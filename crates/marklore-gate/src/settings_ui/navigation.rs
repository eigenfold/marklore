use marklore_core::i18n::t;
use crate::settings::{IndexExcerptMode, LinkPreviewMode, PreviewMark, Settings, SmoothScrollMode};

use super::{PageId, RowDef, SelectOption};

pub(super) const ROWS: &[RowDef] = &[
    // Library & Index Pages
    RowDef {
        key: "excluded-folders",
        page: PageId::Navigation,
        group: "navigation-library",
        parent: None,
        name: "不参与搜索的文件夹", // i18n-key
        note: "在笔记库中右键文件夹即可排除，适合实验输出、数据等不放笔记的文件夹", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "index-excerpt",
        page: PageId::Navigation,
        group: "navigation-library",
        parent: None,
        name: "文件夹目录页摘要", // i18n-key
        note: "目录页中每个条目的首句摘要显示在标题下方，或仅在悬停和键盘选中时显示", // i18n-key
        synonyms: "导航与滚动 navigation scroll excerpt", // i18n-ignore
        implemented: true,
    },
    // Outline & History
    RowDef {
        key: "outline-anchors",
        page: PageId::Navigation,
        group: "navigation-history",
        parent: None,
        name: "大纲中的引用点", // i18n-key
        note: "定义、定理等用锚点标出的位置，以及被引用的次数", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "show-breadcrumb",
        page: PageId::Navigation,
        group: "navigation-history",
        parent: None,
        name: "显示路径导航", // i18n-key
        note: "在笔记与目录页上方显示所属笔记库与层级路径", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "open-notes",
        page: PageId::Navigation,
        group: "navigation-history",
        parent: None,
        name: "打开笔记方式", // i18n-key
        note: "从链接、笔记库、搜索或目录页打开笔记时的去向；有未保存改动、Ctrl+点击或中键始终新开标签页", // i18n-key
        synonyms: "标签页 原地打开 替换 current tab new tab replace in place", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "navigation-scope",
        page: PageId::Navigation,
        group: "navigation-history",
        parent: None,
        name: "前进 / 后退范围", // i18n-key
        note: "决定前进、后退按钮和 Alt+← / → 是在全部打开过的笔记间跳转，还是只在当前笔记内跳转", // i18n-key
        synonyms: "导航范围 导航与滚动 navigation scope scroll history", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "history-buttons",
        page: PageId::Navigation,
        group: "navigation-history",
        parent: None,
        name: "前进 / 后退按钮", // i18n-key
        note: "隐藏后仍可用鼠标侧键或 Alt+← / →", // i18n-key
        synonyms: "",
        implemented: true,
    },
];

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    let opts = match key {
        "open-notes" => vec![
            SelectOption::new("new-tab", t("新标签页")),
            SelectOption::new("current-tab", t("当前标签页")),
        ],
        "navigation-scope" => vec![
            SelectOption::new("all", t("全部笔记")),
            SelectOption::new("current", t("仅当前笔记")),
        ],
        "link-preview-mode" => vec![
            SelectOption::new("hover", t("悬停（克制，默认）")),
            SelectOption::new("ctrl", t("按住 Ctrl 悬停")),
            SelectOption::new("off", t("关")),
        ],
        "preview-mark" => vec![
            SelectOption::new("frame", t("收拢的框")),
            SelectOption::new("underline", t("下划线")),
        ],
        "smooth-scroll" => vec![
            SelectOption::new("off", t("关")),
            SelectOption::new("touchpad", t("仅触控板")),
            SelectOption::new("all", t("触控板、滚轮与滚动条")),
        ],
        "index-excerpt" => vec![
            SelectOption::new("below", t("显示在标题下方")),
            SelectOption::new("hover", t("悬停时显示")),
        ],
        _ => return None,
    };
    let cur_val = match key {
        "open-notes" => (if s.open_in_current_tab { "current-tab" } else { "new-tab" }).to_string(),
        "navigation-scope" => (if s.navigation_current_only { "current" } else { "all" }).to_string(),
        "link-preview-mode" => s.link_preview.as_str().to_string(),
        "preview-mark" => s.preview_mark.as_str().to_string(),
        "smooth-scroll" => s.smooth_scroll.as_str().to_string(),
        "index-excerpt" => s.index_excerpt.as_str().to_string(),
        _ => opts[0].value.to_string(),
    };
    let ix = opts.iter().position(|o| o.value == cur_val).unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "show-breadcrumb" | "show_breadcrumb" => {
            s.show_breadcrumb = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.show_breadcrumb,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "open-notes" | "open_notes" => match v {
            "new-tab" | "current-tab" => s.open_in_current_tab = v == "current-tab",
            _ => return Err(format!("invalid open-notes {value:?}")),
        },
        "navigation-scope" | "navigation_scope" => match v {
            "all" | "current" => s.navigation_current_only = v == "current",
            _ => return Err(format!("invalid navigation-scope {value:?}")),
        },
        "history-buttons" | "history_buttons" => match v {
            "visible" | "true" | "1" | "on" => s.show_history_buttons = true,
            "hidden" | "false" | "0" | "off" => s.show_history_buttons = false,
            "toggle" => s.show_history_buttons = !s.show_history_buttons,
            _ => return Err(format!("invalid history-buttons {value:?}")),
        },
        "link-preview-mode" | "link_preview" => {
            if !LinkPreviewMode::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid link-preview-mode {value:?}"));
            }
            s.link_preview = LinkPreviewMode::from_setting(v);
        }
        "preview-mark" | "preview_mark" => {
            if !PreviewMark::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid preview-mark {value:?}"));
            }
            s.preview_mark = PreviewMark::from_setting(v);
        }
        "smooth-scroll" | "smooth_scroll" => {
            if !SmoothScrollMode::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid smooth-scroll {value:?}"));
            }
            s.smooth_scroll = SmoothScrollMode::from_setting(v);
        }
        "index-excerpt" | "index_excerpt" => {
            if !IndexExcerptMode::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid index-excerpt {value:?}"));
            }
            s.index_excerpt = IndexExcerptMode::from_setting(v);
        }
        "export-toc" | "export_toc" => {
            s.export_toc = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.export_toc,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        _ => return Ok(false),
    }
    Ok(true)
}
