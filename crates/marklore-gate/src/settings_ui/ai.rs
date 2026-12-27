//! Settings → AI 助手 (Electron `src/ai-settings.js`): which library folders an
//! AI may read through Marklore's MCP server, and the assistants it is added
//! to. Claude Code and Codex are connected with one button (the app writes
//! their settings: `marklore_ai::connect`), and each says whether it is
//! connected to this copy and how many of its sessions use it now; any other
//! assistant takes the server's setup as JSON. Live connection details live in
//! each row's info tooltip (DESIGN.md §11). The data side is `crate::ai_settings`.

use gpui::prelude::*;
use gpui::{AnyElement, ClipboardItem, Context, ElementId, div, px};
use marklore_ai::connect::Kind;
use marklore_core::excluded::excluded_key;
use marklore_core::i18n::{t, tf};
use std::borrow::Cow;

use crate::ai_settings::{self, ConnectionButtons, plain};
use crate::settings::Settings;
use crate::shell::Shell;

use super::focus::{FocusCollector, FocusTarget};
use super::widgets::{action_button, info_icon_button, inline_warning, switch_control};
use super::{PageId, RowDef, SettingsPanelState};

pub(super) const CLAUDE_INFO_KEY: &str = "ai-connect-claude";
pub(super) const CODEX_INFO_KEY: &str = "ai-connect-codex";
/// The assistants' info icons, then one per library folder (its path), for
/// the first 16 folders.
pub(super) const EXTRA_INFO_KEYS: &[&str] = &[
    CLAUDE_INFO_KEY, CODEX_INFO_KEY,
    "ai-library-info-0", "ai-library-info-1", "ai-library-info-2", "ai-library-info-3",
    "ai-library-info-4", "ai-library-info-5", "ai-library-info-6", "ai-library-info-7",
    "ai-library-info-8", "ai-library-info-9", "ai-library-info-10", "ai-library-info-11",
    "ai-library-info-12", "ai-library-info-13", "ai-library-info-14", "ai-library-info-15",
];
const LIBRARY_INFO_KEYS: &[&str] = EXTRA_INFO_KEYS.split_at(2).1;

fn info_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => CLAUDE_INFO_KEY,
        Kind::Codex => CODEX_INFO_KEY,
    }
}

pub(super) const ROWS: &[RowDef] = &[
    RowDef {
        key: "ai-libraries",
        page: PageId::Ai,
        group: "ai-scope",
        parent: None,
        name: "AI 可以读取的笔记库", // i18n-key
        note: "AI 助手通过 MCP 读取开启的笔记库并提出修改；修改需在 Marklore 中预览并接受才会写入。同时受“导航与文件 → 不参与搜索的文件夹”过滤", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "ai-connect",
        page: PageId::Ai,
        group: "ai-connect",
        parent: None,
        name: "连接 AI 助手", // i18n-key
        note: "连接后，AI 助手新开的会话就能读取上方开启的笔记库、提出修改并收到你的标记", // i18n-key
        synonyms: "",
        implemented: true,
    },
    RowDef {
        key: "ai-copy-json",
        page: PageId::Ai,
        group: "ai-connect",
        parent: None,
        name: "其他 AI 助手", // i18n-key
        note: "复制 MCP 服务器的 JSON 配置，按对应 AI 助手的说明添加", // i18n-key
        synonyms: "",
        implemented: true,
    },
];

/// On the assistants row, the assistant whose label or live details (its info
/// tooltip) contain `q` (lower case): search lists the row and opens that tooltip.
pub(super) fn assistant_hit(row_key: &str, q: &str) -> Option<&'static str> {
    if row_key != "ai-connect" {
        return None;
    }
    Kind::ALL.into_iter().find_map(|kind| {
        let key = info_key(kind);
        (kind.name().to_lowercase().contains(q) || info_note(key, "").to_lowercase().contains(q)).then_some(key)
    })
}

/// Rows whose control is a list under the label, across the page.
pub(super) fn full_width(key: &str) -> bool {
    matches!(key, "ai-libraries" | "ai-connect")
}

pub(super) fn server_line(setup: &marklore_ai::connect::Setup) -> String {
    if setup.args.is_empty() {
        tf!("服务器：{command}", command => setup.command)
    } else {
        tf!("服务器：{command} {args}", command => setup.command, args => setup.args.join(" "))
    }
}

pub(super) fn info_note(key: &str, note: &'static str) -> Cow<'static, str> {
    match key {
        "ai-copy-json" => match ai_settings::setup() {
            Some(setup) => format!("{note}\n{}", server_line(&setup)).into(),
            None => note.into(),
        },
        CLAUDE_INFO_KEY | CODEX_INFO_KEY => {
            let kind = if key == CLAUDE_INFO_KEY { Kind::Claude } else { Kind::Codex };
            let snapshot = ai_settings::snapshot();
            match snapshot.connections.iter().find(|c| c.status.kind == kind) {
                Some(c) => ai_settings::tooltip_text(c).into(),
                None => t("找不到 AI 助手的设置位置").into(),
            }
        }
        _ => match LIBRARY_INFO_KEYS.iter().position(|k| *k == key) {
            Some(ix) => ai_settings::known_roots().get(ix).map(|root| plain(root).into()).unwrap_or_default(),
            None => note.into(),
        },
    }
}

pub(super) fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    match row.key {
        "ai-libraries" => libraries(s, panel, focus, cx),
        "ai-connect" => connections(panel, narrow, focus, cx),
        _ => action_button(
            (ElementId::from("settings-btn"), "ai-copy-json"),
            "ai-copy-json",
            Some("ai-copy-json"),
            t("复制配置"),
            crate::shell_style::layout::SETTINGS_CONTROL_W,
            ai_settings::setup().is_none(),
            focus,
            |shell, _, cx| {
                let Some(setup) = ai_settings::setup() else { return };
                let text = setup.json();
                #[cfg(feature = "shot")]
                let copied = crate::editor::write_test_clipboard_item(ClipboardItem::new_string(text.clone()));
                #[cfg(not(feature = "shot"))]
                let copied = false;
                if !copied {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                shell.show_toast(t("已复制 MCP 配置（JSON）"), false, cx);
            },
            cx,
        ),
    }
}

fn quiet(text: impl Into<gpui::SharedString>) -> AnyElement {
    let p = crate::theme::palette();
    let xs = crate::shell_style::ui_scale().xs;
    div()
        .w_full()
        .text_size(px(xs.size))
        .line_height(px(xs.line_height))
        .text_color(p.muted)
        .child(text.into())
        .into_any_element()
}

/// One row per library folder: its name, an info icon with its path (two
/// folders may share a name), and a switch; below them a warning while what
/// was turned off can still be read.
fn libraries(
    s: &Settings,
    panel: &SettingsPanelState,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    let roots = ai_settings::known_roots();
    let warning = ai_settings::withdrawal_warning();
    if roots.is_empty() {
        return div()
            .w_full()
            .child(quiet(t("尚未添加笔记库")))
            .when_some(warning, |d, msg| d.child(inline_warning(msg)))
            .into_any_element();
    }
    let chosen: Vec<String> = s.ai_libraries.iter().map(|p| excluded_key(p)).collect();
    let mut list = div()
        .w_full()
        .pt(px(crate::shell_style::space::S1))
        .pb(px(crate::shell_style::space::S2))
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S1));
    for (ix, root) in roots.into_iter().enumerate() {
        let path = plain(&root);
        let key = excluded_key(&path);
        let on = chosen.contains(&key);
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let toggled = path.clone();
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
                        .flex()
                        .items_center()
                        .gap(px(crate::shell_style::space::S1))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(md.size))
                                .line_height(px(md.line_height))
                                .text_color(p.ink)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(name),
                        )
                        .when_some(LIBRARY_INFO_KEYS.get(ix), |d, key| {
                            d.child(info_icon_button(*key, Some("ai-libraries"), panel, focus, cx))
                        }),
                )
                .child(switch_control(
                    ("ai-library", ix).into(),
                    ("ai-library-transition", ix).into(),
                    on,
                    false,
                    FocusTarget::AiLibrarySwitch(ix),
                    Some("ai-libraries"),
                    focus,
                    move |shell, window, cx| {
                        let mut next = crate::settings::current();
                        let key = excluded_key(&toggled);
                        if next.ai_libraries.iter().any(|p| excluded_key(p) == key) {
                            next.ai_libraries.retain(|p| excluded_key(p) != key);
                        } else {
                            next.ai_libraries.push(toggled.clone());
                        }
                        shell.apply_settings(next, window, cx);
                    },
                    cx,
                )),
        );
    }
    list.when_some(warning, |d, msg| d.child(inline_warning(msg))).into_any_element()
}

/// One row per assistant: label + info icon (+ inline warning when needed),
/// and its action button(s) filling the `224 px` control column.
fn connections(
    panel: &SettingsPanelState,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    let snapshot = ai_settings::snapshot();
    if snapshot.connections.is_empty() {
        return quiet(t("找不到 AI 助手的设置位置"));
    }
    let width = crate::shell_style::layout::SETTINGS_CONTROL_W;
    let gap = crate::shell_style::space::S2;
    let mut list = div()
        .w_full()
        .pt(px(crate::shell_style::space::S1))
        .pb(px(crate::shell_style::space::S2))
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S2));
    for (ix, c) in snapshot.connections.iter().enumerate() {
        let kind = c.status.kind;
        let warning = ai_settings::warning_text(c);
        let press = |connect: bool| {
            move |shell: &mut Shell, _: &mut gpui::Window, cx: &mut Context<Shell>| {
                match ai_settings::change(kind, connect) {
                    Ok(message) => shell.show_toast(message, false, cx),
                    Err(error) => shell.show_toast(error, false, cx),
                }
                cx.notify();
            }
        };
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(crate::shell_style::space::S1))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(crate::shell_style::space::S1))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(md.size))
                            .line_height(px(md.line_height))
                            .text_color(p.ink)
                            .child(kind.name()),
                    )
                    .child(info_icon_button(info_key(kind), Some("ai-connect"), panel, focus, cx)),
            )
            .when_some(warning, |d, msg| d.child(inline_warning(msg)));
        let actions = match ai_settings::button_layout(c) {
            ConnectionButtons::Single { label, connect } => div()
                .w(px(width))
                .max_w_full()
                .flex_none()
                .child(action_button(
                    ("ai-connection-btn", ix * 4),
                    format!("ai-conn-{ix}-single"),
                    Some("ai-connect"),
                    label,
                    width,
                    connect.is_none(),
                    focus,
                    press(connect.unwrap_or(false)),
                    cx,
                )),
            ConnectionButtons::Pair {
                primary_label,
                secondary_label,
            } => {
                // Two buttons share the column equally (DESIGN.md §11): 108 + 8 + 108 px.
                let half = (width - gap) / 2.0;
                div()
                    .w(px(width))
                    .max_w_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(gap))
                    .child(action_button(
                        ("ai-connection-btn", ix * 4 + 1),
                        format!("ai-conn-{ix}-primary"),
                        Some("ai-connect"),
                        primary_label,
                        half,
                        false,
                        focus,
                        press(true),
                        cx,
                    ))
                    .child(action_button(
                        ("ai-connection-btn", ix * 4 + 2),
                        format!("ai-conn-{ix}-secondary"),
                        Some("ai-connect"),
                        secondary_label,
                        half,
                        false,
                        focus,
                        press(false),
                        cx,
                    ))
            }
        };
        let row = div().w_full().flex();
        let row = if narrow {
            row.flex_col()
                .items_start()
                .gap(px(crate::shell_style::space::S1))
                .child(div().w_full().flex().items_center().child(left))
                .child(actions)
        } else {
            row.items_center()
                .justify_between()
                .gap(px(crate::shell_style::space::S3))
                .child(left)
                .child(actions)
        };
        list = list.child(row);
    }
    list.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::server_line;
    use marklore_ai::connect::Setup;

    #[test]
    fn server_line_omits_trailing_space_without_args() {
        let no_args = Setup {
            command: r"C:\Apps\Marklore\marklore-mcp.exe".into(),
            args: Vec::new(),
            env: Vec::new(),
        };
        assert_eq!(server_line(&no_args), r"服务器：C:\Apps\Marklore\marklore-mcp.exe");

        let with_args = Setup {
            command: r"C:\Apps\Marklore\marklore-gate.exe".into(),
            args: vec!["--mcp".into()],
            env: Vec::new(),
        };
        assert_eq!(
            server_line(&with_args),
            r"服务器：C:\Apps\Marklore\marklore-gate.exe --mcp"
        );
    }
}
