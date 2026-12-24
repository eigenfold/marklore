//! The list of keyboard shortcuts. Every entry names the registration it
//! stands for, so the shown keys follow the platform's real bindings.

use std::collections::HashMap;
use std::sync::LazyLock;

use gpui::prelude::*;
use gpui::{AnyElement, SharedString, div, px};
use crate::keys::KeyOs;

use super::{PageId, RowDef};

/// One line of the list: its keys as registered (`KeyBinding::new` spec and
/// action name), alternatives or the parts of the name in order. An empty
/// action is a key its view handles itself.
pub(crate) struct Shortcut {
    pub(crate) key: &'static str,
    group: &'static str,
    name: &'static str,
    pub(crate) keys: &'static [(&'static str, &'static str)],
}

const fn sc(
    key: &'static str,
    group: &'static str,
    name: &'static str,
    keys: &'static [(&'static str, &'static str)],
) -> Shortcut {
    Shortcut { key, group, name, keys }
}

const COMMON: &str = "shortcuts-common";
const VIEW: &str = "shortcuts-view";
const FIND: &str = "shortcuts-find";
const EDIT: &str = "shortcuts-edit";
const FORMAT: &str = "shortcuts-format";
const CARET: &str = "shortcuts-caret";
const LIBRARY: &str = "shortcuts-library";
const PREVIEW: &str = "shortcuts-preview";
const REVIEW: &str = "shortcuts-review";

pub(crate) const SHORTCUTS: &[Shortcut] = &[
    sc("keys-new-note", COMMON, "新建笔记", &[("ctrl-n", "app_shell::NewNote")]), // i18n-key
    sc("keys-open-file", COMMON, "打开文件", &[("ctrl-o", "app_shell::OpenFile")]), // i18n-key
    sc("keys-open-folder", COMMON, "打开文件夹", &[("ctrl-shift-o", "app_shell::OpenFolder")]), // i18n-key
    sc("keys-save", COMMON, "保存", &[("ctrl-s", "gate::Save")]), // i18n-key
    sc("keys-save-as", COMMON, "另存为…", &[("ctrl-shift-s", "app_shell::SaveAs")]), // i18n-key
    sc("keys-refresh", COMMON, "检查外部修改", &[("ctrl-r", "app_shell::RefreshDisk")]), // i18n-key
    sc("keys-settings", COMMON, "设置", &[("ctrl-,", "library_shell::OpenSettings")]), // i18n-key
    sc("keys-context-menu", COMMON, "打开右键菜单", &[("shift-f10", "ctx_menu::OpenContextMenu")]), // i18n-key
    sc("keys-full-screen", COMMON, "切换全屏", &[("f11", "window_chrome::ToggleFullScreen")]), // i18n-key

    sc("keys-new-tab", VIEW, "新建标签页", &[("ctrl-t", "app_shell::NewTab")]), // i18n-key
    sc("keys-close-tab", VIEW, "关闭标签页", &[("ctrl-w", "library_shell::CloseTab")]), // i18n-key
    sc("keys-switch-tab", VIEW, "下一个 / 上一个标签页", &[ // i18n-key
        ("ctrl-tab", "library_shell::NextTab"),
        ("ctrl-shift-tab", "library_shell::PreviousTab"),
    ]),
    sc("keys-move-tab", VIEW, "左移 / 右移选中的标签页", &[ // i18n-key
        ("ctrl-shift-left", "tab_bar::MoveTabLeft"),
        ("ctrl-shift-right", "tab_bar::MoveTabRight"),
    ]),
    sc("keys-history", VIEW, "后退 / 前进", &[ // i18n-key
        ("alt-left", "nav_history::NavBack"),
        ("alt-right", "nav_history::NavForward"),
    ]),
    sc("keys-read-mode", VIEW, "阅读模式", &[("ctrl-1", "modes::ReadMode")]), // i18n-key
    sc("keys-edit-mode", VIEW, "编辑模式", &[("ctrl-2", "modes::EditMode")]), // i18n-key
    sc("keys-source-mode", VIEW, "源码模式", &[("ctrl-3", "modes::SourceMode")]), // i18n-key
    sc("keys-fold", VIEW, "折叠 / 展开一层章节", &[ // i18n-key
        ("alt-shift-[", "modes::FoldLevel"),
        ("alt-shift-]", "modes::UnfoldLevel"),
    ]),
    sc("keys-zoom", VIEW, "放大 / 缩小", &[("ctrl-=", "gate::ZoomIn"), ("ctrl--", "gate::ZoomOut")]), // i18n-key
    sc("keys-zoom-reset", VIEW, "重置缩放", &[("ctrl-0", "gate::ZoomReset")]), // i18n-key

    sc("keys-find", FIND, "在笔记中查找", &[("ctrl-f", "gate::OpenFind")]), // i18n-key
    sc("keys-find-step", FIND, "下一处 / 上一处匹配", &[("f3", "gate::FindNext"), ("shift-f3", "gate::FindPrev")]), // i18n-key
    sc("keys-replace", FIND, "替换", &[("ctrl-h", "find_input::OpenReplace")]), // i18n-key
    sc("keys-replace-all", FIND, "全部替换", &[("ctrl-alt-enter", "find_input::ReplaceAll")]), // i18n-key
    sc("keys-search-library", FIND, "搜索全部笔记", &[("ctrl-shift-f", "library_search::SearchLibrary")]), // i18n-key
    sc("keys-search-peek", FIND, "预览搜索结果", &[ // i18n-key
        ("space", "library_search::ResultPeek"),
        ("ctrl-p", "library_search::ResultPeek"),
    ]),

    sc("keys-undo", EDIT, "撤销", &[("ctrl-z", "gate::Undo")]), // i18n-key
    sc("keys-redo", EDIT, "重做", &[("ctrl-shift-z", "gate::Redo"), ("ctrl-y", "gate::Redo")]), // i18n-key
    sc("keys-clipboard", EDIT, "剪切 / 复制 / 粘贴", &[ // i18n-key
        ("ctrl-x", "gate::Cut"),
        ("ctrl-c", "gate::Copy"),
        ("ctrl-v", "gate::Paste"),
    ]),
    sc("keys-copy-rendered", EDIT, "复制渲染结果", &[("ctrl-shift-c", "htmlclip::CopyRendered")]), // i18n-key
    sc("keys-paste-plain", EDIT, "粘贴为纯文本", &[("ctrl-shift-v", "htmlclip::PastePlain")]), // i18n-key
    sc("keys-select-all", EDIT, "全选", &[("ctrl-a", "gate::SelectAll")]), // i18n-key
    sc("keys-line-break", EDIT, "段内换行", &[("shift-enter", "gate::ShiftEnter")]), // i18n-key
    sc("keys-leave-block", EDIT, "离开代码块或公式", &[("ctrl-enter", "gate::ModEnter")]), // i18n-key
    sc("keys-delete-word", EDIT, "向前 / 向后删除一个词", &[ // i18n-key
        ("ctrl-backspace", "gate::DeleteWordLeft"),
        ("ctrl-delete", "gate::DeleteWordRight"),
    ]),
    sc("keys-source-indent", EDIT, "缩进 / 取消缩进源码行", &[ // i18n-key
        ("ctrl-]", "source::IndentLines"),
        ("ctrl-[", "source::OutdentLines"),
    ]),

    sc("keys-bold", FORMAT, "粗体", &[("ctrl-b", "gate::ToggleBold")]), // i18n-key
    sc("keys-italic", FORMAT, "斜体", &[("ctrl-i", "gate::ToggleItalic")]), // i18n-key
    sc("keys-inline-code", FORMAT, "行内代码", &[("ctrl-e", "toolbar::ToggleCode")]), // i18n-key
    sc("keys-link", FORMAT, "链接", &[("ctrl-k", "gate::EditLink")]), // i18n-key
    sc("keys-footnote", FORMAT, "插入脚注", &[("ctrl-alt-f", "toolbar::InsertFootnote")]), // i18n-key
    sc("keys-details", FORMAT, "折叠块", &[("ctrl-shift-d", "toolbar::ToggleDetails")]), // i18n-key
    sc("keys-format-bar", FORMAT, "进入浮动格式栏", &[("alt-f10", "bubble::FocusBubble")]), // i18n-key

    sc("keys-word", CARET, "左移 / 右移一个词", &[("ctrl-left", "gate::WordLeft"), ("ctrl-right", "gate::WordRight")]), // i18n-key
    sc("keys-paragraph", CARET, "上移 / 下移一段", &[("ctrl-up", "gate::ParaUp"), ("ctrl-down", "gate::ParaDown")]), // i18n-key
    sc("keys-line-ends", CARET, "行首 / 行尾", &[("home", "gate::Home"), ("end", "gate::End")]), // i18n-key
    sc("keys-note-ends", CARET, "笔记开头 / 结尾", &[("ctrl-home", "gate::DocStart"), ("ctrl-end", "gate::DocEnd")]), // i18n-key

    sc("keys-peek-row", LIBRARY, "预览选中的笔记", &[("space", "")]), // i18n-key
    sc("keys-rename", LIBRARY, "重命名", &[("f2", "tree_menu::TreeRenameKey")]), // i18n-key
    sc("keys-delete", LIBRARY, "删除", &[("delete", "tree_menu::TreeTrashKey")]), // i18n-key
    sc("keys-move-row", LIBRARY, "上移 / 下移", &[("alt-up", "indexview::IxMoveUp"), ("alt-down", "indexview::IxMoveDown")]), // i18n-key
    sc("keys-nest-row", LIBRARY, "移入上一条之下 / 移出一层", &[ // i18n-key
        ("alt-shift-right", "indexview::IxIndent"),
        ("alt-shift-left", "indexview::IxOutdent"),
    ]),
    sc("keys-new-child", LIBRARY, "在目录页新建子页", &[("ctrl-shift-n", "indexview::IxNewPage")]), // i18n-key
    sc("keys-focus-folder", LIBRARY, "只显示选中的文件夹", &[("ctrl-shift-.", "")]), // i18n-key
    sc("keys-whole-library", LIBRARY, "回到全部笔记库", &[("escape", "")]), // i18n-key

    sc("keys-preview-enter", PREVIEW, "进入预览", &[("f2", "")]), // i18n-key
    sc("keys-preview-open", PREVIEW, "打开预览的笔记", &[("enter", "link_preview::PreviewOpenNote")]), // i18n-key
    sc("keys-preview-pin", PREVIEW, "固定预览", &[("alt-p", "link_preview::PreviewTogglePin")]), // i18n-key
    sc("keys-preview-history", PREVIEW, "在预览中后退 / 前进", &[ // i18n-key
        ("alt-left", "link_preview::PreviewBack"),
        ("alt-right", "link_preview::PreviewForward"),
    ]),
    sc("keys-preview-insert", PREVIEW, "插入指向预览位置的链接", &[("ctrl-shift-l", "link_preview::PreviewInsertLink")]), // i18n-key
    sc("keys-preview-move", PREVIEW, "移动预览", &[ // i18n-key
        ("ctrl-alt-left", "link_preview::PreviewMoveLeft"),
        ("ctrl-alt-right", "link_preview::PreviewMoveRight"),
        ("ctrl-alt-up", "link_preview::PreviewMoveUp"),
        ("ctrl-alt-down", "link_preview::PreviewMoveDown"),
    ]),
    sc("keys-preview-reset", PREVIEW, "恢复预览的位置与大小", &[("alt-0", "link_preview::PreviewResetWindow")]), // i18n-key
    sc("keys-preview-close", PREVIEW, "关闭预览", &[("escape", "link_preview::PreviewClose")]), // i18n-key

    sc("keys-mark", REVIEW, "标记给 AI", &[("ctrl-alt-m", "ai_marks::CreateMark")]), // i18n-key
    sc("keys-proposal-step", REVIEW, "下一处 / 上一处修改", &[("n", "ai_marks::ProposalNext"), ("p", "ai_marks::ProposalPrev")]), // i18n-key
    sc("keys-proposal-decide", REVIEW, "接受 / 拒绝这处修改", &[ // i18n-key
        ("a", "ai_marks::ProposalAcceptOne"),
        ("r", "ai_marks::ProposalRejectOne"),
    ]),
    sc("keys-proposal-exit", REVIEW, "退出审阅", &[("escape", "ai_marks::ProposalExit")]), // i18n-key
];

pub(super) const ROWS: &[RowDef] = &{
    let mut rows = [RowDef {
        key: "",
        page: PageId::Shortcuts,
        group: "",
        parent: None,
        name: "",
        note: "",
        synonyms: "",
        implemented: true,
    }; SHORTCUTS.len()];
    let mut i = 0;
    while i < SHORTCUTS.len() {
        rows[i].key = SHORTCUTS[i].key;
        rows[i].group = SHORTCUTS[i].group;
        rows[i].name = SHORTCUTS[i].name;
        i += 1;
    }
    rows
};

fn labels_for(entry: &Shortcut, os: KeyOs) -> Vec<SharedString> {
    entry
        .keys
        .iter()
        .flat_map(|(spec, action)| crate::keys::binding_labels(spec, action, os))
        .map(SharedString::from)
        .collect()
}

static LABELS: LazyLock<HashMap<&'static str, Vec<SharedString>>> = LazyLock::new(|| {
    SHORTCUTS.iter().map(|s| (s.key, labels_for(s, KeyOs::current()))).collect()
});

fn labels(key: &str) -> &'static [SharedString] {
    LABELS.get(key).map_or(&[], Vec::as_slice)
}

/// `query` (lower case) is part of one of the keys shown for `key`.
pub(super) fn keys_match(key: &str, query: &str) -> bool {
    labels(key).iter().any(|l| l.to_lowercase().contains(query))
}

pub(super) fn row_control(row: &RowDef) -> AnyElement {
    let p = crate::theme::palette();
    let xs = crate::shell_style::typography::CHROME_XS;
    div()
        .flex()
        .min_w_0()
        .flex_wrap()
        .justify_end()
        .gap(px(crate::shell_style::space::S1))
        .children(labels(row.key).iter().map(|label| {
            div()
                .flex_none()
                .px(px(crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .bg(p.bg)
                .text_size(px(xs.size))
                .line_height(px(xs.line_height))
                .text_color(p.muted)
                .child(label.clone())
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(key: &str, os: KeyOs) -> Vec<String> {
        let entry = SHORTCUTS.iter().find(|s| s.key == key).expect(key);
        labels_for(entry, os).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn labels_name_the_keys_of_each_system() {
        for (key, windows, mac) in [
            ("keys-bold", vec!["Ctrl+B"], vec!["⌘B"]),
            ("keys-save-as", vec!["Ctrl+Shift+S"], vec!["⇧⌘S"]),
            ("keys-switch-tab", vec!["Ctrl+Tab", "Ctrl+Shift+Tab"], vec!["⌃Tab", "⌃⇧Tab"]),
            ("keys-history", vec!["Alt+←", "Alt+→"], vec!["⌘[", "⌘]"]),
            ("keys-zoom", vec!["Ctrl+=", "Ctrl+-"], vec!["⌘=", "⌘-"]),
            ("keys-replace", vec!["Ctrl+H"], vec!["⌥⌘F"]),
            ("keys-replace-all", vec!["Ctrl+Alt+Enter"], vec!["⌥⌘↵"]),
            ("keys-footnote", vec!["Ctrl+Alt+F"], vec!["⌥⇧⌘F"]),
            ("keys-full-screen", vec!["F11"], vec!["⌃⌘F"]),
            ("keys-find-step", vec!["F3", "Shift+F3"], vec!["F3", "⌘G", "⇧F3", "⇧⌘G"]),
            ("keys-note-ends", vec!["Ctrl+Home", "Ctrl+End"], vec!["⌘↑", "⌘↓"]),
            ("keys-focus-folder", vec!["Ctrl+Shift+."], vec!["⇧⌘."]),
            ("keys-proposal-step", vec!["N", "P"], vec!["N", "P"]),
        ] {
            assert_eq!(shown(key, KeyOs::WindowsLinux), windows, "{key}");
            assert_eq!(shown(key, KeyOs::Mac), mac, "{key}");
        }
    }

    #[test]
    fn every_entry_has_its_own_key_and_a_label() {
        let mut seen = std::collections::HashSet::new();
        for entry in SHORTCUTS {
            assert!(seen.insert(entry.key), "{}", entry.key);
            for os in [KeyOs::WindowsLinux, KeyOs::Mac] {
                assert!(labels_for(entry, os).len() >= entry.keys.len(), "{} {os:?}", entry.key);
            }
        }
    }
}
