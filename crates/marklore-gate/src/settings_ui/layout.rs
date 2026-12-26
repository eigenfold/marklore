use gpui::prelude::*;
use gpui::{AnyElement, Context, div, px};
use marklore_core::i18n::t;
use crate::settings::{LibraryPlacement, NAV_SIZE_MAX, NAV_SIZE_MIN, OutlineAnchorsMode, OutlinePlacement, Settings, TAB_SIZE_MAX, TAB_SIZE_MIN};
use crate::shell::Shell;

use super::focus::FocusCollector;
use super::{RowDef, SelectOption, SettingsPanelState};
use super::widgets::{ButtonWidth, select_widget, action_button};

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    let opts = match key {
        "library-placement" => vec![
            SelectOption::new("left", t("左侧")),
            SelectOption::new("right", t("右侧")),
            SelectOption::new("hidden", t("隐藏")),
        ],
        "outline-placement" => vec![
            SelectOption::new("right", t("右侧")),
            SelectOption::new("left", t("左侧")),
            SelectOption::new("hidden", t("隐藏")),
        ],
        "outline-anchors" => vec![
            SelectOption::new("off", t("关")),
            SelectOption::new("referenced", t("被引用的位置")),
            SelectOption::new("all", t("所有锚点")),
        ],
        "navigation-size" => vec![
            SelectOption::new("10", "10 px"),
            SelectOption::new("11", "11 px"),
            SelectOption::new("12", "12 px"),
            SelectOption::new("13", "13 px"),
            SelectOption::new("14", "14 px"),
        ],
        "tab-size" => vec![
            SelectOption::new("10", "10 px"),
            SelectOption::new("11", "11 px"),
            SelectOption::new("12", "12 px"),
            SelectOption::new("13", "13 px"),
        ],
        _ => return None,
    };
    let cur_val = match key {
        "library-placement" => s.library_placement.as_str().to_string(),
        "outline-placement" => s.outline_placement.as_str().to_string(),
        "outline-anchors" => s.outline_anchors.as_str().to_string(),
        "navigation-size" => s.navigation_size.to_string(),
        "tab-size" => s.tab_size.to_string(),
        _ => opts[0].value.to_string(),
    };
    let ix = opts.iter().position(|o| o.value == cur_val).unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "library-placement" | "library_placement" => {
            if !LibraryPlacement::ALL.iter().any(|p| p.as_str() == v) {
                return Err(format!("invalid library-placement {value:?}"));
            }
            s.library_placement = LibraryPlacement::from_setting(v);
        }
        "outline-placement" | "outline_placement" => {
            if !OutlinePlacement::ALL.iter().any(|p| p.as_str() == v) {
                return Err(format!("invalid outline-placement {value:?}"));
            }
            s.outline_placement = OutlinePlacement::from_setting(v);
        }
        "outline-anchors" | "outline_anchors" => {
            if !OutlineAnchorsMode::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid outline-anchors {value:?}"));
            }
            s.outline_anchors = OutlineAnchorsMode::from_setting(v);
        }
        "group-counts" | "group_counts" => {
            s.group_counts = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.group_counts,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "navigation-size" | "navigation_size" => {
            let n: u16 = v
                .trim_end_matches("px")
                .trim()
                .parse()
                .map_err(|_| format!("invalid navigation-size {value:?}"))?;
            s.navigation_size = n.clamp(NAV_SIZE_MIN, NAV_SIZE_MAX);
        }
        "tab-size" | "tab_size" => {
            let n: u16 = v
                .trim_end_matches("px")
                .trim()
                .parse()
                .map_err(|_| format!("invalid tab-size {value:?}"))?;
            s.tab_size = n.clamp(TAB_SIZE_MIN, TAB_SIZE_MAX);
        }
        "excluded-folders" | "search-exclude" | "search_exclude" => {
            if v == "clear" {
                s.search_exclude.clear();
            } else if let Some(rest) = v.strip_prefix('+') {
                let mut list = s.search_exclude.clone();
                list.push(rest.to_string());
                s.search_exclude = marklore_core::excluded::normalize_excluded(&list);
            } else if let Some(rest) = v.strip_prefix('-') {
                let target_key = marklore_core::excluded::excluded_key(rest);
                s.search_exclude
                    .retain(|p| marklore_core::excluded::excluded_key(p) != target_key);
            } else {
                let mut list = s.search_exclude.clone();
                list.push(v.to_string());
                s.search_exclude = marklore_core::excluded::normalize_excluded(&list);
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    match row.key {
        "excluded-folders" => {
            let xs = crate::shell_style::typography::CHROME_XS;
            if s.search_exclude.is_empty() {
                return div()
                    .w_full()
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.muted)
                    .child(t("没有排除的文件夹"))
                    .into_any_element();
            }
            let mut list = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(crate::shell_style::space::S1));
            for (ix, folder) in s.search_exclude.iter().enumerate() {
                let key = marklore_core::excluded::excluded_key(folder);
                let mut parts = folder.rsplit(['/', '\\']).filter(|part| !part.is_empty());
                let name = parts.next().unwrap_or(folder);
                let shown = match parts.next() {
                    Some(parent) if !parent.ends_with(':') => format!("{parent}/{name}"),
                    _ => name.to_owned(),
                };
                let tip = folder.clone();
                list = list.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(crate::shell_style::space::S2))
                        .child(
                            div()
                                .id(("excluded-folder-path", ix))
                                .flex_1()
                                .min_w_0()
                                .text_size(px(xs.size))
                                .line_height(px(xs.line_height))
                                .text_color(p.ink)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .tooltip(crate::tooltip::Tooltip::text(tip))
                                .child(shown),
                        )
                        .child(action_button(
                            ("excluded-restore", ix),
                            format!("excluded-restore-{ix}"),
                            Some("excluded-folders"),
                            t("恢复"),
                            ButtonWidth::Min(64.0),
                            false,
                            focus,
                            move |shell, window, cx| {
                                let mut next = crate::settings::current();
                                next.search_exclude.retain(|p| {
                                    marklore_core::excluded::excluded_key(p) != key
                                });
                                shell.apply_settings(next, window, cx);
                            },
                            cx,
                        )),
                );
            }
            list.into_any_element()
        }
        _ => select_widget(row.key, !row.implemented, panel, s, focus, cx),
    }
}

pub(super) fn render_layout_sample(s: &Settings) -> AnyElement {
    let p = crate::theme::palette();
    let xs = crate::shell_style::typography::CHROME_XS;
    let panel_box = |label: &'static str| {
        div()
            .w(px(68.0))
            .h_full()
            .rounded(px(crate::shell_style::radius::SM))
            .bg(p.bg)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .text_color(p.muted)
            .child(label)
    };
    let page_box = div()
        .flex_1()
        .h_full()
        .rounded(px(crate::shell_style::radius::SM))
        .bg(p.paper)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .text_color(p.muted)
        .child(t("笔记"));

    let mut row = div()
        .w_full()
        .h(px(56.0))
        .p(px(crate::shell_style::space::S1))
        .my(px(crate::shell_style::space::S2))
        .rounded(px(crate::shell_style::radius::MD))
        .bg(p.panel)
        .flex()
        .gap(px(crate::shell_style::space::S1));

    if s.library_placement == LibraryPlacement::Left {
        row = row.child(panel_box(t("文件夹")));
    }
    if s.outline_placement == OutlinePlacement::Left {
        row = row.child(panel_box(t("大纲")));
    }
    row = row.child(page_box);
    if s.library_placement == LibraryPlacement::Right {
        row = row.child(panel_box(t("文件夹")));
    }
    if s.outline_placement == OutlinePlacement::Right {
        row = row.child(panel_box(t("大纲")));
    }
    row.into_any_element()
}
