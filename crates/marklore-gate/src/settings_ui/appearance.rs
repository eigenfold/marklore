use gpui::{AnyElement, Context};
use marklore_core::i18n::t;
use crate::settings::{
    Language, Settings, TableStyle, TableWidth, TextRendering, UI_SIZE_DEFAULT, UI_SIZE_MAX,
    UI_SIZE_MIN,
};
use crate::shell::Shell;
use crate::theme::Theme;

use super::focus::FocusCollector;
use super::{PageId, RowDef, SelectOption, SettingsPanelState};
use super::widgets::{px_stepper_widget, select_widget, switch_widget};

pub(super) const ROWS: &[RowDef] = &[
    // Theme & UI
    RowDef {
        key: "color-theme",
        page: PageId::Appearance,
        group: "appearance-theme",
        parent: None,
        name: "界面颜色", // i18n-key
        note: "",
        synonyms: "主题与语言 主题 theme language", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "interface-language",
        page: PageId::Appearance,
        group: "appearance-theme",
        parent: None,
        name: "界面语言", // i18n-key
        note: "",
        synonyms: "主题与语言 语言 language", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "ui-font",
        page: PageId::Appearance,
        group: "appearance-theme",
        parent: None,
        name: "界面字体", // i18n-key
        note: "",
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "ui-size",
        page: PageId::Appearance,
        group: "appearance-theme",
        parent: None,
        name: "界面字号", // i18n-key
        note: "",
        synonyms: "导航字号 标签页字号 文件夹与大纲字号 ui size font", // i18n-ignore
        implemented: true,
    },
    // Sidebar & Tabs
    RowDef {
        key: "library-placement",
        page: PageId::Appearance,
        group: "appearance-sidebar",
        parent: None,
        name: "文件夹浏览", // i18n-key
        note: "",
        synonyms: "布局与侧栏 侧栏 layout sidebar", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "outline-placement",
        page: PageId::Appearance,
        group: "appearance-sidebar",
        parent: None,
        name: "大纲", // i18n-key
        note: "",
        synonyms: "布局与侧栏 侧栏 大纲 layout sidebar outline", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "group-counts",
        page: PageId::Appearance,
        group: "appearance-sidebar",
        parent: None,
        name: "折叠的分组显示标签数", // i18n-key
        note: "关闭时只在悬停提示中显示", // i18n-key
        synonyms: "",
        implemented: true,
    },
    // Advanced
    RowDef {
        key: "text-rendering",
        page: PageId::Appearance,
        group: "appearance-advanced",
        parent: None,
        name: "文字渲染", // i18n-key
        note: "自动模式在 200% 及以上缩放时使用灰度，其余使用 ClearType 次像素渲染", // i18n-key
        synonyms: "主题与语言 文字抗锯齿 抗锯齿 高级 antialiasing subpixel cleartype advanced", // i18n-ignore
        implemented: true,
    },
];

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    let opts = match key {
        "color-theme" => vec![
            SelectOption::new("light", t("浅色")),
            SelectOption::new("dark", t("深色")),
        ],
        "interface-language" => vec![
            SelectOption::new("auto", t("跟随系统")),
            SelectOption::new("zh", "中文"), // i18n-ignore
            SelectOption::new("en", "English"),
        ],
        "text-rendering" => vec![
            SelectOption::new("auto", t("自动")),
            SelectOption::new("grayscale", t("灰度")),
            SelectOption::new("subpixel", t("次像素")),
        ],
        "table-style" => vec![
            SelectOption::new("soft", t("柔和卡片")),
            SelectOption::new("plain", t("简洁横线")),
            SelectOption::new("grid", t("经典网格")),
        ],
        "table-width" => vec![
            SelectOption::new("auto", t("自适应内容")),
            SelectOption::new("full", t("铺满正文")),
        ],
        _ => return None,
    };
    let cur_val = match key {
        "color-theme" => s.theme.as_str().to_string(),
        "interface-language" => s.language.as_str().to_string(),
        "text-rendering" => s.text_rendering.as_str().to_string(),
        "table-style" => s.table_style.as_str().to_string(),
        "table-width" => s.table_width.as_str().to_string(),
        _ => opts[0].value.to_string(),
    };
    let ix = opts.iter().position(|o| o.value == cur_val).unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "color-theme" | "theme" => match v {
            "light" => s.theme = Theme::Light,
            "dark" => s.theme = Theme::Dark,
            "toggle" => s.theme = s.theme.toggle(),
            _ => return Err(format!("invalid theme {value:?}")),
        },
        "interface-language" | "language" => {
            let low = v.to_ascii_lowercase();
            if !Language::ALL.iter().any(|l| l.as_str() == low) {
                return Err(format!("invalid language {value:?}"));
            }
            s.language = Language::from_setting(&low);
        }
        "ui-size" | "ui_size" => {
            s.ui_size = super::parse_px_stepper(
                s.ui_size, v, value, key, UI_SIZE_MIN, UI_SIZE_MAX, UI_SIZE_DEFAULT,
            )?;
        }
        "text-rendering" | "text_rendering" => {
            if !TextRendering::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid text-rendering {value:?}"));
            }
            s.text_rendering = TextRendering::from_setting(v);
        }
        "table-style" | "table_style" => {
            if !TableStyle::ALL.iter().any(|t| t.as_str() == v) {
                return Err(format!("invalid table-style {value:?}"));
            }
            s.table_style = TableStyle::from_setting(v);
        }
        "table-width" | "table_width" => {
            if !TableWidth::ALL.iter().any(|t| t.as_str() == v) {
                return Err(format!("invalid table-width {value:?}"));
            }
            s.table_width = TableWidth::from_setting(v);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// On/off rows sit on several pages; the settings row dispatch asks this before routing by page.
pub(super) fn is_switch_key(key: &str) -> bool {
    matches!(
        key,
        "cjk-emphasis"
            | "group-counts"
            | "show-breadcrumb"
            | "history-buttons"
            | "export-toc"
            | "rich-edit"
            | "literal-typing"
            | "edit-split"
            | "show-source-button"
            | "new-note-properties"
            | "stamp-modified"
            | "reading-format"
            | "other-formats"
    )
}

pub(super) fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    disabled: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    match row.key {
        "color-theme" => select_widget(row.key, disabled, panel, s, focus, cx),
        "ui-size" => px_stepper_widget(
            "ui-size",
            s.ui_size,
            UI_SIZE_MIN,
            UI_SIZE_MAX,
            UI_SIZE_DEFAULT,
            focus,
            cx,
        ),
        key if is_switch_key(key) => {
            let on = match row.key {
                "rich-edit" => s.rich_edit,
                "edit-split" => s.edit_split,
                "show-source-button" => s.show_source_button,
                "cjk-emphasis" => s.cjk_emphasis,
                "literal-typing" => !s.type_markdown,
                "group-counts" => s.group_counts,
                "show-breadcrumb" => s.show_breadcrumb,
                "history-buttons" => s.show_history_buttons,
                "export-toc" => s.export_toc,
                "reading-format" => s.reading_format,
                "new-note-properties" => s.new_note_properties,
                "stamp-modified" => s.stamp_modified,
                "other-formats" => s.other_formats,
                _ => false,
            };
            switch_widget(row.key, on, disabled, Some(&panel.switch_anchors), focus, cx)
        }
        _ => select_widget(row.key, disabled, panel, s, focus, cx),
    }
}
