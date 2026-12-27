use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, ElementId, MouseButton, Pixels, Window, canvas, div, px};
use marklore_core::i18n::{t, tf};
use crate::settings::Settings;
use crate::desktop::AssociationStatus;
use crate::shell::Shell;
use crate::icons::{self, Icon};

use super::focus::{ActivateFn, FocusCollector, FocusTarget};
use super::{RowDef, SettingsPanelState, apply_setting_kv, row_control, row_select_options};

const SWITCH_WIDTH: f32 = 32.0;

pub(super) fn switch_widget(
    id: &'static str,
    on: bool,
    disabled: bool,
    anchors: Option<&Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>>,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let key = id;
    let sw = switch_control(
        (ElementId::from("settings-switch"), id).into(),
        (ElementId::from("switch-transition"), id).into(),
        on,
        disabled,
        FocusTarget::Switch(id),
        Some(id),
        focus,
        move |shell, window, cx| {
            match key {
                "close-to-tray" => return shell.set_close_to_tray(!on, window, cx),
                "portable-mode" => return shell.switch_portable(!on, window, cx),
                "start-at-login" => {
                    if let Err(error) = shell.desktop.set_startup(!on) {
                        shell.show_toast(error, false, cx);
                    }
                    cx.notify();
                    return;
                }
                _ => {}
            }
            let mut next = crate::settings::current();
            let _ = apply_setting_kv(&mut next, key, "toggle");
            shell.apply_settings(next, window, cx);
        },
        cx,
    );
    match anchors.cloned() {
        Some(anchors) => div()
            .relative()
            .flex_none()
            .child(sw)
            .child(
                canvas(
                    move |bounds, _, _| {
                        anchors.borrow_mut().insert(key, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element(),
        None => sw,
    }
}

/// A switch whose click runs `on_toggle` (one per library folder on the AI
/// page; `switch_widget` for a setting's own switch).
#[allow(clippy::too_many_arguments)]
pub(super) fn switch_control(
    id: ElementId,
    transition_id: ElementId,
    on: bool,
    disabled: bool,
    target: FocusTarget,
    row_key: Option<&'static str>,
    focus: &mut FocusCollector,
    on_toggle: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let track_off = p.muted.opacity(0.45);
    let act: ActivateFn = Rc::new(on_toggle);
    let focused = !disabled && focus.register(target, row_key, Some(act.clone()));
    let control = div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(SWITCH_WIDTH))
        .h(px(20.0))
        .rounded(px(crate::shell_style::radius::PILL))
        .when(disabled, |d| d.opacity(0.45))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act(shell, window, cx);
                }))
        });
    crate::motion::Transition {
        id: transition_id,
        target: if on { 1.0 } else { 0.0 },
        duration: crate::motion::SWITCH,
        draw: move |value| {
            control
                .bg(crate::motion::mix_color(track_off, p.accent, value))
                .child(
                    div()
                        .absolute()
                        .top(px(crate::shell_style::space::INSET_HAIR))
                        .left(px(2.0 + value * 12.0))
                        .size(px(16.0))
                        .rounded(px(crate::shell_style::radius::PILL))
                        .bg(p.paper),
                )
                .when(focused, |d| {
                    d.child(crate::shell_style::focus::ring(crate::shell_style::radius::PILL, crate::shell_style::focus::Kind::Button))
                })
                .into_any_element()
        },
    }
    .into_any_element()
}

pub(super) fn select_widget(
    key: &'static str,
    disabled: bool,
    panel: &SettingsPanelState,
    s: &Settings,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let ui = crate::shell_style::ui_scale();
    let Some((opts, selected_ix)) = row_select_options(key, s) else {
        return div().into_any_element();
    };
    let label = opts[selected_ix].label.clone();
    let is_open = panel.open_select.as_ref().is_some_and(|o| o.row_key == key);
    let act: ActivateFn = Rc::new(move |shell, _, cx| {
        shell.toggle_settings_select(key, cx);
    });
    let focused = !disabled && focus.register(FocusTarget::Select(key), Some(key), Some(act.clone()));
    let anchors = panel.select_anchors.clone();
    let border = if is_open || focused { p.accent } else { p.line };
    let select_box = div()
        .id((ElementId::from("settings-select"), key))
        .relative()
        .w(px(crate::shell_style::layout::SETTINGS_CONTROL_W))
        .max_w_full()
        .h(px(ui.control_h))
        .px(px(crate::shell_style::space::S2))
        .rounded(px(crate::shell_style::radius::SM))
        .border_1()
        .border_color(border)
        .bg(p.bg)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(crate::shell_style::space::S1))
        .text_size(px(ui.md.size))
        .line_height(px(ui.md.line_height))
        .text_color(p.ink)
        .when(disabled, |d| d.opacity(0.45))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act(shell, window, cx);
                }))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
        .child(
            icons::icon(Icon::ChevronDown, icons::COMPACT_GLYPH, p.muted)
                .flex_none(),
        )
        .child(
            canvas(
                move |bounds, _, _| {
                    anchors.borrow_mut().insert(key, bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
    select_box.into_any_element()
}

/// Unified px stepper control (`[ - | N px | + ]`, click middle value to reset).
pub(super) fn px_stepper_widget(
    key: &'static str,
    value: u16,
    min: u16,
    max: u16,
    default: u16,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let ui = crate::shell_style::ui_scale();
    let can_out = value > min;
    let can_in = value < max;
    let act_out: ActivateFn = Rc::new(move |shell, window, cx| {
        let mut next = crate::settings::current();
        let _ = apply_setting_kv(&mut next, key, "out");
        shell.apply_settings(next, window, cx);
    });
    let act_reset: ActivateFn = Rc::new(move |shell, window, cx| {
        let mut next = crate::settings::current();
        let _ = apply_setting_kv(&mut next, key, "reset");
        shell.apply_settings(next, window, cx);
    });
    let act_in: ActivateFn = Rc::new(move |shell, window, cx| {
        let mut next = crate::settings::current();
        let _ = apply_setting_kv(&mut next, key, "in");
        shell.apply_settings(next, window, cx);
    });
    let focused_out = can_out && focus.register(FocusTarget::StepperOut(key), Some(key), Some(act_out.clone()));
    let focused_reset = focus.register(FocusTarget::StepperReset(key), Some(key), Some(act_reset.clone()));
    let focused_in = can_in && focus.register(FocusTarget::StepperIn(key), Some(key), Some(act_in.clone()));
    let reset_tip = tf!("恢复默认（{default} px）", default => default);
    div()
        .w(px(crate::shell_style::layout::SETTINGS_CONTROL_W))
        .max_w_full()
        .h(px(ui.control_h))
        .bg(p.bg)
        .border_1()
        .border_color(p.line)
        .rounded(px(crate::shell_style::radius::SM))
        .flex()
        .items_center()
        .justify_between()
        .px(px(crate::shell_style::space::S1))
        .child(
            div()
                .id((ElementId::from("settings-stepper-out"), key))
                .relative()
                .w(px(32.0))
                .h(px(ui.control_h - crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .when(!can_out, |d| d.opacity(0.45))
                .when(can_out, |d| {
                    d.cursor_pointer()
                        .hover(|st| st.bg(p.hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.clear_settings_kb_focus(window, cx);
                            act_out(shell, window, cx);
                        }))
                })
                .when(focused_out, |d| {
                    d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
                })
                .child(icons::icon(Icon::Minus, icons::STANDARD_GLYPH, p.ink)),
        )
        .child(
            div()
                .id((ElementId::from("settings-stepper-reset"), key))
                .relative()
                .flex_1()
                .h(px(ui.control_h - crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(ui.md.size))
                .line_height(px(ui.md.line_height))
                .font_features(crate::shell_style::tabular_nums())
                .text_color(p.ink)
                .tooltip(crate::tooltip::Tooltip::text(reset_tip))
                .hover(|st| st.bg(p.hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act_reset(shell, window, cx);
                }))
                .when(focused_reset, |d| {
                    d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
                })
                .child(format!("{value} px")),
        )
        .child(
            div()
                .id((ElementId::from("settings-stepper-in"), key))
                .relative()
                .w(px(32.0))
                .h(px(ui.control_h - crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_center()
                .when(!can_in, |d| d.opacity(0.45))
                .when(can_in, |d| {
                    d.cursor_pointer()
                        .hover(|st| st.bg(p.hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |shell, _, window, cx| {
                            shell.clear_settings_kb_focus(window, cx);
                            act_in(shell, window, cx);
                        }))
                })
                .when(focused_in, |d| {
                    d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
                })
                .child(icons::icon(Icon::Plus, icons::STANDARD_GLYPH, p.ink)),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
pub(super) enum ButtonWidth {
    Fixed(f32),
    Min(f32),
    /// At least this wide, and its part of what a wrapping row has left.
    Share(f32),
}

impl From<f32> for ButtonWidth {
    fn from(w: f32) -> Self {
        Self::Fixed(w)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn action_button(
    id: impl Into<ElementId>,
    focus_id: impl Into<String>,
    row_key: Option<&'static str>,
    label: impl Into<gpui::SharedString>,
    width: impl Into<ButtonWidth>,
    disabled: bool,
    focus: &mut FocusCollector,
    on_press: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let width = width.into();
    let act: ActivateFn = Rc::new(on_press);
    let focused = !disabled
        && focus.register(
            FocusTarget::Button(focus_id.into()),
            row_key,
            Some(act.clone()),
        );
    let ui = crate::shell_style::ui_scale();
    let el = div()
        .id(id)
        .relative()
        .max_w_full()
        .h(px(ui.control_h))
        .px(px(crate::shell_style::space::S3))
        .rounded(px(crate::shell_style::radius::SM))
        .border_1()
        .border_color(p.line)
        .bg(p.bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(ui.md.size))
        .line_height(px(ui.md.line_height))
        .text_color(p.ink)
        .whitespace_nowrap()
        .when(disabled, |d| d.opacity(0.45))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .active(|st| st.bg(p.pressed))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act(shell, window, cx);
                }))
        })
        .when(focused, |d| {
            d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
        });
    match width {
        ButtonWidth::Fixed(w) => el
            .w(px(w))
            .min_w_0()
            .child(div().min_w_0().overflow_hidden().text_ellipsis().child(label.into())),
        ButtonWidth::Min(w) => el
            .min_w(px(w))
            .flex_none()
            .child(div().child(label.into())),
        ButtonWidth::Share(w) => el
            .min_w(px(w))
            .flex_grow_1()
            .flex_shrink_0()
            .child(div().child(label.into())),
    }
    .into_any_element()
}

pub(super) fn info_icon_button(
    key: &'static str,
    row_key: Option<&'static str>,
    panel: &SettingsPanelState,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let active = panel.info_open == Some(key);
    let anchors = panel.info_anchors.clone();
    let act: ActivateFn = Rc::new(move |shell, _, cx| {
        shell.show_settings_info(key, true, cx);
    });
    let focused = focus.register(
        FocusTarget::Info(key),
        row_key.or(Some(key)),
        Some(act.clone()),
    );
    div()
        .id((ElementId::from("setting-info"), key))
        .relative()
        .flex_none()
        .size(px(icons::COMPACT_BOX))
        .rounded(px(crate::shell_style::radius::SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|st| st.bg(p.hover))
        .when(active, |b| b.bg(p.accent_soft))
        .when(focused, |b| {
            b.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
        })
        .on_hover(cx.listener(move |shell, hovered: &bool, _, cx| {
            shell.hover_settings_info(key, *hovered, cx);
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |shell, _, window, cx| {
            cx.stop_propagation();
            shell.clear_settings_kb_focus(window, cx);
            act(shell, window, cx);
        }))
        .child(icons::icon(
            Icon::Info,
            icons::STANDARD_GLYPH,
            if active { p.accent } else { p.muted },
        ))
        .child(
            canvas(
                move |bounds, window, _| {
                    // The tooltip is placed from these bounds when it is built;
                    // if the open row moved (scroll, page switch), draw once more.
                    let moved = anchors.borrow_mut().insert(key, bounds) != Some(bounds);
                    if moved && active {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

pub(super) fn inline_warning(text: &'static str) -> AnyElement {
    let p = crate::theme::palette();
    let xs = crate::shell_style::ui_scale().xs;
    div()
        .w_full()
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .text_color(p.danger)
        .child(text)
        .into_any_element()
}

pub(super) fn control_column(control: AnyElement) -> gpui::Div {
    div()
        .w(px(crate::shell_style::layout::SETTINGS_CONTROL_W))
        .max_w_full()
        .flex_none()
        .flex()
        .justify_end()
        .child(control)
}

/// The muted second line of a row.
pub(super) fn row_subtitle(key: &str, assoc: &AssociationStatus) -> Option<String> {
    match key {
        "update" => assoc.update.row_line(),
        "data-dir" if !assoc.data_dir.path.is_empty() => {
            Some(format!("{} · {}", t(assoc.data_dir.source.label()), assoc.data_dir.path))
        }
        _ => None,
    }
}

pub(super) fn render_label_with_info(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &AssociationStatus,
    disabled: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let ui = crate::shell_style::ui_scale();
    let md = ui.md;
    let note = super::dynamic_note(row, s);
    let key = row.key;

    let warning = match key {
        "register-markdown" if assoc.registered && !assoc.registered_here => {
            Some(t("注册指向其他版本"))
        }
        "start-at-login" if assoc.startup == crate::desktop::LoginStatus::OtherCopy => {
            Some(t("启动项指向其他版本"))
        }
        "start-at-login" if assoc.startup == crate::desktop::LoginStatus::Disabled => {
            Some(t("已被系统禁用，请在启动管理中启用"))
        }
        "data-dir" => assoc.data_dir.foreign_appdata_notice.map(t),
        "font-packs" if crate::fonts::is_offline() => {
            Some(t("离线：无法连接字体服务器，正文暂用系统字体"))
        }
        _ => None,
    };

    let title_row = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(crate::shell_style::space::S1))
        .child(
            div()
                .min_w_0()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(if row.implemented { p.ink } else { p.muted })
                .when(disabled && row.implemented, |d| d.opacity(0.45))
                .child(match key {
                    "keys-zoom-reset" => marklore_core::i18n::tf!(
                        row.name,
                        default => crate::settings::BODY_SIZE_DEFAULT
                    ),
                    "keys-preview-zoom-reset" => marklore_core::i18n::tf!(
                        row.name,
                        default => crate::settings::PREVIEW_SIZE_DEFAULT
                    ),
                    _ => marklore_core::i18n::t(row.name).to_string(),
                }),
        )
        .when(!note.is_empty(), |d| {
            d.child(info_icon_button(key, Some(key), panel, focus, cx))
        });

    let subtitle = row_subtitle(key, assoc);
    let xs = ui.xs;

    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S1))
        .child(title_row)
        .when_some(subtitle, |d, text| {
            d.child(
                div()
                    .w_full()
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.muted)
                    .child(text),
            )
        })
        .when_some(warning, |d, text| d.child(inline_warning(text)))
        .into_any_element()
}

pub(super) fn render_row(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &crate::desktop::AssociationStatus,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let highlighted = panel.highlighted_row == Some(row.key);
    let disabled = super::is_row_disabled(row, s);
    let bounds_map = panel.row_bounds.clone();
    let key = row.key;
    let left = render_label_with_info(row, panel, s, assoc, disabled, focus, cx);
    let ctrl = row_control(row, panel, s, assoc, disabled, narrow, focus, cx);
    let ctrl = if matches!(key, "property-template" | "excluded-folders")
        || super::ai::full_width(key)
        || super::reading::full_width(key)
    {
        div().w_full().child(ctrl)
    } else if row.page == super::PageId::Shortcuts {
        super::shortcuts::column(ctrl, narrow)
    } else {
        control_column(ctrl)
    };

    let base = div()
        .id((ElementId::from("setting-row"), key))
        .relative()
        .when(row.parent.is_some(), |d| d.ml(px(crate::shell_style::space::S4)))
        .when(row.parent.is_none(), |d| d.w_full())
        .flex()
        .py(px(crate::shell_style::space::S1))
        // The hit highlight is a layer behind the row that bleeds 8 px to each
        // side, so neither the label nor the control moves.
        .when(highlighted, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-crate::shell_style::space::S2))
                    .right(px(-crate::shell_style::space::S2))
                    .rounded(px(crate::shell_style::radius::SM))
                    .bg(p.accent_soft),
            )
        });
    let row_el = if key == "property-template" {
        base.flex_col()
            .items_start()
            .gap(px(crate::shell_style::space::S2))
            .child(div().w_full().flex().items_center().child(left))
            .child(ctrl)
    } else if narrow
        || key == "excluded-folders"
        || super::ai::full_width(key)
        || super::reading::full_width(key)
    {
        base.flex_col()
            .items_start()
            .gap(px(crate::shell_style::space::S1))
            .child(div().w_full().flex().items_center().child(left))
            .child(ctrl)
    } else {
        base.items_center()
            .justify_between()
            .gap(px(crate::shell_style::space::S3))
            .child(left)
            .child(ctrl)
    };
    row_el
        .child(
            canvas(
                move |bounds, _, _| {
                    bounds_map.borrow_mut().insert(key, bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}
