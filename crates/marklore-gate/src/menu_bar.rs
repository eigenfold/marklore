//! Native application menu bar (`App::set_menus`, macOS) and global menu actions.

use gpui::{App, KeyBinding, actions};

use crate::appshell::{NewNote, OpenFile, OpenFolder};
use crate::keys::{KeyOs, active_os, bind_keys as bind_os_keys};
use crate::settings_ui::PageId;
use crate::shell::OpenSettings;

actions!(
    app_menu,
    [
        AboutApp,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        QuitApp,
        MinimizeWindow,
        ZoomWindow,
        OpenShowcase
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    if active_os(cx) != KeyOs::Mac {
        return;
    }
    bind_os_keys(
        cx,
        [
            KeyBinding::new("cmd-q", QuitApp, None),
            KeyBinding::new("cmd-h", HideApp, None),
            KeyBinding::new("alt-cmd-h", HideOtherApps, None),
            KeyBinding::new("cmd-m", MinimizeWindow, None),
        ],
    );
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_menus() -> Vec<gpui::Menu> {
    use gpui::{Menu, MenuItem, OsAction, SystemMenuType};
    use marklore_core::i18n::{t, tf};

    use crate::appshell::{NewTab, RefreshDisk, SaveAs};
    use crate::editor::{
        Copy, Cut, FindNext, FindPrev, OpenFind, Paste, Redo, Save, SelectAll, Undo, ZoomIn,
        ZoomOut, ZoomReset,
    };
    use crate::find::OpenReplace;
    use crate::history::{NavBack, NavForward};
    use crate::htmlclip::PastePlain;
    use crate::libsearch::SearchLibrary;
    use crate::modes::{EditMode, FoldLevel, ReadMode, SourceMode, UnfoldLevel};
    use crate::shell::{CloseTab, NextTab, PreviousTab};
    use crate::winchrome::ToggleFullScreen;

    vec![
        Menu::new("Marklore").items([
            MenuItem::action(t("关于 Marklore"), AboutApp),
            MenuItem::separator(),
            MenuItem::action(t("设置…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(t("服务"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(t("隐藏 Marklore"), HideApp),
            MenuItem::action(t("隐藏其他"), HideOtherApps),
            MenuItem::action(t("全部显示"), ShowAllApps),
            MenuItem::separator(),
            MenuItem::action(t("退出 Marklore"), QuitApp),
        ]),
        Menu::new(t("文件")).items([
            MenuItem::action(t("新建笔记"), NewNote),
            MenuItem::action(t("新建标签页"), NewTab),
            MenuItem::separator(),
            MenuItem::action(t("打开文件…"), OpenFile),
            MenuItem::action(t("打开文件夹…"), OpenFolder),
            MenuItem::separator(),
            MenuItem::action(t("保存"), Save),
            MenuItem::action(t("另存为…"), SaveAs),
            MenuItem::action(t("刷新文件"), RefreshDisk),
            MenuItem::separator(),
            MenuItem::action(t("关闭标签页"), CloseTab),
        ]),
        Menu::new(t("编辑")).items([
            MenuItem::os_action(t("撤销"), Undo, OsAction::Undo),
            MenuItem::os_action(t("重做"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(t("剪切"), Cut, OsAction::Cut),
            MenuItem::os_action(t("复制"), Copy, OsAction::Copy),
            MenuItem::os_action(t("粘贴"), Paste, OsAction::Paste),
            MenuItem::action(t("粘贴为纯文本"), PastePlain),
            MenuItem::os_action(t("全选"), SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action(t("查找…"), OpenFind),
            MenuItem::action(t("查找与替换…"), OpenReplace),
            MenuItem::action(t("查找下一个"), FindNext),
            MenuItem::action(t("查找上一个"), FindPrev),
            MenuItem::action(t("在笔记库中搜索…"), SearchLibrary),
        ]),
        Menu::new(t("视图")).items([
            MenuItem::action(t("阅读模式"), ReadMode),
            MenuItem::action(t("编辑模式"), EditMode),
            MenuItem::action(t("源码模式"), SourceMode),
            MenuItem::separator(),
            MenuItem::action(t("增大正文字号（+1 px）"), ZoomIn),
            MenuItem::action(t("减小正文字号（-1 px）"), ZoomOut),
            MenuItem::action(
                tf!("重置正文字号（{default} px）", default => crate::settings::BODY_SIZE_DEFAULT),
                ZoomReset,
            ),
            MenuItem::separator(),
            MenuItem::action(t("折叠一层"), FoldLevel),
            MenuItem::action(t("展开一层"), UnfoldLevel),
            MenuItem::separator(),
            MenuItem::action(t("后退"), NavBack),
            MenuItem::action(t("前进"), NavForward),
            MenuItem::separator(),
            MenuItem::action(t("切换全屏"), ToggleFullScreen),
        ]),
        Menu::new(t("窗口")).items([
            MenuItem::action(t("最小化"), MinimizeWindow),
            MenuItem::action(t("缩放"), ZoomWindow),
            MenuItem::separator(),
            MenuItem::action(t("下一个标签页"), NextTab),
            MenuItem::action(t("上一个标签页"), PreviousTab),
        ]),
        Menu::new(t("帮助")).items([MenuItem::action(t("打开示例库"), OpenShowcase)]),
    ]
}

pub(crate) fn install(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        cx.set_menus(build_menus());
        if let Some(menus) = cx.get_menus() {
            let names: Vec<&str> = menus.iter().map(|m| m.name.as_ref()).collect();
            crate::log(&format!(
                "app-menu: {} top-level menus ({})",
                menus.len(),
                names.join(", ")
            ));
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

/// Registers a menu action that needs the shell window. GPUI runs global
/// listeners while the window that received the action is being updated, and
/// that window cannot be found or updated until the dispatch ends. Without the
/// `defer`, Quit would skip the save question and About would open a second
/// window.
fn on_menu_action<A: gpui::Action>(cx: &mut App, run: impl Fn(&mut App) + Clone + 'static) {
    cx.on_action(move |_: &A, cx| {
        let run = run.clone();
        cx.defer(move |cx| run(cx));
    });
}

pub(crate) fn register_global_actions(cx: &mut App) {
    on_menu_action::<QuitApp>(cx, |cx| {
        if let Some(handle) = crate::active_shell_window(cx) {
            let _ = handle.update(cx, |shell, window, cx| {
                shell.quit_from_tray(window, cx);
            });
        } else {
            cx.quit();
        }
    });
    on_menu_action::<AboutApp>(cx, |cx| {
        crate::open_or_activate_shell_window(
            Vec::new(),
            Some(Box::new(|shell, window, cx| {
                shell.open_settings(Some(PageId::System), window, cx);
            })),
            cx,
        );
    });
    on_menu_action::<OpenShowcase>(cx, |cx| {
        crate::open_or_activate_shell_window(
            Vec::new(),
            Some(Box::new(|shell, window, cx| {
                shell.open_showcase(window, cx);
            })),
            cx,
        );
    });
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());

    if cfg!(target_os = "macos") {
        on_menu_action::<OpenSettings>(cx, |cx| {
            crate::open_or_activate_shell_window(
                Vec::new(),
                Some(Box::new(|shell, window, cx| {
                    shell.open_settings(None, window, cx);
                })),
                cx,
            );
        });
        on_menu_action::<NewNote>(cx, |cx| {
            crate::open_or_activate_shell_window(
                Vec::new(),
                Some(Box::new(|shell, window, cx| {
                    shell.new_note(window, cx);
                })),
                cx,
            );
        });
        on_menu_action::<OpenFile>(cx, |cx| {
            crate::open_or_activate_shell_window(
                Vec::new(),
                Some(Box::new(|shell, window, cx| {
                    shell.open_files_dialog(window, cx);
                })),
                cx,
            );
        });
        on_menu_action::<OpenFolder>(cx, |cx| {
            crate::open_or_activate_shell_window(
                Vec::new(),
                Some(Box::new(|shell, window, cx| {
                    shell.open_folder_dialog(window, cx);
                })),
                cx,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{MenuItem, OsAction, SystemMenuType};
    use marklore_core::i18n::{lookup_en, t};

    #[cfg(feature = "shot")]
    #[test]
    fn menu_actions_can_update_the_window_that_dispatched_them() {
        use std::{cell::Cell, rc::Rc};

        let mut cx = gpui::TestAppContext::single();
        let vcx = cx.add_empty_window();
        let updated = Rc::new(Cell::new(None));
        let seen = updated.clone();
        vcx.update(move |window, cx| {
            let handle = window.window_handle();
            on_menu_action::<QuitApp>(cx, move |cx| {
                seen.set(Some(handle.update(cx, |_, _, _| ()).is_ok()));
            });
        });
        vcx.dispatch_action(QuitApp);
        assert_eq!(updated.get(), Some(true));
    }

    #[test]
    fn menu_bar_contains_six_menus_os_actions_and_translations() {
        let zh = build_menus();
        let zh_names: Vec<&str> = zh.iter().map(|m| m.name.as_ref()).collect();
        assert_eq!(zh_names, vec!["Marklore", "文件", "编辑", "视图", "窗口", "帮助"]);

        let has_services = zh[0].items.iter().any(|item| {
            matches!(
                item,
                MenuItem::SystemMenu(os) if os.menu_type == SystemMenuType::Services
            )
        });
        assert!(has_services, "App menu must include macOS Services submenu");

        let edit_os_actions: Vec<OsAction> = zh[2]
            .items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { os_action: Some(os), .. } => Some(*os),
                _ => None,
            })
            .collect();
        // `OsAction` has no `Debug`, so no `assert_eq!`.
        assert!(edit_os_actions == [
            OsAction::Undo,
            OsAction::Redo,
            OsAction::Cut,
            OsAction::Copy,
            OsAction::Paste,
            OsAction::SelectAll,
        ]);

        // Looked up, not switched: the active language is shared by every test.
        let en_names: Vec<&str> =
            zh_names.iter().map(|name| lookup_en(name).unwrap_or(name)).collect();
        assert_eq!(en_names, vec!["Marklore", "File", "Edit", "View", "Window", "Help"]);

        // The start page's name for the same command.
        assert!(zh[5].items.iter().any(
            |item| matches!(item, MenuItem::Action { name, .. } if **name == *t("打开示例库"))
        ));
    }
}
