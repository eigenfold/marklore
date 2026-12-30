// Settings modal dialog adapted from:
// - Quiet.md (MIT): src/settings.rs, src/design/control.rs, src/design/field.rs
// - Ely-GPUI-Components (MIT): crates/ely-core/src/forms/{switch,select}.rs,
//   crates/ely-core/src/shell/status.rs (ZoomControl), crates/ely-settings/src/search.rs
// - Marklore Electron (MIT): src/appearance.js, src/desktop-settings.js, src/layout.css, src/icons.js

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, Context, CursorStyle, ElementId, Entity, KeyDownEvent, MouseButton, Pixels, ScrollHandle, Window, canvas, div, px};
use marklore_core::i18n::{is_en, lookup_en, t, tf};
use crate::settings::{LayoutChange, Settings};
use crate::desktop::AssociationStatus;
use crate::dialog::{DialogFocus, ModalFrame, ModalPlacement};
use crate::shell::Shell;
use crate::shell_style::ui_font;
use crate::textblock::TextStyle;
use crate::find::{FindInput, SearchField};
use crate::icons::{self, Icon};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

mod ai;
mod appearance;
mod desktop;
mod editing;
mod focus;
mod layout;
mod navigation;
mod overlays;
mod preview;
mod reading;
mod shortcuts;
mod template_input;
mod widgets;

pub use focus::{PendingFocus, bind_keys};
pub(crate) use focus::{on_key_down, tab_settings};
#[cfg(feature = "shot")]
pub(crate) use focus::{script_focus_order, script_focus_state};

use focus::{ActivateFn, FocusCollector, FocusTarget};
use overlays::{render_info_tooltip, render_select_popup};
use template_input::template_input_font;
use widgets::{control_column, render_label_with_info, render_row};

pub(crate) use reading::preset_packs as reading_preset_packs;
#[cfg(all(test, feature = "shot"))]
pub(crate) use shortcuts::SHORTCUTS;
pub use template_input::TemplateInput;

#[cfg(feature = "shot")]
pub fn ai_info_keys() -> &'static [&'static str] {
    ai::EXTRA_INFO_KEYS
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageId {
    #[default]
    Appearance,
    Reading,
    Editing,
    Navigation,
    Ai,
    System,
    Shortcuts,
}

impl PageId {
    /// All pages in task-oriented order (`appearance` -> `reading` -> `editing` -> `navigation` -> `ai` -> `system` -> `shortcuts`).
    pub const ALL: [Self; 7] = [
        Self::Appearance,
        Self::Reading,
        Self::Editing,
        Self::Navigation,
        Self::Ai,
        Self::System,
        Self::Shortcuts,
    ];

    /// Pages with at least one working setting, in `ALL` order; the rest stay hidden.
    pub fn visible() -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|&p| ROWS.iter().any(|r| r.page == p && r.implemented))
            .collect()
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Appearance => "settings-appearance",
            Self::Reading => "settings-reading",
            Self::Editing => "settings-editing",
            Self::Navigation => "settings-navigation",
            Self::Ai => "settings-ai",
            Self::System => "settings-system",
            Self::Shortcuts => "settings-shortcuts",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观与布局", // i18n-key
            Self::Reading => "阅读与排版", // i18n-key
            Self::Editing => "编辑", // i18n-key
            Self::Navigation => "导航与文件", // i18n-key
            Self::Ai => "AI 助手", // i18n-key
            Self::System => "系统与更新", // i18n-key
            Self::Shortcuts => "快捷键", // i18n-key
        }
    }

    pub const fn desc(self) -> &'static str {
        match self {
            Self::Appearance => "浅深外观颜色、界面字体、侧栏位置与字号", // i18n-key
            Self::Reading => "正文字体、字号、排版风格、表格与划选", // i18n-key
            Self::Editing => "所见即所得编辑、源码栏与新笔记属性模板", // i18n-key
            Self::Navigation => "排除目录、目录页摘要、大纲引用点与历史导航", // i18n-key
            Self::Ai => "管理授权读取的笔记库与 MCP 助手连接", // i18n-key
            Self::System => "检查更新、托盘驻留、开机启动与文件关联", // i18n-key
            Self::Shortcuts => "键盘快捷键一览", // i18n-key
        }
    }

    #[cfg(any(feature = "shot", test))]
    pub fn from_name(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        let low = trimmed.to_ascii_lowercase();
        match low.as_str() {
            "settings-appearance" | "appearance" | "settings-theme" | "theme" | "language"
            | "settings-layout" | "layout" | "sidebar" => Some(Self::Appearance),
            "settings-reading" | "reading" | "typo" | "settings-tables" | "tables" | "table"
            | "settings-annotation" | "annotation" | "marks" | "settings-export" | "export" => {
                Some(Self::Reading)
            }
            "settings-editing" | "editing" | "edit" => Some(Self::Editing),
            "settings-navigation" | "navigation" | "nav" | "scroll" | "files" => {
                Some(Self::Navigation)
            }
            "settings-ai" | "ai" | "mcp" => Some(Self::Ai),
            "settings-system" | "system" | "desktop-settings" | "desktop" | "update"
            | "updates" => Some(Self::System),
            "settings-shortcuts" | "shortcuts" | "keys" => Some(Self::Shortcuts),
            _ => match trimmed {
                "外观与布局" | "主题与语言" | "布局与侧栏" => Some(Self::Appearance), // i18n-ignore
                "阅读与排版" | "阅读排版" | "表格" | "批注" | "导出" => Some(Self::Reading), // i18n-ignore
                "编辑" => Some(Self::Editing), // i18n-ignore
                "导航与文件" | "导航与滚动" => Some(Self::Navigation), // i18n-ignore
                "AI 助手" => Some(Self::Ai), // i18n-ignore
                "系统与更新" | "后台与系统" => Some(Self::System), // i18n-ignore
                "快捷键" => Some(Self::Shortcuts), // i18n-ignore
                _ => None,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupDef {
    pub id: &'static str,
    pub page: PageId,
    pub label: &'static str,
    pub collapsible: bool,
}

pub const GROUPS: &[GroupDef] = &[
    GroupDef { id: "appearance-theme", page: PageId::Appearance, label: "主题与界面", collapsible: false }, // i18n-key
    GroupDef { id: "appearance-sidebar", page: PageId::Appearance, label: "侧栏与标签", collapsible: false }, // i18n-key
    GroupDef { id: "appearance-advanced", page: PageId::Appearance, label: "高级", collapsible: true }, // i18n-key
    GroupDef { id: "reading-prose", page: PageId::Reading, label: "正文排版", collapsible: false }, // i18n-key
    GroupDef { id: "reading-code-table", page: PageId::Reading, label: "代码与表格", collapsible: false }, // i18n-key
    GroupDef { id: "reading-experience", page: PageId::Reading, label: "阅读体验", collapsible: false }, // i18n-key
    GroupDef { id: "reading-fonts", page: PageId::Reading, label: "字体下载", collapsible: true }, // i18n-key
    GroupDef { id: "reading-advanced", page: PageId::Reading, label: "高级", collapsible: true }, // i18n-key
    GroupDef { id: "editing-prose", page: PageId::Editing, label: "正文编辑", collapsible: false }, // i18n-key
    GroupDef { id: "editing-properties", page: PageId::Editing, label: "笔记属性", collapsible: false }, // i18n-key
    GroupDef { id: "navigation-library", page: PageId::Navigation, label: "笔记库与目录页", collapsible: false }, // i18n-key
    GroupDef { id: "navigation-history", page: PageId::Navigation, label: "大纲与历史", collapsible: false }, // i18n-key
    GroupDef { id: "ai-scope", page: PageId::Ai, label: "授权范围", collapsible: false }, // i18n-key
    GroupDef { id: "ai-connect", page: PageId::Ai, label: "助手连接", collapsible: false }, // i18n-key
    GroupDef { id: "system-update", page: PageId::System, label: "版本与更新", collapsible: false }, // i18n-key
    GroupDef { id: "system-background", page: PageId::System, label: "后台与启动", collapsible: false }, // i18n-key
    GroupDef { id: "system-files", page: PageId::System, label: "文件关联与数据", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-common", page: PageId::Shortcuts, label: "常用", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-view", page: PageId::Shortcuts, label: "标签页与视图", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-find", page: PageId::Shortcuts, label: "查找与搜索", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-edit", page: PageId::Shortcuts, label: "编辑", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-format", page: PageId::Shortcuts, label: "格式", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-caret", page: PageId::Shortcuts, label: "移动光标（加按 Shift 则选中）", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-library", page: PageId::Shortcuts, label: "笔记库面板", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-index", page: PageId::Shortcuts, label: "目录页（编辑模式）", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-preview", page: PageId::Shortcuts, label: "链接预览", collapsible: false }, // i18n-key
    GroupDef { id: "shortcuts-review", page: PageId::Shortcuts, label: "AI 标记与审阅", collapsible: false }, // i18n-key
];

pub fn find_group(id: &str) -> Option<&'static GroupDef> {
    GROUPS.iter().find(|g| g.id == id)
}

pub fn is_collapsible_group(id: &str) -> bool {
    find_group(id).is_some_and(|g| g.collapsible)
}

fn group_summary(group_id: &str) -> Option<String> {
    if group_id == "reading-fonts" {
        let packs = marklore_core::font_catalog::FONT_PACKS;
        let ready = packs.iter().filter(|p| crate::fonts::is_ready(p.id)).count();
        return Some(tf!("已下载 {ready}/{total}", ready => ready, total => packs.len()));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowDef {
    pub key: &'static str,
    pub page: PageId,
    pub group: &'static str,
    pub parent: Option<&'static str>,
    pub name: &'static str,
    pub note: &'static str,
    pub synonyms: &'static str,
    pub implemented: bool,
}

pub fn is_row_disabled(row: &RowDef, s: &Settings) -> bool {
    if !row.implemented {
        return true;
    }
    match row.key {
        "literal-typing" | "formula-edit" | "edit-split" => !s.rich_edit,
        "outline-anchors" => s.outline_placement == crate::settings::OutlinePlacement::Hidden,
        _ => false,
    }
}

pub fn is_key_disabled(key: &str, s: &Settings) -> bool {
    ROWS.iter().find(|r| r.key == key).is_some_and(|r| is_row_disabled(r, s))
}

pub(super) fn dynamic_note(row: &RowDef, s: &Settings) -> &'static str {
    match row.key {
        "text-weight" => reading::dynamic_note(row, s),
        "column-width" => {
            if s.wide {
                "当前顶栏已开启宽栏，正文宽度以宽栏为准" // i18n-key
            } else {
                "顶栏开启宽栏时会覆盖此设置" // i18n-key
            }
        }
        "literal-typing" if !s.rich_edit => {
            "需先开启“在渲染后的正文里编辑”；当前保留已存选项" // i18n-key
        }
        "formula-edit" if !s.rich_edit => {
            "需先开启“在渲染后的正文里编辑”；当前保留已存选项" // i18n-key
        }
        "edit-split" if !s.rich_edit => {
            "关闭“在渲染后的正文里编辑”时源码栏始终显示；当前保留已存选项" // i18n-key
        }
        "outline-anchors"
            if s.outline_placement == crate::settings::OutlinePlacement::Hidden =>
        {
            "当前“大纲”已隐藏，在“外观与布局”中显示后生效；当前保留已存选项" // i18n-key
        }
        "ai-connect" if s.ai_libraries.is_empty() => {
            "连接后，AI 助手新开的会话就能读取上方开启的笔记库、提出修改并收到你的标记；当前尚未开启任何笔记库" // i18n-key
        }
        _ => row.note,
    }
}

const PAGE_ROWS: &[&[RowDef]] = &[
    appearance::ROWS,
    reading::ROWS,
    editing::ROWS,
    navigation::ROWS,
    ai::ROWS,
    desktop::ROWS,
    shortcuts::ROWS,
];

const ROW_COUNT: usize = {
    let mut count = 0;
    let mut page = 0;
    while page < PAGE_ROWS.len() {
        count += PAGE_ROWS[page].len();
        page += 1;
    }
    count
};

// Keep the public row list in page order for search, focus, and script callers.
pub const ROWS: &[RowDef] = &{
    let mut rows = [appearance::ROWS[0]; ROW_COUNT];
    let mut next = 0;
    let mut page = 0;
    while page < PAGE_ROWS.len() {
        let page_rows = PAGE_ROWS[page];
        let mut row = 0;
        while row < page_rows.len() {
            rows[next] = page_rows[row];
            next += 1;
            row += 1;
        }
        page += 1;
    }
    rows
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchGroup {
    pub page: PageId,
    pub rows: Vec<&'static RowDef>,
}

fn matches_bilingual(zh: &str, q: &str) -> bool {
    if zh.is_empty() {
        return false;
    }
    zh.to_lowercase().contains(q)
        || lookup_en(zh).is_some_and(|en| en.to_lowercase().contains(q))
}

/// Search matching Electron `src/appearance.js::renderSearch`:
/// matches `name` or `note` (including hidden info tooltip notes) case-insensitively
/// in both Chinese and English regardless of the active UI language.
pub fn search_rows(query: &str, s: &Settings, assoc: &AssociationStatus) -> Vec<SearchGroup> {
    let raw = query.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let q = raw.to_lowercase();
    let mut groups = Vec::new();
    for page in PageId::ALL {
        let mut hits = Vec::new();
        for row in ROWS {
            if row.page != page || !row.implemented {
                continue;
            }
            let dyn_note = dynamic_note(row, s);
            if matches_bilingual(row.name, &q)
                || matches_bilingual(row.note, &q)
                || row.synonyms.to_lowercase().contains(&q)
                || matches_bilingual(dyn_note, &q)
                || reading::extra_notes(row.key).iter().any(|n| matches_bilingual(n, &q))
                || (row.page == PageId::System
                    && desktop::info_note_matches(row.key, dyn_note, s, assoc, &q))
                || ai::assistant_hit(row.key, &q).is_some()
                || (row.page == PageId::Shortcuts && shortcuts::keys_match(row.key, &q))
            {
                hits.push(row);
            }
        }
        if !hits.is_empty() {
            groups.push(SearchGroup { page, rows: hits });
        }
    }
    groups
}

/// The info tooltip a search hit opens: on the assistants row the matched
/// assistant's, else the row's own.
pub fn hit_info_key(key: &'static str, query: &str) -> &'static str {
    ai::assistant_hit(key, &query.trim().to_lowercase()).unwrap_or(key)
}

#[derive(Clone, Debug)]
pub struct SelectOption {
    pub value: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub group: Option<Cow<'static, str>>,
    pub disabled: bool,
}

impl SelectOption {
    pub fn new(value: &'static str, label: &'static str) -> Self {
        Self {
            value: Cow::Borrowed(value),
            label: Cow::Borrowed(label),
            group: None,
            disabled: false,
        }
    }

    pub fn grouped(
        value: impl Into<Cow<'static, str>>,
        label: impl Into<Cow<'static, str>>,
        group: impl Into<Cow<'static, str>>,
        disabled: bool,
    ) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            group: Some(group.into()),
            disabled,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OpenSelect {
    pub row_key: &'static str,
    pub options: Vec<SelectOption>,
    pub selected_ix: usize,
    pub highlighted_ix: usize,
    pub anchor: Bounds<Pixels>,
    pub scroll: ScrollHandle,
}

impl OpenSelect {
    /// A list opens with the current choice highlighted and in view.
    pub fn new(row_key: &'static str, options: Vec<SelectOption>, selected_ix: usize, anchor: Bounds<Pixels>) -> Self {
        let open = Self {
            row_key,
            options,
            selected_ix,
            highlighted_ix: selected_ix,
            anchor,
            scroll: ScrollHandle::new(),
        };
        open.reveal_highlighted();
        open
    }

    /// Whether the heading of a group is drawn above the option.
    fn starts_group(&self, ix: usize) -> bool {
        self.options[ix].group.is_some() && (ix == 0 || self.options[ix].group != self.options[ix - 1].group)
    }

    /// Scrolls the highlighted line into view; the first line brings its heading along.
    pub fn reveal_highlighted(&self) {
        let ix = self.highlighted_ix;
        let above = if ix == 0 {
            0
        } else {
            ix + (0..=ix).filter(|&ix| self.starts_group(ix)).count()
        };
        // `render_select_popup` puts the font probe before the lines.
        self.scroll.scroll_to_item(above + usize::from(cfg!(feature = "shot")));
    }
}

pub struct SettingsPanelState {
    pub active_page: PageId,
    pub highlighted_row: Option<&'static str>,
    pub highlight_gen: u64,
    pub open_select: Option<OpenSelect>,
    pub select_anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    pub switch_anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    pub row_bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    pub pane_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub pending_scroll_row: Rc<RefCell<Option<&'static str>>>,
    pub pane_scroll: ScrollHandle,
    pub info_open: Option<&'static str>,
    pub info_hover: Option<&'static str>,
    pub info_anchors: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    pub info_timer: Option<gpui::Task<()>>,
    pub template_input: Option<Entity<TemplateInput>>,
    /// The picture above the rows.
    picture: Option<Entity<preview::SettingsPicture>>,
    /// Scrolls the rows, whether the wheel turns over them or over the head.
    pane_wheel: Option<crate::smooth_scroll::SharedWheel>,
    pub expanded_groups: HashSet<&'static str>,
    focus: RefCell<focus::FocusState>,
    last_header_h: Cell<Option<f32>>,
}

impl SettingsPanelState {
    pub fn new(page: PageId) -> Self {
        Self {
            active_page: page,
            highlighted_row: None,
            highlight_gen: 0,
            open_select: None,
            select_anchors: Rc::new(RefCell::new(HashMap::new())),
            switch_anchors: Rc::new(RefCell::new(HashMap::new())),
            row_bounds: Rc::new(RefCell::new(HashMap::new())),
            pane_bounds: Rc::new(RefCell::new(None)),
            pending_scroll_row: Rc::new(RefCell::new(None)),
            pane_scroll: ScrollHandle::new(),
            info_open: None,
            info_hover: None,
            info_anchors: Rc::new(RefCell::new(HashMap::new())),
            info_timer: None,
            template_input: None,
            picture: None,
            pane_wheel: None,
            expanded_groups: HashSet::new(),
            focus: RefCell::new(focus::FocusState::default()),
            last_header_h: Cell::new(None),
        }
    }

    /// Opens `page` with its picture at the start.
    pub(crate) fn show_page(&mut self, page: PageId, cx: &mut App) {
        self.active_page = page;
        self.last_header_h.set(None);
        if let Some(picture) = &self.picture {
            picture.update(cx, |picture, cx| picture.show_page(page, cx));
        }
    }

    /// Draws the picture for the settings just set, at what `change` acts on.
    pub(crate) fn show_change(&self, change: LayoutChange, cx: &mut App) {
        if let Some(picture) = &self.picture {
            picture.update(cx, |picture, cx| picture.show_change(change, cx));
        }
    }

    /// Shows the text of the sample note in the picture.
    fn show_text(&self, cx: &mut App) {
        if let Some(picture) = &self.picture {
            picture.update(cx, |picture, cx| picture.show_text(cx));
        }
    }

    /// The text style of the shell changed.
    pub(crate) fn set_note_style(&self, style: &TextStyle, cx: &mut App) {
        if let Some(picture) = &self.picture {
            picture.update(cx, |picture, cx| picture.set_style(style.clone(), cx));
        }
    }

    /// Fills an open list anew, with the same line highlighted.
    pub(crate) fn refresh_open_select(&mut self) {
        let Some(sel) = &mut self.open_select else {
            return;
        };
        let Some((options, selected_ix)) = row_select_options(sel.row_key, &crate::settings::current()) else {
            return;
        };
        let highlighted = &sel.options[sel.highlighted_ix];
        sel.highlighted_ix = options
            .iter()
            .position(|o| !o.disabled && o.value == highlighted.value)
            .unwrap_or(selected_ix);
        sel.selected_ix = selected_ix;
        sel.options = options;
        sel.reveal_highlighted();
    }

    pub fn is_group_expanded(&self, id: &str) -> bool {
        self.expanded_groups.contains(id)
    }

    pub fn set_group_expanded(&mut self, id: &'static str, open: bool) {
        if open {
            self.expanded_groups.insert(id);
        } else {
            self.expanded_groups.remove(id);
        }
    }

    pub fn toggle_group(&mut self, id: &'static str) -> bool {
        if self.expanded_groups.contains(id) {
            self.expanded_groups.remove(id);
            false
        } else {
            self.expanded_groups.insert(id);
            true
        }
    }

    pub(crate) fn init_controls(&mut self, note_style: &TextStyle, cx: &mut Context<Shell>) {
        if self.template_input.is_none() {
            let shell_weak = cx.weak_entity();
            let font = template_input_font(cx);
            let text = crate::settings::current().property_template;
            self.template_input = Some(cx.new(|cx| TemplateInput::new(shell_weak, text, font, cx)));
        }
        if self.picture.is_none() {
            let page = self.active_page;
            let style = note_style.clone();
            self.picture = Some(cx.new(|cx| preview::SettingsPicture::new(page, style, cx)));
        }
        if self.pane_wheel.is_none() {
            self.pane_wheel = Some(crate::smooth_scroll::SharedWheel::new(self.pane_scroll.clone(), cx));
        }
    }

    pub fn clear_kb_focus(&self) {
        let mut st = self.focus.borrow_mut();
        st.current = None;
        st.pending = None;
    }

    pub fn set_pending_focus(&self, pending: PendingFocus) {
        self.focus.borrow_mut().pending = Some(pending);
    }

    #[cfg(feature = "shot")]
    pub fn sync_template_input(&self, text: &str, window: &Window, cx: &mut App) {
        if let Some(inp) = &self.template_input {
            if !inp.read(cx).is_focused(window) {
                inp.update(cx, |t, cx| t.set_text(text.to_string(), cx));
            }
        }
    }

    pub fn clear_info(&mut self) {
        self.info_open = None;
        self.info_hover = None;
        self.info_timer = None;
        self.info_anchors.borrow_mut().clear();
    }

    pub fn clear_anchors(&mut self) {
        self.row_bounds.borrow_mut().clear();
        self.select_anchors.borrow_mut().clear();
        self.switch_anchors.borrow_mut().clear();
    }
}

fn row_note_key(key: &str, s: &Settings) -> &'static str {
    ROWS.iter()
        .find(|r| r.key == key)
        .map(|r| dynamic_note(r, s))
        .unwrap_or("")
}

pub fn row_note_for_key(key: &str, s: &Settings) -> &'static str {
    let k = row_note_key(key, s);
    if k.is_empty() { "" } else { t(k) }
}

fn info_note(key: &str, s: &Settings, assoc: &AssociationStatus) -> Cow<'static, str> {
    let raw = if key.starts_with("ai-") {
        ai::info_note(key, row_note_for_key(key, s))
    } else {
        desktop::info_note(key, row_note_key(key, s), s, assoc)
    };
    let adapted = if matches!(key, "navigation-scope" | "history-buttons") {
        crate::keys::adapt_nav_shortcuts_in_text(&raw)
    } else {
        crate::keys::adapt_shortcuts_in_text(&raw)
    };
    match adapted {
        Cow::Borrowed(_) => raw,
        Cow::Owned(s) => Cow::Owned(s),
    }
}

type SelectOptions = fn(&str, &Settings) -> Option<(Vec<SelectOption>, usize)>;

const SELECT_OPTIONS: &[SelectOptions] = &[
    reading::select_options,
    appearance::select_options,
    layout::select_options,
    navigation::select_options,
    editing::select_options,
    desktop::select_options,
];

pub fn row_select_options(key: &'static str, s: &Settings) -> Option<(Vec<SelectOption>, usize)> {
    SELECT_OPTIONS.iter().find_map(|options| options(key, s))
}

type SettingUpdate = fn(&mut Settings, &str, &str, &str) -> Result<bool, String>;

const SETTING_UPDATES: &[SettingUpdate] = &[
    reading::apply_setting_kv,
    appearance::apply_setting_kv,
    layout::apply_setting_kv,
    navigation::apply_setting_kv,
    editing::apply_setting_kv,
    desktop::apply_setting_kv,
];

/// Shared parser for px stepper settings (`in`, `out`, `reset`, or `<N>` / `<N>px`).
pub(super) fn parse_px_stepper(
    current: u16,
    v: &str,
    raw: &str,
    key: &str,
    min: u16,
    max: u16,
    default: u16,
) -> Result<u16, String> {
    Ok(match v {
        "in" => current.saturating_add(1).min(max),
        "out" => current.saturating_sub(1).max(min),
        "reset" => default,
        _ => {
            let n: u16 = v
                .trim_end_matches("px")
                .trim()
                .parse()
                .map_err(|_| format!("invalid {key} {raw:?}"))?;
            n.clamp(min, max)
        }
    })
}

/// Applies a `(key, value)` update to `Settings`, shared by UI controls and script steps.
pub fn apply_setting_kv(s: &mut Settings, key: &str, value: &str) -> Result<(), String> {
    let k = key.trim().to_ascii_lowercase();
    let v = value.trim();
    for update in SETTING_UPDATES {
        if update(s, &k, v, value)? {
            return Ok(());
        }
    }
    Err(format!("setting {key:?} is not implemented or unknown"))
}

fn row_control(
    row: &RowDef,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &AssociationStatus,
    disabled: bool,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    if row.page == PageId::Shortcuts {
        return shortcuts::row_control(row, narrow);
    }
    if row.page == PageId::Ai {
        return ai::row_control(row, panel, s, narrow, focus, cx);
    }
    if appearance::is_switch_key(row.key) {
        return appearance::row_control(row, panel, s, disabled, focus, cx);
    }
    if row.page == PageId::System {
        return desktop::row_control(row, panel, s, assoc, focus, cx);
    }
    match row.key {
        "ui-size" => appearance::row_control(row, panel, s, disabled, focus, cx),
        "body-size" | "preview-size" | "typeface" | "ui-font" | "code-font" | "font-packs" | "reset-typography" => {
            reading::row_control(row, panel, s, focus, cx)
        }
        "excluded-folders" => layout::row_control(row, panel, s, focus, cx),
        "property-template" => editing::row_control(row, panel, s, disabled, focus, cx),
        _ => widgets::select_widget(row.key, disabled, panel, s, focus, cx),
    }
}

fn render_page_title(page: PageId) -> AnyElement {
    let p = crate::theme::palette();
    let md = crate::shell_style::ui_scale().md;
    div()
        .w_full()
        .pb(px(crate::shell_style::space::S2))
        .text_size(px(md.size))
        .line_height(px(md.line_height))
        .font_weight(md.weight_strong)
        .text_color(p.ink)
        .child(t(page.label()))
        .into_any_element()
}

fn render_page(
    page: PageId,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &crate::desktop::AssociationStatus,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let xs = crate::shell_style::ui_scale().xs;
    // Among the rows, not under the title: there it would take the picture its room.
    let mut body = div().w_full().flex().flex_col().child(
        div()
            .w_full()
            .pb(px(crate::shell_style::space::S2))
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .text_color(p.muted)
            .child(t(page.desc())),
    );

    let mut visible_group_ix = 0usize;
    for group in GROUPS.iter().filter(|g| g.page == page) {
        let group_rows: Vec<&RowDef> = ROWS
            .iter()
            .filter(|r| r.page == page && r.group == group.id && r.implemented)
            .collect();
        if group_rows.is_empty() {
            continue;
        }
        let top_gap = if visible_group_ix == 0 {
            crate::shell_style::space::S1
        } else {
            crate::shell_style::space::S5
        };
        visible_group_ix += 1;

        let mut section = div().w_full().mt(px(top_gap)).flex().flex_col();
        if group.collapsible {
            let expanded = panel.is_group_expanded(group.id);
            let group_id = group.id;
            let chevron = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
            let summary = group_summary(group.id);
            let bounds_map = panel.row_bounds.clone();
            let act: ActivateFn = Rc::new(move |shell, _, cx| {
                shell.toggle_settings_group(group_id, cx);
            });
            let header_focused = focus.register(
                FocusTarget::GroupToggle(group_id),
                Some(group_id),
                Some(act.clone()),
            );
            let header = div()
                .id((ElementId::from("settings-group"), group.id))
                .relative()
                .h(px(crate::shell_style::ui_scale().row_h))
                .mx(px(-crate::shell_style::space::S2))
                .px(px(crate::shell_style::space::S2))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .when(header_focused, |d| {
                    d.bg(p.hover).child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Row))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act(shell, window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(crate::shell_style::space::S1))
                        .child(icons::icon(chevron, icons::COMPACT_GLYPH, p.muted))
                        .child(
                            div()
                                .text_size(px(xs.size))
                                .line_height(px(xs.line_height))
                                .font_weight(xs.weight_strong)
                                .text_color(p.muted)
                                .child(t(group.label)),
                        ),
                )
                .when_some(summary, |d, text| {
                    d.child(
                        div()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .font_features(crate::shell_style::tabular_nums())
                            .text_color(p.muted)
                            .child(text),
                    )
                })
                .child(
                    canvas(
                        move |bounds, _, _| {
                            bounds_map.borrow_mut().insert(group_id, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                );
            section = section.child(header);
            if expanded {
                let mut rows_col = div()
                    .w_full()
                    .pt(px(crate::shell_style::space::S1))
                    .flex()
                    .flex_col()
                    .gap(px(crate::shell_style::space::S1));
                for row in group_rows {
                    rows_col = rows_col.child(render_row(row, panel, s, assoc, narrow, focus, cx));
                }
                section = section.child(rows_col);
            }
        } else {
            section = section.child(
                div()
                    .w_full()
                    .pb(px(crate::shell_style::space::S2))
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .font_weight(xs.weight_strong)
                    .text_color(p.muted)
                    .child(t(group.label)),
            );
            let mut rows_col = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(crate::shell_style::space::S1));
            for row in group_rows {
                rows_col = rows_col.child(render_row(row, panel, s, assoc, narrow, focus, cx));
            }
            section = section.child(rows_col);
        }
        body = body.child(section);
    }
    body.into_any_element()
}

fn render_search_results(
    query: &str,
    panel: &SettingsPanelState,
    s: &Settings,
    assoc: &crate::desktop::AssociationStatus,
    narrow: bool,
    focus: &mut FocusCollector,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = crate::theme::palette();
    let groups = search_rows(query, s, assoc);
    if groups.is_empty() {
        return div()
            .w_full()
            .my(px(crate::shell_style::space::S6))
            .flex()
            .justify_center()
            .text_size(px(crate::shell_style::ui_scale().md.size))
            .line_height(px(crate::shell_style::ui_scale().md.line_height))
            .text_color(p.muted)
            .child(t("没有找到匹配的设置"))
            .into_any_element();
    }

    let mut container = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S4));
    let md = crate::shell_style::ui_scale().md;
    for g in groups {
        let mut group = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(crate::shell_style::space::S1))
            .child(
                div()
                    .w_full()
                    .pb(px(crate::shell_style::space::S2))
                    .text_size(px(md.size))
                    .line_height(px(md.line_height))
                    .font_weight(md.weight_strong)
                    .text_color(p.ink)
                    .child(t(g.page.label())),
            );
        for hit in g.rows {
            let key = hit.key;
            let page = hit.page;
            let disabled = is_row_disabled(hit, s);
            let mut preview_focus = FocusCollector::inactive();
            let left = render_label_with_info(hit, panel, s, assoc, disabled, &mut preview_focus, cx);
            let bounds_map = panel.row_bounds.clone();
            let act: ActivateFn = Rc::new(move |shell, window, cx| {
                shell.pick_settings_search_hit(page, key, window, cx);
            });
            let hit_focused = focus.register(
                FocusTarget::SearchHit { page, key },
                Some(key),
                Some(act.clone()),
            );
            let base = div()
                .id((ElementId::from("search-hit"), key))
                .relative()
                // No `w_full`: stretched in the column, the negative margins widen the
                // hover fill to both sides while label and control keep the page's edges.
                .mx(px(-crate::shell_style::space::S2))
                .px(px(crate::shell_style::space::S2))
                .py(px(crate::shell_style::space::S1))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .when(hit_focused, |d| {
                    d.bg(p.hover).child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Row))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    act(shell, window, cx);
                }));
            let ctrl = if key == "property-template" {
                editing::render_template_preview(s, cx)
            } else {
                row_control(hit, panel, s, assoc, disabled, narrow, &mut preview_focus, cx)
            };
            let ctrl = if key == "excluded-folders" || ai::full_width(key) || reading::full_width(key) {
                div().w_full().child(ctrl)
            } else if hit.page == PageId::Shortcuts {
                shortcuts::column(ctrl, narrow)
            } else {
                control_column(ctrl)
            };
            let item = if narrow || key == "excluded-folders" || ai::full_width(key) || reading::full_width(key) {
                base.flex_col()
                    .items_start()
                    .gap(px(crate::shell_style::space::S1))
                    .child(div().w_full().flex().items_center().child(left))
                    .child(ctrl)
            } else {
                base.flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(crate::shell_style::space::S3))
                    .child(left)
                    .child(ctrl)
            }
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_map.borrow_mut().insert(key, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
            group = group.child(item);
        }
        container = container.child(group);
    }
    container.into_any_element()
}

pub(crate) fn modal_size(viewport: gpui::Size<Pixels>) -> (f32, f32) {
    let w = (f32::from(viewport.width) - crate::shell_style::space::S4 * 2.0)
        .clamp(crate::shell_style::layout::SETTINGS_MIN_W, crate::shell_style::layout::SETTINGS_W);
    let h = (f32::from(viewport.height) - crate::shell_style::space::S6 * 2.0)
        .clamp(crate::shell_style::layout::SETTINGS_MIN_H, crate::shell_style::layout::SETTINGS_H);
    (w, h)
}

pub fn render_modal(
    panel: &SettingsPanelState,
    focus: &DialogFocus,
    search: &Entity<FindInput>,
    assoc: &crate::desktop::AssociationStatus,
    window: &mut Window,
    cx: &Context<Shell>,
) -> (AnyElement, bool) {
    let p = crate::theme::palette();
    let s = crate::settings::current();
    let viewport = window.viewport_size();
    let (modal_w, modal_h) = modal_size(viewport);
    let narrow = modal_w < crate::shell_style::layout::SETTINGS_NARROW_W;
    let sidebar_w = if narrow {
        crate::shell_style::layout::SETTINGS_SIDEBAR_NARROW_W
    } else {
        crate::shell_style::layout::SETTINGS_SIDEBAR_W
    };
    let query = search.read(cx).committed_text().into_owned();
    let searching = !query.trim().is_empty();
    let search_focused = search.read(cx).is_focused(window);
    let template_focused = panel
        .template_input
        .as_ref()
        .is_some_and(|t| t.read(cx).is_focused(window));
    let mut focus_col = FocusCollector::from_panel(panel, search_focused, template_focused);

    // Header: .settings-title
    let close_act: ActivateFn = Rc::new(|shell, window, cx| shell.close_settings(window, cx));
    let close_focused = focus_col.register(FocusTarget::Close, None, Some(close_act.clone()));
    let header = div()
        .w_full()
        .h(px(crate::shell_style::ui_scale().settings_header_h))
        .flex_none()
        .pl(px(crate::shell_style::space::S5))
        .pr(px(crate::shell_style::space::S3))
        .border_b_1()
        .border_color(p.line)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(crate::shell_style::space::S3))
        .child(
            div()
                .text_size(px(crate::shell_style::ui_scale().lg.size))
                .line_height(px(crate::shell_style::ui_scale().lg.line_height))
                .font_weight(crate::shell_style::ui_scale().lg.weight_strong)
                .text_color(p.ink)
                .child(t("设置")),
        )
        .child(
            icons::standard_icon_box("settings-close", Icon::Close, p.muted)
                .relative()
                .cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .when(close_focused, |d| {
                    d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    close_act(shell, window, cx);
                })),
        );

    // Search box: .settings-search-box
    focus_col.register(FocusTarget::Search, None, None);
    let clear_act: ActivateFn =
        Rc::new(|shell, window, cx| shell.clear_settings_search(true, window, cx));
    let clear_focused = !query.is_empty()
        && focus_col.register(FocusTarget::SearchClear, None, Some(clear_act.clone()));
    let weak = cx.weak_entity();
    let search_inner = SearchField::new("settings-search-box", search.clone(), search_focused)
        .clear_button("settings-search-clear", clear_focused, move |window, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.clear_settings_kb_focus(window, cx);
                clear_act(shell, window, cx);
            });
        })
        .render(cx)
        .w_full();
    let search_box = div().w_full().flex_none().px(px(8.0)).pt(px(8.0)).pb(px(4.0)).child(search_inner);

    // Nav links: .settings-nav (DESIGN.md §11: 8 px pad, 28 px items, r-sm, 4 px gap).
    let nav_md = crate::shell_style::ui_scale().md;
    let mut nav = div()
        .id("settings-nav")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(crate::shell_style::space::S2))
        .pt(px(crate::shell_style::space::S1))
        .pb(px(crate::shell_style::space::S2))
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S1));

    for page in PageId::visible() {
        let active = !searching && panel.active_page == page;
        let nav_act: ActivateFn = Rc::new(move |shell, window, cx| {
            shell.select_settings_page(page, window, cx);
            focus::apply_focus_target(shell, FocusTarget::Nav(page), None, window, cx);
        });
        let nav_focused = focus_col.register(FocusTarget::Nav(page), None, Some(nav_act));
        let nav_label = t(page.label());
        #[cfg(feature = "shot")]
        crate::script::i18n::record_chrome(&format!("settings-nav:{}", page.id()), nav_label);
        nav = nav.child(
            div()
                .id((ElementId::from("settings-nav"), page.id()))
                .relative()
                .w_full()
                .when(!is_en(), |d| d.h(px(crate::shell_style::ui_scale().row_h)))
                .when(is_en(), |d| {
                    d.min_h(px(crate::shell_style::ui_scale().row_h))
                        .py(px(crate::shell_style::space::S1))
                })
                .px(px(crate::shell_style::space::S2))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(nav_md.size))
                .line_height(px(nav_md.line_height))
                .text_color(if active { p.accent } else { p.muted })
                .when(active, |d| d.bg(p.hover).font_weight(nav_md.weight_strong))
                .when(!active, |d| d.hover(|st| st.bg(p.hover).text_color(p.ink)))
                .when(nav_focused, |d| {
                    d.bg(p.hover).child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Row))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.clear_settings_kb_focus(window, cx);
                    shell.select_settings_page(page, window, cx);
                }))
                .child(div().w_full().min_w_0().child(nav_label)),
        );
    }

    let shell_info = cx.entity().downgrade();
    let hide_info_hook: crate::smooth_scroll::OnScrollHook = Rc::new(move |_, cx| {
        let _ = shell_info.update(cx, |shell, cx| shell.hide_all_settings_info(cx));
    });

    let sidebar = div()
        .w(px(sidebar_w))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(p.line)
        .flex()
        .flex_col()
        .min_h_0()
        .child(search_box)
        .child(crate::smooth_scroll::smooth_div("settings-nav-smooth", nav));

    let pane_bounds_sink = panel.pane_bounds.clone();
    let row_bounds_read = panel.row_bounds.clone();
    let pending_scroll = panel.pending_scroll_row.clone();
    let scroll_handle = panel.pane_scroll.clone();
    let pane_content = if searching {
        render_search_results(&query, panel, &s, assoc, narrow, &mut focus_col, cx)
    } else {
        render_page(panel.active_page, panel, &s, assoc, narrow, &mut focus_col, cx)
    };
    focus_col.finish(panel, window);

    let ui = crate::shell_style::ui_scale();
    let border = crate::shell_style::elevation::depth(
        crate::shell_style::elevation::Elevation::L3,
        crate::theme::current(),
    )
    .border_px;
    let picture = panel.picture.as_ref().filter(|_| {
        !searching
            && preview::has_preview(panel.active_page)
            && preview::preview_fits(modal_h - 2.0 * border, ui)
    });
    let header_h = preview::pane_header_height(searching, picture.is_some(), ui);
    let header_changed = panel
        .last_header_h
        .replace(Some(header_h))
        .is_some_and(|prev| (prev - header_h).abs() > 0.5);
    let mut close_popups = false;
    if header_changed {
        let need_scroll = panel.pending_scroll_row.borrow().is_none();
        if need_scroll
            && let Some(key) = panel.focus.borrow().focused_row_key()
        {
            *panel.pending_scroll_row.borrow_mut() = Some(key);
        }
        close_popups = panel.open_select.is_some() || panel.info_open.is_some();
    }
    let pane_header = (!searching).then(|| {
        div()
            .relative()
            .w_full()
            .flex_none()
            .px(px(crate::shell_style::space::S5))
            .pt(px(crate::shell_style::space::S5))
            .flex()
            .flex_col()
            .child(render_page_title(panel.active_page))
            .children(picture.map(|picture| {
                let size = gpui::StyleRefinement::default()
                    .w_full()
                    .h(px(crate::shell_style::layout::SETTINGS_PREVIEW_H));
                div()
                    .w_full()
                    .pb(px(crate::shell_style::space::S3))
                    .child(picture.clone().cached(size))
            }))
            .children(
                panel
                    .pane_wheel
                    .as_ref()
                    .map(|w| w.wheel("settings-header-wheel", Some(hide_info_hook.clone())).over_element()),
            )
            .into_any_element()
    });

    let pane = div()
        .id("settings-pane")
        .relative()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .track_scroll(&panel.pane_scroll)
        .on_scroll(cx.listener(|shell, _, _, cx| shell.hide_all_settings_info(cx)))
        .px(px(crate::shell_style::space::S5))
        .pb(px(crate::shell_style::space::S5))
        .when(searching, |d| d.pt(px(crate::shell_style::space::S5)))
        .children(panel.pane_wheel.as_ref().map(|w| w.wheel("settings-pane-smooth", Some(hide_info_hook))))
        .child(pane_content)
        .child(
            canvas(
                move |_, window, _| {
                    let bounds = scroll_handle.bounds();
                    *pane_bounds_sink.borrow_mut() = Some(bounds);
                    if let Some(target_key) = pending_scroll.borrow_mut().take()
                        && let Some(rb) = row_bounds_read.borrow().get(target_key).copied()
                    {
                        let prev_off = scroll_handle.offset();
                        let mut off = prev_off;
                        if rb.bottom() > bounds.bottom() {
                            off.y -= rb.bottom() - bounds.bottom() + px(8.0);
                        } else if rb.top() < bounds.top() {
                            off.y += bounds.top() - rb.top() + px(8.0);
                        }
                        if off != prev_off {
                            scroll_handle.set_offset(off);
                            window.request_animation_frame();
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0(),
        );

    let pane_col = div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .flex()
        .flex_col()
        .children(pane_header)
        .child(pane);

    let body = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_row()
        .child(sidebar)
        .child(pane_col);

    let card = crate::shell_style::elevation::apply_depth(
        div()
            .id("settings-dialog")
            .debug_selector(|| "settings-dialog".into())
            .occlude()
            .track_focus(&focus.handle)
            .key_context("Settings")
            .w(px(modal_w))
            .max_w_full()
            .h(px(modal_h))
            .max_h_full()
            .bg(p.paper)
            .rounded(px(crate::shell_style::radius::LG)),
        crate::shell_style::elevation::Elevation::L3,
        crate::theme::current(),
    )
    .overflow_hidden()
        .flex()
        .flex_col()
        .font(ui_font(cx))
        .text_color(p.ink)
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .on_action(cx.listener(|shell, _: &focus::SettingsShiftTab, window, cx| {
            cx.stop_propagation();
            focus::tab_settings(shell, true, window, cx);
        }))
        .on_key_down(cx.listener(|shell, ev: &KeyDownEvent, window, cx| {
            cx.stop_propagation();
            shell.on_settings_key_down(ev, window, cx);
        }))
        .child(header)
        .child(body)
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("settings-modal"))
            }
            #[cfg(not(feature = "shot"))]
            d
        });

    let popup = if header_changed {
        None
    } else if let Some(sel) = &panel.open_select {
        Some(render_select_popup(sel, viewport, cx))
    } else {
        panel
            .info_open
            .and_then(|key| render_info_tooltip(key, panel, &s, assoc, viewport, window, cx))
    };

    (
        ModalFrame::new("settings-dialog", ModalPlacement::Centered, card)
            .on_click(cx.listener(|shell, _, window, cx| shell.close_settings(window, cx)))
            .children(popup)
            .into_any_element(),
        close_popups,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{DataDirInfo, DataSource, FOREIGN_APPDATA_NOTICE, LoginStatus, PortableStatus};
    use crate::settings::{BODY_SIZE_DEFAULT, BODY_SIZE_MAX, BODY_SIZE_MIN, LibraryPlacement, PREVIEW_SIZE_DEFAULT, PREVIEW_SIZE_MAX, TableStyle, TableWidth, TextRendering, TextWeight, Typeface};
    use crate::theme::Theme;

    #[test]
    fn desktop_switches_drawn_by_the_desktop_page() {
        // The generic switch path reads no desktop state: a desktop key routed
        // there always shows "off" whatever is stored.
        for row in desktop::ROWS {
            assert!(!appearance::is_switch_key(row.key) || row.key == "other-formats", "{}", row.key);
        }
    }

    #[test]
    fn pages_match_reorg_order() {
        assert_eq!(PageId::ALL.len(), 7);
        assert_eq!(PageId::ALL[0], PageId::Appearance);
        assert_eq!(PageId::ALL[1], PageId::Reading);
        assert_eq!(PageId::ALL[2], PageId::Editing);
        assert_eq!(PageId::ALL[3], PageId::Navigation);
        assert_eq!(PageId::ALL[4], PageId::Ai);
        assert_eq!(PageId::ALL[4].id(), "settings-ai");
        assert_eq!(PageId::ALL[5], PageId::System);
        assert_eq!(PageId::ALL[5].id(), "settings-system");
        assert_eq!(PageId::ALL[6], PageId::Shortcuts);
        assert_eq!(PageId::from_name("shortcuts"), Some(PageId::Shortcuts));
        assert_eq!(PageId::from_name("ai"), Some(PageId::Ai));
        assert!(PageId::visible().contains(&PageId::Ai));
        assert_eq!(ROWS.len(), 54 + shortcuts::ROWS.len());
        assert!(ROWS.iter().all(|r| GROUPS.iter().any(|g| g.id == r.group && g.page == r.page)));
    }

    #[test]
    fn unimplemented_settings_are_hidden() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        let search_rows = |query| super::search_rows(query, &s, &assoc);
        let visible = PageId::visible();
        assert!(visible.contains(&PageId::System));
        assert!(visible.contains(&PageId::Reading));
        assert!(visible.contains(&PageId::Editing));
        for page in &visible {
            assert!(ROWS.iter().any(|r| r.page == *page && r.implemented));
        }
        assert!(search_rows("界面语言").iter().any(|g| g.rows.iter().any(|r| r.key == "interface-language")));
        assert!(search_rows("language").iter().any(|g| g.rows.iter().any(|r| r.key == "interface-language")));
        assert!(search_rows("源码栏").iter().any(|g| g.rows.iter().any(|r| r.key == "edit-split")));
        assert!(search_rows("渲染后的正文").iter().any(|g| g.rows.iter().any(|r| r.key == "rich-edit")));
        assert!(search_rows("排除").iter().any(|g| g.page == PageId::Navigation && g.rows.iter().any(|r| r.key == "excluded-folders")));
    }

    #[test]
    fn desktop_search_matches_labels_and_live_tooltip_details() {
        let mut s = Settings::default();
        s.other_formats = false;
        let mut assoc = AssociationStatus {
            supported: true,
            executable: r"D:\Apps\Marklore-portable.EXE".into(),
            startup: LoginStatus::OtherCopy,
            portable: PortableStatus::On,
            tray_available: true,
            ..AssociationStatus::default()
        };
        for (query, key, win_only) in [
            ("关联", "register-markdown", true),
            ("diff", "other-formats", false),
            ("marklore-portable.exe", "register-markdown", true),
            ("未注册", "register-markdown", true),
            ("已关闭", "other-formats", false),
            ("关闭窗口后留在托盘", "close-to-tray", true),
            ("启动项指向其他版本", "start-at-login", true),
            ("数据位于程序旁", "portable-mode", true),
            ("完全退出", "tray", true),
        ] {
            let hits = search_rows(query, &s, &assoc);
            if cfg!(target_os = "macos") && win_only {
                assert!(hits.is_empty(), "{query}");
                continue;
            }
            assert_eq!(hits.len(), 1, "{query}");
            assert_eq!(hits[0].page, PageId::System);
            assert_eq!(hits[0].rows.len(), 1, "{query}");
            assert_eq!(hits[0].rows[0].key, key);
            assert!(!row_note_for_key(key, &s).is_empty());
        }
        let note = info_note("register-markdown", &s, &assoc);
        assert!(note.starts_with(row_note_for_key("register-markdown", &s)));
        assert!(note.ends_with(&assoc.executable));
        assoc.registered = true;
        assert!(info_note("register-markdown", &s, &assoc).contains("注册指向其他版本"));
        #[cfg(not(target_os = "macos"))]
        {
            let mgmt_hits = search_rows("Windows 启动管理", &s, &assoc);
            assert_eq!(mgmt_hits.len(), 1);
            assert_eq!(mgmt_hits[0].rows[0].key, "startup-management");
        }
        #[cfg(target_os = "macos")]
        assert!(search_rows("Windows 启动管理", &s, &assoc).is_empty());
        assert!(info_note("startup-management", &s, &assoc).contains("更新路径"));
        assoc.startup = LoginStatus::Unavailable;
        assert_eq!(info_note("startup-management", &s, &assoc), "仅 Windows 支持启动应用设置");

        assoc.data_dir = DataDirInfo {
            path: r"C:\Users\me\AppData\Roaming\Marklore".into(),
            source: DataSource::AppData,
            foreign_appdata_notice: None,
        };
        let data_note = info_note("data-dir", &s, &assoc);
        assert!(data_note.contains("用户数据目录"));
        assert!(data_note.contains(r"C:\Users\me\AppData\Roaming\Marklore"));
        assert!(search_rows("用户数据目录", &s, &assoc).iter().any(|g| g.rows.iter().any(|r| r.key == "data-dir")));
        assert!(search_rows("AppData\\Roaming\\Marklore", &s, &assoc).iter().any(|g| g.rows.iter().any(|r| r.key == "data-dir")));

        assoc.data_dir = DataDirInfo {
            path: r"D:\Apps\Marklore".into(),
            source: DataSource::ExeDir,
            foreign_appdata_notice: Some(FOREIGN_APPDATA_NOTICE),
        };
        let fallback_note = info_note("data-dir", &s, &assoc);
        assert!(fallback_note.contains("程序所在文件夹"));
        assert!(fallback_note.contains(FOREIGN_APPDATA_NOTICE));
        assert!(search_rows("已有其他程序的文件", &s, &assoc).iter().any(|g| g.rows.iter().any(|r| r.key == "data-dir")));

        assoc.portable = PortableStatus::Unavailable;
        assoc.data_dir = DataDirInfo {
            path: r"D:\Temp\ml-data".into(),
            source: DataSource::Env,
            foreign_appdata_notice: None,
        };
        assert!(info_note("portable-mode", &s, &assoc).contains("MARKLORE_DATA_DIR"));
    }

    #[test]
    fn search_finds_assistants_by_label_and_live_details() {
        use crate::ai_settings::Connection;
        use marklore_ai::connect::{Kind, State, Status};
        let conn = |kind, file: &str| Connection {
            status: Status { kind, file: file.into(), installed: true, state: State::None },
            sessions: 0,
        };
        crate::ai_settings::seed_snapshot(vec![
            conn(Kind::Claude, r"C:\cfg\.claude.json"),
            conn(Kind::Codex, r"C:\cfg\codex\config.toml"),
        ]);
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        for (query, info) in [
            ("Claude Code", "ai-connect-claude"),
            ("codex", "ai-connect-codex"),
            ("config.toml", "ai-connect-codex"),
            (".claude.json", "ai-connect-claude"),
        ] {
            let hits = search_rows(query, &s, &assoc);
            assert!(hits.iter().any(|g| g.page == PageId::Ai && g.rows.iter().any(|r| r.key == "ai-connect")), "{query}");
            assert_eq!(hit_info_key("ai-connect", query), info);
        }
        assert_eq!(hit_info_key("ai-libraries", "codex"), "ai-libraries");
        assert!(search_rows("config.yaml", &s, &assoc).is_empty());
    }

    #[test]
    fn search_matches_name_and_note_case_insensitively() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        let search_rows = |query| super::search_rows(query, &s, &assoc);
        assert!(search_rows("   ").is_empty());

        let font_hits = search_rows("字体");
        assert!(font_hits.iter().any(|g| g.page == PageId::Reading));

        let size_hits = search_rows("字号");
        assert!(size_hits.iter().any(|g| g.page == PageId::Reading));
        assert!(size_hits.iter().any(|g| g.page == PageId::Appearance));

        let typora_hits = search_rows("typora");
        assert_eq!(typora_hits.len(), 1);
        assert_eq!(typora_hits[0].page, PageId::Editing);
        assert_eq!(typora_hits[0].rows[0].key, "literal-typing");

        // HTML contents is chosen in the export dialog, not in settings.
        assert!(search_rows("HTML").is_empty());

        assert!(search_rows("no-such-setting-xyz").is_empty());

        let hidden_hits = search_rows("行高");
        assert!(hidden_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "reading-style"));

        let weight_hits = search_rows("宋体笔画");
        assert!(weight_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "text-weight"));

        let tr_hits = search_rows("文字渲染");
        assert!(tr_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "text-rendering"));

        let tpl_hits = search_rows("默认属性");
        assert!(tpl_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "property-template"));

        let new_prop_hits = search_rows("新笔记自带属性");
        assert!(new_prop_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "new-note-properties"));

        let stamp_hits = search_rows("修改时间");
        assert!(stamp_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "stamp-modified"));
        for query in ["粗体", "bold", if cfg!(target_os = "macos") { "⌘b" } else { "ctrl+b" }] {
            assert!(search_rows(query).iter().any(|g| g.page == PageId::Shortcuts && g.rows.iter().any(|r| r.key == "keys-bold")), "{query}");
        }
        for key in ["当前顶栏已开启宽栏，正文宽度以宽栏为准", "顶栏开启宽栏时会覆盖此设置"] {
            assert!(marklore_core::i18n::lookup_en(key).unwrap().contains("top bar"), "{key}");
        }
        let cjk_hits = search_rows("中文旁的粗体与斜体");
        assert!(cjk_hits.iter().flat_map(|g| &g.rows).any(|r| r.key == "cjk-emphasis"));
    }

    #[test]
    fn apply_setting_kv_updates_implemented_fields() {
        let mut s = Settings::default();
        apply_setting_kv(&mut s, "typeface", "serif").unwrap();
        assert_eq!(s.typeface, Typeface::Serif);
        apply_setting_kv(&mut s, "body-size", "22").unwrap();
        assert_eq!(s.body_size, 22);
        apply_setting_kv(&mut s, "color-theme", "dark").unwrap();
        assert_eq!(s.theme, Theme::Dark);
        apply_setting_kv(&mut s, "interface-language", "en").unwrap();
        assert_eq!(s.language, crate::settings::Language::En);
        apply_setting_kv(&mut s, "language", "zh").unwrap();
        assert_eq!(s.language, crate::settings::Language::Zh);
        apply_setting_kv(&mut s, "interface-language", "auto").unwrap();
        assert_eq!(s.language, crate::settings::Language::Auto);
        assert!(apply_setting_kv(&mut s, "interface-language", "fr").is_err());
        apply_setting_kv(&mut s, "text-rendering", "grayscale").unwrap();
        assert_eq!(s.text_rendering, TextRendering::Grayscale);
        apply_setting_kv(&mut s, "text-rendering", "subpixel").unwrap();
        assert_eq!(s.text_rendering, TextRendering::Subpixel);
        assert!(apply_setting_kv(&mut s, "text-rendering", "lcd").is_err());
        apply_setting_kv(&mut s, "table-style", "grid").unwrap();
        assert_eq!(s.table_style, TableStyle::Grid);
        apply_setting_kv(&mut s, "table-width", "full").unwrap();
        assert_eq!(s.table_width, TableWidth::Full);
        apply_setting_kv(&mut s, "library-placement", "right").unwrap();
        assert_eq!(s.library_placement, LibraryPlacement::Right);
        apply_setting_kv(&mut s, "literal-typing", "true").unwrap();
        assert!(!s.type_markdown);
        apply_setting_kv(&mut s, "rich-edit", "false").unwrap();
        assert!(!s.rich_edit);
        apply_setting_kv(&mut s, "rich-edit", "toggle").unwrap();
        assert!(s.rich_edit);
        assert!(apply_setting_kv(&mut s, "rich-edit", "bogus").is_err());
        apply_setting_kv(&mut s, "edit-split", "true").unwrap();
        assert!(s.edit_split);
        apply_setting_kv(&mut s, "edit-split", "toggle").unwrap();
        assert!(!s.edit_split);
        assert!(apply_setting_kv(&mut s, "edit-split", "bogus").is_err());
        apply_setting_kv(&mut s, "show-source-button", "true").unwrap();
        assert!(s.show_source_button);
        apply_setting_kv(&mut s, "show-source-button", "toggle").unwrap();
        assert!(!s.show_source_button);
        assert!(apply_setting_kv(&mut s, "show-source-button", "bogus").is_err());
        apply_setting_kv(&mut s, "formula-edit", "display-popover").unwrap();
        assert_eq!(s.formula_edit, crate::settings::FormulaEditMode::DisplayPopover);
        apply_setting_kv(&mut s, "formula-edit", "inline").unwrap();
        assert_eq!(s.formula_edit, crate::settings::FormulaEditMode::Inline);
        assert!(apply_setting_kv(&mut s, "formula-edit", "unknown").is_err());
        s.wide = true;
        apply_setting_kv(&mut s, "reset-typography", "").unwrap();
        let def = Settings::default();
        assert_eq!(s.body_size, def.body_size);
        assert_eq!(s.typeface, def.typeface);
        assert_eq!(s.weight, def.weight);
        assert_eq!(s.reading_style, def.reading_style);
        assert_eq!(s.column_width, def.column_width);
        assert!(s.wide);
        // Resetting typography leaves theme, table, and layout settings intact.
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.table_style, TableStyle::Grid);
        assert_eq!(s.table_width, TableWidth::Full);
        assert_eq!(s.library_placement, LibraryPlacement::Right);

        apply_setting_kv(&mut s, "body-size", "in").unwrap();
        assert_eq!(s.body_size, 19);
        apply_setting_kv(&mut s, "body-size", "out").unwrap();
        assert_eq!(s.body_size, 18);
        apply_setting_kv(&mut s, "body-size", "100").unwrap();
        assert_eq!(s.body_size, BODY_SIZE_MAX);
        apply_setting_kv(&mut s, "body-size", "1").unwrap();
        assert_eq!(s.body_size, BODY_SIZE_MIN);
        apply_setting_kv(&mut s, "body-size", "reset").unwrap();
        assert_eq!(s.body_size, BODY_SIZE_DEFAULT);

        apply_setting_kv(&mut s, "preview-size", "in").unwrap();
        assert_eq!(s.preview_size, 19);
        apply_setting_kv(&mut s, "preview-size", "out").unwrap();
        assert_eq!(s.preview_size, 18);
        apply_setting_kv(&mut s, "preview-size", "99").unwrap();
        assert_eq!(s.preview_size, PREVIEW_SIZE_MAX);
        apply_setting_kv(&mut s, "preview-size", "reset").unwrap();
        assert_eq!(s.preview_size, PREVIEW_SIZE_DEFAULT);

        apply_setting_kv(&mut s, "export-toc", "false").unwrap();
        assert!(!s.export_toc);
        apply_setting_kv(&mut s, "export-toc", "toggle").unwrap();
        assert!(s.export_toc);
        apply_setting_kv(&mut s, "group-counts", "true").unwrap();
        assert!(s.group_counts);
        apply_setting_kv(&mut s, "group-counts", "toggle").unwrap();
        assert!(!s.group_counts);
        apply_setting_kv(&mut s, "reading-format", "true").unwrap();
        assert!(s.reading_format);
        apply_setting_kv(&mut s, "reading-format", "false").unwrap();
        assert!(!s.reading_format);
        apply_setting_kv(&mut s, "reading-format", "toggle").unwrap();
        assert!(s.reading_format);
        apply_setting_kv(&mut s, "other-formats", "true").unwrap();
        assert!(s.other_formats);
        apply_setting_kv(&mut s, "other-formats", "false").unwrap();
        assert!(!s.other_formats);
        apply_setting_kv(&mut s, "other-formats", "toggle").unwrap();
        assert!(s.other_formats);
        assert!(apply_setting_kv(&mut s, "reading-format", "bogus").is_err());
        apply_setting_kv(&mut s, "new-note-properties", "true").unwrap();
        assert!(s.new_note_properties);
        apply_setting_kv(&mut s, "new-note-properties", "toggle").unwrap();
        assert!(!s.new_note_properties);
        assert!(apply_setting_kv(&mut s, "new-note-properties", "bogus").is_err());
        apply_setting_kv(&mut s, "property-template", "title: {title}\\ncreated: {date}").unwrap();
        assert_eq!(s.property_template, "title: {title}\ncreated: {date}");
        apply_setting_kv(&mut s, "property-template", "\"\"").unwrap();
        assert_eq!(s.property_template, "");
        apply_setting_kv(&mut s, "stamp-modified", "true").unwrap();
        assert!(s.stamp_modified);
        apply_setting_kv(&mut s, "stamp-modified", "toggle").unwrap();
        assert!(!s.stamp_modified);
        assert!(apply_setting_kv(&mut s, "stamp-modified", "bogus").is_err());
        apply_setting_kv(&mut s, "cjk-emphasis", "true").unwrap();
        assert!(s.cjk_emphasis);
        apply_setting_kv(&mut s, "cjk-emphasis", "false").unwrap();
        assert!(!s.cjk_emphasis);
        apply_setting_kv(&mut s, "cjk-emphasis", "toggle").unwrap();
        assert!(s.cjk_emphasis);
        assert!(apply_setting_kv(&mut s, "cjk-emphasis", "bogus").is_err());
        apply_setting_kv(&mut s, "index-excerpt", "hover").unwrap();
        assert_eq!(s.index_excerpt, crate::settings::IndexExcerptMode::Hover);
        apply_setting_kv(&mut s, "index-excerpt", "below").unwrap();
        assert_eq!(s.index_excerpt, crate::settings::IndexExcerptMode::Below);
        assert!(apply_setting_kv(&mut s, "index-excerpt", "inline").is_err());
        let (opts, ix) = row_select_options("index-excerpt", &s).unwrap();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].label, "显示在标题下方");
        assert_eq!(opts[1].label, "悬停时显示");
        assert_eq!(ix, 0);
        let hits = search_rows("目录页摘要", &s, &AssociationStatus::default());
        assert!(hits.iter().any(|g| g.page == PageId::Navigation && g.rows.iter().any(|r| r.key == "index-excerpt")));
        apply_setting_kv(&mut s, "preview-mark", "underline").unwrap();
        assert_eq!(s.preview_mark, crate::settings::PreviewMark::Underline);
        assert!(apply_setting_kv(&mut s, "preview-mark", "halo").is_err());
        let (opts, ix) = row_select_options("preview-mark", &s).unwrap();
        assert_eq!(opts.iter().map(|o| o.label.as_ref()).collect::<Vec<_>>(), ["收拢的框", "下划线"]);
        assert_eq!(ix, 1);
        assert!(apply_setting_kv(&mut s, "typeface", "comic-sans").is_err());
    }

    #[test]
    fn collapsible_groups_start_collapsed_and_toggle() {
        let collapsible: Vec<&str> = GROUPS
            .iter()
            .filter(|g| g.collapsible)
            .map(|g| g.id)
            .collect();
        assert_eq!(
            collapsible,
            vec!["appearance-advanced", "reading-fonts", "reading-advanced"]
        );
        let mut panel = SettingsPanelState::new(PageId::Appearance);
        assert!(!panel.is_group_expanded("appearance-advanced"));
        assert!(panel.toggle_group("appearance-advanced"));
        assert!(panel.is_group_expanded("appearance-advanced"));
        assert!(!panel.toggle_group("appearance-advanced"));
        assert!(!panel.is_group_expanded("appearance-advanced"));
        panel.set_group_expanded("reading-fonts", true);
        assert!(panel.is_group_expanded("reading-fonts"));
        panel.set_group_expanded("reading-fonts", false);
        assert!(!panel.is_group_expanded("reading-fonts"));
    }

    #[test]
    fn hard_dependencies_disable_children_keeping_stored_values() {
        let mut s = Settings::default();
        s.rich_edit = false;
        s.type_markdown = false;
        s.edit_split = true;
        s.formula_edit = crate::settings::FormulaEditMode::Inline;
        assert!(is_key_disabled("literal-typing", &s));
        assert!(is_key_disabled("formula-edit", &s));
        assert!(is_key_disabled("edit-split", &s));
        assert!(!is_key_disabled("show-source-button", &s));
        assert!(!is_key_disabled("property-template", &s));
        assert!(!s.type_markdown);
        assert!(s.edit_split);
        assert_eq!(s.formula_edit, crate::settings::FormulaEditMode::Inline);
        for key in ["literal-typing", "formula-edit", "edit-split"] {
            let row = ROWS.iter().find(|r| r.key == key).unwrap();
            assert_eq!(row.parent, Some("rich-edit"));
            assert!(dynamic_note(row, &s).contains("保留已存选项"));
        }

        s.outline_placement = crate::settings::OutlinePlacement::Hidden;
        assert!(is_key_disabled("outline-anchors", &s));
        assert!(row_note_for_key("outline-anchors", &s).contains("保留已存选项"));
        s.outline_placement = crate::settings::OutlinePlacement::Left;
        assert!(!is_key_disabled("outline-anchors", &s));
    }

    #[test]
    fn history_buttons_switch_preserves_serialized_values() {
        let mut s = Settings::default();
        assert!(!s.show_history_buttons);
        assert!(appearance::is_switch_key("history-buttons"));
        assert!(row_select_options("history-buttons", &s).is_none());
        apply_setting_kv(&mut s, "history-buttons", "toggle").unwrap();
        assert!(s.show_history_buttons);
        assert!(s.serialize().contains("history_buttons=visible\n"));
        apply_setting_kv(&mut s, "history-buttons", "false").unwrap();
        assert!(!s.show_history_buttons);
        assert!(s.serialize().contains("history_buttons=hidden\n"));
    }

    #[test]
    fn open_notes_chooses_between_a_new_and_the_current_tab() {
        let mut s = Settings::default();
        assert!(!s.open_in_current_tab);
        for (ix, value) in ["new-tab", "current-tab"].into_iter().enumerate() {
            apply_setting_kv(&mut s, "open-notes", value).unwrap();
            assert_eq!(s.open_in_current_tab, value == "current-tab");
            let (opts, chosen) = row_select_options("open-notes", &s).unwrap();
            assert_eq!((opts.len(), chosen, opts[ix].value.as_ref()), (2, ix, value));
            assert!(s.serialize().contains(&format!("open_notes={value}\n")));
            assert_eq!(Settings::parse(&s.serialize()).open_in_current_tab, s.open_in_current_tab);
        }
        assert!(apply_setting_kv(&mut s, "open-notes", "window").is_err());
        for query in ["标签页", "opening notes", "current tab"] {
            let hits = search_rows(query, &s, &AssociationStatus::default());
            assert!(hits.iter().any(|g| g.page == PageId::Navigation && g.rows.iter().any(|r| r.key == "open-notes")), "{query}");
        }
    }

    #[test]
    fn settings_round_trip_preserves_all_keys_byte_for_byte() {
        let mut s = Settings::default();
        s.body_size = 22;
        s.theme = Theme::Dark;
        s.typeface = Typeface::Serif;
        s.wide = true;
        s.rich_edit = false;
        s.type_markdown = false;
        s.edit_split = true;
        s.show_source_button = true;
        s.show_history_buttons = true;
        s.export_toc = false;
        s.reading_format = true;
        s.cjk_emphasis = true;
        s.text_rendering = TextRendering::Grayscale;
        s.unknown_keys.push(("custom_legacy_flag".into(), "keep_me".into()));
        let first = s.serialize();
        let parsed = Settings::parse(&first);
        assert_eq!(parsed.serialize(), first);
    }

    #[test]
    fn search_synonyms_cover_old_page_names_and_collapsed_groups() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        let has_hit = |query: &str, page: PageId, key: &str| {
            search_rows(query, &s, &assoc)
                .iter()
                .any(|g| g.page == page && g.rows.iter().any(|r| r.key == key))
        };
        assert!(has_hit("批注", PageId::Reading, "reading-format"));
        assert!(has_hit("表格", PageId::Reading, "table-style"));
        assert!(has_hit("表格", PageId::Reading, "table-width"));
        assert!(has_hit("主题与语言", PageId::Appearance, "color-theme"));
        assert!(has_hit("主题与语言", PageId::Appearance, "text-rendering"));
        assert!(has_hit("布局与侧栏", PageId::Appearance, "library-placement"));
        assert!(has_hit("布局与侧栏", PageId::Appearance, "outline-placement"));
        assert!(has_hit("导航范围", PageId::Navigation, "navigation-scope"));
        #[cfg(not(target_os = "macos"))]
        assert!(has_hit("后台与系统", PageId::System, "tray"));
        assert!(has_hit("文字抗锯齿", PageId::Appearance, "text-rendering"));
        assert!(has_hit("字体下载", PageId::Reading, "font-packs"));
        assert!(is_collapsible_group("appearance-advanced"));
        assert!(is_collapsible_group("reading-fonts"));
        assert!(is_collapsible_group("reading-advanced"));
    }

    #[test]
    fn page_id_from_name_resolves_ids_labels_and_aliases() {
        assert_eq!(PageId::from_name("settings-reading"), Some(PageId::Reading));
        assert_eq!(PageId::from_name("主题与语言"), Some(PageId::Appearance));
        assert_eq!(PageId::from_name("tables"), Some(PageId::Reading));
        assert_eq!(PageId::from_name("sidebar"), Some(PageId::Appearance));
        assert_eq!(PageId::from_name("export"), Some(PageId::Reading));
        assert_eq!(PageId::from_name("settings-annotation"), Some(PageId::Reading));
        assert_eq!(PageId::from_name("nav"), Some(PageId::Navigation));
        assert_eq!(PageId::from_name("editing"), Some(PageId::Editing));
        assert_eq!(PageId::from_name("desktop"), Some(PageId::System));
        assert_eq!(PageId::from_name("system"), Some(PageId::System));
        assert_eq!(PageId::from_name("ai"), Some(PageId::Ai));
    }

    #[test]
    fn committed_settings_search_ignores_uncommitted_ime_preedit() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        let raw_only_preedit = crate::find::committed_input_text("字体", &Some(0.."字体".len()));
        assert_eq!(raw_only_preedit.as_ref(), "");
        assert!(raw_only_preedit.trim().is_empty());

        let with_suffix_preedit = crate::find::committed_input_text("字体pinyin", &Some("字体".len().."字体pinyin".len()));
        assert_eq!(with_suffix_preedit.as_ref(), "字体");
        let hits = search_rows(with_suffix_preedit.as_ref(), &s, &assoc);
        assert!(hits.iter().any(|g| g.rows.iter().any(|r| r.key == "ui-font")));
    }

    #[test]
    fn search_is_bilingual_in_both_languages() {
        let s = Settings::default();
        let assoc = AssociationStatus {
            portable: PortableStatus::On,
            ..AssociationStatus::default()
        };
        let has_hit = |query: &str, page: PageId, key: &str| {
            search_rows(query, &s, &assoc)
                .iter()
                .any(|g| g.page == page && g.rows.iter().any(|r| r.key == key))
        };
        // English queries match names, notes, and live desktop notes regardless of active language
        assert!(has_hit("body font", PageId::Reading, "typeface"));
        assert!(has_hit("smooth scrolling", PageId::Reading, "smooth-scroll"));
        assert!(has_hit("preview place mark", PageId::Reading, "preview-mark"));
        assert!(has_hit("预览定位", PageId::Reading, "preview-mark"));
        assert!(has_hit("formula editing", PageId::Editing, "formula-edit"));
        assert!(has_hit("Source\" button in top bar", PageId::Editing, "show-source-button"));
        assert!(has_hit("顶栏显示", PageId::Editing, "show-source-button"));
        assert!(has_hit("breadcrumb", PageId::Navigation, "show-breadcrumb"));
        #[cfg(not(target_os = "macos"))]
        assert!(has_hit("restarts when toggled", PageId::System, "portable-mode"));
        // Chinese queries match the same rows
        assert!(has_hit("正文字体", PageId::Reading, "typeface"));
        assert!(has_hit("平滑滚动", PageId::Reading, "smooth-scroll"));
        #[cfg(not(target_os = "macos"))]
        assert!(has_hit("数据位于程序旁", PageId::System, "portable-mode"));
    }

    #[test]
    fn macos_hides_windows_only_settings_rows() {
        let win_only = [
            "close-to-tray",
            "start-at-login",
            "startup-management",
            "tray",
            "register-markdown",
            "portable-mode",
        ];
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        for key in win_only {
            let row = ROWS.iter().find(|r| r.key == key).expect(key);
            assert_eq!(row.implemented, !cfg!(target_os = "macos"), "row={key}");
            if cfg!(target_os = "macos") {
                assert!(
                    !search_rows(row.name, &s, &assoc)
                        .iter()
                        .any(|g| g.rows.iter().any(|r| r.key == key)),
                    "hidden row {key} leaked into search results"
                );
            }
        }
        for kept in ["startup-tabs", "other-formats", "data-dir", "showcase-library"] {
            assert!(ROWS.iter().find(|r| r.key == kept).expect(kept).implemented);
        }
    }

    #[test]
    fn characterize_settings_modal_size_across_viewports() {
        use gpui::{px, size};
        assert_eq!(modal_size(size(px(1280.0), px(800.0))), (640.0, 520.0));
        assert_eq!(modal_size(size(px(720.0), px(560.0))), (640.0, 512.0));
        assert_eq!(modal_size(size(px(520.0), px(480.0))), (488.0, 432.0));
        assert_eq!(modal_size(size(px(260.0), px(220.0))), (280.0, 240.0));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_settings_modal_frame_scrim_popups_focus_and_keys() {
        use gpui::{Bounds, Modifiers, MouseButton, point, px, size};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-settings-frame-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        let (tab0_id, ed_focus) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.new_note(w, cx);
                let fh = s.tabs[1].editor().unwrap().read(cx).focus.clone();
                w.focus(&fh, cx);
                (s.tabs[0].id, fh)
            })
        });
        vcx.run_until_parked();
        let tab0_center = vcx.update(|_, cx| {
            shell.read(cx).tab_bounds_of(tab0_id).expect("tab0 bounds").center()
        });

        // Open Settings: focus moves to settings_focus.handle.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shell.read(cx).settings_focus_handle().is_focused(w));
        });

        // Geometry across 1280x800, 720x560, and narrow 520x480 (< 560 px).
        for (vw, vh, exp) in [
            (1280.0, 800.0, Bounds::new(point(px(320.0), px(140.0)), size(px(640.0), px(520.0)))),
            (720.0, 560.0, Bounds::new(point(px(40.0), px(24.0)), size(px(640.0), px(512.0)))),
            (520.0, 480.0, Bounds::new(point(px(16.0), px(24.0)), size(px(488.0), px(432.0)))),
        ] {
            vcx.simulate_resize(size(px(vw), px(vh)));
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            let scrim_b = vcx.debug_bounds("dialog-scrim").expect("settings scrim");
            let card_b = vcx.debug_bounds("settings-dialog").expect("settings card");
            assert_eq!(scrim_b, Bounds::new(point(px(0.0), px(0.0)), size(px(vw), px(vh))));
            assert_eq!(card_b, exp);
        }

        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Select popup & info tooltip stack above the frame; clicking backdrop closes only select.
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.toggle_settings_select("color-theme", cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.debug_bounds("settings-select-backdrop"),
            Some(Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0))))
        );
        assert!(vcx.debug_bounds("settings-select-popup").is_some());
        vcx.simulate_click(point(px(12.0), px(12.0)), Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.as_ref().unwrap().open_select.is_none());
            assert!(s.settings_panel.is_some());
        });

        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.show_settings_info("group-counts", false, cx));
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("settings-info-tooltip").is_some());
        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| s.hide_all_settings_info(cx));
        });
        vcx.run_until_parked();

        // Tab & Shift+Tab order: Close -> Search -> Nav(Appearance) -> ..., wrapping backward.
        let order: Vec<String> = vcx.update(|_, cx| {
            super::script_focus_order(shell.read(cx))
                .split(',')
                .map(str::to_string)
                .collect()
        });
        assert!(order.len() >= 10, "{order:?}");
        assert_eq!(&order[..3], &["close", "search", "nav:settings-appearance"]);

        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)), "close");
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)), "search");
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)),
            "nav:settings-appearance"
        );
        vcx.simulate_keystrokes("shift-tab shift-tab shift-tab");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)),
            *order.last().unwrap()
        );
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)), "close");

        // Escape priority: closes open select first, clears search second, closes Settings third.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                focus::apply_focus_target(
                    s,
                    FocusTarget::Select("color-theme"),
                    Some("color-theme"),
                    w,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| {
            shell.read(cx).settings_panel.as_ref().unwrap().open_select.is_some()
        }));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.is_some());
            assert!(s.settings_panel.as_ref().unwrap().open_select.is_none());
        });

        vcx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.settings_search.update(cx, |f, cx| f.set_text("theme", cx));
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.is_some());
            assert!(s.settings_search.read(cx).committed_text().is_empty());
            assert!(s.settings_search.read(cx).is_focused(w));
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(shell.read(cx).settings_panel.is_none());
            assert!(ed_focus.is_focused(w));
        });

        // Reopen: Enter on Close closes Settings; scrim occludes tab0 and outside click closes Settings.
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab enter");
        vcx.run_until_parked();
        assert!(vcx.update(|w, cx| shell.read(cx).settings_panel.is_none() && ed_focus.is_focused(w)));

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
        });
        vcx.run_until_parked();

        vcx.simulate_mouse_down(tab0_center, MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(tab0_center, MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.is_some());
            assert!(s.tab_ext.menu.is_none());
            assert_eq!(s.active, Some(1));
        });

        let inside = vcx.debug_bounds("settings-dialog").unwrap().origin + point(px(16.0), px(16.0));
        vcx.simulate_click(inside, Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).settings_panel.is_some()));

        vcx.simulate_click(tab0_center, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.is_none());
            assert_eq!(s.active, Some(1));
            assert!(ed_focus.is_focused(w));
        });
    }

    #[test]
    fn pin_settings_search_group_and_row_order_unicode_and_mixed_case() {
        let s = Settings::default();
        let assoc = AssociationStatus::default();
        let shape = |query: &str| -> Vec<(PageId, Vec<&'static str>)> {
            search_rows(query, &s, &assoc)
                .into_iter()
                .map(|g| (g.page, g.rows.into_iter().map(|r| r.key).collect()))
                .collect()
        };

        // Mixed-case English query preserves PageId::ALL group order and row order.
        let smooth = shape("SmOoTh ScRoLlInG");
        assert_eq!(smooth, vec![(PageId::Reading, vec!["smooth-scroll"])]);

        // Mixed-case "FoNt" matches in PageId::ALL order without duplicating rows.
        let html = shape("FoNt");
        assert!(!html.is_empty());
        let pages: Vec<PageId> = html.iter().map(|(p, _)| *p).collect();
        let mut sorted_pages = pages.clone();
        sorted_pages.sort_by_key(|p| PageId::ALL.iter().position(|x| x == p).unwrap());
        assert_eq!(pages, sorted_pages);

        // Unicode Chinese query matches multiple groups in PageId::ALL order (Appearance, Reading, System).
        let font_groups = shape("字体");
        let font_pages: Vec<PageId> = font_groups.iter().map(|(p, _)| *p).collect();
        assert_eq!(font_pages, vec![PageId::Appearance, PageId::Reading, PageId::System]);
        assert!(font_groups[0].1.contains(&"ui-font"));
        assert!(font_groups[1].1.contains(&"typeface"));

        let body_font = shape("正文字体");
        assert_eq!(body_font[0].0, PageId::Reading);
        assert_eq!(body_font[0].1[0], "typeface");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn shortcut_page_scrolls_with_the_page_keys_and_opens_a_found_key() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings = std::env::temp_dir().join(format!("marklore-settings-keys-{}.cfg", std::process::id()));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, settings, window, cx)
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_settings(Some(PageId::Shortcuts), w, cx));
        });
        vcx.run_until_parked();
        let offset = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| shell.read(cx).settings_panel.as_ref().unwrap().pane_scroll.offset().y)
        };
        assert_eq!(offset(vcx), px(0.0));
        vcx.simulate_keystrokes("pagedown");
        vcx.run_until_parked();
        assert!(offset(vcx) < px(-200.0));
        vcx.simulate_keystrokes("pageup pageup");
        vcx.run_until_parked();
        assert_eq!(offset(vcx), px(0.0));

        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.pick_settings_search_hit(PageId::Shortcuts, "keys-proposal-exit", w, cx);
            });
        });
        for _ in 0..3 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        vcx.update(|_, cx| {
            let panel = shell.read(cx).settings_panel.as_ref().unwrap();
            assert_eq!(panel.highlighted_row, Some("keys-proposal-exit"));
            let pane = panel.pane_bounds.borrow().unwrap();
            let row = panel.row_bounds.borrow()["keys-proposal-exit"];
            assert!(row.top() >= pane.top() && row.bottom() <= pane.bottom(), "{row:?} in {pane:?}");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_long_select_list_opens_and_moves_with_the_highlighted_line_in_view() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings = std::env::temp_dir().join(format!("marklore-settings-list-{}.cfg", std::process::id()));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(None, Default::default(), style, "test", 18, settings, window, cx)
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| s.open_settings(Some(PageId::Appearance), w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                focus::apply_focus_target(s, focus::FocusTarget::Select("color-theme"), Some("color-theme"), w, cx);
                let panel = s.settings_panel.as_mut().unwrap();
                let anchor = panel.select_anchors.borrow()["color-theme"];
                let options = (0..60)
                    .map(|i| SelectOption::grouped(format!("v{i}"), format!("Line {i}"), format!("Group {}", i / 20), false))
                    .collect();
                panel.open_select = Some(OpenSelect::new("color-theme", options, 45, anchor));
                cx.notify();
            });
        });
        // Three groups of twenty lines; the font probe is the first child.
        let assert_shown = |vcx: &mut gpui::VisualTestContext, line: usize| {
            for _ in 0..2 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
            vcx.update(|_, cx| {
                let sel = shell.read(cx).settings_panel.as_ref().unwrap().open_select.as_ref().unwrap();
                assert_eq!(sel.highlighted_ix, line);
                let row = sel.scroll.bounds_for_item(1 + line + line / 20 + 1).unwrap() + sel.scroll.offset();
                let list = sel.scroll.bounds();
                let slack = px(0.5);
                assert!(
                    row.top() + slack >= list.top() && row.bottom() <= list.bottom() + slack,
                    "{line}: {row:?} in {list:?}"
                );
            });
        };
        assert_shown(vcx, 45);
        vcx.simulate_keystrokes("end");
        assert_shown(vcx, 59);
        for _ in 0..15 {
            vcx.simulate_keystrokes("up");
        }
        assert_shown(vcx, 44);
        vcx.simulate_keystrokes("home");
        assert_shown(vcx, 0);
        for _ in 0..25 {
            vcx.simulate_keystrokes("down");
        }
        assert_shown(vcx, 25);
    }

    #[test]
    fn the_font_chosen_is_offered_while_the_system_fonts_are_read() {
        let mut opts = vec![SelectOption::new("kai", "Kai")];
        reading::append_system_groups(&mut opts, None, false, "family:Marklore Test Kai");
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[1].value, "family:Marklore Test Kai");
        assert_eq!(opts[1].label, "Marklore Test Kai");
        assert!(!opts[1].disabled);
        assert!(opts[2].disabled);

        // Without a system font chosen only the note about the reading follows.
        let mut opts = vec![SelectOption::new("kai", "Kai")];
        reading::append_system_groups(&mut opts, None, false, "kai");
        assert_eq!(opts.len(), 2);
        assert!(opts[1].disabled);

        // Picking the same Chinese font again keeps it the Chinese one.
        let mut s = Settings { typeface: Typeface::System, reading_cjk: "Marklore Test Kai".into(), ..Settings::default() };
        apply_setting_kv(&mut s, "typeface", "family:Marklore Test Kai").unwrap();
        assert_eq!((s.typeface, s.reading_cjk.as_str(), s.reading_latin.as_str()), (Typeface::System, "Marklore Test Kai", ""));
    }

    #[test]
    fn an_open_list_fills_in_and_keeps_its_highlighted_line() {
        let (full, selected) = row_select_options("text-weight", &crate::settings::current()).unwrap();
        let kept = (0..full.len()).rev().find(|&ix| ix != selected).unwrap();
        let mut panel = SettingsPanelState::new(PageId::Reading);
        // Opened with two lines, the second of them highlighted.
        let mut open = OpenSelect::new("text-weight", vec![full[selected].clone(), full[kept].clone()], 0, Bounds::default());
        open.highlighted_ix = 1;
        panel.open_select = Some(open);
        panel.refresh_open_select();
        let open = panel.open_select.as_ref().unwrap();
        assert_eq!(open.options.len(), full.len());
        assert_eq!((open.selected_ix, open.highlighted_ix), (selected, kept));

        // The line is gone from the list: the current choice is highlighted.
        let open = OpenSelect::new("text-weight", vec![SelectOption::new("gone", "Gone")], 0, Bounds::default());
        panel.open_select = Some(open);
        panel.refresh_open_select();
        assert_eq!(panel.open_select.as_ref().unwrap().highlighted_ix, selected);
    }

    #[test]
    fn text_weight_options_and_apply_follow_settings_owner() {
        let (opts, _) = row_select_options("text-weight", &Settings::default()).unwrap();
        let got: Vec<&str> = opts.iter().map(|o| o.value.as_ref()).collect();
        let want: Vec<&str> = TextWeight::CHOICES.iter().map(|(_, val, _)| *val).collect();
        assert_eq!(got, want);
        assert!(!got.contains(&"600"));

        let mut s = Settings::default();
        for key in ["text-weight", "weight"] {
            for (w, val, _) in TextWeight::CHOICES {
                apply_setting_kv(&mut s, key, val).unwrap();
                assert_eq!(s.weight, w, "{key}={val}");
            }
            apply_setting_kv(&mut s, key, "600").unwrap();
            assert_eq!(s.weight, TextWeight::Step(550), "{key}=600");
            for bad in ["250", "650", ""] {
                assert!(apply_setting_kv(&mut s, key, bad).is_err(), "{key}={bad:?}");
            }
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_settings_search_ime_clear_escape_submit_and_result_focus() {
        use gpui::{EntityInputHandler as _, Focusable as _, Modifiers, px, size};

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
            page_scale: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-settings-search-pin-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.open_settings(Some(PageId::Appearance), w, cx);
                let fh = s.settings_search.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
            });
        });
        vcx.run_until_parked();

        // 1. Active IME preedit keeps committed query empty, omits search-clear, and suppresses hit rows.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).settings_search.clone();
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "ziti", None, w, cx));
        });
        vcx.run_until_parked();
        let preedit_order = vcx.update(|_, cx| super::script_focus_order(shell.read(cx)));
        assert!(!preedit_order.contains("search-clear"), "{preedit_order}");
        assert!(!preedit_order.contains("hit:"), "{preedit_order}");

        // Escape during composition cancels preedit only without closing Settings.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_panel.is_some());
            assert_eq!(s.settings_search.read(cx).text, "");
            assert!(s.settings_search.read(cx).marked.is_none());
            assert!(s.settings_search.read(cx).is_focused(w));
        });

        // Commit Unicode query, then start suffix preedit: Enter finishes/commits preedit without submitting a hit.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).settings_search.clone();
            inp.update(cx, |f, cx| {
                f.replace_text_in_range(None, "正文字体", w, cx);
                f.replace_and_mark_text_in_range(None, "abc", None, w, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| shell.read(cx).settings_search.read(cx).committed_text().into_owned()),
            "正文字体"
        );
        assert!(vcx.update(|_, cx| super::script_focus_order(shell.read(cx)).contains("search-clear")));
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_search.read(cx).marked.is_none());
            assert_eq!(s.settings_search.read(cx).committed_text(), "正文字体abc");
            assert!(s.settings_search.read(cx).is_focused(w));
        });
        // Unmark / cancel suffix preedit leaves committed "正文字体".
        vcx.update(|w, cx| {
            let inp = shell.read(cx).settings_search.clone();
            inp.update(cx, |f, cx| {
                f.set_text("正文字体", cx);
                f.replace_and_mark_text_in_range(None, "abc", None, w, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert_eq!(shell.read(cx).settings_search.read(cx).text, "正文字体");
        });

        // 2. Keys into and out of result list: Up/Down stay in search; Tab enters search-clear -> nav -> hit:*; Shift+Tab returns.
        vcx.simulate_keystrokes("down up");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)), "search");

        let hit_order: Vec<String> = vcx.update(|_, cx| {
            super::script_focus_order(shell.read(cx))
                .split(',')
                .map(str::to_string)
                .collect()
        });
        let first_hit_pos = hit_order.iter().position(|x| x.starts_with("hit:")).expect("search hit stop");
        assert_eq!(hit_order[1], "search");
        assert_eq!(hit_order[2], "search-clear");
        assert_eq!(hit_order[first_hit_pos], "hit:typeface");

        for step in 2..=first_hit_pos {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            assert_eq!(
                vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)),
                hit_order[step]
            );
        }
        for step in (1..first_hit_pos).rev() {
            vcx.simulate_keystrokes("shift-tab");
            vcx.run_until_parked();
            assert_eq!(
                vcx.update(|w, cx| super::script_focus_state(shell.read(cx), w, cx)),
                hit_order[step]
            );
        }

        // 3. Clear button click (4 px gap + 24x24 compact box right of input) clears query, removes search-clear & hit stops, and keeps focus on search input.
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let clear_pt = vcx.update(|_, cx| {
            let b = shell
                .read(cx)
                .settings_search
                .read(cx)
                .bounds_for_script()
                .expect("settings search input painted");
            gpui::point(b.right() + px(16.0), b.center().y)
        });
        vcx.simulate_click(clear_pt, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_search.read(cx).text.is_empty());
            assert!(s.settings_search.read(cx).is_focused(w));
            let cleared_order = super::script_focus_order(s);
            assert!(!cleared_order.contains("search-clear"), "{cleared_order}");
            assert!(!cleared_order.contains("hit:"), "{cleared_order}");
        });

        // 4. Submit (Enter) on mixed-case query picks first hit, clears search, and jumps to its control.
        vcx.update(|w, cx| {
            let inp = shell.read(cx).settings_search.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "SmOoTh ScRoLlInG", w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let s = shell.read(cx);
            assert!(s.settings_search.read(cx).text.is_empty());
            assert_eq!(s.settings_panel.as_ref().unwrap().active_page, PageId::Reading);
            assert_eq!(super::script_focus_state(s, w, cx), "select:smooth-scroll");
        });
    }
}
