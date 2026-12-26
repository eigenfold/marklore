use gpui::prelude::*;
use gpui::{AnyElement, Context, ElementId, div, px};
use marklore_core::i18n::{format_positional, lookup_en, t};
use crate::settings::{Settings, StartupTabs};
use crate::desktop::{AssociationStatus, DataSource, LoginStatus, PortableStatus, UpdateStatus};
use crate::shell::Shell;
use std::borrow::Cow;

use super::focus::FocusCollector;
use super::{PageId, RowDef, SelectOption, SettingsPanelState};
use super::widgets::{ButtonWidth, action_button, select_widget, switch_widget};

pub(super) const ROWS: &[RowDef] = &[
    // Version & Updates
    RowDef {
        key: "update",
        page: PageId::System,
        group: "system-update",
        parent: None,
        name: "版本", // i18n-key
        note: if cfg!(target_os = "macos") {
            "有新版本时打开 GitHub 发布页，由你下载安装" // i18n-key
        } else {
            "从 GitHub 发布页下载新版本，校验后替换程序" // i18n-key
        },
        synonyms: "后台与系统 background system", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "check-updates",
        page: PageId::System,
        group: "system-update",
        parent: None,
        name: "启动时检查更新", // i18n-key
        note: "访问 GitHub 查看有没有新版本", // i18n-key
        synonyms: "",
        implemented: true,
    },
    // Background & Startup
    RowDef {
        key: "startup-tabs",
        page: PageId::System,
        group: "system-background",
        parent: None,
        name: "启动时恢复标签页", // i18n-key
        note: "从开始菜单或任务栏启动时，恢复上次的标签；直接打开文件启动的窗口，关闭后不保留标签；未保存的草稿始终保留", // i18n-key
        synonyms: "会话 标签 起始页 session tabs startup restore", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "close-to-tray",
        page: PageId::System,
        group: "system-background",
        parent: None,
        name: "关闭窗口后留在托盘", // i18n-key
        note: "后台保留标签与草稿", // i18n-key
        synonyms: "后台与系统 background system tray", // i18n-ignore
        implemented: !cfg!(target_os = "macos"),
    },
    RowDef {
        key: "start-at-login",
        page: PageId::System,
        group: "system-background",
        parent: None,
        name: "开机启动到托盘", // i18n-key
        note: "登录 Windows 后在托盘启动 Marklore", // i18n-key
        synonyms: "后台与系统 background system startup login", // i18n-ignore
        implemented: !cfg!(target_os = "macos"),
    },
    RowDef {
        key: "startup-management",
        page: PageId::System,
        group: "system-background",
        parent: None,
        name: "Windows 启动管理", // i18n-key
        note: "在 Windows 设置中查看或启用开机启动项", // i18n-key
        synonyms: "",
        implemented: !cfg!(target_os = "macos"),
    },
    RowDef {
        key: "tray",
        page: PageId::System,
        group: "system-background",
        parent: None,
        name: "当前窗口", // i18n-key
        note: "隐藏到托盘可保留标签和草稿；完全退出会关闭程序", // i18n-key
        synonyms: "托盘 后台与系统 tray background system quit", // i18n-ignore
        implemented: !cfg!(target_os = "macos"),
    },
    // File Associations & Data
    RowDef {
        key: "register-markdown",
        page: PageId::System,
        group: "system-files",
        parent: None,
        name: "Markdown 文件关联", // i18n-key
        note: "加入“打开方式”，不更改默认应用", // i18n-key
        synonyms: "",
        implemented: !cfg!(target_os = "macos"),
    },
    RowDef {
        key: "other-formats",
        page: PageId::System,
        group: "system-files",
        parent: None,
        name: "其他格式：diff / patch", // i18n-key
        note: "打开 .diff / .patch（统一 diff），只读查看；不进笔记库", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "portable-mode",
        page: PageId::System,
        group: "system-files",
        parent: None,
        name: "便携模式", // i18n-key
        note: "数据随程序放在旁边的 data 文件夹；切换后重启", // i18n-key
        synonyms: "",
        implemented: !cfg!(target_os = "macos"),
    },
    RowDef {
        key: "data-dir",
        page: PageId::System,
        group: "system-files",
        parent: None,
        name: "数据目录", // i18n-key
        note: "存放设置、会话、备份与字体等程序数据", // i18n-key
        synonyms: "数据 文件夹 AppData 便携 环境变量 data folder portable env", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "showcase-library",
        page: PageId::System,
        group: "system-files",
        parent: None,
        name: "示例笔记库", // i18n-key
        note: "在“文档”中创建或打开示例笔记库，体验全部功能", // i18n-key
        synonyms: "教程 帮助 导览 示例 help tutorial sample showcase", // i18n-ignore
        implemented: true,
    },
];

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    if key != "startup-tabs" {
        return None;
    }
    let opts = vec![
        SelectOption::new(StartupTabs::Always.as_str(), t("始终恢复")),
        SelectOption::new(StartupTabs::NotForFiles.as_str(), t("直接打开文件时不恢复")),
        SelectOption::new(StartupTabs::Never.as_str(), t("从不恢复")),
    ];
    let ix = opts.iter().position(|o| o.value == s.startup_tabs.as_str()).unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "startup-tabs" | "startup_tabs" => {
            if !StartupTabs::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid startup-tabs {value:?}"));
            }
            s.startup_tabs = StartupTabs::from_setting(v);
        }
        "check-updates" | "check_updates" => {
            s.check_updates = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.check_updates,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "other-formats" | "other_formats" => {
            s.other_formats = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.other_formats,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn update_action_button_text(update: &UpdateStatus) -> (String, Option<String>) {
    let full = update.action_label();
    if update.ready.is_none() && update.offer().is_some() && !update.page_only {
        (t("立即更新").into(), Some(full))
    } else {
        (full, None)
    }
}

pub(super) fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &AssociationStatus,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    match row.key {
        "check-updates" => switch_widget(
            row.key, s.check_updates, !assoc.update.available, Some(&panel.switch_anchors), focus, cx,
        ),
        "update" => {
            let update = &assoc.update;
            let width = crate::shell_style::layout::SETTINGS_CONTROL_W;
            let gap = crate::shell_style::space::S2;
            let disabled = !update.available || update.busy() || assoc.portable_busy;
            if update.release.is_none() {
                return action_button(
                    (ElementId::from("settings-btn"), "update-action"),
                    "update-action",
                    Some("update"),
                    update.action_label(),
                    width,
                    disabled,
                    focus,
                    |shell, window, cx| shell.update_action(window, cx),
                    cx,
                );
            }
            let half = (width - gap) / 2.0;
            let (action_label, action_tip) = update_action_button_text(update);
            let action_btn = action_button(
                (ElementId::from("settings-btn"), "update-action"),
                "update-action",
                Some("update"),
                action_label,
                ButtonWidth::Share(half),
                disabled,
                focus,
                |shell, window, cx| shell.update_action(window, cx),
                cx,
            );
            let action_el = match action_tip {
                Some(tip) => div()
                    .id("settings-update-action-tip")
                    .flex()
                    .flex_grow_1()
                    .flex_shrink_0()
                    .min_w(px(half))
                    .max_w_full()
                    .tooltip(crate::tooltip::Tooltip::text(tip))
                    .child(action_btn)
                    .into_any_element(),
                None => action_btn,
            };
            div()
                .w(px(width))
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(gap))
                .child(action_button(
                    (ElementId::from("settings-btn"), "update-notes"),
                    "update-notes",
                    Some("update"),
                    t("更新说明"),
                    ButtonWidth::Share(half),
                    false,
                    focus,
                    |shell, _, cx| {
                        if let Err(error) = shell.desktop.open_update_page() {
                            shell.show_toast(error, false, cx);
                        }
                    },
                    cx,
                ))
                .child(action_el)
                .into_any_element()
        }
        "close-to-tray" => switch_widget(
            row.key, s.close_to_tray, !assoc.tray_available || assoc.portable_busy, Some(&panel.switch_anchors), focus, cx,
        ),
        "portable-mode" => switch_widget(
            row.key,
            assoc.portable == PortableStatus::On,
            assoc.portable_busy || !matches!(assoc.portable, PortableStatus::On | PortableStatus::Off),
            Some(&panel.switch_anchors),
            focus,
            cx,
        ),
        "data-dir" => action_button(
            (ElementId::from("settings-btn"), "open-data-dir"),
            "open-data-dir",
            Some("data-dir"),
            t("打开文件夹"),
            crate::shell_style::layout::SETTINGS_CONTROL_W,
            assoc.data_dir.path.is_empty(),
            focus,
            |shell, _, cx| {
                if let Err(error) = shell.desktop.open_data_dir() {
                    shell.show_toast(error, false, cx);
                }
            },
            cx,
        ),
        "showcase-library" => action_button(
            (ElementId::from("settings-btn"), "open-showcase"),
            "open-showcase",
            Some("showcase-library"),
            t("打开示例库"),
            crate::shell_style::layout::SETTINGS_CONTROL_W,
            false,
            focus,
            |shell, window, cx| {
                shell.close_settings(window, cx);
                shell.open_showcase(window, cx);
            },
            cx,
        ),
        "start-at-login" => {
            let other_copy = assoc.startup == LoginStatus::OtherCopy;
            let disabled = assoc.startup == LoginStatus::Unavailable || assoc.portable_busy;
            switch_widget(
                row.key,
                assoc.startup.for_this_copy() || other_copy,
                disabled,
                Some(&panel.switch_anchors),
                focus,
                cx,
            )
        }
        "startup-management" => {
            let width = crate::shell_style::layout::SETTINGS_CONTROL_W;
            let gap = crate::shell_style::space::S2;
            let other_copy = assoc.startup == LoginStatus::OtherCopy;
            let disabled = assoc.startup == LoginStatus::Unavailable || assoc.portable_busy;
            if other_copy {
                let button_width = (width - gap) / 2.0;
                div()
                    .w(px(width))
                    .max_w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(gap))
                    .child(action_button(
                        (ElementId::from("settings-btn"), "update-startup"),
                        "update-startup",
                        Some("startup-management"),
                        t("更新路径"),
                        ButtonWidth::Share(button_width),
                        disabled,
                        focus,
                        |shell, _, cx| {
                            if let Err(error) = shell.desktop.set_startup(true) {
                                shell.show_toast(error, false, cx);
                            }
                            cx.notify();
                        },
                        cx,
                    ))
                    .child(action_button(
                        (ElementId::from("settings-btn"), "startup-settings"),
                        "startup-settings",
                        Some("startup-management"),
                        t("启动管理"),
                        ButtonWidth::Share(button_width),
                        disabled,
                        focus,
                        |shell, _, cx| {
                            if let Err(error) = shell.desktop.open_startup_settings() {
                                shell.show_toast(error, false, cx);
                            }
                        },
                        cx,
                    ))
                    .into_any_element()
            } else {
                action_button(
                    (ElementId::from("settings-btn"), "startup-settings"),
                    "startup-settings",
                    Some("startup-management"),
                    t("启动管理"),
                    width,
                    disabled,
                    focus,
                    |shell, _, cx| {
                        if let Err(error) = shell.desktop.open_startup_settings() {
                            shell.show_toast(error, false, cx);
                        }
                    },
                    cx,
                )
            }
        }
        "tray" => {
            let width = crate::shell_style::layout::SETTINGS_CONTROL_W;
            let gap = crate::shell_style::space::S2;
            let button_width = (width - gap) / 2.0;
            div()
                .w(px(width))
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(gap))
                .child(action_button(
                    (ElementId::from("settings-btn"), "hide-to-tray"),
                    "hide-to-tray",
                    Some("tray"),
                    t("隐藏到托盘"),
                    ButtonWidth::Share(button_width),
                    !assoc.tray_available || assoc.portable_busy,
                    focus,
                    |shell, window, cx| {
                        shell.hide_to_tray_with_flush(window, cx);
                    },
                    cx,
                ))
                .child(action_button(
                    (ElementId::from("settings-btn"), "quit-app"),
                    "quit-app",
                    Some("tray"),
                    t("完全退出"),
                    ButtonWidth::Share(button_width),
                    assoc.portable_busy,
                    focus,
                    |shell, window, cx| shell.quit_from_tray(window, cx),
                    cx,
                ))
                .into_any_element()
        }
        "register-markdown" => {
            let width = crate::shell_style::layout::SETTINGS_CONTROL_W;
            let gap = crate::shell_style::space::S2;
            let button_width = (width - gap) / 2.0;
            div()
                .w(px(width))
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(gap))
                .child(action_button(
                    (ElementId::from("settings-btn"), "register-markdown"),
                    "register-markdown",
                    Some("register-markdown"),
                    t(assoc.register_button_label()),
                    ButtonWidth::Share(button_width),
                    !assoc.supported,
                    focus,
                    |shell, _, cx| shell.desktop_register(cx),
                    cx,
                ))
                .child(action_button(
                    (ElementId::from("settings-btn"), "manage-defaults"),
                    "manage-defaults",
                    Some("register-markdown"),
                    t("默认应用…"),
                    ButtonWidth::Share(button_width),
                    !assoc.supported,
                    focus,
                    |shell, _, cx| shell.desktop_open_defaults(cx),
                    cx,
                ))
                .into_any_element()
        }
        _ => select_widget(row.key, !row.implemented, panel, s, focus, cx),
    }
}

fn info_note_with(
    key: &str,
    note_key: &'static str,
    s: &Settings,
    assoc: &AssociationStatus,
    t: fn(&'static str) -> &'static str,
) -> Cow<'static, str> {
    let note = if note_key.is_empty() { "" } else { t(note_key) };
    match key {
        "update" => format!("{}\n{note}", assoc.update.note()).into(),
        "close-to-tray" if !assoc.tray_available => t("托盘当前不可用").into(),
        "start-at-login" => match assoc.startup {
            LoginStatus::Unavailable => t("仅 Windows 支持开机启动").into(),
            LoginStatus::Off => format!("{note}\n{}", t("未启用")).into(),
            LoginStatus::OtherCopy => format!("{note}\n{}", t("启动项指向其他版本，请更新路径")).into(),
            LoginStatus::Disabled => format!("{note}\n{}", t("已被系统禁用，可在启动管理中启用")).into(),
            LoginStatus::Enabled => format!("{note}\n{}", t("已启用")).into(),
        },
        "startup-management" => match assoc.startup {
            LoginStatus::Unavailable => t("仅 Windows 支持启动应用设置").into(),
            LoginStatus::OtherCopy => {
                format!("{note}\n{}", t("点击“更新路径”可将开机启动改为当前 Marklore")).into()
            }
            _ => note.into(),
        },
        "portable-mode" if assoc.portable_busy => t("正在迁移数据，完成后重启 Marklore").into(),
        "portable-mode" => match assoc.portable {
            PortableStatus::Unavailable if assoc.data_dir.source == DataSource::Env => {
                t("已由环境变量 MARKLORE_DATA_DIR 指定数据目录，暂不可切换便携模式").into()
            }
            PortableStatus::Unavailable => t("仅 Windows 打包版可用").into(),
            PortableStatus::Installed => t("安装版不支持；需要随身携带请使用 zip 版").into(),
            PortableStatus::Off => note.into(),
            PortableStatus::On => t("已开启。数据位于程序旁的 data 文件夹\n切换后会重启").into(),
        },
        "data-dir" => {
            let src = t(assoc.data_dir.source.label());
            let mut out = format!("{note}\n{}", format_positional(t("来源：{}"), &[&src]));
            if !assoc.data_dir.path.is_empty() {
                out.push('\n');
                out.push_str(&format_positional(t("路径：{}"), &[&assoc.data_dir.path]));
            }
            if let Some(notice) = assoc.data_dir.foreign_appdata_notice {
                out.push('\n');
                out.push_str(t(notice));
            }
            out.into()
        }
        "register-markdown" => {
            let status = assoc.markdown_summary();
            let cur = format_positional(t("当前程序：{}"), &[&assoc.executable]);
            format!("{note}\n{status}\n{cur}").into()
        }
        "other-formats" => {
            let status = if s.other_formats {
                assoc.other_formats_summary(true)
            } else {
                t("已关闭").into()
            };
            format!("{note}\n{status}").into()
        }
        _ => note.into(),
    }
}

pub(super) fn info_note(
    key: &str,
    note_key: &'static str,
    s: &Settings,
    assoc: &AssociationStatus,
) -> Cow<'static, str> {
    info_note_with(key, note_key, s, assoc, t)
}

pub(super) fn info_note_matches(
    key: &str,
    note_key: &'static str,
    s: &Settings,
    assoc: &AssociationStatus,
    q: &str,
) -> bool {
    info_note_with(key, note_key, s, assoc, |k| k).to_lowercase().contains(q)
        || info_note_with(key, note_key, s, assoc, |k| lookup_en(k).unwrap_or(k))
            .to_lowercase()
            .contains(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_button_uses_short_label_with_version_tooltip_when_download_available() {
        let check = UpdateStatus::default();
        assert_eq!(update_action_button_text(&check), ("检查更新".into(), None));

        let mut download = UpdateStatus::default();
        download.set_fake_release(Some("99.0.0-preview.2"), true);
        assert_eq!(
            update_action_button_text(&download),
            ("立即更新".into(), Some("更新到 v99.0.0-preview.2".into()))
        );

        let mut open_page = UpdateStatus::default();
        open_page.set_fake_release(Some("99.0.0-preview.2"), false);
        assert_eq!(update_action_button_text(&open_page), ("前往下载".into(), None));

        let mut restart = download;
        restart.ready = Some("99.0.0-preview.2".into());
        assert_eq!(update_action_button_text(&restart), ("立即重启".into(), None));
    }

    #[test]
    fn the_version_row_tells_what_goes_on_and_is_quiet_at_rest() {
        let version = env!("CARGO_PKG_VERSION");
        let mut assoc = AssociationStatus::default();
        let line = |assoc: &AssociationStatus| crate::settings_ui::widgets::row_subtitle("update", assoc);
        assert_eq!(line(&assoc), None);

        assoc.update.checking = true;
        assert_eq!(line(&assoc), Some("正在检查…".into()));
        assoc.update.checking = false;
        assoc.update.set_fake_release(None, true);
        assert_eq!(line(&assoc), None);
        assoc.update.error = Some("timeout".into());
        assert_eq!(line(&assoc), Some(format!("v{version} · timeout")));
        assoc.update.error = None;

        assoc.update.set_fake_release(Some("99.0.0"), true);
        assert_eq!(line(&assoc), Some(format!("v{version}，有新版本 v99.0.0；更新后自动重新打开")));
        assoc.update.downloading = Some(42);
        assert_eq!(line(&assoc), Some("正在下载 v99.0.0… 42%".into()));
        assoc.update.downloading = None;
        assoc.update.ready = Some("99.0.0".into());
        assert_eq!(line(&assoc), Some(format!("v{version}，v99.0.0 已下载；重新启动后生效")));
    }

    #[test]
    fn showcase_row_is_searchable_by_all_synonyms() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        for query in ["示例笔记库", "教程", "帮助", "导览", "示例", "help", "tutorial"] {
            let hits = crate::settings_ui::search_rows(query, &s, &assoc);
            assert!(
                hits.iter()
                    .any(|g| g.page == PageId::System && g.rows.iter().any(|r| r.key == "showcase-library")),
                "query {query:?} should match showcase-library"
            );
        }
    }
}
