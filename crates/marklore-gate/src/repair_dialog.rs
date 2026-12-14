//! Keyboard-navigable broken-link repair dialog (`修复链接…`), following
//! `DialogFocus` / `AskIndexRepairFocus` key cycling and focus-ring rules.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, ClickEvent, MouseButton, ScrollHandle, Window, div, px};
use marklore_core::backlinks::RepairOptions;

use crate::dialog::{
    ButtonTone, Dialog, DialogFocus, ModalFrame, ModalPlacement, modal_button,
    modal_danger_text_button, modal_split_footer, step_focus_stops,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairDialogFocus {
    Remove,
    Cancel,
    Create,
    Relocate,
}

impl RepairDialogFocus {
    pub(crate) fn initial(creatable: bool, has_candidates: bool) -> Self {
        if has_candidates {
            Self::Relocate
        } else if creatable {
            Self::Create
        } else {
            Self::Cancel
        }
    }

    fn is_available(self, creatable: bool, has_candidates: bool) -> bool {
        match self {
            Self::Remove | Self::Cancel => true,
            Self::Create => creatable,
            Self::Relocate => has_candidates,
        }
    }

    pub(crate) fn normalize(self, creatable: bool, has_candidates: bool) -> Self {
        if self.is_available(creatable, has_candidates) {
            self
        } else {
            Self::initial(creatable, has_candidates)
        }
    }

    pub(crate) fn step(self, backward: bool, creatable: bool, has_candidates: bool) -> Self {
        step_focus_stops(
            &[Self::Remove, Self::Cancel, Self::Create, Self::Relocate],
            self,
            backward,
            |s| s.is_available(creatable, has_candidates),
        )
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::Cancel => "cancel",
            Self::Create => "create",
            Self::Relocate => "relocate",
        }
    }
}

#[derive(Clone)]
pub struct RepairDialogState {
    pub note_path: PathBuf,
    pub href: String,
    pub opts: RepairOptions,
    pub selected: Option<usize>,
    pub scroll: ScrollHandle,
    pub(crate) searching: bool,
    pub kb_focus: RepairDialogFocus,
}

pub(super) struct RepairDialogActions {
    pub on_select_or_relocate: Rc<dyn Fn(usize, bool, &mut Window, &mut App)>,
    pub on_step_candidate: Rc<dyn Fn(bool, &mut App)>,
    pub on_step_focus: Rc<dyn Fn(bool, &mut App)>,
    pub on_activate: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_remove: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_cancel: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_create: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_relocate: Rc<dyn Fn(PathBuf, &mut Window, &mut App)>,
}

pub(super) fn render_repair_dialog_card(
    dlg: &RepairDialogState,
    repair_focus: &DialogFocus,
    actions: RepairDialogActions,
) -> AnyElement {
    let p = crate::theme::palette();
    let title = marklore_core::i18n::tf!("“{}”不存在", dlg.opts.name);
    let desc = marklore_core::i18n::tf!("这个链接指向 {}，那里没有文件。", dlg.opts.rel);

    let sm = crate::shell_style::typography::CHROME_SM;
    let md = crate::shell_style::typography::CHROME_MD;
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S2));
    if dlg.opts.candidates.is_empty() {
        let empty_msg = if dlg.searching {
            marklore_core::i18n::t("正在笔记库中查找同名文件…")
        } else {
            marklore_core::i18n::t("笔记库中没有找到同名或刚改名的文件。")
        };
        body = body.child(
            div()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(p.muted)
                .child(empty_msg),
        );
    } else {
        body = body.child(
            div()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .font_weight(md.weight_strong)
                .text_color(p.ink)
                .child(marklore_core::i18n::t("可以改为指向：")),
        );
        let mut list = div()
            .id("repair-options")
            .max_h(px(212.0))
            .overflow_y_scroll()
            .track_scroll(&dlg.scroll)
            .bg(p.panel)
            .rounded(px(crate::shell_style::radius::MD))
            .p(px(crate::shell_style::space::S1))
            .flex()
            .flex_col()
            .gap(px(crate::shell_style::space::INSET_HAIR));
        for (ix, cand) in dlg.opts.candidates.iter().enumerate() {
            let is_sel = dlg.selected == Some(ix);
            let row_cb = actions.on_select_or_relocate.clone();
            list = list.child(
                div()
                    .id(("repair-cand", ix))
                    .px(px(crate::shell_style::space::S2))
                    .py(px(crate::shell_style::space::S1))
                    .rounded(px(crate::shell_style::radius::SM))
                    .cursor_pointer()
                    .when(is_sel, |d| d.bg(p.hover))
                    .hover(move |s| s.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |ev: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        row_cb(ix, ev.click_count() >= 2, window, cx);
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(crate::shell_style::space::S2))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(md.size))
                            .line_height(px(md.line_height))
                            .text_color(p.ink)
                            .child(cand.rel.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(sm.size))
                            .line_height(px(sm.line_height))
                            .text_color(p.muted)
                            .child(cand.reason.label()),
                    ),
            );
        }
        list = list.child(crate::smooth_scroll::wheel_for_handle(
            "repair-options-smooth",
            dlg.scroll.clone(),
            None,
        ));
        body = body.child(list);
    }

    let kb_focus = dlg.kb_focus;
    let button = |id: &'static str,
                  label: &'static str,
                  tone: ButtonTone,
                  focused: bool,
                  press: Rc<dyn Fn(&mut Window, &mut App)>| {
        modal_button(id, label, tone, focused, false, press)
    };

    let on_remove = actions.on_remove;
    let remove_btn = modal_danger_text_button(
        "repair-remove",
        marklore_core::i18n::t("移除链接"),
        kb_focus == RepairDialogFocus::Remove,
        move |window, cx| on_remove(window, cx),
    );

    let cancel_cb = actions.on_cancel;
    let mut right_actions = vec![button(
        "repair-cancel",
        marklore_core::i18n::t("取消"),
        ButtonTone::Secondary,
        kb_focus == RepairDialogFocus::Cancel,
        cancel_cb.clone(),
    )];

    if dlg.opts.creatable {
        right_actions.push(button(
            "repair-create",
            marklore_core::i18n::t("新建这篇笔记"),
            ButtonTone::Secondary,
            kb_focus == RepairDialogFocus::Create,
            actions.on_create,
        ));
    }
    if !dlg.opts.candidates.is_empty() {
        let chosen = dlg
            .selected
            .and_then(|ix| dlg.opts.candidates.get(ix))
            .map(|c| c.path.clone());
        let relocate_cb = actions.on_relocate;
        let press: Rc<dyn Fn(&mut Window, &mut App)> = match chosen {
            Some(to) => Rc::new(move |window, cx| relocate_cb(to.clone(), window, cx)),
            None => Rc::new(|_, _| {}),
        };
        right_actions.push(button(
            "repair-relocate",
            marklore_core::i18n::t("改为指向所选"),
            ButtonTone::Primary,
            kb_focus == RepairDialogFocus::Relocate,
            press,
        ));
    }

    let footer = modal_split_footer(remove_btn, right_actions);

    let act_enter = actions.on_activate.clone();
    let act_space = actions.on_activate;
    let step_focus = actions.on_step_focus;
    let step_cand = actions.on_step_candidate;

    let card = Dialog::new("repair-dialog")
        .title(title)
        .description(desc)
        .footer(footer)
        .keys(
            repair_focus,
            move |window, cx| cancel_cb(window, cx),
            Some(move |window: &mut Window, cx: &mut App| act_enter(window, cx)),
        )
        .focus_keys(
            move |backward, _arrow, _, cx| step_focus(backward, cx),
            move |window, cx| act_space(window, cx),
        )
        .on_key_down(move |ev, _, cx| {
            let k = ev.keystroke.key.as_str();
            if k == "up" || k == "down" {
                cx.stop_propagation();
                step_cand(k == "down", cx);
            }
        })
        .child(body);

    ModalFrame::new("repair-dialog", ModalPlacement::Centered, card).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_dialog_focus_initial_is_never_destructive() {
        assert_eq!(RepairDialogFocus::initial(true, true), RepairDialogFocus::Relocate);
        assert_eq!(RepairDialogFocus::initial(false, true), RepairDialogFocus::Relocate);
        assert_eq!(RepairDialogFocus::initial(true, false), RepairDialogFocus::Create);
        assert_eq!(RepairDialogFocus::initial(false, false), RepairDialogFocus::Cancel);
    }

    #[test]
    fn repair_dialog_focus_steps_and_wraps_all_button_combinations() {
        use RepairDialogFocus::*;
        // All 4 buttons present
        let mut cur = Relocate;
        cur = cur.step(false, true, true);
        assert_eq!(cur, Remove);
        cur = cur.step(false, true, true);
        assert_eq!(cur, Cancel);
        cur = cur.step(false, true, true);
        assert_eq!(cur, Create);
        cur = cur.step(false, true, true);
        assert_eq!(cur, Relocate);
        cur = cur.step(true, true, true);
        assert_eq!(cur, Create);

        // No candidates, not creatable -> [Remove, Cancel]
        assert_eq!(Cancel.step(false, false, false), Remove);
        assert_eq!(Remove.step(true, false, false), Cancel);

        // No candidates, creatable -> [Remove, Cancel, Create]
        assert_eq!(Create.step(false, true, false), Remove);
        assert_eq!(Remove.step(true, true, false), Create);
    }

    #[test]
    fn repair_dialog_focus_normalize_keeps_valid_and_falls_back_when_removed() {
        use RepairDialogFocus::*;
        assert_eq!(Remove.normalize(false, false), Remove);
        assert_eq!(Cancel.normalize(true, true), Cancel);
        assert_eq!(Create.normalize(false, true), Relocate);
        assert_eq!(Relocate.normalize(true, false), Create);
        assert_eq!(Relocate.normalize(false, false), Cancel);
    }

    #[test]
    fn characterize_repair_dialog_focus_skipped_and_missing_stops() {
        use RepairDialogFocus::*;
        // [Remove, Cancel, Relocate] (Create absent)
        assert_eq!(Cancel.step(false, false, true), Relocate);
        assert_eq!(Relocate.step(false, false, true), Remove);
        assert_eq!(Remove.step(true, false, true), Relocate);
        assert_eq!(Relocate.step(true, false, true), Cancel);
        // Missing Create steps from first stop (Remove)
        assert_eq!(Create.step(false, false, true), Cancel);
        assert_eq!(Create.step(true, false, true), Relocate);

        // [Remove, Cancel] (both Create and Relocate absent)
        assert_eq!(Remove.step(false, false, false), Cancel);
        assert_eq!(Cancel.step(true, false, false), Remove);
        assert_eq!(Create.step(false, false, false), Cancel);
        assert_eq!(Relocate.step(true, false, false), Cancel);

        // [Remove, Cancel, Create] (Relocate absent): missing Relocate steps from Remove
        assert_eq!(Relocate.step(false, true, false), Cancel);
        assert_eq!(Relocate.step(true, true, false), Create);
    }
}
