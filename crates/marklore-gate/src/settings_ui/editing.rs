use gpui::prelude::*;
use gpui::{AnyElement, Context, div, px};
use marklore_core::i18n::t;
use crate::settings::Settings;
use crate::shell::Shell;

use super::focus::{FocusCollector, FocusTarget};
use super::{PageId, RowDef, SelectOption, SettingsPanelState};
use super::widgets::select_widget;

pub(super) const ROWS: &[RowDef] = &[
    // Prose Editing
    RowDef {
        key: "rich-edit",
        page: PageId::Editing,
        group: "editing-prose",
        parent: None,
        name: "在渲染后的正文里编辑", // i18n-key
        note: "编辑模式里直接在排好版的笔记上打字；公式、表格和链接都就地编辑", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "literal-typing",
        page: PageId::Editing,
        group: "editing-prose",
        parent: Some("rich-edit"),
        name: "字面输入（自动转义）", // i18n-key
        note: "打出的 Markdown 符号按原样显示，写入文件时自动加反斜杠；关闭时像 Typora，打完 **粗体** 就变粗", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "formula-edit",
        page: PageId::Editing,
        group: "editing-prose",
        parent: Some("rich-edit"),
        name: "公式编辑方式", // i18n-key
        note: "弹框编辑保持正文排版不变并实时预览；就地编辑直接在正文里展开公式源码", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "edit-split",
        page: PageId::Editing,
        group: "editing-prose",
        parent: Some("rich-edit"),
        name: "编辑模式显示源码栏", // i18n-key
        note: "在正文旁同时显示 Markdown 源码，两边同步", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "show-source-button",
        page: PageId::Editing,
        group: "editing-prose",
        parent: None,
        name: "顶栏显示「源码」按钮", // i18n-key
        note: "隐藏后仍可用 Ctrl+3 切换到源码模式", // i18n-key
        synonyms: "",
        implemented: true,
    },
    // Note Properties
    RowDef {
        key: "new-note-properties",
        page: PageId::Editing,
        group: "editing-properties",
        parent: None,
        name: "新笔记自带属性", // i18n-key
        note: "在 Marklore 里新建的笔记按下面的模板写好属性", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "property-template",
        page: PageId::Editing,
        group: "editing-properties",
        parent: None,
        name: "默认属性", // i18n-key
        note: "每行一项“名称: 值”；{title} 为文件名，{date}、{time}、{datetime} 为当时的日期和时间。右键笔记“添加默认属性”也用它，已有的属性不变", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "stamp-modified",
        page: PageId::Editing,
        group: "editing-properties",
        parent: None,
        name: "保存时更新修改时间", // i18n-key
        note: "只改笔记已有的 modified 或 updated，沿用它原来的写法；不添加", // i18n-key
        synonyms: "",
        implemented: true,
    },
];

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    let opts = match key {
        "formula-edit" => vec![
            SelectOption::new("popover", t("弹框编辑（默认）")),
            SelectOption::new("display-popover", t("仅块级弹框（行内就地）")),
            SelectOption::new("inline", t("就地编辑")),
        ],
        _ => return None,
    };
    let cur_val = match key {
        "formula-edit" => s.formula_edit.as_str().to_string(),
        _ => opts[0].value.to_string(),
    };
    let ix = opts.iter().position(|o| o.value == cur_val).unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "rich-edit" | "rich_edit" => {
            s.rich_edit = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.rich_edit,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "edit-split" | "edit_split" => {
            s.edit_split = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.edit_split,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "show-source-button" | "show_source_button" => {
            s.show_source_button = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.show_source_button,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "literal-typing" => {
            let on = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => s.type_markdown,
                _ => return Err(format!("invalid bool {value:?}")),
            };
            s.type_markdown = !on;
        }
        "type_markdown" => {
            s.type_markdown = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.type_markdown,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "formula-edit" | "formula_edit" => {
            if !crate::settings::FormulaEditMode::ALL.iter().any(|m| m.as_str() == v) {
                return Err(format!("invalid formula-edit {value:?}"));
            }
            s.formula_edit = crate::settings::FormulaEditMode::from_setting(v);
        }
        "reading-format" | "reading_format" => {
            s.reading_format = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.reading_format,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "new-note-properties" | "new_note_properties" => {
            s.new_note_properties = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.new_note_properties,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        "property-template" | "property_template" => {
            s.property_template = crate::settings::decode_property_template(v);
        }
        "stamp-modified" | "stamp_modified" => {
            s.stamp_modified = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.stamp_modified,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        _ => return Ok(false),
    }
    Ok(true)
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
        "property-template" => match &panel.template_input {
            Some(inp) => {
                focus.register(FocusTarget::TemplateInput, Some("property-template"), None);
                inp.clone().into_any_element()
            }
            None => div().into_any_element(),
        },
        _ => select_widget(row.key, disabled, panel, s, focus, cx),
    }
}

pub(super) fn render_template_preview(s: &Settings, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let preview = s
        .property_template
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(t("空"))
        .to_string();
    let xs = crate::shell_style::typography::CHROME_XS;
    div()
        .max_w(px(crate::shell_style::layout::SETTINGS_CONTROL_W))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .font(crate::shell_style::mono_font(cx))
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .text_color(p.muted)
        .child(preview)
        .into_any_element()
}
