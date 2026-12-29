use gpui::prelude::*;
use gpui::{
    AnyElement, Context, KeyDownEvent, MouseButton, Window, deferred, div, px,
};
use marklore_core::i18n::{is_en, t, t_plural, tf};
use marklore_core::treeops;

use crate::ctxmenu::{MenuRow, edge_menu_index, menu_panel, menu_separator, place_menu, step_menu_index};
use crate::dialog::{
    ButtonTone, Dialog, ModalDialog, ModalFrame, ModalPlacement, modal_button,
    modal_danger_text_button, modal_footer, modal_split_footer,
};
use crate::find::SearchField;
use crate::floating::{mount_in_window, record_bounds};
use crate::shell::Shell;
use crate::shell_style::elevation;

use super::*;

fn render_checkbox(
    id: &'static str,
    checked: bool,
    focused: bool,
    label: impl Into<gpui::SharedString>,
    p: &crate::theme::Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let md = crate::shell_style::ui_scale().md;
    let box_el = div()
        .relative()
        .size(px(crate::shell_style::space::S4))
        .rounded(px(crate::shell_style::radius::SM))
        .border_1()
        .border_color(if checked { p.accent } else { p.line })
        .bg(if checked { p.accent } else { p.paper })
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |b| {
            b.child(crate::icons::icon(
                crate::icons::Icon::Check,
                crate::icons::COMPACT_GLYPH,
                p.paper,
            ))
        })
        .when(focused, |b| b.child(crate::dialog::dialog_focus_ring()));
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(crate::shell_style::space::S2))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .relative()
        .children(crate::dialog::focus_target(focused))
        .child(box_el)
        .child(
            div()
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .child(label.into()),
        )
        .into_any_element()
}

pub(super) fn render_tree_menu(this_shell: &Shell,
    window: &Window,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    let menu = this_shell.tree_menu.as_ref()?;
    let (menu_w, sz) = tree_menu_size(&menu.items);
    let origin = place_menu(menu.pos, sz, window.viewport_size());
    let mut panel = menu_panel("tree-ctx-menu", cx).w(px(menu_w));

    for (ix, entry) in menu.items.iter().enumerate() {
        match entry {
            TreeMenuEntry::Separator => {
                panel = panel.child(menu_separator());
            }
            TreeMenuEntry::Item {
                id,
                label,
                detail,
                action,
                disabled,
            } => {
                let is_sel = !disabled && menu.selected == Some(ix);
                let show_kb_ring = is_sel && window.last_input_was_keyboard();
                let sh_hover = cx.weak_entity();
                let sh_click = cx.weak_entity();
                let row = MenuRow::new(*id, *label)
                    .detail(detail.as_deref())
                    .wrap_label(is_en())
                    .selected(is_sel, show_kb_ring)
                    .disabled(*disabled)
                    .danger(*action == TreeMenuAction::MoveToTrash)
                    .on_hover(move |_, cx| {
                        let _ = sh_hover.update(cx, |s, cx| {
                            if let Some(m) = &mut s.tree_menu
                                && m.selected != Some(ix)
                            {
                                m.selected = Some(ix);
                                cx.notify();
                            }
                        });
                    })
                    .on_press(matches!(action, TreeMenuAction::Open | TreeMenuAction::OpenIndex), move |disposition, w, cx| {
                        let _ = sh_click.update(cx, |s, cx| s.activate_tree_menu_with(ix, disposition, w, cx));
                    })
                    .render()
                    .when(*disabled, |d| {
                        d.on_mouse_move(cx.listener(|s, _, _, cx| {
                            if let Some(m) = &mut s.tree_menu
                                && m.selected.take().is_some()
                            {
                                cx.notify();
                            }
                        }))
                    });
                panel = panel.child(row);
            }
        }
    }

    panel = panel.child(record_bounds(menu.bounds.clone(), Some("tree-menu")));

    let el = div()
        .absolute()
        .top_0()
        .left_0()
        .track_focus(&menu.focus)
        .key_context("TreeContextMenu")
        .on_action(cx.listener(|s, _: &TreeMenuUp, _, cx| {
            cx.stop_propagation();
            if let Some(m) = &mut s.tree_menu {
                m.selected = step_menu_index(&m.items, m.selected, false, is_menu_entry_enabled);
                cx.notify();
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuDown, _, cx| {
            cx.stop_propagation();
            if let Some(m) = &mut s.tree_menu {
                m.selected = step_menu_index(&m.items, m.selected, true, is_menu_entry_enabled);
                cx.notify();
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuHome, _, cx| {
            cx.stop_propagation();
            if let Some(m) = &mut s.tree_menu {
                m.selected = edge_menu_index(&m.items, false, is_menu_entry_enabled);
                cx.notify();
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuEnd, _, cx| {
            cx.stop_propagation();
            if let Some(m) = &mut s.tree_menu {
                m.selected = edge_menu_index(&m.items, true, is_menu_entry_enabled);
                cx.notify();
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuOpenNewTab, w, cx| {
            cx.stop_propagation();
            if let Some(ix) = s.tree_menu.as_ref().and_then(|m| m.selected) {
                s.activate_tree_menu_with(ix, OpenDisposition::NewTab, w, cx);
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuConfirm, w, cx| {
            cx.stop_propagation();
            if let Some(ix) = s.tree_menu.as_ref().and_then(|m| m.selected) {
                s.activate_tree_menu_entry(ix, w, cx);
            }
        }))
        .on_action(cx.listener(|s, _: &TreeMenuClose, w, cx| {
            cx.stop_propagation();
            s.close_tree_menu(true, w, cx);
        }))
        .on_key_down(|_, _, cx| cx.stop_propagation())
        .child(mount_in_window(origin, elevation::z::FLOAT_MENU, panel));

    Some(el.into_any_element())
}

pub(super) fn render_tree_dialog(this_shell: &Shell, cx: &Context<Shell>) -> Option<AnyElement> {
    let dlg = this_shell.tree_dialog.as_ref()?;
    let p = crate::theme::palette();
    let shell = cx.weak_entity();
    let btn = |id: &'static str,
               label: String,
               tone: ButtonTone,
               focused: bool,
               disabled: bool,
               cb: Rc<dyn Fn(&mut Window, &mut App)>| modal_button(id, label, tone, focused, disabled, cb);
    // A row changes the selection only of the picker that drew it.
    let kind = std::mem::discriminant(dlg);
    let picker_row = |id_prefix: &'static str,
                      ix: usize,
                      active: bool,
                      left: String,
                      right: String,
                      truncate_right: bool| {
        let md = crate::shell_style::ui_scale().md;
        let sm = crate::shell_style::ui_scale().sm;
        let cell = |text: String, size: f32, line_height: f32, color: gpui::Hsla, truncate: bool| {
            let d = div().text_size(px(size)).line_height(px(line_height)).text_color(color).child(text);
            if truncate {
                d.min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap()
            } else {
                d.flex_none()
            }
        };
        let sh_click = shell.clone();
        div()
            .id((id_prefix, ix))
            .relative()
            .children(crate::dialog::focus_target(active))
            .w_full()
            .px(px(crate::shell_style::space::S2))
            .py(px(crate::shell_style::space::S1))
            .rounded(px(crate::shell_style::radius::SM))
            .flex()
            .items_baseline()
            .justify_between()
            .gap(px(crate::shell_style::space::S2))
            .cursor_pointer()
            .when(active, |d| d.bg(p.accent_soft).debug_selector(|| "tree-active-row".into()))
            .when(!active, |d| d.hover(move |s| s.bg(p.hover)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |ev, w, cx| {
                cx.stop_propagation();
                let _ = sh_click.update(cx, |s, cx| {
                    if let Some(dlg) = &mut s.tree_dialog
                        && std::mem::discriminant(&*dlg) == kind
                        && let Some((_, sel, _)) = dlg.picker_selection_mut()
                    {
                        *sel = ix;
                    }
                    if ev.click_count() >= 2 {
                        s.submit_tree_dialog(w, cx);
                    } else {
                        cx.notify();
                    }
                });
            })
            .child(cell(left, md.size, md.line_height, p.ink, !truncate_right))
            .child(cell(right, sm.size, sm.line_height, p.muted, truncate_right))
    };

    let cancel_sh = shell.clone();
    let cancel_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
        let _ = cancel_sh.update(cx, |s, cx| s.close_tree_dialog(w, cx));
    });
    let ok_sh = shell.clone();
    let ok_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
        let _ = ok_sh.update(cx, |s, cx| s.submit_tree_dialog(w, cx));
    });
    let act_sh = shell.clone();
    let act_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
        let _ = act_sh.update(cx, |s, cx| s.activate_focused_tree_dialog(w, cx));
    });
    // Tab, Shift+Tab and Left/Right follow the form's typed focus order; Space activates.
    let wire_dialog_keys = |d: Dialog| -> Dialog {
        let sh_step = shell.clone();
        let act_space = act_cb.clone();
        d.focus_keys(
            move |backward, arrow, _, cx| {
                let _ = sh_step.update(cx, |s, cx| s.step_tree_dialog_focus(backward, arrow, cx));
            },
            move |w, cx| act_space(w, cx),
        )
    };

    let card = match dlg {
        // Typed in place in the tree (tree.rs name_box_row), not a dialog.
        TreeDialog::NamePrompt { .. } => return None,
        TreeDialog::AskCreateIndex { folder_name, .. } => {
            let md = ModalDialog {
                title: tf!("为“{folder_name}”建立目录？", folder_name => folder_name).into(),
                message: tf!(
                    "这个文件夹按名称排列。调整顺序、建立子页需要一个目录文件 {name}：它按现在的顺序列出文件夹中的笔记和子文件夹，之后的顺序和层级都记在里面。",
                    name => treeops::starter_index_name_for(None)
                )
                .into(),
                buttons: vec![
                    crate::dialog::DialogButton {
                        id: "tree-dlg-cancel".into(),
                        label: t("取消").into(),
                        tone: ButtonTone::Secondary,
                        on_press: cancel_cb,
                    },
                    crate::dialog::DialogButton {
                        id: "tree-dlg-ok".into(),
                        label: t("建立 _目录.md").into(),
                        tone: ButtonTone::Primary,
                        on_press: ok_cb,
                    },
                ],
                default_ix: 1,
                cancel_ix: 0,
            };
            md.card(&this_shell.tree_dialog_focus).into_any_element()
        }
        TreeDialog::PickFolder {
            source_name,
            filtered,
            selected_ix,
            kb_focus,
            ..
        } => {
            let h_list = dlg.pick_folder_hierarchy().expect("PickFolder hierarchy");
            let title = tf!("把“{source_name}”移动到…", source_name => source_name);
            let sh_in = shell.clone();
            let input_box = SearchField::new(
                "pick-folder-filter-box",
                this_shell.tree_input.clone(),
                *kb_focus == PickFolderFocus::Input,
            )
            .control_height()
            .render(cx)
            .debug_selector(|| "pick-folder-filter-box".into())
            .children(crate::dialog::focus_target(*kb_focus == PickFolderFocus::Input))
            .w_full()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = sh_in.update(cx, |s, cx| {
                    if let Some(TreeDialog::PickFolder { kb_focus, .. }) = &mut s.tree_dialog {
                        *kb_focus = PickFolderFocus::Input;
                        cx.notify();
                    }
                });
            });

            let list = h_list.render_fixed_well(
                "folder-options",
                "folder-options-smooth",
                240.0,
                p,
                || {
                    div()
                        .px(px(crate::shell_style::space::S2))
                        .py(px(crate::shell_style::space::S1))
                        .text_size(px(crate::shell_style::ui_scale().md.size))
                        .line_height(px(crate::shell_style::ui_scale().md.line_height))
                        .text_color(p.muted)
                        .child(t("没有可移动到的文件夹"))
                        .into_any_element()
                },
                |ix, _| {
                    let opt = &filtered[ix];
                    picker_row(
                        "folder-opt",
                        ix,
                        ix == *selected_ix,
                        opt.name.clone(),
                        opt.rel.clone(),
                        true,
                    )
                    .into_any_element()
                },
            );

            let move_btn = btn(
                "tree-dlg-ok",
                t("移到这里").into(),
                ButtonTone::Primary,
                *kb_focus == PickFolderFocus::Move,
                filtered.is_empty(),
                ok_cb,
            );

            let footer = modal_footer()
                .child(btn(
                    "tree-dlg-cancel",
                    t("取消").into(),
                    ButtonTone::Secondary,
                    *kb_focus == PickFolderFocus::Cancel,
                    false,
                    cancel_cb,
                ))
                .child(move_btn);

            let sh_tab = shell.clone();
            let sh_stab = shell.clone();
            let sh_key = shell.clone();
            Dialog::new("folder-picker-dialog")
                .track_focus(&this_shell.tree_dialog_focus.handle)
                .key_context("PickFolderDialog")
                .title(title)
                .child(input_box)
                .child(list)
                .footer(footer)
                .on_action(move |_: &PickFolderTab, w, cx| {
                    cx.stop_propagation();
                    let _ = sh_tab.update(cx, |s, cx| s.step_pick_folder_focus(false, w, cx));
                })
                .on_action(move |_: &PickFolderShiftTab, w, cx| {
                    cx.stop_propagation();
                    let _ = sh_stab.update(cx, |s, cx| s.step_pick_folder_focus(true, w, cx));
                })
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    let _ = sh_key.update(cx, |s, cx| {
                        if matches!(
                            s.tree_dialog,
                            Some(TreeDialog::PickFolder {
                                kb_focus: PickFolderFocus::Input,
                                ..
                            })
                        ) {
                            return;
                        }
                        cx.stop_propagation();
                        match ev.keystroke.key.as_str() {
                            "escape" => s.close_tree_dialog(w, cx),
                            "left" => s.step_pick_folder_focus_lr(true, w, cx),
                            "right" => s.step_pick_folder_focus_lr(false, w, cx),
                            "up" => s.step_tree_picker(-1, cx),
                            "down" => s.step_tree_picker(1, cx),
                            "enter" | "space" => s.activate_focused_tree_dialog(w, cx),
                            _ => {}
                        }
                    });
                })
                .into_any_element()
        }
        TreeDialog::AskLinks {
            kind,
            title,
            children,
            children_checked,
            children_error,
            affected,
            affected_with,
            kb_focus,
            ..
        } => {
            let shown_list = if *children_checked {
                affected_with
            } else {
                affected
            };
            let mut d = Dialog::new("links-question-dialog").title(title.clone());
            if !children.is_empty() {
                let sh_chk = shell.clone();
                d = d.child(render_checkbox(
                    "tree-dlg-children",
                    *children_checked,
                    *kb_focus == AskLinksFocus::Children,
                    t_plural(children.len(), "同时移动 {n} 个子页", "Also move {n} child page", "Also move {n} child pages"),
                    p,
                    move |_, _, cx| {
                        cx.stop_propagation();
                        let _ = sh_chk.update(cx, |s, cx| s.toggle_ask_links_children(cx));
                    },
                ));
            }
            if !shown_list.is_empty() {
                d = d.child(
                    div()
                        .text_size(px(crate::shell_style::ui_scale().md.size))
                        .line_height(px(crate::shell_style::ui_scale().md.line_height))
                        .font_features(crate::shell_style::tabular_nums())
                        .text_color(p.muted)
                        .child(t_plural(shown_list.len(), "{n} 篇笔记中有链接会随之改变：", "Links in {n} note will change:", "Links in {n} notes will change:")),
                );
                let mut list = div()
                    .id("tree-dialog-list")
                    .w_full()
                    .max_h(px(188.0))
                    .overflow_y_scroll()
                    .p(px(crate::shell_style::space::S1))
                    .rounded(px(crate::shell_style::radius::MD))
                    .bg(p.panel)
                    .flex()
                    .flex_col();
                for note in shown_list {
                    list = list.child(
                        div()
                            .px(px(crate::shell_style::space::S2))
                            .py(px(crate::shell_style::space::S1))
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .gap(px(crate::shell_style::space::S2))
                            .text_size(px(crate::shell_style::ui_scale().md.size))
                            .line_height(px(crate::shell_style::ui_scale().md.line_height))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(note.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(crate::shell_style::ui_scale().sm.size))
                                    .line_height(px(crate::shell_style::ui_scale().sm.line_height))
                                    .font_features(crate::shell_style::tabular_nums())
                                    .text_color(p.muted)
                                    .child(tf!("{} 处", note.links)),
                            ),
                    );
                }
                d = d.child(crate::smooth_scroll::smooth_div(
                    "tree-dialog-list-smooth",
                    list,
                ))
                .child(
                    div()
                        .text_size(px(crate::shell_style::ui_scale().sm.size))
                        .line_height(px(crate::shell_style::ui_scale().sm.line_height))
                        .text_color(p.muted)
                        .child(t("改写前每个文件都会备份，可用“撤销上次改名/移动”一并恢复。")),
                );
            }
            if let Some(reason) = children_error {
                d = d.child(
                    div()
                        .text_size(px(crate::shell_style::ui_scale().sm.size))
                        .line_height(px(crate::shell_style::ui_scale().sm.line_height))
                        .text_color(p.muted)
                        .child(tf!("子页不能一起移动：{reason}", reason => reason)),
                );
            }
            let only_label = if *kind == AskLinksKind::Rename {
                t("只改名")
            } else {
                t("只移动")
            };
            let apply_label = if !shown_list.is_empty() {
                t_plural(shown_list.len(), "更新 {n} 篇笔记的链接", "Update links in {n} note", "Update links in {n} notes")
            } else if *kind == AskLinksKind::Rename {
                t("重命名").to_string()
            } else {
                t("移动").to_string()
            };
            let only_sh = shell.clone();
            let only_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
                let _ = only_sh.update(cx, |s, cx| s.submit_ask_links_without_rewriting(w, cx));
            });
            let mut footer = modal_footer()
                .when(is_en(), |d| d.flex_wrap())
                .child(btn(
                    "tree-dlg-cancel",
                    t("取消").into(),
                    ButtonTone::Secondary,
                    *kb_focus == AskLinksFocus::Cancel,
                    false,
                    cancel_cb.clone(),
                ));
            if !shown_list.is_empty() {
                footer = footer.child(btn(
                    "tree-dlg-only",
                    only_label.into(),
                    ButtonTone::Secondary,
                    *kb_focus == AskLinksFocus::Only,
                    false,
                    only_cb,
                ));
            }
            footer = footer.child(btn(
                "tree-dlg-ok",
                apply_label,
                ButtonTone::Primary,
                *kb_focus == AskLinksFocus::Ok,
                false,
                ok_cb.clone(),
            ));
            let act_enter = act_cb.clone();
            wire_dialog_keys(d)
                .footer(footer)
                .keys(
                    &this_shell.tree_dialog_focus,
                    move |w, cx| cancel_cb(w, cx),
                    Some(move |w: &mut Window, cx: &mut App| act_enter(w, cx)),
                )
                .into_any_element()
        }
        TreeDialog::ConfirmTrash { name, is_dir, .. } => {
            let message = if cfg!(target_os = "macos") {
                if *is_dir {
                    tf!("把文件夹“{name}”及其中的全部内容移到废纸篓？", name => name)
                } else {
                    tf!("把“{name}”移到废纸篓？", name => name)
                }
            } else if *is_dir {
                tf!("把文件夹“{name}”及其中的全部内容移到回收站？", name => name)
            } else {
                tf!("把“{name}”移到回收站？", name => name)
            };
            let trash = super::trash_label();
            let md = ModalDialog {
                title: trash.into(),
                message: message.into(),
                buttons: vec![
                    crate::dialog::DialogButton {
                        id: "tree-dlg-cancel".into(),
                        label: t("取消").into(),
                        tone: ButtonTone::Secondary,
                        on_press: cancel_cb,
                    },
                    crate::dialog::DialogButton {
                        id: "tree-dlg-ok".into(),
                        label: trash.into(),
                        tone: ButtonTone::Danger,
                        on_press: ok_cb,
                    },
                ],
                default_ix: 0,
                cancel_ix: 0,
            };
            md.card(&this_shell.tree_dialog_focus).into_any_element()
        }
        TreeDialog::AskUnify {
            folder_name,
            only,
            note_title,
            deep,
            plan,
            scroll,
            kb_focus,
            ..
        } => {
            let md = crate::shell_style::ui_scale().md;
            let sm = crate::shell_style::ui_scale().sm;
            let title = match note_title {
                Some(note) => tf!("统一“{note}”的名字", note => note),
                None => tf!("统一“{folder_name}”中的名字", folder_name => folder_name),
            };
            let mut d = Dialog::new("unify-question-dialog")
                .title(title)
                .description(t("笔记的名字是它开头的一级标题；没有标题的笔记取目录条目或文件名作为标题。文件名、目录条目和属性 title 都改为这个名字。"));
            if only.is_none() {
                let sh_chk = shell.clone();
                d = d.child(render_checkbox(
                    "tree-dlg-deep",
                    *deep,
                    *kb_focus == AskUnifyFocus::Deep,
                    t("包括子文件夹"),
                    p,
                    move |_, w, cx| {
                        cx.stop_propagation();
                        let _ = sh_chk.update(cx, |s, cx| s.toggle_unify_deep(w, cx));
                    },
                ));
            }
            let unchecked = treeops::unchecked_names(&plan.folder, &plan.unchecked);
            let lead_text = if plan.notes.is_empty() {
                reports::unify_summary(&unchecked)
            } else {
                t_plural(plan.notes.len(), "{n} 篇笔记会改变：", "{n} note will change:", "{n} notes will change:")
            };
            if !lead_text.is_empty() {
                d = d.child(
                    div()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .font_features(crate::shell_style::tabular_nums())
                        .text_color(p.muted)
                        .child(lead_text),
                );
            }
            if !plan.notes.is_empty() {
                let mut list = div()
                    .id("unify-dialog-list")
                    .w_full()
                    .max_h(px(240.0))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .p(px(crate::shell_style::space::S1))
                    .rounded(px(crate::shell_style::radius::MD))
                    .bg(p.panel)
                    .flex()
                    .flex_col();
                for note in &plan.notes {
                    let mut what = Vec::new();
                    if let Some(to) = &note.to {
                        what.push(tf!("文件名 {from} → {to}", from => note.name, to => to));
                    }
                    if note.heading.is_some() {
                        what.push(t("加上标题").to_string());
                    }
                    if let Some(e) = &note.entry {
                        what.push(tf!("目录条目“{}”", e.from));
                    }
                    if let Some(f) = &note.front {
                        what.push(tf!("属性 title“{}”", f.from));
                    }
                    list = list.child(
                        div()
                            .px(px(crate::shell_style::space::S2))
                            .py(px(crate::shell_style::space::S1))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(md.size))
                                    .line_height(px(md.line_height))
                                    .text_color(p.ink)
                                    .child(note.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(sm.size))
                                    .line_height(px(sm.line_height))
                                    .text_color(p.muted)
                                    .child(what.join(t("；"))),
                            ),
                    );
                }
                d = d.child(
                    list.child(crate::smooth_scroll::wheel_for_handle(
                        "unify-dialog-list-smooth",
                        scroll.clone(),
                        None,
                    )),
                );
            }
            if !plan.skipped.is_empty() {
                let names: Vec<&str> = plan.skipped.iter().map(|s| s.name.as_str()).collect();
                d = d.child(
                    div()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .child(tf!("有未保存修改的笔记不改：{}", names.join(", "))),
                );
            }
            if !unchecked.is_empty() {
                d = d.child(
                    div()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .child(reports::with_unchecked(String::new(), &unchecked)),
                );
            }
            d = d.child(
                div()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .text_color(p.muted)
                    .child(t("其他笔记中的链接随之更新；改写前每个文件都会备份，可用“撤销上次改名/移动”一并恢复。")),
            );
            let apply_btn = btn(
                "tree-dlg-ok",
                t("统一名字").into(),
                ButtonTone::Primary,
                *kb_focus == AskUnifyFocus::Ok,
                plan.notes.is_empty(),
                ok_cb.clone(),
            );
            let footer = modal_footer()
                .child(btn(
                    "tree-dlg-cancel",
                    t("取消").into(),
                    ButtonTone::Secondary,
                    *kb_focus == AskUnifyFocus::Cancel,
                    false,
                    cancel_cb.clone(),
                ))
                .child(apply_btn);
            let act_enter = act_cb.clone();
            wire_dialog_keys(d)
                .footer(footer)
                .keys(
                    &this_shell.tree_dialog_focus,
                    move |w, cx| cancel_cb(w, cx),
                    Some(move |w: &mut Window, cx: &mut App| act_enter(w, cx)),
                )
                .into_any_element()
        }
        TreeDialog::PickIndexIssue { issues, selected_ix, scroll, kb_focus, .. } => {
            let mut list = div()
                .id("index-issue-options")
                .w_full()
                .h(px(240.0))
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p(px(crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::MD))
                .bg(p.panel)
                .flex()
                .flex_col();
            for (ix, item) in issues.iter().enumerate() {
                let label = if item.title.is_empty() { item.name.clone() } else { item.title.clone() };
                list = list.child(picker_row(
                    "index-issue-opt",
                    ix,
                    ix == *selected_ix,
                    label,
                    item.name.clone(),
                    false,
                ));
            }
            let footer = modal_footer()
                .child(btn(
                    "tree-dlg-cancel",
                    t("取消").into(),
                    ButtonTone::Secondary,
                    *kb_focus == PickIndexIssueFocus::Cancel,
                    false,
                    cancel_cb.clone(),
                ))
                .child(btn(
                    "tree-dlg-ok",
                    t("修复这一项").into(),
                    ButtonTone::Primary,
                    *kb_focus == PickIndexIssueFocus::Ok,
                    issues.is_empty(),
                    ok_cb.clone(),
                ));
            let sh_key = shell.clone();
            let act_enter = act_cb.clone();
            wire_dialog_keys(
                Dialog::new("index-issue-picker-dialog")
                    .title(t("修复目录中不存在的条目"))
                    .child(
                        list.child(crate::smooth_scroll::wheel_for_handle(
                            "index-issue-options-smooth",
                            scroll.clone(),
                            None,
                        )),
                    ),
            )
            .footer(footer)
            .keys(
                &this_shell.tree_dialog_focus,
                move |w, cx| cancel_cb(w, cx),
                Some(move |w: &mut Window, cx: &mut App| act_enter(w, cx)),
            )
            .on_key_down(move |ev: &KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                "up" => {
                    cx.stop_propagation();
                    let _ = sh_key.update(cx, |s, cx| s.step_tree_picker(-1, cx));
                }
                "down" => {
                    cx.stop_propagation();
                    let _ = sh_key.update(cx, |s, cx| s.step_tree_picker(1, cx));
                }
                _ => {}
            })
            .into_any_element()
        }
        TreeDialog::AskIndexRepair {
            entry,
            rel,
            candidates,
            creatable,
            selected_ix,
            scroll,
            kb_focus,
            ..
        } => {
            let md = crate::shell_style::ui_scale().md;
            let sm = crate::shell_style::ui_scale().sm;
            let mut d = Dialog::new("index-repair-dialog")
                .title(tf!("“{}”不存在", entry.name))
                .description(tf!("目录中的这一项指向 {rel}，那里没有文件。", rel => rel));
            if candidates.is_empty() {
                d = d.child(
                    div()
                        .text_size(px(sm.size))
                        .line_height(px(sm.line_height))
                        .text_color(p.muted)
                        .child(t("笔记库中没有找到同名或刚改名的文件。")),
                );
            } else {
                d = d.child(
                    div()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .text_color(p.muted)
                        .child(t("可以改为指向：")),
                );
                let mut list = div()
                    .id("index-repair-options")
                    .w_full()
                    .max_h(px(188.0))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .p(px(crate::shell_style::space::S1))
                    .rounded(px(crate::shell_style::radius::MD))
                    .bg(p.panel)
                    .flex()
                    .flex_col();
                for (ix, cand) in candidates.iter().enumerate() {
                    let reason = match cand.reason {
                        treeops::IndexRepairReason::SameName => t("同名的文件"),
                        treeops::IndexRepairReason::Unlisted => t("这个文件夹中未列入目录的笔记"),
                    };
                    list = list.child(picker_row(
                        "index-repair-cand",
                        ix,
                        ix == *selected_ix,
                        cand.rel.clone(),
                        reason.to_string(),
                        false,
                    ));
                }
                d = d.child(
                    list.child(crate::smooth_scroll::wheel_for_handle(
                        "index-repair-options-smooth",
                        scroll.clone(),
                        None,
                    )),
                );
            }

            let sh_rm = shell.clone();
            let remove_btn = modal_danger_text_button(
                "index-repair-remove",
                t("从目录中移除"),
                *kb_focus == AskIndexRepairFocus::Remove,
                move |w, cx| {
                    let _ = sh_rm.update(cx, |s, cx| {
                        s.apply_index_repair_action(treeops::IndexRepairAction::Remove, w, cx);
                    });
                },
            );

            let mut right_actions = vec![btn(
                    "tree-dlg-cancel",
                    t("取消").into(),
                    ButtonTone::Secondary,
                    *kb_focus == AskIndexRepairFocus::Cancel,
                    false,
                    cancel_cb.clone(),
                )];
            if *creatable {
                let sh_cr = shell.clone();
                let create_cb: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |w, cx| {
                    let _ = sh_cr.update(cx, |s, cx| {
                        s.apply_index_repair_action(treeops::IndexRepairAction::Create, w, cx);
                    });
                });
                right_actions.push(btn(
                    "index-repair-create",
                    t("新建这篇笔记").into(),
                    ButtonTone::Secondary,
                    *kb_focus == AskIndexRepairFocus::Create,
                    false,
                    create_cb,
                ));
            }
            if !candidates.is_empty() {
                right_actions.push(btn(
                    "tree-dlg-ok",
                    t("改为指向所选").into(),
                    ButtonTone::Primary,
                    *kb_focus == AskIndexRepairFocus::Relocate,
                    false,
                    ok_cb.clone(),
                ));
            }
            let footer = modal_split_footer(remove_btn, right_actions);
            let act_enter = act_cb.clone();
            let sh_key = shell.clone();
            wire_dialog_keys(d)
                .footer(footer)
                .keys(
                    &this_shell.tree_dialog_focus,
                    move |w, cx| cancel_cb(w, cx),
                    Some(move |w: &mut Window, cx: &mut App| act_enter(w, cx)),
                )
                .on_key_down(move |ev: &KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                    "up" => {
                        cx.stop_propagation();
                        let _ = sh_key.update(cx, |s, cx| s.step_tree_picker(-1, cx));
                    }
                    "down" => {
                        cx.stop_propagation();
                        let _ = sh_key.update(cx, |s, cx| s.step_tree_picker(1, cx));
                    }
                    _ => {}
                })
                .into_any_element()
        }
    };

    Some(ModalFrame::new("tree-dialog", ModalPlacement::Centered, card).into_any_element())
}

pub(super) fn render_shell_toast(this_shell: &Shell, cx: &Context<Shell>) -> Option<AnyElement> {
    use crate::shell_style::{elevation, layout, radius, space, toast_frame};

    if this_shell.has_l3_modal(cx) {
        return None;
    }
    let toast = this_shell.toast.as_ref()?;
    let p = crate::theme::palette();
    let undo = toast.move_id.filter(|&id| this_shell.last_move_token() == Some(id));
    let sm = crate::shell_style::ui_scale().sm;
    let pill = toast_frame(this_shell.theme(), cx)
        .id("shell-toast")
        .relative()
        .child(toast.message.clone())
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("shell-toast"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .when_some(undo, |d, move_id| {
            d.child(
                div()
                    .id("shell-toast-undo")
                    .px(px(space::S2))
                    .py(px(space::S1))
                    .rounded(px(radius::SM))
                    .border_1()
                    .border_color(p.toast_fg.opacity(0.45))
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.toast_fg.opacity(0.14)))
                    .active(move |s| s.bg(p.toast_fg.opacity(0.22)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        s.toast = None;
                        s.enqueue_tree_op(TreeOpJob::UndoLastMove { move_id, index_origin: None }, w, cx);
                    }))
                    .child(t("撤销")),
            )
        });

    Some(
        deferred(
            div()
                .absolute()
                .bottom(px(layout::TOAST_BOTTOM_INSET))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(pill),
        )
        .with_priority(elevation::z::TOAST)
        .into_any_element(),
    )
}
