use std::borrow::Cow;

use gpui::prelude::*;
use gpui::{AnyElement, Context, ElementId, div, px};
use marklore_core::font_catalog::{
    CODE_DEFAULT_LABEL, FONT_PACKS, PackStatus, font_pack, megabytes, pack_size,
};
use marklore_core::i18n::{is_en, t, tf};
use marklore_core::system_fonts::{FontClass, SystemFontFamily};

use crate::settings::{
    BODY_SIZE_DEFAULT, BODY_SIZE_MAX, BODY_SIZE_MIN, CodeFont, ColumnWidth, PREVIEW_SIZE_DEFAULT,
    PREVIEW_SIZE_MAX, PREVIEW_SIZE_MIN, ReadingStyle, Settings, TextWeight, Typeface, UiFont,
    normalize_family_name,
};
use crate::shell::Shell;

use super::focus::FocusCollector;
use super::widgets::{ButtonWidth, action_button, px_stepper_widget, select_widget};
use super::{PageId, RowDef, SelectOption, SettingsPanelState};

pub(super) const ROWS: &[RowDef] = &[
    // Prose Typography
    RowDef {
        key: "typeface",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "正文字体", // i18n-key
        note: "",
        synonyms: "阅读排版 reading typography font", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "body-size",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "正文字号", // i18n-key
        note: "",
        synonyms: "字号 缩放 zoom font size", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "text-weight",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "正文浓度", // i18n-key
        note: "",
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "reading-style",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "排版风格", // i18n-key
        note: "只改行高、段距和标题大小；栏宽在下面单独设置", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "column-width",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "正文栏宽", // i18n-key
        note: "",
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "reset-typography",
        page: PageId::Reading,
        group: "reading-prose",
        parent: None,
        name: "默认排版", // i18n-key
        note: "将正文字体、字号、正文浓度、排版风格和正文栏宽恢复为默认", // i18n-key
        synonyms: "",
        implemented: true,
    },
    // Code & Tables
    RowDef {
        key: "code-font",
        page: PageId::Reading,
        group: "reading-code-table",
        parent: None,
        name: "代码字体", // i18n-key
        note: "",
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "table-style",
        page: PageId::Reading,
        group: "reading-code-table",
        parent: None,
        name: "表格风格", // i18n-key
        note: "",
        synonyms: "表格 table tables", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "table-width",
        page: PageId::Reading,
        group: "reading-code-table",
        parent: None,
        name: "表格宽度", // i18n-key
        note: "",
        synonyms: "表格 table tables", // i18n-ignore
        implemented: true,
    },
    // Reading Experience
    RowDef {
        key: "reading-format",
        page: PageId::Reading,
        group: "reading-experience",
        parent: None,
        name: "阅读模式划选格式栏", // i18n-key
        note: "划选文字即可高亮、标色和加粗；Alt+双击跳到源码", // i18n-key
        synonyms: "批注 annotation 标注 阅读模式中的格式栏 highlight format", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "link-preview-mode",
        page: PageId::Reading,
        group: "reading-experience",
        parent: None,
        name: "链接预览", // i18n-key
        note: "指针停留片刻才打开；按着鼠标或刚选过文字时不打开", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "preview-size",
        page: PageId::Reading,
        group: "reading-experience",
        parent: None,
        name: "预览字号", // i18n-key
        note: "",
        synonyms: "预览缩放 preview zoom size", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "preview-mark",
        page: PageId::Reading,
        group: "reading-experience",
        parent: None,
        name: "预览定位标记", // i18n-key
        note: "标出预览打开后要看的词、链接或段落；细线留到卡片关闭", // i18n-key
        synonyms: "预览高亮 命中位置 preview highlight mark", // i18n-ignore
        implemented: true,
    },
    RowDef {
        key: "smooth-scroll",
        page: PageId::Reading,
        group: "reading-experience",
        parent: None,
        name: "平滑滚动", // i18n-key
        note: "速度更均匀，跟手稍慢；系统开启减弱动画时自动关闭", // i18n-key
        synonyms: "导航与滚动 navigation scroll", // i18n-ignore
        implemented: true,
    },
    // Font Downloads
    RowDef {
        key: "font-packs",
        page: PageId::Reading,
        group: "reading-fonts",
        parent: None,
        name: "Marklore 字体", // i18n-key
        note: "按需从 Marklore 的发布页下载，校验后存在数据文件夹；删除即释放磁盘", // i18n-key
        synonyms: "字体下载 font downloads", // i18n-ignore
        implemented: true,
    },
    // Advanced
    RowDef {
        key: "cjk-emphasis",
        page: PageId::Reading,
        group: "reading-advanced",
        parent: None,
        name: "中文旁的粗体与斜体", // i18n-key
        note: "**定义：**其中 这样标点收尾、紧接中文的写法也显示为粗体；其他严格遵循 CommonMark 的软件仍显示星号", // i18n-key
        synonyms: "高级 advanced cjk", // i18n-ignore
        implemented: true,
    },
];

pub(super) fn full_width(key: &str) -> bool {
    key == "font-packs"
}

pub(crate) fn preset_packs(key: &str, value: &str) -> &'static [&'static str] {
    match (key, value) {
        ("typeface", "serif") => &["noto-serif-sc"],
        ("typeface", "serif-literata") => &["literata", "noto-serif-sc"],
        ("typeface", "kai") => &["lxgw-wenkai-screen"],
        ("typeface", "balanced") => &["noto-sans-sc"],
        ("ui-font", "default") => &["noto-sans-sc"],
        ("code-font", "maple") => &["maple-mono-cn"],
        _ => &[],
    }
}

fn pack_name(id: &str) -> &'static str {
    match id {
        "noto-sans-sc" => t("思源黑体"),
        "noto-serif-sc" => t("思源宋体"),
        "lxgw-wenkai-screen" => t("霞鹜文楷"),
        "literata" => "Literata",
        "maple-mono-cn" => "Maple Mono CN",
        _ => t("未知字体"),
    }
}

enum ChoiceDownloadState {
    None,
    Ready,
    Downloading(u8),
    Failed(String),
    Absent(String),
}

fn choice_state(ids: &[&str]) -> ChoiceDownloadState {
    if ids.is_empty() {
        return ChoiceDownloadState::None;
    }
    let states: Vec<PackStatus> = ids.iter().map(|id| crate::fonts::pack_status(id)).collect();
    if states.iter().all(|s| matches!(s, PackStatus::Ready)) {
        return ChoiceDownloadState::Ready;
    }
    if let Some(PackStatus::Downloading { progress }) =
        states.iter().find(|s| matches!(s, PackStatus::Downloading { .. }))
    {
        return ChoiceDownloadState::Downloading(*progress);
    }
    if let Some(PackStatus::Failed { error }) =
        states.iter().find(|s| matches!(s, PackStatus::Failed { .. }))
    {
        return ChoiceDownloadState::Failed(error.clone());
    }
    let bytes: u64 = ids
        .iter()
        .zip(states.iter())
        .filter(|(_, st)| !matches!(st, PackStatus::Ready))
        .filter_map(|(id, _)| font_pack(id).map(pack_size))
        .sum();
    ChoiceDownloadState::Absent(megabytes(bytes))
}

fn preset_option_label(key: &str, value: &str, name: &'static str) -> Cow<'static, str> {
    let ids = preset_packs(key, value);
    match choice_state(ids) {
        ChoiceDownloadState::Downloading(pct) => {
            Cow::Owned(tf!("{name} · 下载中 {pct}%", name => name, pct => pct))
        }
        ChoiceDownloadState::Failed(_) => Cow::Owned(tf!("{name} · 失败，重试", name => name)),
        ChoiceDownloadState::Absent(sz) => {
            Cow::Owned(tf!("{name} · 下载 ({sz})", name => name, sz => sz))
        }
        ChoiceDownloadState::None | ChoiceDownloadState::Ready => Cow::Borrowed(name),
    }
}

pub(super) fn append_system_groups(
    opts: &mut Vec<SelectOption>,
    families: Option<Vec<SystemFontFamily>>,
    code_first: bool,
    current: &str,
) {
    let Some(families) = families else {
        // The font chosen is known by its name before the others are read.
        if let Some(chosen) = current.strip_prefix("family:") {
            opts.push(SelectOption::grouped(
                current.to_string(),
                chosen.to_string(),
                t("系统字体"),
                false,
            ));
        }
        opts.push(SelectOption::grouped(
            "",
            t("正在读取系统字体…"),
            t("系统字体"),
            true,
        ));
        return;
    };
    let mut order: Vec<FontClass> = Vec::new();
    for &cls in &FontClass::ALL {
        if families.iter().any(|f| f.class == cls) {
            order.push(cls);
        }
    }
    if code_first && let Some(ix) = order.iter().position(|&c| c == FontClass::Mono) {
        order.remove(ix);
        order.insert(0, FontClass::Mono);
    }
    for cls in order {
        for f in families.iter().filter(|x| x.class == cls) {
            let label = if !is_en() && !f.zh.is_empty() {
                f.zh.clone()
            } else {
                f.family.clone()
            };
            opts.push(SelectOption::grouped(
                format!("family:{}", f.family),
                label,
                t(cls.label()),
                false,
            ));
        }
    }
    if let Some(missing) = current.strip_prefix("family:")
        && !opts.iter().any(|o| o.value.as_ref() == current)
    {
        opts.push(SelectOption::grouped(
            current.to_string(),
            missing.to_string(),
            t("未找到的字体"),
            false,
        ));
    }
}

pub(super) fn select_options(key: &str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    let (opts, cur_val): (Vec<SelectOption>, String) = match key {
        "typeface" => {
            let cur = if !s.reading_latin.is_empty() {
                format!("family:{}", s.reading_latin)
            } else if s.typeface == Typeface::System {
                format!("family:{}", s.reading_cjk)
            } else {
                s.typeface.as_str().to_string()
            };
            let presets = [
                ("kai", "霞鹜文楷（推荐）"), // i18n-key
                ("serif", "Source Serif + 思源宋体"), // i18n-key
                ("serif-literata", "Literata + 思源宋体"), // i18n-key
                ("balanced", "思源黑体"), // i18n-key
                ("yahei", "微软雅黑（系统）"), // i18n-key
                ("classic", "Arial / 微软雅黑"), // i18n-key
                ("book", "Cambria / 宋体"), // i18n-key
            ];
            let mut opts: Vec<SelectOption> = presets
                .into_iter()
                .map(|(val, name)| {
                    SelectOption::grouped(
                        val,
                        preset_option_label("typeface", val, t(name)),
                        t("Marklore 字体"),
                        false,
                    )
                })
                .collect();
            append_system_groups(&mut opts, crate::fonts::system_families(), false, &cur);
            (opts, cur)
        }
        "ui-font" => {
            let cur = if s.ui_font == UiFont::System {
                format!("family:{}", s.ui_family)
            } else {
                "default".to_string()
            };
            let mut opts = vec![SelectOption::grouped(
                "default",
                preset_option_label("ui-font", "default", t("系统字体 + 思源黑体（默认）")),
                t("Marklore 字体"),
                false,
            )];
            append_system_groups(&mut opts, crate::fonts::system_families(), false, &cur);
            (opts, cur)
        }
        "code-font" => {
            let cur = if s.code_font == CodeFont::System {
                format!("family:{}", s.code_family)
            } else {
                s.code_font.as_str().to_string()
            };
            let presets = [
                ("jetbrains", CODE_DEFAULT_LABEL),
                ("maple", "Maple Mono CN"),
            ];
            let mut opts: Vec<SelectOption> = presets
                .into_iter()
                .map(|(val, name)| {
                    SelectOption::grouped(
                        val,
                        preset_option_label("code-font", val, t(name)),
                        t("Marklore 字体"),
                        false,
                    )
                })
                .collect();
            append_system_groups(&mut opts, crate::fonts::system_families(), true, &cur);
            (opts, cur)
        }
        "text-weight" => (
            vec![
                SelectOption::new("auto", t("自动（按屏幕）")),
                SelectOption::new("300", t("细 300")),
                SelectOption::new("350", t("较细 350")),
                SelectOption::new("400", t("标准 400")),
                SelectOption::new("450", t("适中 450")),
                SelectOption::new("500", t("较浓 500")),
                SelectOption::new("550", t("浓 550")),
            ],
            s.weight.as_setting(),
        ),
        "reading-style" => (
            vec![
                SelectOption::new("relaxed", t("舒展")),
                SelectOption::new("standard", t("标准（默认）")),
                SelectOption::new("compact", t("紧凑")),
            ],
            s.reading_style.as_str().to_string(),
        ),
        "column-width" => (
            vec![
                SelectOption::new("window", t("随窗口")),
                SelectOption::new("measure", t("按字数")),
                SelectOption::new("fixed", t("固定（默认）")),
            ],
            s.column_width.as_str().to_string(),
        ),
        _ => return None,
    };
    let ix = opts
        .iter()
        .position(|o| !o.disabled && o.value.as_ref() == cur_val)
        .unwrap_or(0);
    Some((opts, ix))
}

pub(super) fn apply_setting_kv(s: &mut Settings, key: &str, v: &str, value: &str) -> Result<bool, String> {
    match key {
        "typeface" => {
            if let Some(fam) = v.strip_prefix("family:") {
                let norm = normalize_family_name(fam);
                if norm.is_empty() {
                    return Err(format!("invalid typeface family {value:?}"));
                }
                let chinese = crate::fonts::system_families()
                    .and_then(|list| list.into_iter().find(|f| f.family.eq_ignore_ascii_case(&norm)))
                    .is_some_and(|f| f.chinese)
                    // Chosen again before the fonts are read: it stays what it was.
                    || (s.typeface == Typeface::System && s.reading_latin.is_empty() && s.reading_cjk == norm);
                if chinese {
                    s.typeface = Typeface::System;
                    s.reading_cjk = norm;
                    s.reading_latin.clear();
                } else {
                    s.reading_latin = norm;
                }
            } else {
                if !Typeface::ALL.iter().any(|t| t.as_str() == v) {
                    return Err(format!("invalid typeface {value:?}"));
                }
                s.typeface = Typeface::from_setting(v);
                s.reading_cjk.clear();
                s.reading_latin.clear();
            }
        }
        "reading-cjk" | "reading_cjk" => {
            let norm = normalize_family_name(v);
            if norm.is_empty() {
                s.reading_cjk.clear();
                if s.typeface == Typeface::System {
                    s.typeface = Typeface::Yahei;
                }
            } else {
                s.typeface = Typeface::System;
                s.reading_cjk = norm;
                s.reading_latin.clear();
            }
        }
        "reading-latin" | "reading_latin" => {
            s.reading_latin = normalize_family_name(v);
        }
        "ui-font" | "ui_font" => {
            if let Some(fam) = v.strip_prefix("family:") {
                let norm = normalize_family_name(fam);
                if norm.is_empty() {
                    return Err(format!("invalid ui-font family {value:?}"));
                }
                s.ui_font = UiFont::System;
                s.ui_family = norm;
            } else if v == "default" {
                s.ui_font = UiFont::Default;
                s.ui_family.clear();
            } else {
                return Err(format!("invalid ui-font {value:?}"));
            }
        }
        "ui-family" | "ui_family" => {
            let norm = normalize_family_name(v);
            if norm.is_empty() {
                s.ui_font = UiFont::Default;
                s.ui_family.clear();
            } else {
                s.ui_font = UiFont::System;
                s.ui_family = norm;
            }
        }
        "code-font" | "code_font" => {
            if let Some(fam) = v.strip_prefix("family:") {
                let norm = normalize_family_name(fam);
                if norm.is_empty() {
                    return Err(format!("invalid code-font family {value:?}"));
                }
                s.code_font = CodeFont::System;
                s.code_family = norm;
            } else if matches!(v, "jetbrains" | "maple") {
                s.code_font = CodeFont::from_setting(v);
                s.code_family.clear();
            } else {
                return Err(format!("invalid code-font {value:?}"));
            }
        }
        "code-family" | "code_family" => {
            let norm = normalize_family_name(v);
            if norm.is_empty() {
                s.code_font = CodeFont::JetBrains;
                s.code_family.clear();
            } else {
                s.code_font = CodeFont::System;
                s.code_family = norm;
            }
        }
        "body-size" | "body_size" => {
            s.body_size = super::parse_px_stepper(
                s.body_size, v, value, key, BODY_SIZE_MIN, BODY_SIZE_MAX, BODY_SIZE_DEFAULT,
            )?;
        }
        "preview-size" | "preview_size" => {
            s.preview_size = super::parse_px_stepper(
                s.preview_size, v, value, key, PREVIEW_SIZE_MIN, PREVIEW_SIZE_MAX, PREVIEW_SIZE_DEFAULT,
            )?;
        }
        "text-weight" | "weight" => {
            if v != "auto" && !TextWeight::STEPS.iter().any(|n| n.to_string() == v) && v != "600" {
                return Err(format!("invalid weight {value:?}"));
            }
            s.weight = TextWeight::from_setting(v);
        }
        "reading-style" | "reading_style" => {
            if !ReadingStyle::ALL.iter().any(|r| r.as_str() == v) {
                return Err(format!("invalid reading-style {value:?}"));
            }
            s.reading_style = ReadingStyle::from_setting(v);
        }
        "column-width" | "column_width" => {
            if !ColumnWidth::ALL.iter().any(|c| c.as_str() == v) {
                return Err(format!("invalid column-width {value:?}"));
            }
            s.column_width = ColumnWidth::from_setting(v);
        }
        "reset-typography" => {
            s.reset_typography();
        }
        "cjk-emphasis" | "cjk_emphasis" => {
            s.cjk_emphasis = match v {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                "toggle" => !s.cjk_emphasis,
                _ => return Err(format!("invalid bool {value:?}")),
            };
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn render_font_state_line(
    key: &'static str,
    choice_value: &str,
    reading_latin: &str,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> Option<AnyElement> {
    let p = crate::theme::palette();
    let xs = crate::shell_style::ui_scale().xs;
    let ids = preset_packs(key, choice_value);
    let state = choice_state(ids);
    let mut lines: Vec<AnyElement> = Vec::new();

    match state {
        ChoiceDownloadState::Downloading(pct) => {
            let owned_ids: Vec<&'static str> = ids.to_vec();
            lines.push(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(crate::shell_style::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .font_features(crate::shell_style::tabular_nums())
                            .text_color(p.muted)
                            .child(tf!("下载中 {pct}%", pct => pct)),
                    )
                    .child(action_button(
                        (ElementId::from("font-state-cancel"), key),
                        format!("font-state-cancel-{key}"),
                        Some(key),
                        t("取消"),
                        80.0,
                        false,
                        focus,
                        move |shell, _, cx| {
                            for id in &owned_ids {
                                shell.fonts_store().cancel_download(id, cx);
                            }
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        ChoiceDownloadState::Absent(sz) => {
            let owned_ids: Vec<&'static str> = ids.to_vec();
            lines.push(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(crate::shell_style::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .text_color(p.muted)
                            .child(t("未下载，暂用系统字体")),
                    )
                    .child(action_button(
                        (ElementId::from("font-state-dl"), key),
                        format!("font-state-dl-{key}"),
                        Some(key),
                        tf!("下载 ({sz})", sz => sz),
                        ButtonWidth::Min(112.0),
                        false,
                        focus,
                        move |shell, window, cx| {
                            for id in &owned_ids {
                                shell.fonts_store().start_download(id, window, cx);
                            }
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        ChoiceDownloadState::Failed(err) => {
            let owned_ids: Vec<&'static str> = ids.to_vec();
            lines.push(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(crate::shell_style::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .text_color(p.danger)
                            .child(if err.is_empty() { t("下载失败").to_string() } else { err }),
                    )
                    .child(action_button(
                        (ElementId::from("font-state-retry"), key),
                        format!("font-state-retry-{key}"),
                        Some(key),
                        t("重试"),
                        80.0,
                        false,
                        focus,
                        move |shell, window, cx| {
                            for id in &owned_ids {
                                shell.fonts_store().start_download(id, window, cx);
                            }
                        },
                        cx,
                    ))
                    .into_any_element(),
            );
        }
        ChoiceDownloadState::None | ChoiceDownloadState::Ready => {}
    }

    if key == "typeface" && !reading_latin.is_empty() {
        lines.push(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(crate::shell_style::space::S2))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .text_color(p.muted)
                        .child(tf!("西文用 {reading_latin}", reading_latin => reading_latin)),
                )
                .child(action_button(
                    ElementId::from("font-unpair"),
                    "font-unpair",
                    Some(key),
                    t("取消西文搭配"),
                    112.0,
                    false,
                    focus,
                    |shell, window, cx| {
                        let mut next = crate::settings::current();
                        next.reading_latin.clear();
                        shell.apply_settings(next, window, cx);
                    },
                    cx,
                ))
                .into_any_element(),
        );
    }

    if lines.is_empty() {
        None
    } else {
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(crate::shell_style::space::S1))
                .children(lines)
                .into_any_element(),
        )
    }
}

fn render_font_select_control(
    key: &'static str,
    choice_value: &str,
    reading_latin: &str,
    panel: &SettingsPanelState,
    s: &Settings,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let sel = select_widget(key, false, panel, s, focus, cx);
    let Some(state_el) = render_font_state_line(key, choice_value, reading_latin, focus, cx) else {
        return sel;
    };
    div()
        .w(px(crate::shell_style::layout::SETTINGS_CONTROL_W))
        .max_w_full()
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S1))
        .child(sel)
        .child(state_el)
        .into_any_element()
}

fn render_font_packs(focus: &mut FocusCollector, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    let xs = crate::shell_style::ui_scale().xs;
    let mut list = div()
        .w_full()
        .pt(px(crate::shell_style::space::S1))
        .pb(px(crate::shell_style::space::S2))
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S1));

    for pack in FONT_PACKS {
        let id = pack.id;
        let size = megabytes(pack_size(pack));
        let status = crate::fonts::pack_status(id);
        let (state_text, is_err, btn_label, action_kind) = match status {
            PackStatus::Ready => (tf!("已下载 · {size}", size => size), false, t("删除"), "remove"),
            PackStatus::Downloading { progress } => {
                (tf!("下载中 {progress}%", progress => progress), false, t("取消"), "cancel")
            }
            PackStatus::Failed { error } => (
                if error.is_empty() { t("下载失败").to_string() } else { error },
                true,
                t("重试"),
                "download",
            ),
            PackStatus::Absent => (size, false, t("下载"), "download"),
        };

        list = list.child(
            div()
                .w_full()
                .min_h(px(crate::shell_style::ui_scale().row_h))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(crate::shell_style::space::S3))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .text_color(p.ink)
                        .child(pack_name(id)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(crate::shell_style::space::S2))
                        .child(
                            div()
                                .max_w(px(224.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(xs.size))
                                .line_height(px(xs.line_height))
                                .font_features(crate::shell_style::tabular_nums())
                                .text_color(if is_err { p.danger } else { p.muted })
                                .child(state_text),
                        )
                        .child(action_button(
                            (ElementId::from("font-pack-btn"), id),
                            format!("font-pack-{id}"),
                            Some("font-packs"),
                            btn_label,
                            ButtonWidth::Min(80.0),
                            false,
                            focus,
                            move |shell, window, cx| match action_kind {
                                "remove" => shell.fonts_store().remove_pack(id, window, cx),
                                "cancel" => shell.fonts_store().cancel_download(id, cx),
                                _ => shell.fonts_store().start_download(id, window, cx),
                            },
                            cx,
                        )),
                ),
        );
    }

    list.into_any_element()
}

pub(super) fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    match row.key {
        "body-size" => px_stepper_widget(
            "body-size", s.body_size, BODY_SIZE_MIN, BODY_SIZE_MAX, BODY_SIZE_DEFAULT, focus, cx,
        ),
        "preview-size" => px_stepper_widget(
            "preview-size", s.preview_size, PREVIEW_SIZE_MIN, PREVIEW_SIZE_MAX, PREVIEW_SIZE_DEFAULT, focus, cx,
        ),
        "typeface" => render_font_select_control("typeface", s.typeface.as_str(), &s.reading_latin, panel, s, focus, cx),
        "ui-font" => render_font_select_control("ui-font", s.ui_font.as_str(), "", panel, s, focus, cx),
        "code-font" => render_font_select_control("code-font", s.code_font.as_str(), "", panel, s, focus, cx),
        "font-packs" => render_font_packs(focus, cx),
        "reset-typography" => action_button(
            (ElementId::from("settings-btn"), "reset-typography"),
            "reset-typography",
            Some("reset-typography"),
            t("恢复默认排版"),
            crate::shell_style::layout::SETTINGS_CONTROL_W,
            false,
            focus,
            |shell, window, cx| {
                let mut next = crate::settings::current();
                next.reset_typography();
                shell.apply_settings(next, window, cx);
                if let Some(panel) = &shell.settings_panel {
                    panel.show_text(cx);
                }
            },
            cx,
        ),
        _ => select_widget(row.key, !row.implemented, panel, s, focus, cx),
    }
}

pub(super) fn extra_notes(key: &str) -> &'static [&'static str] {
    if key == "text-weight" {
        &[
            "系统字体非可变字体，细微浓度不明显", // i18n-key
            "宋体笔画较细，中文比所选浓度重 100，与西文一致", // i18n-key
        ]
    } else {
        &[]
    }
}

pub(super) fn dynamic_note(row: &RowDef, s: &Settings) -> &'static str {
    if row.key == "text-weight" {
        if s.typeface.is_static_stack_live(crate::fonts::is_ready("noto-sans-sc")) {
            return "系统字体非可变字体，细微浓度不明显"; // i18n-key
        }
        if s.typeface.is_serif_pairing() {
            return "宋体笔画较细，中文比所选浓度重 100，与西文一致"; // i18n-key
        }
    }
    row.note
}
