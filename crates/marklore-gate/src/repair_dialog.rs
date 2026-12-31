//! Keyboard-navigable broken-link repair dialog (`修复链接…`), following
//! `DialogFocus` / `AskIndexRepairFocus` key cycling and focus-ring rules.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, ClickEvent, KeyBinding, MouseButton, ScrollHandle, Window, actions, div, px};
use marklore_core::backlinks::RepairOptions;

use crate::dialog::{
    ButtonTone, Dialog, DialogFocus, ModalFrame, ModalPlacement, modal_button,
    modal_danger_text_button, modal_split_footer, step_focus_stops,
};

actions!(repair_dialog, [RepairUp, RepairDown]);

pub(crate) fn bind_keys(cx: &mut App) {
    let c = Some("RepairDialog");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", RepairUp, c),
        KeyBinding::new("down", RepairDown, c),
    ]);
}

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

    #[cfg(feature = "shot")]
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
    pub(crate) bounds: crate::floating::BoundsCell,
    #[cfg(feature = "shot")]
    pub(crate) row_bounds: Rc<std::cell::RefCell<Vec<Option<gpui::Bounds<gpui::Pixels>>>>>,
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
    pub candidate_peeks: Vec<Option<(crate::linkpreview::ContentsRow, bool)>>,
    pub on_watch_peek: Rc<dyn Fn(&mut App)>,
}

pub(super) fn render_repair_dialog_card(
    dlg: &RepairDialogState,
    repair_focus: &DialogFocus,
    actions: RepairDialogActions,
) -> AnyElement {
    let p = crate::theme::palette();
    let title = marklore_core::i18n::tf!("“{}”不存在", dlg.opts.name);
    let desc = marklore_core::i18n::tf!("这个链接指向 {}，那里没有文件。", dlg.opts.rel);

    let sm = crate::shell_style::ui_scale().sm;
    let md = crate::shell_style::ui_scale().md;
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
        #[cfg(feature = "shot")]
        {
            let mut rb = dlg.row_bounds.borrow_mut();
            rb.clear();
            rb.resize(dlg.opts.candidates.len(), None);
        }
        let mut peeks = actions.candidate_peeks.into_iter();
        for (ix, cand) in dlg.opts.candidates.iter().enumerate() {
            let is_sel = dlg.selected == Some(ix);
            let row_cb = actions.on_select_or_relocate.clone();
            let (peek_row, peek_lit) = peeks.next().flatten().map_or((None, false), |(r, lit)| (Some(r), lit));
            let watch_cb = actions.on_watch_peek.clone();
            let row = div()
                .id(("repair-cand", ix))
                .children(crate::dialog::focus_target(is_sel))
                .relative()
                .px(px(crate::shell_style::space::S2))
                .py(px(crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .cursor_pointer()
                .when(is_sel || peek_lit, |d| d.bg(p.hover))
                .hover(move |s| s.bg(p.hover))
                .when_some(peek_row, |d, pr| {
                    pr.follow_with(d, move |on, _, cx| {
                        if on {
                            watch_cb(cx);
                        }
                    })
                })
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
                );
            #[cfg(feature = "shot")]
            let row = {
                let rb = dlg.row_bounds.clone();
                row.child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| {
                            if let Some(slot) = rb.borrow_mut().get_mut(ix) {
                                *slot = Some(bounds);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            };
            list = list.child(row);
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
    let step_up = actions.on_step_candidate.clone();
    let step_down = actions.on_step_candidate;

    let card = Dialog::new("repair-dialog")
        .title(title)
        .description(desc)
        .footer(footer)
        .keys(
            repair_focus,
            move |window, cx| cancel_cb(window, cx),
            Some(move |window: &mut Window, cx: &mut App| act_enter(window, cx)),
        )
        .key_context("Dialog RepairDialog")
        .focus_keys(
            move |backward, _arrow, _, cx| step_focus(backward, cx),
            move |window, cx| act_space(window, cx),
        )
        .on_action(move |_: &RepairUp, _, cx| {
            cx.stop_propagation();
            step_up(false, cx);
        })
        .on_action(move |_: &RepairDown, _, cx| {
            cx.stop_propagation();
            step_down(true, cx);
        })
        .child(body)
        .record_bounds(dlg.bounds.clone());

    ModalFrame::new("repair-dialog", ModalPlacement::Window, card).into_any_element()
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

    #[cfg(feature = "shot")]
    #[test]
    fn repair_dialog_candidate_previews_above_dialog_closes_with_it_and_blocks_behind() {
        use gpui::{Bounds, Modifiers, Pixels, VisualTestContext, point, size};
        use marklore_core::backlinks::{CandidateReason, RepairCandidate, RepairOptions};
        use crate::linkpreview::ContentsSurface;
        use crate::shell_style::motion;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-repair-peek-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )));
        let folder = dir.0.join("Vault");
        let moved_dir = folder.join("moved");
        std::fs::create_dir_all(&moved_dir).unwrap();
        let folder = folder.canonicalize().unwrap_or(folder);
        let hub = folder.join("hub.md");
        let other = folder.join("other.md");
        let cand_path = folder.join("moved").join("gone.md");
        std::fs::write(&hub, "# Hub\n\nSee [Other](other.md) and [gone](gone.md).\n").unwrap();
        std::fs::write(&other, "# Other\n\nOther note.\n").unwrap();
        std::fs::write(&cand_path, "# Gone\n\nMoved content.\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::dialog::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let hub_open = hub.clone();
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            crate::shell::Shell::new(Some(hub_open), Default::default(), style, "test-repair-peek", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("editor open"));
        let open_repair = |vcx: &mut VisualTestContext| {
            let cand_for_dlg = cand_path.clone();
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.open_repair_dialog("gone.md".into(), w, cx);
                    if let Some(dlg) = &mut e.backlinks.repair_dialog {
                        dlg.opts = RepairOptions {
                            target: folder.join("gone.md"),
                            name: "gone.md".into(),
                            rel: "gone.md".into(),
                            missing: true,
                            candidates: vec![RepairCandidate {
                                path: cand_for_dlg,
                                rel: "moved/gone.md".into(),
                                reason: CandidateReason::SameName,
                            }],
                            creatable: true,
                        };
                        dlg.selected = Some(0);
                        dlg.kb_focus = RepairDialogFocus::initial(true, true);
                    }
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
        };
        open_repair(vcx);

        let overlaps = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
        };
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let ctrl = Modifiers { control: true, ..Default::default() };
        let (row0, dlg_b) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let dlg = e.backlinks.repair_dialog.as_ref().expect("repair dialog open");
            let r0 = dlg.row_bounds.borrow()[0].expect("candidate row painted");
            let db = dlg.bounds.get().expect("dialog card painted");
            let s = shell.read(cx);
            assert!(s.is_peek_blocked(cx));
            assert!(!s.allows_contents_peek(ContentsSurface::Page, point(px(40.0), px(120.0)), cx));
            assert!(s.allows_contents_peek(ContentsSurface::RepairDialog, r0.center(), cx));
            (r0, db)
        });

        // Hovering a background row while the dialog is open opens nothing.
        vcx.simulate_mouse_move(point(px(40.0), px(120.0)), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // Hovering the candidate without Ctrl opens nothing.
        vcx.simulate_mouse_move(row0.center(), None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // Ctrl opens the preview above the dialog and beside it.
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let card_b = vcx.update(|_, cx| {
            let pk = shell.read(cx).note_peek().read(cx);
            assert!(pk.is_visible());
            assert!(pk.is_above_modal());
            assert!(pk.is_surface_active(ContentsSurface::RepairDialog));
            assert_eq!(pk.active_path(), Some(cand_path.as_path()));
            pk.card_bounds().expect("card painted")
        });
        assert!(!overlaps(card_b, dlg_b));
        assert!(!overlaps(card_b, row0));

        // Escape closes the card first while keeping the dialog open.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(!shell.read(cx).note_peek().read(cx).is_visible());
            assert!(ed.read(cx).backlinks.repair_dialog.is_some());
        });

        // Closing the dialog closes a preview opened from its candidate row.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_mouse_move(row0.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_surface_active(ContentsSurface::RepairDialog)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_repair_dialog(w, cx)));
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // Pinning keeps the card, but a later dialog owns the keys.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        open_repair(vcx);
        vcx.simulate_mouse_move(row0.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.simulate_modifiers_change(Modifiers::default());
        let peek = vcx.update(|_, cx| shell.read(cx).note_peek().clone());
        vcx.update(|w, cx| {
            assert!(peek.update(cx, |pk, cx| pk.toggle_pin(Some(w), cx)));
            assert!(peek.read(cx).is_above_modal());
            ed.update(cx, |e, cx| {
                e.close_repair_dialog(w, cx);
                e.confirm_external_link("https://example.com/".into(), w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("f2");
        vcx.update(|w, cx| {
            let pk = peek.read(cx);
            assert!(pk.is_visible() && pk.is_pinned());
            assert!(!pk.is_above_modal());
            assert!(ed.read(cx).dialog_focus.handle.is_focused(w));
        });
    }
}
