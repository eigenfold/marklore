use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, MouseButton, Pixels, Point, SharedString, Size,
    Window, canvas, div, px, size,
};
use marklore_core::export_multi::PlanItem;
use marklore_core::i18n::{t, t_plural, tf};

use crate::dialog::{self, ButtonTone, Dialog, ModalFrame, ModalPlacement, render_dialog_button};
use crate::find::SearchField;
use crate::floating::{FloatSpec, Side, place_floating};
use crate::icons::{self, Icon};
use crate::indexrow::RowRole;
use crate::settings::ExportThemePref;
use crate::shell_style::{elevation, focus, layout, radius, space, tabular_nums, ui_font};

use super::{
    AdvancedDropdown, ExportInfoTip, HTML_FOLDS_INFO_TEXT, INFO_TIP_MAX_W, MultiExportCancel,
    MultiExportConfirm, MultiExportDialog, MultiExportDown, MultiExportEnd, MultiExportFocus,
    MultiExportFormat, MultiExportHome, MultiExportLeft, MultiExportRight, MultiExportShiftTab,
    MultiExportSource, MultiExportSpace, MultiExportTab, MultiExportUp, PAGED_INFO_TIP_TEXT,
    PAPER_SIZES, PDF_FOLDS_INFO_TEXT, PICKER_DIALOG_W, SINGLE_FILE_INFO_TEXT, format_bytes_est,
    paper_size_label, theme_pref_label,
};

const PICKER_LIST_MAX_H: f32 = 200.0;
const PREVIEW_LIST_MAX_H: f32 = 160.0;

pub(super) fn place_advanced_dropdown(anchor: Bounds<Pixels>, count: usize, viewport: Size<Pixels>) -> (Point<Pixels>, Pixels) {
    let menu_h = 2.0 * space::S1 + count as f32 * crate::shell_style::ui_scale().row_h;
    let spec = FloatSpec {
        gap: space::INSET_HAIR,
        min_width: layout::SETTINGS_CONTROL_W,
        clamp_x: (false, false),
        inside: false,
        ..FloatSpec::in_window(anchor, size(anchor.size.width, px(menu_h)), viewport, Side::Below)
    };
    (place_floating(spec).origin, spec.width())
}

pub(super) fn place_export_info_tip(anchor: Bounds<Pixels>, viewport: Size<Pixels>) -> Point<Pixels> {
    let est_h = 4.0 * crate::shell_style::ui_scale().sm.line_height + 2.0 * space::S1;
    place_floating(FloatSpec {
        inset: layout::TOOLTIP_CLAMP_MARGIN,
        inside: false,
        ..FloatSpec::in_window(anchor, size(px(INFO_TIP_MAX_W), px(est_h)), viewport, Side::Below)
    })
    .origin
}

impl MultiExportDialog {
    /// Close a popup when its control leaves the body. A control opened
    /// off screen still needs a frame to scroll into view.
    fn popup_anchor<F: FnOnce(&mut Self) + 'static>(
        cell: Rc<Cell<Option<Bounds<Pixels>>>>, active: bool, cx: &Context<Self>, close: F,
    ) -> impl IntoElement + use<F> {
        let dialog = cx.weak_entity();
        canvas(move |bounds, w, cx| {
            let anchor = bounds.intersects(&w.content_mask().bounds).then_some(bounds);
            if cell.replace(anchor) != anchor && active {
                if anchor.is_none() {
                    w.defer(cx, move |_, cx| {
                        if cell.get().is_none() {
                            let _ = dialog.update(cx, |this, cx| {
                                close(this);
                                cx.notify();
                            });
                        }
                    });
                } else {
                    w.request_animation_frame();
                }
            }
        }, |_, _, _, _| {}).absolute().inset_0()
    }

    fn render_checkbox_row(
        &self,
        id: &'static str,
        checked: bool,
        disabled: bool,
        focused: bool,
        label: impl Into<SharedString>,
        on_toggle: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let box_el = div()
            .relative()
            .flex_none()
            .size(px(space::S4))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(if checked { p.accent } else { p.muted })
            .bg(if checked { p.accent } else { p.paper })
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |b| {
                b.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.paper))
            })
            .when(focused && !disabled, |b| {
                b.child(focus::ring(radius::SM, focus::Kind::Button))
            });
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(space::S2))
            .when(disabled, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.kb_focus = None;
                        this.open_dropdown = None;
                        this.dismiss_info();
                        on_toggle(this, window, cx);
                    }))
            })
            .relative().children(dialog::focus_target_for(focused, Some(checked)))
            .child(box_el)
            .child(
                div()
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .font_features(tabular_nums())
                    .text_color(p.ink)
                    .child(label.into()),
            )
            .into_any_element()
    }

    fn render_info_button(
        &self,
        id: &'static str,
        tip: ExportInfoTip,
        focus_target: MultiExportFocus,
        bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette();
        let focused = !busy && self.kb_focus == Some(focus_target);
        let active = self.active_info == Some(tip) || focused;
        div()
            .id(id)
            .relative()
            .children(dialog::focus_target_for(focused, (self.active_info == Some(tip)).then_some(())))
            .flex_none()
            .size(px(icons::COMPACT_BOX))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_center()
            .when(busy, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
            .when(active, |d| d.bg(p.hover))
            .when(focused, |d| {
                d.child(focus::ring(radius::SM, focus::Kind::Button))
            })
            .when(!busy, |d| {
                d.cursor_pointer()
                    .hover(|st| st.bg(p.hover))
                    .on_hover(cx.listener(move |this, &hovered, _, cx| {
                        this.on_info_hover(tip, hovered, cx);
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.kb_focus = None;
                        this.open_dropdown = None;
                        this.toggle_info_tip(tip);
                        cx.notify();
                    }))
            })
            .child(icons::icon(
                Icon::Info,
                icons::STANDARD_GLYPH,
                if active { p.ink } else { p.muted },
            ))
            .child(Self::popup_anchor(bounds_cell, self.active_info == Some(tip), cx, move |this| {
                if this.active_info == Some(tip) {
                    this.dismiss_info();
                }
            }))
            .into_any_element()
    }

    fn render_select_row(
        &self,
        id: &'static str,
        label: &'static str,
        value_label: &'static str,
        kind: AdvancedDropdown,
        focus_target: MultiExportFocus,
        bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let active = self.open_dropdown == Some(kind);
        let focused = !busy && self.kb_focus == Some(focus_target);
        let border = if active || focused { p.accent } else { p.line };

        let select_box = div()
            .id(id)
            .relative()
            .children(dialog::focus_target_for(focused, active.then_some(())))
            .w(px(layout::SETTINGS_CONTROL_W))
            .h(px(crate::shell_style::ui_scale().control_h))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .border_1()
            .border_color(border)
            .bg(p.bg)
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .text_color(p.ink)
            .when(busy, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
            .when(!busy, |d| {
                d.cursor_pointer()
                    .hover(|st| st.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.kb_focus = None;
                        if this.open_dropdown == Some(kind) {
                            this.open_dropdown = None;
                        } else {
                            this.open_advanced_dropdown(kind);
                        }
                        cx.notify();
                    }))
            })
            .child(value_label)
            .child(icons::icon(Icon::ChevronDown, icons::COMPACT_GLYPH, p.muted))
            .child(Self::popup_anchor(bounds_cell, active, cx, move |this| {
                if this.open_dropdown == Some(kind) {
                    this.open_dropdown = None;
                }
            }));

        let control: AnyElement = select_box.into_any_element();

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(space::S3))
            .child(
                div()
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .text_color(p.ink)
                    .child(label),
            )
            .child(control)
            .into_any_element()
    }

    fn render_advanced_dropdown(
        &self,
        viewport: gpui::Size<Pixels>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let kind = self.open_dropdown?;
        let anchor = match kind {
            AdvancedDropdown::Theme => self.theme_select_bounds.get()?,
            AdvancedDropdown::PaperSize => self.paper_select_bounds.get()?,
        };
        let p = crate::theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let count = match kind {
            AdvancedDropdown::Theme => ExportThemePref::ALL.len(),
            AdvancedDropdown::PaperSize => PAPER_SIZES.len(),
        };
        let (origin, width) = place_advanced_dropdown(anchor, count, viewport);

        let mut menu = elevation::apply_depth(
            div()
                .id("export-advanced-popup")
                .debug_selector(|| "export-advanced-popup".into())
                .occlude()
                .absolute()
                .left(origin.x)
                .top(origin.y)
                .w(width)
                .p(px(space::S1))
                .rounded(px(radius::MD))
                .bg(p.paper)
                .font(ui_font(cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            elevation::Elevation::L2,
            crate::theme::current(),
        )
        .flex()
        .flex_col();

        for ix in 0..count {
            let (label, selected) = match kind {
                AdvancedDropdown::Theme => {
                    let v = ExportThemePref::ALL[ix];
                    (theme_pref_label(v), self.theme_pref == v)
                }
                AdvancedDropdown::PaperSize => {
                    let v = PAPER_SIZES[ix];
                    (paper_size_label(v), self.paper_size == v)
                }
            };
            let highlighted = self.dropdown_highlight == ix;
            menu = menu.child(
                div()
                    .id(("export-adv-opt", ix))
                    .relative()
                    .w_full()
                    .h(px(crate::shell_style::ui_scale().row_h))
                    .px(px(space::S2))
                    .rounded(px(radius::SM))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .text_color(if selected { p.accent } else { p.ink })
                    .cursor_pointer()
                    .when(highlighted, |d| {
                        d.bg(p.hover).child(
                            crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Row),
                        )
                    })
                    .hover(|st| st.bg(p.hover))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.dropdown_highlight != ix {
                            this.dropdown_highlight = ix;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.kb_focus = None;
                        match kind {
                            AdvancedDropdown::Theme => {
                                this.set_theme_pref(ExportThemePref::ALL[ix]);
                            }
                            AdvancedDropdown::PaperSize => {
                                this.set_paper_size(PAPER_SIZES[ix]);
                            }
                        }
                        cx.notify();
                    }))
                    .child(label)
                    .when(selected, |d| {
                        d.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.accent))
                    }),
            );
        }
        Some(menu.into_any_element())
    }

    fn render_info_tooltip(
        &self,
        viewport: gpui::Size<Pixels>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let tip = self.active_info?;
        let (anchor, text) = match tip {
            ExportInfoTip::Folds => (
                self.folds_info_bounds.get()?,
                match self.format {
                    MultiExportFormat::Html => t(HTML_FOLDS_INFO_TEXT),
                    MultiExportFormat::Pdf => t(PDF_FOLDS_INFO_TEXT),
                },
            ),
            ExportInfoTip::SingleFile => {
                if self.format != MultiExportFormat::Html {
                    return None;
                }
                (self.single_file_info_bounds.get()?, t(SINGLE_FILE_INFO_TEXT))
            }
            ExportInfoTip::Paged => {
                if self.format != MultiExportFormat::Html || self.is_single() {
                    return None;
                }
                (self.paged_info_bounds.get()?, t(PAGED_INFO_TIP_TEXT))
            }
        };
        let origin = place_export_info_tip(anchor, viewport);
        Some(
            crate::tooltip::surface(text.into_any_element(), cx)
                .id("export-info-tooltip")
                .debug_selector(|| "export-info-tooltip".into())
                .occlude()
                .absolute()
                .left(origin.x)
                .top(origin.y)
                .w(px(INFO_TIP_MAX_W))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .into_any_element(),
        )
    }

    fn render_format_choice_group(&self, busy: bool, cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        let md = crate::shell_style::ui_scale().md;
        let focused = !busy && self.kb_focus == Some(MultiExportFocus::Format);
        let choices = self.format_choices();

        let mut group = div()
            .id("export-format-group")
            .relative()
            .children(dialog::focus_target_for(focused, Some(self.format)))
            .w(px(layout::SETTINGS_CONTROL_W))
            .h(px(crate::shell_style::ui_scale().control_h))
            .p(px(space::INSET_HAIR))
            .rounded(px(radius::SM))
            .bg(p.bg)
            .border_1()
            .border_color(if focused { p.accent } else { p.line })
            .flex()
            .items_center()
            .gap(px(space::INSET_HAIR))
            .when(busy, |d| d.opacity(0.45));

        for (fmt, label) in choices {
            let active = self.format == fmt;
            let seg = div()
                .id(("export-format-seg", fmt as usize))
                .flex_1()
                .h_full()
                .rounded(px(radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(if active { p.accent } else { p.muted })
                .when(active, |d| d.bg(p.hover))
                .when(!busy, |d| {
                    d.cursor_pointer()
                        .when(!active, |s| {
                            s.hover(move |st| st.text_color(p.ink))
                                .active(move |st| st.bg(p.pressed))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.kb_focus = None;
                            this.set_format(fmt);
                            cx.notify();
                        }))
                })
                .child(label);
            group = group.child(seg);
        }

        let control: AnyElement = group.into_any_element();

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(space::S3))
            .child(
                div()
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .text_color(p.ink)
                    .child(t("格式")),
            )
            .child(control)
            .into_any_element()
    }

    fn render_advanced_section(&self, busy: bool, cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        let xs = crate::shell_style::ui_scale().xs;
        let chevron = if self.advanced_open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let focused = !busy && self.kb_focus == Some(MultiExportFocus::AdvancedToggle);
        let summary = (!self.advanced_open).then(|| {
            format!(
                "{} · {}",
                theme_pref_label(self.theme_pref),
                paper_size_label(self.paper_size)
            )
        });

        let header = div()
            .id("export-advanced-toggle")
            .relative()
            .children(dialog::focus_target_for(focused, Some(self.advanced_open)))
            .h(px(crate::shell_style::ui_scale().row_h))
            .mx(px(-space::S2))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .justify_between()
            .when(busy, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
            .when(!busy, |d| {
                d.cursor_pointer()
                    .hover(|st| st.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.kb_focus = None;
                        this.dismiss_info();
                        this.set_advanced_open(!this.advanced_open);
                        cx.notify();
                    }))
            })
            .when(focused, |d| {
                d.bg(p.hover)
                    .child(focus::ring(radius::SM, focus::Kind::Row))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::S1))
                    .child(icons::icon(chevron, icons::COMPACT_GLYPH, p.muted))
                    .child(
                        div()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .font_weight(xs.weight_strong)
                            .text_color(p.muted)
                            .child(t("高级")),
                    ),
            )
            .when_some(summary, |d, text| {
                d.child(
                    div()
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .font_features(tabular_nums())
                        .text_color(p.muted)
                        .child(text),
                )
            });

        let mut section = div().w_full().flex().flex_col().child(header);
        if self.advanced_open {
            let body = div()
                .w_full()
                .pt(px(space::S2))
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .child(self.render_select_row(
                    "export-theme-select",
                    t("主题"),
                    theme_pref_label(self.theme_pref),
                    AdvancedDropdown::Theme,
                    MultiExportFocus::Theme,
                    self.theme_select_bounds.clone(),
                    busy,
                    cx,
                ))
                .child(self.render_select_row(
                    "export-paper-select",
                    t("纸张大小"),
                    paper_size_label(self.paper_size),
                    AdvancedDropdown::PaperSize,
                    MultiExportFocus::PaperSize,
                    self.paper_select_bounds.clone(),
                    busy,
                    cx,
                ));
            section = section.child(body);
        }
        section.into_any_element()
    }

    fn render_multi_preview(&self, card: Dialog, busy: bool, cx: &Context<Self>) -> Dialog {
        let p = crate::theme::palette();
        let sm = crate::shell_style::ui_scale().sm;
        let is_picker = self.is_picker();
        let list_max_h = if is_picker {
            PICKER_LIST_MAX_H
        } else {
            PREVIEW_LIST_MAX_H
        };
        let row_count = if self.planning.is_some() { 0 } else { self.hierarchy.len() };
        let mut list = if row_count > 0 {
            let rh = crate::shell_style::ui_scale().row_h;
            let inner_h = (row_count as f32 * rh)
                .min(list_max_h - 2.0 * space::S1)
                .max(rh);
            div()
                .id("multi-export-list")
                .w_full()
                .h(px(inner_h + 2.0 * space::S1))
                .min_h(px(inner_h.min(3.0 * rh) + 2.0 * space::S1))
                .p(px(space::S1))
                .rounded(px(radius::MD))
                .bg(p.panel)
                .flex()
                .flex_col()
        } else {
            div()
                .id("multi-export-list")
                .w_full()
                .max_h(px(list_max_h))
                .p(px(space::S1))
                .rounded(px(radius::MD))
                .bg(p.panel)
                .flex()
                .flex_col()
        };

        if let Some(plan_st) = &self.planning {
            let found = plan_st.scanned.load(Ordering::Relaxed);
            let msg = if found == 0 {
                t("正在后台扫描文件夹…").to_string()
            } else {
                t_plural(
                    found,
                    "正在后台扫描文件夹（已找到 {n} 篇）…",
                    "Scanning folder ({n} note found)…",
                    "Scanning folder ({n} notes found)…",
                )
            };
            list = list.child(
                div()
                    .id("multi-export-scanning")
                    .h(px(crate::shell_style::ui_scale().row_h))
                    .px(px(space::S2))
                    .flex()
                    .items_center()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .font_features(tabular_nums())
                    .text_color(p.muted)
                    .child(msg),
            );
        } else if row_count == 0 {
            if is_picker {
                list = list.child(
                    div()
                        .id("multi-export-empty-filter")
                        .h(px(crate::shell_style::ui_scale().row_h))
                        .px(px(space::S2))
                        .flex()
                        .items_center()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .child(t("没有匹配的笔记或文件夹")),
                );
            }
        } else {
            let list_focused = !busy && self.kb_focus == Some(MultiExportFocus::Checklist);
            let view = cx.entity();
            list = self.hierarchy.mount_uniform(
                list,
                "multi-export-list-rows",
                "multi-export-list-smooth",
                None,
                move |range, _window, cx| {
                    let dlg = view.read(cx);
                    let p = crate::theme::palette();
                    let sm = crate::shell_style::ui_scale().sm;
                    range
                        .map(|row_ix| {
                            let item_ix = dlg.visible_rows.get(row_ix).copied().unwrap_or(row_ix);
                            let title = match &dlg.plan.items[item_ix] {
                                PlanItem::Folder(f) => f.title.clone(),
                                PlanItem::Note(n) => n.title.clone(),
                            };
                            let is_folder = dlg.hierarchy.row(row_ix).is_some_and(|r| r.role == RowRole::Group);
                            let indent = dlg.hierarchy.row_indent_px(row_ix, space::S2, space::S3, Some(6));
                            let row_id = if is_picker { ("multi-export-pick", row_ix) } else { ("multi-export-item", row_ix) };
                            let mut row = div()
                                .id(row_id)
                                .w_full()
                                .h(px(crate::shell_style::ui_scale().row_h))
                                .pl(px(indent))
                                .pr(px(space::S2))
                                .rounded(px(radius::SM))
                                .flex()
                                .items_center()
                                .gap(px(if is_picker { space::S2 } else { space::S1 }));
                            if is_picker {
                                let (ticked, partial) = if is_folder {
                                    dlg.folder_check_state(item_ix)
                                } else {
                                    (dlg.checked.get(item_ix).copied().unwrap_or(false), false)
                                };
                                let row_focused = list_focused && dlg.list_cursor == Some(row_ix);
                                let chk_filled = ticked || partial;
                                let chk_box = div()
                                    .flex_none()
                                    .size(px(space::S4))
                                    .rounded(px(radius::SM))
                                    .border_1()
                                    .border_color(if chk_filled { p.accent } else { p.line })
                                    .bg(if chk_filled { p.accent } else { p.paper })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(ticked, |b| b.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.paper)))
                                    .when(partial, |b| b.child(icons::icon(Icon::Minus, icons::COMPACT_GLYPH, p.paper)));
                                let ent = view.clone();
                                row = row
                                    .relative()
                                    .when(row_focused, |d| d.bg(p.hover).child(focus::ring(radius::SM, focus::Kind::Row)))
                                    .when(!busy, |d| {
                                        d.cursor_pointer()
                                            .hover(|st| st.bg(p.hover))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(move |_, _, cx| {
                                                ent.update(cx, |this, cx| {
                                                    this.kb_focus = None;
                                                    this.list_cursor = Some(row_ix);
                                                    this.toggle_picker_row(item_ix);
                                                    cx.notify();
                                                });
                                            })
                                    })
                                    .child(chk_box);
                            }
                            row.when(is_folder, |d| d.child(icons::icon(Icon::Folder, icons::COMPACT_GLYPH, p.muted)))
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(sm.size))
                                        .line_height(px(sm.line_height))
                                        .text_color(p.ink)
                                        .child(title),
                                )
                                .into_any_element()
                        })
                        .collect()
                },
            );
            if list_focused && let Some(cursor) = self.list_cursor {
                list = list.child(dialog::list_focus_target(cursor, self.scroll.clone(), px(crate::shell_style::ui_scale().row_h)));
            }
        }

        let summary_text = if let Some(plan_st) = &self.planning {
            let found = plan_st.scanned.load(Ordering::Relaxed);
            if found == 0 {
                t("正在扫描笔记…").to_string()
            } else {
                t_plural(
                    found,
                    "正在扫描笔记（已找到 {n} 篇）…",
                    "Scanning notes ({n} found)…",
                    "Scanning notes ({n} found)…",
                )
            }
        } else if is_picker {
            let (sel, total, est) = self.picker_stats();
            tf!(
                "已选 {sel} / {total} 篇 · 约 {size}",
                sel => sel,
                total => total,
                size => format_bytes_est(est)
            )
        } else {
            t_plural(self.plan.note_count, "共 {n} 篇笔记", "{n} note", "{n} notes")
        };

        let mut summary_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(space::S2))
            .child(
                div()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .font_features(tabular_nums())
                    .text_color(p.muted)
                    .child(summary_text),
            );
        if is_picker && !self.is_planning() && !self.visible_rows.is_empty() {
            let all_on = self.all_visible_checked();
            let toggle_lbl = if all_on { t("清空") } else { t("全选") };
            let sel_focused = !busy && self.kb_focus == Some(MultiExportFocus::SelectAll);
            summary_row = summary_row.child(
                div()
                    .id("multi-export-select-all")
                    .relative()
                    .children(dialog::focus_target_for(sel_focused, Some(all_on)))
                    .px(px(space::S2))
                    .py(px(space::INSET_HAIR))
                    .rounded(px(radius::SM))
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.accent)
                    .when(!busy, |d| {
                        d.cursor_pointer()
                            .hover(|st| st.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.kb_focus = None;
                                this.toggle_select_all_visible();
                                cx.notify();
                            }))
                    })
                    .when(sel_focused, |d| {
                        d.child(focus::ring(radius::SM, focus::Kind::Button))
                    })
                    .child(toggle_lbl),
            );
        }

        let mut preview_col = div().flex().flex_col().gap(px(space::S2));
        if let Some(search_ent) = &self.search_input {
            let search_focused = !busy && self.kb_focus == Some(MultiExportFocus::Search);
            preview_col = preview_col.child(
                SearchField::new("multi-export-search-box", search_ent.clone(), search_focused)
                    .control_height()
                    .render(cx)
                    .children(dialog::focus_target(search_focused))
                    .w_full(),
            );
        }
        let gap = px(space::S2 - space::S4);
        let card = card.child(preview_col.child(summary_row)).shrink_child(list.mt(gap));
        let message = self.limit_error().map(|s| (s, p.danger))
            .or_else(|| self.limit_warning().map(|s| (s, p.muted)));
        card.when_some(message, |d, (text, color)| {
            d.shrink_child(div().flex_none().mt(gap).text_size(px(sm.size))
                .line_height(px(sm.line_height)).text_color(color).child(text))
        })
    }

    fn dismiss_popups(&mut self, _: &gpui::MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let mut changed = false;
        if self.open_dropdown.take().is_some() {
            changed = true;
        }
        if self.active_info.is_some() {
            self.dismiss_info();
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }
}

impl Render for MultiExportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.plan_dirty {
            self.plan_dirty = false;
            self.start_plan(cx);
        }
        let p = crate::theme::palette();
        let lg = crate::shell_style::ui_scale().lg;
        let sm = crate::shell_style::ui_scale().sm;
        let busy = self.running.is_some() || self.prompting || self.is_planning();
        let is_single = self.is_single();
        let is_picker = self.is_picker();

        let format_row = self.render_format_choice_group(busy, cx);

        let mut options_col = div().flex().flex_col().gap(px(space::S3));
        if self.show_subfolders_toggle {
            options_col = options_col.child(self.render_checkbox_row(
                "multi-export-subfolders",
                self.include_subfolders,
                busy,
                self.kb_focus == Some(MultiExportFocus::Subfolders),
                t("包括子文件夹"),
                |this, _, cx| {
                    this.set_include_subfolders(!this.include_subfolders);
                    cx.notify();
                },
                cx,
            ));
        }
        if matches!(self.source, MultiExportSource::Folder { .. }) && self.plan.has_index {
            options_col = options_col.child(self.render_checkbox_row(
                "multi-export-unlisted",
                self.include_unlisted,
                busy || self.plan.unlisted_count == 0,
                self.kb_focus == Some(MultiExportFocus::Unlisted),
                tf!("包括未列入目录的笔记 ({})", self.plan.unlisted_count),
                |this, _, cx| {
                    this.set_include_unlisted(!this.include_unlisted);
                    cx.notify();
                },
                cx,
            ));
        }

        match self.format {
            MultiExportFormat::Html => {
                options_col = options_col.child(self.render_checkbox_row(
                    "multi-export-toc",
                    self.include_toc,
                    busy,
                    self.kb_focus == Some(MultiExportFocus::Toc),
                    t("附带目录"),
                    |this, _, cx| {
                        this.set_include_toc(!this.include_toc);
                        cx.notify();
                    },
                    cx,
                ));

                let folds_row = div()
                    .flex()
                    .items_center()
                    .gap(px(space::S1))
                    .child(self.render_checkbox_row(
                        "export-interactive-folds",
                        self.interactive_folds,
                        busy,
                        self.kb_focus == Some(MultiExportFocus::Folds),
                        t("保留折叠交互"),
                        |this, _, cx| {
                            this.set_interactive_folds(!this.interactive_folds);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_info_button(
                        "export-folds-info",
                        ExportInfoTip::Folds,
                        MultiExportFocus::FoldsInfo,
                        self.folds_info_bounds.clone(),
                        busy,
                        cx,
                    ));
                options_col = options_col.child(folds_row);

                let single_file_parent = div()
                    .flex()
                    .items_center()
                    .gap(px(space::S1))
                    .child(self.render_checkbox_row(
                        "export-single-file",
                        self.single_file,
                        busy,
                        self.kb_focus == Some(MultiExportFocus::SingleFile),
                        t("打包为单个文件（嵌入图片与字体）"),
                        |this, _, cx| {
                            this.set_single_file(!this.single_file);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_info_button(
                        "export-single-file-info",
                        ExportInfoTip::SingleFile,
                        MultiExportFocus::SingleFileInfo,
                        self.single_file_info_bounds.clone(),
                        busy,
                        cx,
                    ));

                let mut single_file_group = div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .child(single_file_parent);

                if !is_single {
                    let paged_disabled = busy || !self.single_file;
                    let paged_row = div()
                        .pl(px(space::S4))
                        .flex()
                        .items_center()
                        .gap(px(space::S1))
                        .child(self.render_checkbox_row(
                            "multi-export-paged",
                            self.paged_html,
                            paged_disabled,
                            self.kb_focus == Some(MultiExportFocus::Paged),
                            t("每次显示一篇"),
                            |this, _, cx| {
                                this.set_paged_html(!this.paged_html);
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(self.render_info_button(
                            "multi-export-paged-info",
                            ExportInfoTip::Paged,
                            MultiExportFocus::PagedInfo,
                            self.paged_info_bounds.clone(),
                            busy,
                            cx,
                        ));
                    single_file_group = single_file_group.child(paged_row);
                }

                let zip_disabled = busy || self.single_file;
                let zip_row = div()
                    .pl(px(space::S4))
                    .flex()
                    .items_center()
                    .child(self.render_checkbox_row(
                        "multi-export-zip",
                        self.as_zip,
                        zip_disabled,
                        self.kb_focus == Some(MultiExportFocus::Zip),
                        t("打包为 .zip 压缩包"),
                        |this, _, cx| {
                            this.set_as_zip(!this.as_zip);
                            cx.notify();
                        },
                        cx,
                    ));
                single_file_group = single_file_group.child(zip_row);
                options_col = options_col.child(single_file_group);
            }
            MultiExportFormat::Pdf => {
                let pdf_folds_row = div()
                    .flex()
                    .items_center()
                    .gap(px(space::S1))
                    .child(self.render_checkbox_row(
                        "export-pdf-expand-folds",
                        self.pdf_expand_folds,
                        busy,
                        self.kb_focus == Some(MultiExportFocus::Folds),
                        t("展开全部折叠内容"),
                        |this, _, cx| {
                            this.set_pdf_expand_folds(!this.pdf_expand_folds);
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(self.render_info_button(
                        "export-folds-info",
                        ExportInfoTip::Folds,
                        MultiExportFocus::FoldsInfo,
                        self.folds_info_bounds.clone(),
                        busy,
                        cx,
                    ));
                options_col = options_col.child(pdf_folds_row);

                if !is_single {
                    options_col = options_col.child(self.render_checkbox_row(
                        "multi-export-page-breaks",
                        self.page_breaks,
                        busy,
                        self.kb_focus == Some(MultiExportFocus::PageBreaks),
                        t("每篇另起一页"),
                        |this, _, cx| {
                            this.set_page_breaks(!this.page_breaks);
                            cx.notify();
                        },
                        cx,
                    ));
                }
            }
        }

        let advanced_section = self.render_advanced_section(busy, cx);

        let entity_cancel = cx.entity().downgrade();
        let cancel_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
            let _ = entity_cancel.update(cx, |d, cx| {
                d.kb_focus = None;
                d.cancel_or_close(w, cx);
            });
        });
        let entity_ok = cx.entity().downgrade();
        let ok_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
            let _ = entity_ok.update(cx, |d, cx| {
                d.kb_focus = None;
                d.prompt_and_start(w, cx);
            });
        });

        let cancel_focused = !self.prompting && self.kb_focus == Some(MultiExportFocus::Cancel);
        let export_focused = self.can_export() && self.kb_focus == Some(MultiExportFocus::Export);

        let footer = if let Some(run) = &self.running {
            let done = run.done.load(Ordering::Relaxed);
            let cancel_lbl = if run.cancelling { t("正在取消…") } else { t("取消") };
            let mut cancel_btn = render_dialog_button(
                "multi-export-cancel",
                cancel_lbl,
                ButtonTone::Secondary,
                false,
                cancel_cb.clone(),
            )
            .relative();
            if run.cancelling {
                cancel_btn = cancel_btn.opacity(0.45);
            } else if cancel_focused {
                cancel_btn = cancel_btn.child(focus::ring(radius::SM, focus::Kind::Button));
            }
            let status_text = if is_single {
                t("正在导出…").to_string()
            } else {
                tf!(
                    "正在导出 {done} / {total}…",
                    done => done,
                    total => run.total
                )
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .font_features(tabular_nums())
                        .text_color(p.muted)
                        .child(status_text),
                )
                .child(cancel_btn)
        } else {
            let export_label = self.format.primary_button_label();
            let enabled = self.can_export();
            let mut ok_btn = render_dialog_button(
                "multi-export-ok",
                export_label,
                ButtonTone::Primary,
                false,
                ok_cb.clone(),
            )
            .debug_selector(|| "multi-export-ok".into()).relative();
            if !enabled {
                ok_btn = ok_btn.opacity(0.45).cursor(CursorStyle::Arrow);
            } else if export_focused {
                ok_btn = ok_btn.child(focus::ring(radius::SM, focus::Kind::Button));
            }
            let mut cancel_btn = render_dialog_button(
                "multi-export-cancel",
                t("取消"),
                ButtonTone::Secondary,
                false,
                cancel_cb.clone(),
            )
            .debug_selector(|| "multi-export-cancel".into()).relative();
            if self.prompting {
                cancel_btn = cancel_btn.opacity(0.45).cursor(CursorStyle::Arrow);
            } else if cancel_focused {
                cancel_btn = cancel_btn.child(focus::ring(radius::SM, focus::Kind::Button));
            }
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(space::S2))
                .child(cancel_btn)
                .child(ok_btn)
        };

        let card_title = if is_picker {
            self.title.clone()
        } else {
            tf!("导出“{}”", self.title)
        };

        let mut card = Dialog::new("multi-export-dialog");
        if is_picker {
            card = card.w(px(PICKER_DIALOG_W));
        }
        if self.can_switch_to_multi() {
            let switch_focused =
                !busy && self.kb_focus == Some(MultiExportFocus::SwitchToMulti);
            let header_row = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::S2))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(lg.size))
                        .line_height(px(lg.line_height))
                        .font_weight(lg.weight)
                        .text_color(p.ink)
                        .child(card_title),
                )
                .child(
                    div()
                        .id("export-switch-multi")
                        .relative()
                        .flex_none()
                        .px(px(space::S2))
                        .py(px(space::INSET_HAIR))
                        .rounded(px(radius::SM))
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.accent)
                        .when(busy, |d| d.opacity(0.45).cursor(CursorStyle::Arrow))
                        .when(!busy, |d| {
                            d.cursor_pointer()
                                .hover(|st| st.bg(p.hover))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.kb_focus = None;
                                    if let Some(cb) = this.on_switch_multi.clone() {
                                        cb(window, cx);
                                    }
                                }))
                        })
                        .when(switch_focused, |d| {
                            d.child(focus::ring(radius::SM, focus::Kind::Button))
                        })
                        .child(t("选择多篇…")),
                );
            card = card.header(header_row);
        } else {
            card = card.title(card_title);
        }

        card = card
            .child(format_row)
            .child(options_col)
            .child(advanced_section);

        if !is_single {
            card = self.render_multi_preview(card, busy, cx);
        }

        let card = card
            .footer(footer)
            .track_focus(&self.focus.handle)
            .key_context("MultiExportDialog")
            .on_action(cx.listener(|this, _: &MultiExportTab, window, cx| {
                cx.stop_propagation();
                this.step_focus(false, Some(window), cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &MultiExportShiftTab, window, cx| {
                cx.stop_propagation();
                this.step_focus(true, Some(window), cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &MultiExportCancel, window, cx| {
                cx.stop_propagation();
                this.cancel_or_close(window, cx);
            }))
            .on_action(cx.listener(|this, _: &MultiExportConfirm, window, cx| {
                cx.stop_propagation();
                if this.open_dropdown.is_some() {
                    this.commit_dropdown_highlight();
                    cx.notify();
                } else {
                    match this.kb_focus {
                        Some(MultiExportFocus::Theme | MultiExportFocus::PaperSize
                            | MultiExportFocus::AdvancedToggle | MultiExportFocus::SelectAll
                            | MultiExportFocus::FoldsInfo | MultiExportFocus::SingleFileInfo
                            | MultiExportFocus::PagedInfo | MultiExportFocus::SwitchToMulti) => {
                            if this.toggle_focused_control(window, cx) {
                                cx.notify();
                            }
                        }
                        Some(MultiExportFocus::Cancel) => {
                            this.cancel_or_close(window, cx);
                        }
                        _ => {
                            this.prompt_and_start(window, cx);
                        }
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportSpace, window, cx| {
                cx.stop_propagation();
                if this.open_dropdown.is_some() {
                    this.commit_dropdown_highlight();
                    cx.notify();
                } else {
                    match this.kb_focus {
                        Some(MultiExportFocus::Cancel) => this.cancel_or_close(window, cx),
                        Some(MultiExportFocus::Export) => this.prompt_and_start(window, cx),
                        Some(_) => {
                            if this.toggle_focused_control(window, cx) {
                                cx.notify();
                            }
                        }
                        None => {}
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportUp, _, cx| {
                cx.stop_propagation();
                let moved = if this.open_dropdown.is_none()
                    && this.kb_focus == Some(MultiExportFocus::Checklist)
                {
                    this.step_list_cursor(-1)
                } else {
                    this.step_choice_or_dropdown(-1)
                };
                if moved {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportDown, _, cx| {
                cx.stop_propagation();
                let moved = if this.open_dropdown.is_none()
                    && this.kb_focus == Some(MultiExportFocus::Checklist)
                {
                    this.step_list_cursor(1)
                } else {
                    this.step_choice_or_dropdown(1)
                };
                if moved {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportLeft, _, cx| {
                cx.stop_propagation();
                if this.step_choice_or_dropdown(-1) || this.step_footer_lr(false) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportRight, _, cx| {
                cx.stop_propagation();
                if this.step_choice_or_dropdown(1) || this.step_footer_lr(true) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportHome, _, cx| {
                cx.stop_propagation();
                let moved = if this.open_dropdown.is_none()
                    && this.kb_focus == Some(MultiExportFocus::Checklist)
                {
                    this.set_list_edge(false)
                } else {
                    this.set_choice_edge(false)
                };
                if moved {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &MultiExportEnd, _, cx| {
                cx.stop_propagation();
                let moved = if this.open_dropdown.is_none()
                    && this.kb_focus == Some(MultiExportFocus::Checklist)
                {
                    this.set_list_edge(true)
                } else {
                    this.set_choice_edge(true)
                };
                if moved {
                    cx.notify();
                }
            }))
            .capture_key_down(crate::dialog::keep_commands_inside)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::dismiss_popups));

        let viewport = window.viewport_size();
        ModalFrame::new("multi-export-dialog", ModalPlacement::Centered, card)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::dismiss_popups))
            .children(self.render_advanced_dropdown(viewport, cx))
            .children(self.render_info_tooltip(viewport, cx))
            .into_any_element()
    }
}
