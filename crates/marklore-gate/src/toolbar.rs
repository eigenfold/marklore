//! Floating editing toolbar shared by Edit and Source.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Div, Entity, FocusHandle, Hsla, KeyBinding,
    MouseButton, Pixels, Point, Size, Stateful, StyleRefinement, Subscription, WeakEntity, Window,
    div, point, px, size,
};
use marklore_core::block_edit::Structure;
use marklore_core::cell::CellRect;
use marklore_core::edit::Caret;
use marklore_core::htmlmark::PaintKind;
use marklore_core::i18n::t;
use marklore_core::{Block, Marks};

use super::Editor;
use crate::bubble::BubbleAction;
use crate::ctxmenu::{ListEdge, ListStep, MenuRow, menu_panel, step_list_cursor};
use crate::floating::{FloatSpec, Side, mount_in_window, place_floating, record_bounds};
use crate::icons::{self, Icon};
use crate::shell_style::{
    editing_toolbar as geom, elevation, radius, space, ui_font,
};
use crate::tooltip::Tooltip;

#[path = "toolbar_commands.rs"]
mod commands;
#[path = "toolbar_form.rs"]
mod form;
#[path = "toolbar_markdown.rs"]
pub(crate) mod markdown;

pub(crate) use commands::apply_source_paint;
pub(crate) use form::ensure_keys_bound as ensure_form_keys_bound;
use form::FormKind;

gpui::actions!(
    toolbar,
    [
        ToggleCode,
        ToggleDetails,
        InsertFootnote,
        ToolbarActivate,
        ToolbarOpenPopup,
        ToolbarEscape,
        ToolbarNext,
        ToolbarPrev,
        ToolbarStepLeft,
        ToolbarStepRight,
        ToolbarSwallow,
        StyleMenuUp,
        StyleMenuDown,
        StyleMenuHome,
        StyleMenuEnd,
        StyleMenuConfirm,
        StyleMenuClose,
    ]
);

pub(crate) fn bind_keys(cx: &mut gpui::App) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-e", ToggleCode, Some("Editor")),
        KeyBinding::new("ctrl-shift-d", ToggleDetails, Some("Editor")),
        KeyBinding::new("ctrl-shift-d", ToggleDetails, Some("SourceView")),
        KeyBinding::new("ctrl-alt-f", InsertFootnote, Some("Editor")),
        KeyBinding::new("ctrl-alt-f", InsertFootnote, Some("SourceView")),
        KeyBinding::new("enter", ToolbarActivate, Some("FormatToolbarButton")),
        KeyBinding::new("space", ToolbarActivate, Some("FormatToolbarButton")),
        KeyBinding::new("down", ToolbarOpenPopup, Some("FormatToolbarButton")),
        KeyBinding::new("shift-f10", ToolbarOpenPopup, Some("FormatToolbarButton")),
        KeyBinding::new("menu", ToolbarOpenPopup, Some("FormatToolbarButton")),
        KeyBinding::new("escape", ToolbarEscape, Some("FormatToolbarButton")),
        KeyBinding::new("tab", ToolbarNext, Some("FormatToolbarButton")),
        KeyBinding::new("shift-tab", ToolbarPrev, Some("FormatToolbarButton")),
        KeyBinding::new("left", ToolbarStepLeft, Some("FormatToolbarButton")),
        KeyBinding::new("right", ToolbarStepRight, Some("FormatToolbarButton")),
        KeyBinding::new("up", ToolbarSwallow, Some("FormatToolbarButton")),
        KeyBinding::new("up", StyleMenuUp, Some("ToolbarStyleMenu")),
        KeyBinding::new("down", StyleMenuDown, Some("ToolbarStyleMenu")),
        KeyBinding::new("home", StyleMenuHome, Some("ToolbarStyleMenu")),
        KeyBinding::new("end", StyleMenuEnd, Some("ToolbarStyleMenu")),
        KeyBinding::new("enter", StyleMenuConfirm, Some("ToolbarStyleMenu")),
        KeyBinding::new("space", StyleMenuConfirm, Some("ToolbarStyleMenu")),
        KeyBinding::new("escape", StyleMenuClose, Some("ToolbarStyleMenu")),
        KeyBinding::new("tab", StyleMenuClose, Some("ToolbarStyleMenu")),
        KeyBinding::new("shift-tab", StyleMenuClose, Some("ToolbarStyleMenu")),
    ]);
}

pub(crate) fn bind_editor_actions(el: Div, cx: &mut Context<Editor>) -> Div {
    el.on_action(cx.listener(|e, _: &ToggleCode, _, cx| {
        if !e.has_l3_modal() { e.run_toggle_code(cx); }
    }))
    .on_action(cx.listener(|e, _: &ToggleDetails, w, cx| {
        if !e.has_l3_modal() { e.run_toggle_details(w, cx); }
    }))
    .on_action(cx.listener(|e, _: &InsertFootnote, w, cx| {
        if !e.has_l3_modal() { e.run_insert_footnote(w, cx); }
    }))
}

#[cfg(feature = "shot")]
thread_local! {
    static RECORD_TOOLBAR_CONTROLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "shot")]
pub(crate) fn enable_toolbar_control_recording() {
    RECORD_TOOLBAR_CONTROLS.set(true);
}

#[derive(Default)]
pub(crate) struct ToolbarState {
    pub(crate) form: Option<form::InsertForm>,
    style_menu: Option<StyleMenuState>,
    /// The table picker under the table button, while open.
    table_picker: Option<(Entity<crate::tablepicker::TablePicker>, Vec<Subscription>)>,
    bounds: ToolbarBounds,
    bar: Option<Entity<ToolbarBar>>,
    /// `Editor::tools_on` for the note, caret and selection it was last asked for.
    on: RefCell<Option<(OnKey, u32)>>,
}

/// What `Editor::tools_on` reads.
#[derive(PartialEq)]
struct OnKey {
    doc_rev: u64,
    caret: Caret,
    anchor: Option<Caret>,
    cells: Option<CellRect>,
    stored_marks: Option<Marks>,
    /// `Some(true)`: the whole note is selected, `Some(false)`: one block is.
    whole_note: Option<bool>,
    editable: bool,
}

struct StyleMenuState {
    origin: Point<Pixels>,
    selected: usize,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

#[derive(Clone, Default)]
struct ToolbarBounds {
    style: Rc<Cell<Option<Bounds<Pixels>>>>,
    highlight: Rc<Cell<Option<Bounds<Pixels>>>>,
    color: Rc<Cell<Option<Bounds<Pixels>>>>,
    table: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(feature = "shot")]
    hits: Rc<std::cell::RefCell<std::collections::HashMap<&'static str, Bounds<Pixels>>>>,
}

#[derive(Clone, PartialEq)]
struct ToolbarAppearance {
    theme: crate::theme::Theme,
    ui_size: u16,
    enabled: u32,
    /// The enabled tools whose style is on at the caret or over the selection.
    on: u32,
    heading: usize,
    style_open: bool,
    history_only: bool,
    highlight: Hsla,
    color: Hsla,
}

struct ToolbarBar {
    editor: WeakEntity<Editor>,
    bounds: ToolbarBounds,
    appearance: ToolbarAppearance,
    focuses: Vec<FocusHandle>,
    focus_subs: Vec<Subscription>,
}

impl ToolbarState {
    pub(crate) fn is_link_form(&self) -> bool {
        self.form
            .as_ref()
            .is_some_and(|form| form.kind == FormKind::Link)
    }
}

#[derive(Clone, Copy)]
enum Action {
    Undo,
    Redo,
    Style,
    Inline(BubbleAction),
    BlockStyle(Structure),
    Details,
    Image,
    Table,
    Code,
    Math,
    Rule,
    Footnote,
    Properties,
}

struct Tool {
    id: &'static str,
    label: &'static str,
    shortcut: &'static str,
    icon: Icon,
    action: Action,
}

impl Tool {
    const fn new(
        id: &'static str,
        label: &'static str,
        shortcut: &'static str,
        icon: Icon,
        action: Action,
    ) -> Self {
        Self {
            id,
            label,
            shortcut,
            icon,
            action,
        }
    }
}

use Action::*;

const STYLE: Tool = Tool::new("style", "段落样式", "", Icon::ChevronDown, Style); // i18n-key
const HISTORY: &[Tool] = &[
    Tool::new("undo", "撤销", "Ctrl+Z", Icon::Undo, Undo), // i18n-key
    Tool::new("redo", "重做", "Ctrl+Shift+Z", Icon::Redo, Redo), // i18n-key
];
const INLINE: &[Tool] = &[
    STYLE,
    Tool::new(
        "bold",
        "粗体", // i18n-key
        "Ctrl+B",
        Icon::Bold,
        Inline(BubbleAction::Bold),
    ),
    Tool::new(
        "italic",
        "斜体", // i18n-key
        "Ctrl+I",
        Icon::Italic,
        Inline(BubbleAction::Italic),
    ),
    Tool::new(
        "strike",
        "删除线", // i18n-key
        "",
        Icon::Strike,
        Inline(BubbleAction::Strike),
    ),
    Tool::new(
        "highlight",
        "高亮", // i18n-key
        "",
        Icon::Highlight,
        Inline(BubbleAction::Highlight),
    ),
    Tool::new(
        "color",
        "文字颜色", // i18n-key
        "",
        Icon::TextColor,
        Inline(BubbleAction::Color),
    ),
    Tool::new(
        "inline",
        "行内代码", // i18n-key
        "Ctrl+E",
        Icon::Code,
        Inline(BubbleAction::Code),
    ),
    Tool::new(
        "inline-math",
        "行内公式", // i18n-key
        "",
        Icon::InlineMath,
        Inline(BubbleAction::InlineMath),
    ),
];
const STRUCTURE: &[Tool] = &[
    Tool::new(
        "bullet",
        "无序列表", // i18n-key
        "",
        Icon::ListBullet,
        BlockStyle(Structure::Bullet),
    ),
    Tool::new(
        "ordered",
        "有序列表", // i18n-key
        "",
        Icon::ListOrdered,
        BlockStyle(Structure::Ordered),
    ),
    Tool::new(
        "task",
        "任务列表", // i18n-key
        "",
        Icon::Task,
        BlockStyle(Structure::Task),
    ),
    Tool::new(
        "quote",
        "引用", // i18n-key
        "",
        Icon::Quote,
        BlockStyle(Structure::Quote),
    ),
    Tool::new(
        "details",
        "折叠块", // i18n-key
        "Ctrl+Shift+D",
        Icon::Details,
        Details,
    ),
];
const INSERT: &[Tool] = &[
    Tool::new(
        "link",
        "插入链接", // i18n-key
        "Ctrl+K",
        Icon::Link,
        Inline(BubbleAction::Link),
    ),
    Tool::new("image", "插入图片", "", Icon::Image, Image), // i18n-key
    Tool::new("table", "插入表格", "", Icon::Table, Table), // i18n-key
    Tool::new("code", "代码块", "", Icon::CodeBlock, Code), // i18n-key
    Tool::new("math", "公式块", "", Icon::MathBlock, Math), // i18n-key
    Tool::new("rule", "分割线", "", Icon::Rule, Rule), // i18n-key
    Tool::new("footnote", "插入脚注", "Ctrl+Alt+F", Icon::Footnote, Footnote), // i18n-key
    Tool::new("properties", "属性", "", Icon::Properties, Properties), // i18n-key
];
const GROUPS: [(&str, &[Tool]); 4] = [
    ("编辑历史", HISTORY), // i18n-key
    ("文字样式", INLINE), // i18n-key
    ("段落结构", STRUCTURE), // i18n-key
    ("插入内容", INSERT), // i18n-key
];
const LEVELS: [(&str, &str); 7] = [
    ("body", "正文"), // i18n-key
    ("h1", "标题 1"), // i18n-key
    ("h2", "标题 2"), // i18n-key
    ("h3", "标题 3"), // i18n-key
    ("h4", "标题 4"), // i18n-key
    ("h5", "标题 5"), // i18n-key
    ("h6", "标题 6"), // i18n-key
];
const TOTAL_TOOLS: usize = HISTORY.len() + INLINE.len() + STRUCTURE.len() + INSERT.len();

const STYLE_MENU_MIN_W: f32 = 112.0;

fn place_style_menu(origin: Point<Pixels>, viewport: Size<Pixels>) -> (Point<Pixels>, Pixels) {
    let spec = FloatSpec {
        gap: space::S1,
        min_width: STYLE_MENU_MIN_W,
        clamp_x: (false, false),
        keep: Some(Side::Below),
        ..FloatSpec::in_window(Bounds::new(origin, Size::default()), Size::default(), viewport, Side::Below)
    };
    (place_floating(spec).origin, spec.width())
}

fn step_style_menu_selection(current: usize, forward: Option<bool>, end: bool) -> usize {
    let step = forward.map_or(ListStep::Edge(end), |fwd| ListStep::By(if fwd { 1 } else { -1 }));
    step_list_cursor(Some(current), step, LEVELS.len(), |_| true, ListEdge::Wrap).unwrap_or(current)
}

fn tool_index_by_id(id: &str) -> Option<usize> {
    GROUPS
        .iter()
        .flat_map(|(_, tools)| *tools)
        .position(|t| t.id == id)
}

#[cfg(any(feature = "shot", test))]
fn tool_id_by_index(ix: usize) -> Option<&'static str> {
    GROUPS
        .iter()
        .flat_map(|(_, tools)| *tools)
        .nth(ix)
        .map(|t| t.id)
}

fn step_enabled_tool_index(enabled: u32, current: usize, forward: bool) -> Option<usize> {
    let flags: Vec<bool> = (0..TOTAL_TOOLS).map(|i| enabled & (1 << i) != 0).collect();
    crate::ctxmenu::step_menu_index(&flags, Some(current), forward, |f| *f)
}

/// Width of the block-type trigger: fixed per language so the wrap estimate
/// below matches what is drawn ("Paragraph" / "Heading 1" need more than 76 px).
fn style_width(ui: crate::shell_style::UiScale) -> f32 {
    if marklore_core::i18n::is_en() {
        ui.style_width_en
    } else {
        ui.style_width_zh
    }
}

fn tool_width(tool: &Tool, ui: crate::shell_style::UiScale) -> f32 {
    if matches!(tool.action, Style) {
        style_width(ui)
    } else {
        ui.row_h
    }
}

fn wrap_clearance(width: f32, history_only: bool, ui: crate::shell_style::UiScale) -> f32 {
    let available = (width - space::S4 - space::INSET_HAIR).max(style_width(ui));
    let mut rows = 1;
    let mut used = 0.0;
    let groups = if history_only { &GROUPS[..1] } else { &GROUPS[..] };
    for (_, tools) in groups {
        let group = tools.iter().map(|t| tool_width(t, ui)).sum::<f32>()
            + (tools.len() - 1) as f32 * space::INSET_HAIR;
        if used > 0.0 && used + space::S2 + group > available {
            rows += 1;
            used = 0.0;
        }
        if group <= available {
            used += if used == 0.0 {
                group
            } else {
                space::S2 + group
            };
        } else {
            for tool in *tools {
                let width = tool_width(tool, ui);
                if used > 0.0 && used + space::INSET_HAIR + width > available {
                    rows += 1;
                    used = 0.0;
                }
                used += if used == 0.0 {
                    width
                } else {
                    space::INSET_HAIR + width
                };
            }
        }
    }
    (rows - 1) as f32 * (ui.row_h + space::S1)
}

impl Editor {
    fn toolbar_top(&self, ui: crate::shell_style::UiScale, theme: crate::theme::Theme) -> f32 {
        if self.find.is_some() {
            space::S2 + crate::shell_style::find_bar_height(&ui, self.find_replace_open(), theme)
        } else {
            geom::TOP
        }
    }

    fn toolbar_sides(&self) -> (f32, f32) {
        let insets = self.chrome_insets.get();
        let left = space::S3.max(
            insets
                .left_toggle_clear
                .max(insets.left_overlay_w + space::S2),
        );
        let right = space::S3.max(
            insets
                .right_toggle_clear
                .max(insets.right_overlay_w + space::S2),
        );
        (left, right)
    }

    pub(crate) fn source_toolbar_inset(&self, window: &Window) -> f32 {
        let ui = crate::shell_style::ui_scale();
        let theme = crate::theme::current();
        self.toolbar_top(ui, theme) + self.toolbar_wrap_clearance(ui, window) + ui.editing_toolbar_source_top - geom::TOP
    }

    fn toolbar_row_height(ui: crate::shell_style::UiScale) -> f32 {
        ui.row_h + 3.0 * space::INSET_HAIR
    }
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn toolbar_style_button_top(&self) -> Option<f32> {
        self.toolbar.bounds.style.get().map(|b| f32::from(b.origin.y))
    }

    pub(crate) fn toolbar_note_top(&self, window: &Window) -> f32 {
        let ui = crate::shell_style::ui_scale();
        let theme = crate::theme::current();
        self.toolbar_top(ui, theme) + Self::toolbar_row_height(ui) + self.toolbar_wrap_clearance(ui, window)
    }

    /// The toolbar covers the note only while it is drawn.
    pub(crate) fn toolbar_cover(&self) -> Pixels {
        if self.modes.is_read() || self.is_generated_index() {
            px(0.0)
        } else {
            self.note_top_inset
        }
    }

    fn toolbar_wrap_clearance(&self, ui: crate::shell_style::UiScale, window: &Window) -> f32 {
        let width = self.chrome_insets.get().editor_w;
        let width = if width > 0.0 {
            width
        } else {
            f32::from(window.viewport_size().width)
        };
        let (left, right) = self.toolbar_sides();
        let history_only = false;
        wrap_clearance(width - left - right, history_only, ui)
    }

    pub(crate) fn render_editing_toolbar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.modes.banner_suppressed {
            self.modes.mode = crate::modes::Mode::Edit;
            self.modes.banner_suppressed = false;
        }
        if self.is_split_shown() {
            return None;
        }
        self.render_editing_toolbar_inner(window, cx)
    }

    pub(crate) fn render_editing_toolbar_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_editing_toolbar_inner(window, cx)
    }

    /// Read-only overlay path for `SplitToolbarOverlayView` once the toolbar
    /// entity exists and the style menu is closed, avoiding an `Editor` write
    /// during prepaint that would invalidate `Shell`'s next-frame splice.
    pub(crate) fn render_editing_toolbar_overlay_read(
        editor: &Entity<Self>,
        window: &Window,
        cx: &mut gpui::App,
    ) -> Option<Option<AnyElement>> {
        let (bar, appearance, top, left, right, height) = {
            let e = editor.read(cx);
            if e.modes.is_read() || e.is_generated_index() {
                return Some(None);
            }
            if e.toolbar.style_menu.is_some() || e.toolbar.table_picker.is_some() {
                return None;
            }
            let bar = e.toolbar.bar.clone()?;
            let appearance = e.toolbar_appearance(cx);
            let ui = crate::shell_style::ui_scale_for(appearance.ui_size);
            let (left, right) = e.toolbar_sides();
            let top = e.toolbar_top(ui, appearance.theme);
            let height = Self::toolbar_row_height(ui) + e.toolbar_wrap_clearance(ui, window);
            (bar, appearance, top, left, right, height)
        };
        if bar.read(cx).appearance != appearance {
            bar.update(cx, |bar, cx| {
                bar.appearance = appearance;
                cx.notify();
            });
        }
        Some(Some(Self::toolbar_overlay_frame_at(
            bar, None, top, left, right, height,
        )))
    }

    /// Whether the toolbar serves the Source pane and not the note's own caret.
    fn toolbar_on_source(&self) -> bool {
        let split_index_src = self.is_index_view() && self.is_split_shown() && self.modes.source.is_some();
        self.toolbar_source().is_some() || split_index_src
    }

    fn current_toolbar_heading(&self, _cx: &gpui::App) -> usize {
        if self.toolbar_on_source() {
            self.modes.source_toolbar.get().0
        } else {
            match self.doc.node(&self.caret.path) {
                Some(Block::Heading { level, .. }) => usize::from(*level),
                _ => 0,
            }
        }
    }

    fn toolbar_appearance(&self, cx: &gpui::App) -> ToolbarAppearance {
        let history_only = false;
        let theme = crate::theme::current();
        let groups = if history_only { &GROUPS[..1] } else { &GROUPS[..] };
        let enabled = groups
            .iter()
            .flat_map(|(_, tools)| *tools)
            .enumerate()
            .fold(0, |mask, (i, tool)| {
                mask | (u32::from(tool.action.enabled(self, cx)) << i)
            });
        // The Source pane tells its heading level only, not the styles at its caret.
        let on = if self.toolbar_on_source() { 0 } else { enabled & self.tools_on() };
        let heading = self.current_toolbar_heading(cx);
        let paint = |kind| {
            self.color_picker.display_hsla(
                kind,
                self.color_picker.remembered(kind),
                theme.is_dark(),
            )
        };
        ToolbarAppearance {
            theme,
            ui_size: crate::settings::with_current(|s| s.ui_size),
            enabled,
            on,
            heading,
            style_open: !history_only && self.toolbar.style_menu.is_some(),
            history_only,
            highlight: paint(PaintKind::Highlight),
            color: paint(PaintKind::Color),
        }
    }

    fn toolbar_overlay_frame_at(
        bar: Entity<ToolbarBar>,
        style_menu: Option<AnyElement>,
        top: f32,
        left: f32,
        right: f32,
        height: f32,
    ) -> AnyElement {
        div()
            .absolute()
            .top(px(top))
            .left(px(left))
            .right(px(right))
            .child(bar.cached(StyleRefinement::default().w_full().h(px(height))))
            .children(style_menu)
            .into_any_element()
    }

    fn render_editing_toolbar_inner(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.modes.is_read() || self.is_generated_index() {
            return None;
        }
        let appearance = self.toolbar_appearance(cx);
        let ui = crate::shell_style::ui_scale_for(appearance.ui_size);
        let top = self.toolbar_top(ui, appearance.theme);
        let bar = if let Some(bar) = &self.toolbar.bar {
            if bar.read(cx).appearance != appearance {
                bar.update(cx, |bar, cx| {
                    bar.appearance = appearance;
                    cx.notify();
                });
            }
            bar.clone()
        } else {
            let editor = cx.weak_entity();
            let bounds = self.toolbar.bounds.clone();
            let bar = cx.new(|cx| ToolbarBar {
                appearance,
                editor,
                bounds,
                focuses: (0..TOTAL_TOOLS)
                    .map(|_| cx.focus_handle().tab_index(0))
                    .collect(),
                focus_subs: Vec::new(),
            });
            self.toolbar.bar = Some(bar.clone());
            bar
        };
        let (left, right) = self.toolbar_sides();
        let height = Self::toolbar_row_height(ui) + self.toolbar_wrap_clearance(ui, window);
        let style_menu = match self.render_style_menu(window, cx) {
            Some(menu) => Some(menu),
            None => self.render_table_picker(cx),
        };
        Some(Self::toolbar_overlay_frame_at(
            bar, style_menu, top, left, right, height,
        ))
    }

    fn style_menu_origin(&self, fallback: Option<Point<Pixels>>) -> Point<Pixels> {
        self.toolbar
            .bounds
            .style
            .get()
            .map(|rect| rect.bottom_left())
            .or(fallback)
            .unwrap_or_else(|| {
                let ui = crate::shell_style::ui_scale();
                point(px(space::S4), px(self.toolbar_top(ui, crate::theme::current()) + ui.row_h))
            })
    }

    fn open_style_menu(
        &mut self,
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_l3_modal() || self.modes.is_read() || self.is_generated_index() {
            return;
        }
        self.close_ctx_menu(false, window, cx);
        self.close_color_picker(false, window, cx);
        self.toolbar.table_picker = None;
        let selected = self
            .current_toolbar_heading(cx)
            .min(LEVELS.len().saturating_sub(1));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let act_sub = cx.observe_window_activation(window, |e, _, cx| {
            if e.toolbar.style_menu.take().is_some() {
                cx.notify();
            }
        });
        self.toolbar.style_menu = Some(StyleMenuState {
            origin,
            selected,
            focus,
            _subs: vec![act_sub],
        });
        cx.notify();
    }

    fn toggle_style_menu(
        &mut self,
        click_pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.toolbar.style_menu.is_some() {
            self.close_style_menu(false, window, cx);
            return;
        }
        let origin = self.style_menu_origin(Some(click_pos));
        self.open_style_menu(origin, window, cx);
    }

    pub(crate) fn open_style_menu_from_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !Action::Style.enabled(self, cx) {
            return;
        }
        let origin = self.style_menu_origin(None);
        self.open_style_menu(origin, window, cx);
    }

    fn close_style_menu(
        &mut self,
        restore_to_tool: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.toolbar.style_menu.take() {
            if restore_to_tool {
                if !self.focus_toolbar_button("style", window, cx) {
                    self.focus_toolbar_target(window, cx);
                }
            } else if menu.focus.is_focused(window) {
                self.focus_toolbar_target(window, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn close_toolbar_popups(&mut self, cx: &mut Context<Self>) {
        let closed = self.toolbar.style_menu.take().is_some()
            | self.toolbar.table_picker.take().is_some();
        if closed {
            cx.notify();
        }
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn has_toolbar_popup(&self) -> bool {
        self.toolbar.style_menu.is_some() || self.toolbar.table_picker.is_some()
    }

    /// The table button's picker; a second press closes it.
    pub(crate) fn toggle_table_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.toolbar.table_picker.take().is_some() {
            cx.notify();
            return;
        }
        if self.has_l3_modal() || self.modes.is_read() || self.is_generated_index() {
            return;
        }
        self.close_ctx_menu(false, window, cx);
        self.toolbar.style_menu = None;
        // The note as it was when the picker opened: a reload or edit in the
        // meantime moves the caret, so the pick is then dropped.
        let opened_at = form::Revision::read(self, cx);
        let view = cx.new(|cx| crate::tablepicker::TablePicker::new(true, cx));
        let events = cx.subscribe_in(&view, window, move |e, _, ev, window, cx| {
            use crate::tablepicker::PickerEvent;
            match *ev {
                PickerEvent::Insert(shape) => {
                    e.toolbar.table_picker = None;
                    e.focus_toolbar_target(window, cx);
                    if form::Revision::read(e, cx) == opened_at {
                        e.insert_shaped_table(shape, cx);
                    }
                    cx.notify();
                }
                PickerEvent::Custom => {
                    e.toolbar.table_picker = None;
                    if form::Revision::read(e, cx) == opened_at {
                        e.open_table_form(window, cx);
                    } else {
                        e.focus_toolbar_target(window, cx);
                        cx.notify();
                    }
                }
                PickerEvent::Close => {
                    e.toolbar.table_picker = None;
                    if !e.focus_toolbar_button("table", window, cx) {
                        e.focus_toolbar_target(window, cx);
                    }
                    cx.notify();
                }
                PickerEvent::Back => {}
            }
        });
        let away = cx.observe_window_activation(window, |e, _, cx| {
            if e.toolbar.table_picker.take().is_some() {
                cx.notify();
            }
        });
        let focus = view.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.toolbar.table_picker = Some((view, vec![events, away]));
        cx.notify();
    }

    /// The open table picker, under the table button, kept 8px inside the
    /// window; a press anywhere else closes it.
    fn render_table_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (view, _) = self.toolbar.table_picker.as_ref()?;
        if self.has_l3_modal() {
            return None;
        }
        let button = self.toolbar.bounds.table.clone();
        let origin = button.get().map_or_else(
            || {
                let ui = crate::shell_style::ui_scale();
                point(px(space::S4), px(self.toolbar_top(ui, crate::theme::current()) + ui.row_h + space::S1))
            },
            |rect| rect.bottom_left() + point(px(0.0), px(space::S1)),
        );
        let close = cx.listener(move |e, ev: &gpui::MouseDownEvent, w, cx| {
            if button.get().is_some_and(|b| b.contains(&ev.position)) {
                return;
            }
            if let Some((view, _)) = e.toolbar.table_picker.take() {
                if view.read(cx).focus_handle().is_focused(w) {
                    e.focus_toolbar_target(w, cx);
                }
                cx.notify();
            }
        });
        let picker = div().child(view.clone()).on_mouse_down_out(close);
        Some(mount_in_window(origin, elevation::z::FLOAT_MENU, picker))
    }

    pub(crate) fn focus_toolbar_button(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modes.is_read() || self.is_generated_index() {
            return false;
        }
        let Some(bar) = &self.toolbar.bar else {
            return false;
        };
        let Some(ix) = tool_index_by_id(id) else {
            return false;
        };
        let Some(tool) = GROUPS.iter().flat_map(|(_, tools)| *tools).nth(ix) else {
            return false;
        };
        if !tool.action.enabled(self, cx) {
            return false;
        }
        let bar_ref = bar.read(cx);
        let enabled = bar_ref.appearance.enabled & (1 << ix) != 0;
        if !enabled {
            return false;
        }
        if let Some(fh) = bar_ref.focuses.get(ix).cloned() {
            window.focus(&fh, cx);
            return true;
        }
        false
    }

    fn open_color_picker_from_toolbar(
        &mut self,
        kind: PaintKind,
        return_fh: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toolbar.style_menu = None;
        let anchor = match kind {
            PaintKind::Highlight => self.toolbar.bounds.highlight.get(),
            PaintKind::Color => self.toolbar.bounds.color.get(),
        }
        .unwrap_or_else(|| {
            let ui = crate::shell_style::ui_scale();
            let ctrl = px(ui.row_h);
            Bounds::new(point(px(space::S4), px(self.toolbar_top(ui, crate::theme::current()))), size(ctrl, ctrl))
        });
        self.open_color_picker(kind, anchor, window, cx);
        if let Some(open) = &mut self.color_picker.open {
            open.return_focus = Some(return_fh);
        }
    }

    fn step_style_menu(&mut self, forward: Option<bool>, end: bool, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(m) = &mut self.toolbar.style_menu {
            m.selected = step_style_menu_selection(m.selected, forward, end);
            cx.notify();
        }
    }

    fn render_style_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu_state = self.toolbar.style_menu.as_ref()?;
        let (pos, min_w) = place_style_menu(menu_state.origin, window.viewport_size());
        if self.has_l3_modal() {
            return None;
        }
        let current_level = self.current_toolbar_heading(cx);
        let show_kb_ring = window.last_input_was_keyboard();
        let menu = menu_panel("toolbar-heading-style", cx)
            .min_w(min_w)
            .cursor(CursorStyle::Arrow)
            .key_context("ToolbarStyleMenu")
            .track_focus(&menu_state.focus)
            .on_action(cx.listener(|e, _: &StyleMenuUp, _, cx| e.step_style_menu(Some(false), false, cx)))
            .on_action(cx.listener(|e, _: &StyleMenuDown, _, cx| e.step_style_menu(Some(true), false, cx)))
            .on_action(cx.listener(|e, _: &StyleMenuHome, _, cx| e.step_style_menu(None, false, cx)))
            .on_action(cx.listener(|e, _: &StyleMenuEnd, _, cx| e.step_style_menu(None, true, cx)))
            .on_action(cx.listener(|e, _: &StyleMenuConfirm, w, cx| {
                cx.stop_propagation();
                if let Some(level) = e.toolbar.style_menu.as_ref().map(|m| m.selected) {
                    e.set_toolbar_heading(level as u8, w, cx);
                }
            }))
            .on_action(cx.listener(|e, _: &StyleMenuClose, w, cx| {
                cx.stop_propagation();
                e.close_style_menu(true, w, cx);
            }))
            .on_key_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|e, ev: &gpui::MouseDownEvent, w, cx| {
                if e.toolbar
                    .bounds
                    .style
                    .get()
                    .is_none_or(|rect| !rect.contains(&ev.position))
                {
                    e.close_style_menu(false, w, cx);
                }
            }))
            .children(LEVELS.into_iter().enumerate().map(|(level, (id, label))| {
                let ed = cx.entity();
                let mut row = MenuRow::new(id, t(label))
                    .selected(menu_state.selected == level, show_kb_ring)
                    .on_hover(move |_, cx| {
                        ed.update(cx, |e, cx| {
                            if let Some(m) = &mut e.toolbar.style_menu
                                && m.selected != level
                            {
                                m.selected = level;
                                cx.notify();
                            }
                        });
                    });
                if current_level == level {
                    row = row.checked();
                }
                self.record_toolbar_control(id, row.render())
                    .on_click(cx.listener(move |e, _, w, cx| {
                        e.set_toolbar_heading(level as u8, w, cx);
                    }))
            }));
        Some(mount_in_window(pos, elevation::z::FLOAT_MENU, menu))
    }

    fn record_toolbar_control(&self, id: &'static str, button: Stateful<Div>) -> Stateful<Div> {
        self.toolbar.bounds.record(id, button)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn toolbar_control_at(&self, id: &str) -> Option<Point<Pixels>> {
        if self.modes.is_read()
            || self.is_generated_index()
            || (self.is_index_view()
                && !self.is_split_shown()
                && self.index_row_focused()
                && !matches!(id, "undo" | "redo" | "properties"))
            || (matches!(id, "insert" | "cancel") && self.toolbar.form.is_none())
            || (LEVELS.iter().any(|(key, _)| *key == id) && self.toolbar.style_menu.is_none())
        {
            return None;
        }
        self.toolbar
            .bounds
            .hits
            .borrow()
            .get(id)
            .map(Bounds::center)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn toolbar_debug_state(&self, cx: &gpui::App) -> String {
        if self.modes.is_read() || self.is_generated_index() {
            return "hidden".to_string();
        }
        let history_only = false;
        let groups = if history_only { &GROUPS[..1] } else { &GROUPS[..] };
        let mut group_names = Vec::new();
        let mut enabled = Vec::new();
        for (name, tools) in groups {
            group_names.push(*name);
            for tool in *tools {
                if tool.action.enabled(self, cx) {
                    enabled.push(tool.id);
                }
            }
        }
        format!(
            "groups=[{}] enabled=[{}]",
            group_names.join(","),
            enabled.join(",")
        )
    }

    pub(crate) fn open_source_link_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.is_read()
            || self.has_l3_modal()
            || self.is_generated_index()
            || self.is_diff()
        {
            return;
        }
        self.open_toolbar_form(FormKind::Link, window, cx);
    }

    pub(crate) fn run_toggle_code(&mut self, cx: &mut Context<Self>) {
        if self.has_l3_modal()
            || self.modes.is_read()
            || self.is_generated_index()
            || self.is_diff()
        {
            return;
        }
        if let Some(src) = self.toolbar_source() {
            cx.defer(move |cx| {
                src.update(cx, |v, cx| v.format(crate::sourceedit::Format::Code, cx));
            });
            return;
        }
        self.toggle_code(cx);
    }

    #[cfg(feature = "shot")]
    pub(crate) fn toolbar_form_debug_state(&self, cx: &gpui::App) -> String {
        match &self.toolbar.form {
            Some(form) => {
                let label = form.first.read(cx).text.clone();
                let url = form
                    .second
                    .as_ref()
                    .map(|s| s.read(cx).text.clone())
                    .unwrap_or_default();
                format!(
                    "open link={} label={label:?} url={url:?} picker_open={} picker_count={}",
                    self.toolbar.is_link_form(),
                    self.link_picker.open,
                    self.link_picker.items.len(),
                )
            }
            None => "closed".to_string(),
        }
    }

    pub(crate) fn toggle_format(&mut self, kind: marklore_core::rules::FormatMark, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        let whole = self.node_selection() == Some(None);
        if !self.can_format()
            || self.marked.is_some()
            || self.has_l3_modal()
            || self.link_box.is_some()
            || self.color_picker.open.is_some()
            || !self.takes_format(kind)
        {
            return;
        }
        if self.toggle_format_in_cells(kind, cx) {
            return;
        }
        if let Some((s, e)) = self.selected_text() {
            self.stored_marks = None;
            let snap = self.snapshot();
            if marklore_core::rules::toggle_format_selection(&mut self.doc, &s, &e, kind) {
                self.undo.isolated(snap);
                self.edited_span(s.path.block, e.path.block + 1, cx);
                if whole {
                    self.node_sel = Some((None, self.caret.clone(), self.doc_rev));
                }
            }
        } else if !whole {
            if !self.editable {
                return;
            }
            let cur = self.typing_marks(kind);
            self.stored_marks = Some(marklore_core::rules::toggle_format_mark(cur, kind));
            cx.notify();
        }
    }
}

impl Render for ToolbarBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_subs.is_empty() {
            for fh in &self.focuses {
                self.focus_subs.push(cx.on_focus(fh, window, |_, _, cx| cx.notify()));
                self.focus_subs.push(cx.on_blur(fh, window, |_, _, cx| cx.notify()));
            }
        }
        #[cfg(feature = "shot")]
        self.bounds.hits.borrow_mut().clear();
        let ui = crate::shell_style::ui_scale_for(self.appearance.ui_size);
        let sm = ui.sm;
        let mut index = 0;
        let (fill, border) = crate::theme::chrome_surface(
            "toolbar-theme", |p| p.bg.opacity(0.94), window, cx,
        );
        let groups = if self.appearance.history_only {
            &GROUPS[..1]
        } else {
            &GROUPS[..]
        };
        let bar = geom::surface(
            div()
                .id("editing-toolbar")
                .occlude()
                .cursor(CursorStyle::Arrow)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_key_down(|_, _, cx| cx.stop_propagation())
                .max_w_full()
                .flex()
                .flex_wrap()
                .justify_center()
                .items_center()
                .gap_1()
                .gap_x_2()
                .px(px(space::S2))
                .py(px(space::INSET_HAIR))
                .font(ui_font(cx))
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .rounded(px(radius::MD)),
            self.appearance.theme,
        )
        .bg(fill)
        .border_color(border)
        .children(groups.iter().map(|(name, tools)| {
            div()
                .id(*name)
                .flex()
                .flex_wrap()
                .flex_shrink_0()
                .max_w_full()
                .items_center()
                .justify_center()
                .gap(px(space::INSET_HAIR))
                .children(tools.iter().map(|tool| {
                    let tool_ix = index;
                    let enabled = self.appearance.enabled & (1 << tool_ix) != 0;
                    index += 1;
                    self.render_tool(tool, tool_ix, enabled, ui, window, cx)
                }))
        }));
        div()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .child(bar)
    }
}

impl ToolbarBar {
    fn render_tool(
        &self,
        tool: &Tool,
        tool_ix: usize,
        enabled: bool,
        ui: crate::shell_style::UiScale,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette_for(self.appearance.theme);
        let action = tool.action;
        let on = self.appearance.on & (1 << tool_ix) != 0;
        let fg = if on {
            p.accent
        } else if enabled {
            p.ink
        } else {
            p.muted
        };
        let mut button = if matches!(action, Style) {
            let level = self.appearance.heading;
            let label = if level == 0 {
                t("段落")
            } else {
                t(LEVELS[level].1)
            };
            div()
                .id(tool.id)
                .flex_none()
                .w(px(style_width(ui)))
                .h(px(ui.row_h))
                .px(px(space::S2))
                .rounded(px(radius::SM))
                .text_color(fg)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(space::S1))
                .child(div().whitespace_nowrap().child(label))
                .child(icons::icon(tool.icon, icons::COMPACT_GLYPH, fg))
                .when(self.appearance.style_open, |d| d.bg(p.accent_soft))
        } else {
            icons::standard_icon_box_for(tool.id, tool.icon, fg, ui)
        };
        button = self.bounds.record(tool.id, button.relative());
        let paint = match action {
            Inline(action) => action.paint_kind(),
            _ => None,
        };
        let track_bounds = if matches!(action, Style) {
            Some(self.bounds.style.clone())
        } else if matches!(action, Table) {
            Some(self.bounds.table.clone())
        } else {
            match paint {
                Some(PaintKind::Highlight) => Some(self.bounds.highlight.clone()),
                Some(PaintKind::Color) => Some(self.bounds.color.clone()),
                None => None,
            }
        };
        if let Some(bounds) = track_bounds {
            button = button.child(record_bounds(bounds, None));
        }
        if let Some(kind) = paint {
            let color = match kind {
                PaintKind::Highlight => self.appearance.highlight,
                PaintKind::Color => self.appearance.color,
            };
            button = button.child(
                div()
                    .absolute()
                    .bottom(px(space::INSET_HAIR))
                    .w(px(icons::STANDARD_GLYPH))
                    .h(px(space::INSET_HAIR))
                    .rounded(px(radius::PILL))
                    .bg(color),
            );
        }
        let tooltip = if paint.is_some() {
            t("右键或 ↓ 选色")
        } else {
            tool.shortcut
        };
        let tip_label = t(tool.label);
        #[cfg(feature = "shot")]
        if tool.id == "bold" {
            crate::script::i18n::record_chrome("toolbar:bold", tip_label);
        }
        let button = button.tooltip(Tooltip::with_meta(tip_label, tooltip));
        let fh = self.focuses[tool_ix].clone().tab_stop(enabled);
        if !enabled {
            return button.opacity(crate::shell_style::tabs::DISABLED_OPACITY);
        }
        let focused_kb = fh.is_focused(window) && window.last_input_was_keyboard();
        let editor = self.editor.clone();
        let right_click = editor.clone();
        let ed_act = editor.clone();
        let ed_pop = editor.clone();
        let ed_esc = editor.clone();
        let fh_pop = fh.clone();
        button
            .key_context("FormatToolbarButton")
            .track_focus(&fh)
            .cursor_pointer()
            .when(on, |d| d.bg(p.accent_soft))
            .hover(|s| s.bg(if on { p.accent_soft } else { p.hover }))
            .active(|s| s.bg(p.pressed))
            .when(focused_kb, |d| {
                d.bg(if on { p.accent_soft } else { p.hover })
                    .child(crate::shell_style::focus::ring(radius::SM, crate::shell_style::focus::Kind::Button))
            })
            .on_action(move |_: &ToolbarActivate, w, cx| {
                cx.stop_propagation();
                let _ = ed_act.update(cx, |e, cx| {
                    if matches!(action, Style) {
                        e.open_style_menu_from_button(w, cx);
                    } else {
                        action.run(e, w, cx);
                    }
                });
            })
            .on_action(move |_: &ToolbarOpenPopup, w, cx| {
                cx.stop_propagation();
                let _ = ed_pop.update(cx, |e, cx| {
                    if matches!(action, Style) {
                        e.open_style_menu_from_button(w, cx);
                    } else if matches!(action, Table) {
                        if e.toolbar.table_picker.is_none() {
                            action.run(e, w, cx);
                        }
                    } else if let Some(kind) = paint {
                        e.open_color_picker_from_toolbar(kind, fh_pop.clone(), w, cx);
                    }
                });
            })
            .on_action(move |_: &ToolbarEscape, w, cx| {
                cx.stop_propagation();
                let _ = ed_esc.update(cx, |e, cx| {
                    e.focus_toolbar_target(w, cx);
                });
            })
            .on_action(cx.listener(|_, _: &ToolbarNext, w, cx| {
                cx.stop_propagation();
                w.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &ToolbarPrev, w, cx| {
                cx.stop_propagation();
                w.focus_prev(cx);
                cx.notify();
            }))
            .on_action(cx.listener(move |bar, _: &ToolbarStepLeft, w, cx| {
                cx.stop_propagation();
                if let Some(next) = step_enabled_tool_index(bar.appearance.enabled, tool_ix, false)
                    && let Some(target) = bar.focuses.get(next)
                {
                    w.focus(target, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(move |bar, _: &ToolbarStepRight, w, cx| {
                cx.stop_propagation();
                if let Some(next) = step_enabled_tool_index(bar.appearance.enabled, tool_ix, true)
                    && let Some(target) = bar.focuses.get(next)
                {
                    w.focus(target, cx);
                    cx.notify();
                }
            }))
            .on_action(|_: &ToolbarSwallow, _, cx| cx.stop_propagation())
            .on_click(move |ev, w, cx| {
                let _ = editor.update(cx, |e, cx| {
                    if matches!(action, Style) {
                        e.toggle_style_menu(ev.position(), w, cx);
                    } else {
                        action.run(e, w, cx);
                    }
                });
            })
            .when_some(paint, |button, kind| {
                button.on_mouse_down(MouseButton::Right, move |ev, w, cx| {
                    cx.stop_propagation();
                    let _ = right_click.update(cx, |e, cx| {
                        e.toolbar.style_menu = None;
                        e.open_color_picker(
                            kind,
                            Bounds::new(ev.position, size(px(0.0), px(space::S3))),
                            w,
                            cx,
                        );
                    });
                })
            })
    }
}

impl ToolbarBounds {
    #[cfg(feature = "shot")]
    fn record(&self, id: &'static str, button: Stateful<Div>) -> Stateful<Div> {
        if !RECORD_TOOLBAR_CONTROLS.get() {
            return button;
        }
        let hits = self.hits.clone();
        button.relative().child(
            gpui::canvas(
                |_, _, _| {},
                move |bounds, _, _, _| {
                    hits.borrow_mut().insert(id, bounds);
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    #[cfg(not(feature = "shot"))]
    fn record(&self, _: &'static str, button: Stateful<Div>) -> Stateful<Div> {
        button
    }
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut gpui::App,
) -> Option<Result<String, String>> {
    match cmd {
        "toolbar-focus" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().cloned().ok_or_else(|| "no active note".to_string())?;
                    ed.update(cx, |e, cx| {
                        let id = arg.trim();
                        if e.focus_toolbar_button(id, w, cx) {
                            Ok(format!("focused={id}"))
                        } else {
                            Err(format!("toolbar button {id:?} unavailable"))
                        }
                    })
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "toolbar-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, cx| -> Result<String, String> {
                    let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                    let e = ed.read(cx);
                    let tool = e.toolbar.bar.as_ref().and_then(|bar| {
                        bar.read(cx)
                            .focuses
                            .iter()
                            .enumerate()
                            .find(|(_, fh)| fh.is_focused(w))
                            .and_then(|(ix, _)| tool_id_by_index(ix))
                    });
                    let style = match &e.toolbar.style_menu {
                        Some(m) => format!(
                            "open(sel={},focused={})",
                            m.selected,
                            m.focus.is_focused(w)
                        ),
                        None => "closed".to_string(),
                    };
                    let target = if e.modes.source.as_ref().is_some_and(|src| src.read(cx).focus.is_focused(w)) {
                        "source"
                    } else if e.focus.is_focused(w) {
                        "editor"
                    } else {
                        "other"
                    };
                    Ok(format!(
                        "tool={tool:?} style={style} target={target} kb={}",
                        w.last_input_was_keyboard()
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "shot")]
    use crate::shell_style::layout;

    #[test]
    fn a_text_style_has_one_name_in_the_toolbar_and_the_selection_bubble() {
        let mut styles = 0;
        for tool in INLINE {
            if let Inline(action) = tool.action {
                assert_eq!(t(tool.label), action.label(), "{}", tool.id);
                styles += 1;
            }
        }
        assert_eq!(styles, 7);
        assert!(BubbleAction::from_name("加粗") == Some(BubbleAction::Bold));
    }

    #[test]
    fn toolbar_indices_and_style_menu_step_wrap_cleanly() {
        assert_eq!(tool_index_by_id("undo"), Some(0));
        assert_eq!(tool_index_by_id("style"), Some(2));
        assert_eq!(tool_index_by_id("properties"), Some(TOTAL_TOOLS - 1));
        assert_eq!(tool_id_by_index(2), Some("style"));
        assert_eq!(tool_index_by_id("missing"), None);

        // Style menu cycles all 7 heading levels in both directions.
        assert_eq!(crate::ctxmenu::step_menu_index(&LEVELS, Some(0), true, |_| true), Some(1));
        assert_eq!(crate::ctxmenu::step_menu_index(&LEVELS, Some(6), true, |_| true), Some(0));
        assert_eq!(crate::ctxmenu::step_menu_index(&LEVELS, Some(0), false, |_| true), Some(6));

        // Toolbar horizontal stepping skips disabled buttons.
        let mask = (1u32 << 0) | (1u32 << 3);
        assert_eq!(step_enabled_tool_index(mask, 0, true), Some(3));
        assert_eq!(step_enabled_tool_index(mask, 3, true), Some(0));
        assert_eq!(step_enabled_tool_index(mask, 0, false), Some(3));
    }

    #[test]
    fn characterize_style_menu_placement_and_stepping() {
        let vp = size(px(1000.0), px(800.0));
        assert_eq!(place_style_menu(point(px(120.0), px(68.0)), vp), (point(px(120.0), px(72.0)), px(112.0)));
        assert_eq!(place_style_menu(point(px(4.0), px(68.0)), vp), (point(px(4.0), px(72.0)), px(112.0)));
        assert_eq!(place_style_menu(point(px(940.0), px(740.0)), vp), (point(px(940.0), px(744.0)), px(112.0)));

        // Wrapping Up/Down arrows and Home/End across all 7 paragraph/heading styles.
        assert_eq!(step_style_menu_selection(0, Some(true), false), 1);
        assert_eq!(step_style_menu_selection(6, Some(true), false), 0);
        assert_eq!(step_style_menu_selection(0, Some(false), false), 6);
        assert_eq!(step_style_menu_selection(3, Some(false), false), 2);
        assert_eq!(step_style_menu_selection(4, None, false), 0);
        assert_eq!(step_style_menu_selection(2, None, true), 6);
    }

    /// Link over two paragraphs, or over the whole note, puts the link on
    /// their text and replaces none of it; Math over the whole note takes
    /// the note's text instead of putting an empty formula in its place.
    #[cfg(feature = "shot")]
    #[test]
    fn link_and_math_over_several_blocks_or_the_whole_note_keep_its_text() {
        use marklore_core::edit::{Caret, TextPath};
        let source = "One **two**\n\nThree\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    // From "ne" in the first paragraph to the end of the second.
                    e.move_to(Caret { path: TextPath::top(0), at: 1 }, false, cx);
                    e.move_to(Caret { path: TextPath::top(1), at: 5 }, true, cx);
                    assert!(e.insert_link_at_caret("label", "https://a.example", cx));
                    assert_eq!(e.doc.save(), "O[ne **two**](https://a.example)\n\n[Three](https://a.example)\n");
                    e.undo(&crate::editor::Undo, w, cx);
                    assert_eq!(e.doc.save(), source);
                    // The whole note (Ctrl+A).
                    e.move_to(e.caret.clone(), false, cx);
                    e.set_node_sel(None);
                    assert!(e.insert_link_at_caret("", "https://b.example", cx));
                    assert_eq!(e.doc.save(), "[One **two**](https://b.example)\n\n[Three](https://b.example)\n");
                    assert_eq!(e.node_selection(), Some(None));
                    e.undo(&crate::editor::Undo, w, cx);
                    assert_eq!(e.doc.save(), source);
                    e.move_to(e.caret.clone(), false, cx);
                    e.set_node_sel(None);
                    Action::Math.run(e, w, cx);
                    assert!(
                        e.doc.blocks.iter().any(|b| matches!(
                            &b.block,
                            marklore_core::Block::MathDisplay { tex } if tex.contains("two") && tex.contains("Three")
                        )),
                        "{}",
                        e.doc.save()
                    );
                });
            })
            .unwrap();
    }

    /// Math over the whole note puts one formula with its text in place of
    /// its blocks, whatever they are, which saves and reads back as one; one
    /// undo step brings the note and the selection back. Where that text
    /// leaves something out, nothing changes.
    #[cfg(feature = "shot")]
    #[test]
    fn math_over_the_whole_note_is_one_formula_in_place_of_its_blocks() {
        for (source, saved) in [
            ("# Title\n\ntext\n", "$$\nTitle\ntext\n$$\n"),
            ("- a\n- b\n", "$$\na\nb\n$$\n"),
            ("> q\n\nend\n", "$$\nq\nend\n$$\n"),
            ("| A | B |\n| --- | --- |\n| 1 | 2 |\n\nend\n", "$$\nA\tB\n1\t2\nend\n$$\n"),
            ("---\ntitle: T\n---\n\none\n\ntwo\n", "---\ntitle: T\n---\n\n$$\none\ntwo\n$$\n"),
            ("one\n\n```rust\nlet a = 1;\n```\n\n$$\nx\n$$\n\ntwo\n", "$$\none\nlet a = 1;\nx\ntwo\n$$\n"),
            ("text ![p](a.png) tail\n\nmore\n", "text ![p](a.png) tail\n\nmore\n"),
            ("a\n\n<div>raw</div>\n\nb\n", "a\n\n<div>raw</div>\n\nb\n"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        e.move_to(e.caret.clone(), false, cx);
                        e.set_node_sel(None);
                        Action::Math.run(e, w, cx);
                        assert_eq!(e.doc.save(), saved);
                        assert!(e.undo.past.is_empty(), "{source}");
                        if saved != source {
                            let formulas = marklore_core::Document::open(saved)
                                .blocks
                                .iter()
                                .filter(|b| matches!(b.block, Block::MathDisplay { .. }))
                                .count();
                            assert_eq!(formulas, 1, "{source}");
                            assert!(e.finish_math_pop(false, cx));
                            assert_eq!(e.doc.save(), source);
                            assert_eq!(e.node_selection(), Some(None), "{source}");
                            Action::Math.run(e, w, cx);
                            assert!(e.finish_math_pop(true, cx));
                            assert_eq!(e.doc.save(), saved);
                            e.undo(&crate::editor::Undo, w, cx);
                            assert_eq!(e.doc.save(), source);
                        }
                        assert_eq!(e.node_selection(), Some(None), "{source}");
                    });
                })
                .unwrap();
        }
    }

    /// Paragraphs selected by hand make one formula too: no blank line, which
    /// would end it, goes into it.
    #[cfg(feature = "shot")]
    #[test]
    fn math_over_selected_paragraphs_reads_back_as_one_formula() {
        use marklore_core::edit::{Caret, TextPath};
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), "one\n\ntwo\n", &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.move_to(Caret { path: TextPath::top(0), at: 0 }, false, cx);
                    e.move_to(Caret { path: TextPath::top(1), at: 3 }, true, cx);
                    Action::Math.run(e, w, cx);
                    let reopened = marklore_core::Document::open(&e.doc.save());
                    let formulas: Vec<_> = reopened
                        .blocks
                        .iter()
                        .filter_map(|b| match &b.block {
                            Block::MathDisplay { tex } => Some(tex.as_str()),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(formulas, ["one\ntwo"]);
                });
            })
            .unwrap();
    }

    /// The Math button opens the formula box, ready for typing. The formula is
    /// one undo step; cancelled or left empty, the note is as it was.
    #[cfg(feature = "shot")]
    #[test]
    fn math_puts_in_a_formula_with_its_box_open() {
        use marklore_core::edit::Caret;
        for (source, saved) in [("one\n\ntwo\n", "one\n\n$$\nx\n$$\n\ntwo\n"), ("- one\n- two\n", "- one\n\n  $$\n  x\n  $$\n- two\n")] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        let first = e.doc.text_paths()[0].clone();
                        for (typed, commit) in [("x", true), ("x", false), ("", true), ("", false)] {
                            e.move_to(Caret { path: first.clone(), at: 3 }, false, cx);
                            Action::Math.run(e, w, cx);
                            assert!(e.undo.past.is_empty(), "{typed:?} {commit}");
                            let input = e.math_pop.as_ref().expect("the box is open").input.clone();
                            input.update(cx, |input, _| input.buf.text = typed.into());
                            assert!(e.finish_math_pop(commit, cx));
                            if commit && !typed.is_empty() {
                                assert_eq!(e.doc.save().split_whitespace().collect::<Vec<_>>(), saved.split_whitespace().collect::<Vec<_>>());
                                e.undo(&crate::editor::Undo, w, cx);
                            }
                            assert_eq!(e.doc.save(), source, "{typed:?} {commit}");
                            assert_eq!(e.caret, Caret { path: first.clone(), at: 3 }, "{typed:?} {commit}");
                            assert!(e.undo.past.is_empty(), "{typed:?} {commit}");
                            assert!(!e.is_dirty(), "{typed:?} {commit}");
                        }
                    });
                })
                .unwrap();
        }
    }

    /// An empty formula box is no change of the note; leaving the tab or
    /// closing the window takes in what is typed in it.
    #[cfg(feature = "shot")]
    #[test]
    fn leaving_with_the_formula_box_open_keeps_what_is_typed() {
        use marklore_core::edit::{Caret, TextPath};
        let source = "one\n";
        for (typed, saved) in [("", source), ("x", "one\n\n$$\nx\n$$\n")] {
            for leave in [Editor::leave_tab, Editor::commit_before_leaving] {
                let mut cx = gpui::TestAppContext::single();
                let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
                let window = cx.windows().last().copied().unwrap();
                window
                    .update(&mut cx, |_, w, cx| {
                        ed.update(cx, |e, cx| {
                            e.set_mode(crate::modes::Mode::Edit, w, cx);
                            e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                            Action::Math.run(e, w, cx);
                            assert_eq!(e.note_text(), source);
                            assert!(!e.has_changes());
                            let input = e.math_pop.as_ref().expect("the box is open").input.clone();
                            input.update(cx, |input, _| input.buf.text = typed.into());
                            leave(e, w, cx);
                            assert!(e.math_pop.is_none(), "{typed:?}");
                            assert_eq!(e.note_text(), saved);
                            assert_eq!(e.is_dirty(), saved != source);
                        });
                    })
                    .unwrap();
            }
        }
    }

    /// The inline formula button opens the formula box without a selection too.
    #[cfg(feature = "shot")]
    #[test]
    fn inline_math_at_the_caret_opens_the_box() {
        use marklore_core::edit::{Caret, TextPath};
        let source = "one two\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    for (typed, commit) in [("x", true), ("x", false), ("", true), ("", false)] {
                        e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                        Inline(BubbleAction::InlineMath).run(e, w, cx);
                        let input = e.math_pop.as_ref().expect("the box is open").input.clone();
                        input.update(cx, |input, _| input.buf.text = typed.into());
                        assert!(e.finish_math_pop(commit, cx));
                        if commit && !typed.is_empty() {
                            assert_eq!(e.doc.save(), "one$x$ two\n");
                            e.undo(&crate::editor::Undo, w, cx);
                        }
                        assert_eq!(e.doc.save(), source, "{typed:?} {commit}");
                        assert!(!e.is_dirty(), "{typed:?} {commit}");
                    }
                });
            })
            .unwrap();
    }

    /// After the Rule button what is typed goes below the rule, also at the
    /// end of the note, of a list item and of a quote.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_on_below_a_new_rule() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::Caret;
        for (source, ruled, indent) in [
            ("one\n", "one\n\n---\n", ""),
            ("one\n\nthree\n", "one\n\n---\n\nthree\n", ""),
            ("- one\n", "- one\n\n  ---\n", "  "),
            ("> one\n", "> one\n>\n> ---\n", "> "),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        let first = e.doc.text_paths()[0].clone();
                        e.move_to(Caret { path: first.clone(), at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        assert_eq!(e.doc.save(), ruled);
                        e.replace_text_in_range(None, "two", w, cx);
                        let saved = e.doc.save();
                        let lines: Vec<_> = saved.lines().filter(|l| l.contains("---") || l.contains("two")).collect();
                        assert_eq!(lines[0], format!("{indent}---"), "{saved}");
                        assert!(lines[1].starts_with(&format!("{indent}two")), "{saved}");
                        e.undo(&crate::editor::Undo, w, cx);
                        assert_eq!(e.doc.save(), ruled);
                        e.undo(&crate::editor::Undo, w, cx);
                        assert_eq!(e.doc.save(), source);
                    });
                })
                .unwrap();
        }
    }

    /// Below a new rule at the end of a list item that another item follows,
    /// typing goes on in that item, also after the tab was left.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_on_below_a_new_rule_in_a_list_item_before_another() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::Caret;
        for left in [false, true] {
            let source = "- one\n- three\n";
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        let first = e.doc.text_paths()[0].clone();
                        e.move_to(Caret { path: first, at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        if left {
                            e.leave_tab(w, cx);
                            e.set_mode(crate::modes::Mode::Edit, w, cx);
                        }
                        assert_eq!(e.block_gap, Some((e.caret.path.clone(), true)), "{left}");
                        e.replace_text_in_range(None, "two", w, cx);
                        let saved = e.doc.save();
                        let lines: Vec<_> = saved.lines().filter(|l| !l.trim().is_empty()).collect();
                        assert_eq!(lines, ["- one", "  ---", "  two", "- three"], "{left}: {saved:?}");
                        e.undo(&crate::editor::Undo, w, cx);
                        e.undo(&crate::editor::Undo, w, cx);
                        assert_eq!(e.doc.save(), source, "{left}");
                    });
                })
                .unwrap();
        }
    }

    /// The place below a new rule or formula holds when the tab or the view is
    /// left, for a dialog too: what is typed later does not replace the block.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_on_below_a_new_block_after_leaving() {
        use crate::modes::Mode;
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::{Caret, TextPath};
        for (action, made) in [(Action::Rule, "one\n\n---\n"), (Action::Math, "one\n\n$$\nx\n$$\n")] {
            for leave in ["tab", "dialog", "read", "read and tab", "source"] {
                let mut cx = gpui::TestAppContext::single();
                if leave == "dialog" {
                    let dir = std::env::temp_dir().join(format!(
                        "marklore-toolbar-dialog-{}",
                        std::process::id()
                    ));
                    let _ = std::fs::remove_dir_all(&dir);
                    std::fs::create_dir_all(&dir).unwrap();
                    let note = dir.join("a.md");
                    std::fs::write(&note, "one\n").unwrap();
                    let settings = dir.join("settings.cfg");
                    cx.update(|cx| {
                        crate::editor::bind_keys(cx);
                        crate::find::bind_keys(cx);
                        crate::shell::bind_keys(cx);
                    });
                    let style = crate::editor::state_tests::test_style();
                    let (shell, vcx) = cx.add_window_view(move |w, cx| {
                        crate::shell::Shell::new(Some(note), Default::default(), style, "test", 18, settings, w, cx)
                    });
                    vcx.update(|w, cx| {
                        let ed = shell.read(cx).editor().cloned().unwrap();
                        ed.update(cx, |e, cx| {
                            e.set_mode(Mode::Edit, w, cx);
                            e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                            action.run(e, w, cx);
                            if let Some(pop) = &e.math_pop {
                                pop.input.clone().update(cx, |input, _| input.buf.text = "x".into());
                            }
                        });
                        shell.update(cx, |s, cx| {
                            s.open_settings(None, w, cx);
                            s.close_settings(w, cx);
                        });
                        ed.update(cx, |e, cx| {
                            e.set_mode(Mode::Edit, w, cx);
                            assert_eq!(e.note_text(), made, "{leave}");
                            e.replace_text_in_range(None, "two", w, cx);
                            let saved = e.doc.save();
                            assert!(saved.starts_with(made) && saved.trim_end().ends_with("\ntwo"), "{leave}: {saved:?}");
                        });
                    });
                    let _ = std::fs::remove_dir_all(&dir);
                    continue;
                }
                let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), "one\n", &mut cx, |_, _| {});
                let window = cx.windows().last().copied().unwrap();
                window
                    .update(&mut cx, |_, w, cx| {
                        ed.update(cx, |e, cx| {
                            e.set_mode(Mode::Edit, w, cx);
                            e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                            action.run(e, w, cx);
                            if let Some(pop) = &e.math_pop {
                                pop.input.clone().update(cx, |input, _| input.buf.text = "x".into());
                            }
                            match leave {
                                "tab" => e.leave_tab(w, cx),
                                "source" => e.set_mode(Mode::Source, w, cx),
                                _ => e.set_mode(Mode::Read, w, cx),
                            }
                            if leave == "read and tab" {
                                e.leave_tab(w, cx);
                            }
                            e.set_mode(Mode::Edit, w, cx);
                            assert_eq!(e.note_text(), made, "{leave}");
                            e.replace_text_in_range(None, "two", w, cx);
                            let saved = e.doc.save();
                            assert!(saved.starts_with(made) && saved.trim_end().ends_with("\ntwo"), "{leave}: {saved:?}");
                        });
                    })
                    .unwrap();
            }
        }
    }

    /// A formula begun below a new rule and cancelled leaves the place there.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_on_below_a_new_rule_after_a_cancelled_formula() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::{Caret, TextPath};
        for display in [false, true] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), "one\n", &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        e.replace_text_in_range(None, "$", w, cx);
                        assert!(e.math_pop.is_some());
                        if display {
                            assert!(e.upgrade_math_pop_to_display(cx));
                        }
                        assert!(e.finish_math_pop(false, cx));
                        assert_eq!(e.doc.save(), "one\n\n---\n", "{display}");
                        e.replace_text_in_range(None, "two", w, cx);
                        let saved = e.doc.save();
                        assert!(saved.starts_with("one\n\n---\n") && saved.trim_end().ends_with("\ntwo"), "{display}: {saved:?}");
                    });
                })
                .unwrap();
        }
    }

    /// Tab and Shift+Tab below a new rule in a list item move the item; typing
    /// goes on below the rule there.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_on_below_a_new_rule_after_its_list_item_is_moved() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::Caret;
        for (source, back) in [("- one\n- two\n", false), ("- one\n- two\n", true), ("- two\n", true)] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        let path = e.doc.text_paths().pop().unwrap();
                        e.move_to(Caret { path, at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        assert!(e.block_gap.is_some());
                        let before = e.caret.path.clone();
                        e.handle_tab(back, w, cx);
                        assert_ne!(e.caret.path, before, "{source:?} {back}");
                        assert_eq!(e.block_gap, Some((e.caret.path.clone(), true)), "{source:?} {back}");
                        e.replace_text_in_range(None, "three", w, cx);
                        let saved = e.doc.save();
                        let at = |s: &str| saved.find(s).unwrap_or_else(|| panic!("{s} missing in {saved:?}"));
                        assert!(at("two") < at("---") && at("---") < at("three"), "{saved:?}");
                    });
                })
                .unwrap();
        }
    }

    /// A note of properties and a block without text opens with the caret
    /// below the properties: what is typed at once starts a paragraph there.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_in_a_note_without_text_starts_below_its_properties() {
        use gpui::EntityInputHandler as _;
        for block in ["| A | B |\n| --- | --- |\n| 1 | 2 |\n", "```\ncode\n```\n", "$$\nx\n$$\n"] {
            let mut cx = gpui::TestAppContext::single();
            let source = format!("---\na: b\n---\n\n{block}");
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), &source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window.update(&mut cx, |_, w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx))).unwrap();
            // Drawn once: the place is still there.
            window.update(&mut cx, |_, w, _| w.refresh()).unwrap();
            cx.run_until_parked();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        assert!(e.block_gap.is_some(), "{block:?}");
                        e.replace_text_in_range(None, "X", w, cx);
                        assert_eq!(e.doc.save(), format!("---\na: b\n---\n\nX\n\n{block}"));
                    });
                })
                .unwrap();
        }
    }

    /// Typing goes where the caret was put by a jump, not below the rule it
    /// was at; properties added above leave it below the rule.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_goes_where_a_jump_put_the_caret() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::{Caret, TextPath};
        for what in ["outline", "link", "caret alone", "source", "properties"] {
            let source = if what == "source" { "---\na: b\n---\n\n[one](b.md)\n" } else { "# Head\n\n[one](b.md)\n" };
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        e.move_to(Caret { path: TextPath::top(1), at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        assert!(e.block_gap.is_some());
                        match what {
                            "outline" => e.scroll_to_outline_path(&TextPath::top(0), w, cx),
                            "link" => e.put_caret_on_link(1, 0),
                            // However the caret got there.
                            "caret alone" => e.caret = Caret { path: TextPath::top(0), at: 0 },
                            "source" => e.open_frontmatter_source(0, w, cx),
                            _ => e.insert_frontmatter_and_open("a: b", cx),
                        }
                        e.replace_text_in_range(None, "X", w, cx);
                        let saved = e.doc.save();
                        let end = if what == "properties" { "---\n\nX" } else { "---" };
                        assert!(saved.contains('X') && saved.trim_end().ends_with(end), "{what}: {saved:?}");
                    });
                })
                .unwrap();
        }
    }

    /// The place below a new rule goes with the rule, and when a match found
    /// takes the selection.
    #[cfg(feature = "shot")]
    #[test]
    fn the_place_below_a_new_rule_goes_with_the_rule_or_the_caret() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::{Caret, TextPath};
        for (what, expected) in [("rule removed", "twoone\n"), ("found", "two\n\n---\n")] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), "one\n", &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                        Action::Rule.run(e, w, cx);
                        assert!(e.block_gap.is_some());
                        if what == "found" {
                            e.reveal_find_match_at("one", None, w, cx);
                            e.step_find(true, w, cx);
                            e.close_find(w, cx);
                        } else {
                            e.replace_whole_document_text_from_source("one\n", cx);
                        }
                        assert!(e.block_gap.is_none(), "{what}");
                        e.replace_text_in_range(None, "two", w, cx);
                        assert_eq!(e.doc.save(), expected, "{what}");
                    });
                })
                .unwrap();
        }
    }

    /// Runs `test` on a note in Edit, the caret at the start of its first block.
    #[cfg(feature = "shot")]
    fn in_edit(source: &str, test: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>)) {
        use marklore_core::edit::{Caret, TextPath};
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.move_to(Caret { path: TextPath::top(0), at: 0 }, false, cx);
                    test(e, w, cx);
                });
            })
            .unwrap();
    }

    /// The ids of the buttons drawn as on.
    #[cfg(feature = "shot")]
    fn shown_on(e: &Editor, cx: &gpui::App) -> Vec<&'static str> {
        let on = e.toolbar_appearance(cx).on;
        (0..TOTAL_TOOLS)
            .filter(|&i| on & (1 << i) != 0)
            .filter_map(tool_id_by_index)
            .collect()
    }

    /// A button is on when the caret or the whole selection has its style or
    /// structure, and pressing the first of those that are on takes it off.
    #[cfg(feature = "shot")]
    #[test]
    fn buttons_show_what_is_at_the_caret_or_over_the_selection() {
        use marklore_core::edit::Caret;
        let check = |source: &str, from: usize, to: usize, on: &[&'static str]| {
            in_edit(source, |e, w, cx| {
                let path = e.doc.text_paths()[0].clone();
                e.move_to(Caret { path: path.clone(), at: from }, false, cx);
                if to != from {
                    e.move_to(Caret { path, at: to }, true, cx);
                }
                assert_eq!(shown_on(e, cx), on, "{source:?} {from}..{to}");
                if let Some(&id) = on.first() {
                    let ix = tool_index_by_id(id).unwrap();
                    let tool = GROUPS.iter().flat_map(|(_, tools)| *tools).nth(ix).unwrap();
                    tool.action.run(e, w, cx);
                    assert!(!shown_on(e, cx).contains(&id), "{source:?} {from}..{to}: {id} pressed");
                }
            });
        };
        check("a **bold** c\n", 1, 1, &[]);
        check("a **bold** c\n", 4, 4, &["bold"]);
        check("a **bold** c\n", 0, 6, &[]);
        check("a **bold** c\n", 2, 6, &["bold"]);
        check("*i* ~~s~~ `c`\n", 1, 1, &["italic"]);
        check("*i* ~~s~~ `c`\n", 3, 3, &["strike"]);
        check("*i* ~~s~~ `c`\n", 5, 5, &["inline"]);
        // Inline code goes as soon as a part of the selection is code.
        check("*i* ~~s~~ `c`\n", 0, 5, &["inline"]);
        check("one\n", 1, 1, &[]);
        check("- one\n", 1, 1, &["bullet"]);
        check("1. one\n", 1, 1, &["ordered"]);
        check("- [ ] one\n", 1, 1, &["bullet", "task"]);
        check("> one\n", 1, 1, &["quote"]);
    }

    /// A style put on for the next letters shows at once and goes with the caret.
    #[cfg(feature = "shot")]
    #[test]
    fn a_style_waiting_for_the_next_letters_is_shown_until_the_caret_moves() {
        use marklore_core::edit::{Caret, TextPath};
        in_edit("plain\n", |e, w, cx| {
            Action::Inline(BubbleAction::Bold).run(e, w, cx);
            assert_eq!(shown_on(e, cx), ["bold"]);
            Action::Inline(BubbleAction::Code).run(e, w, cx);
            assert_eq!(shown_on(e, cx), ["bold", "inline"]);
            e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
            assert!(shown_on(e, cx).is_empty());
        });
    }

    /// The quote round a list cannot be taken off from the first paragraph of
    /// an item: its button is grey, and so not on.
    #[cfg(feature = "shot")]
    #[test]
    fn a_grey_button_is_not_on() {
        use marklore_core::edit::Caret;
        in_edit("> - one\n", |e, _, cx| {
            let path = e.doc.text_paths()[0].clone();
            e.move_to(Caret { path, at: 1 }, false, cx);
            let quote = 1u32 << tool_index_by_id("quote").unwrap();
            assert!(e.tools_on() & quote != 0);
            assert!(e.toolbar_appearance(cx).enabled & quote == 0);
            assert_eq!(shown_on(e, cx), ["bullet"]);
        });
    }

    /// Selected cells and the whole note count with all their text.
    #[cfg(feature = "shot")]
    #[test]
    fn selected_cells_and_the_whole_note_show_the_style_all_their_text_has() {
        use marklore_core::edit::TextPath;
        in_edit("| **a** | b |\n| --- | --- |\n| **c** | d |\n", |e, _, cx| {
            let rect = |head| CellRect { table: TextPath::top(0), anchor: (0, 0), head };
            e.select_cells(rect((1, 0)), cx);
            assert_eq!(shown_on(e, cx), ["bold"]);
            e.select_cells(rect((1, 1)), cx);
            assert!(shown_on(e, cx).is_empty());
        });
        in_edit("**one**\n\n**two**\n", |e, w, cx| {
            e.set_node_sel(None);
            assert_eq!(shown_on(e, cx), ["bold"]);
            Action::Inline(BubbleAction::Bold).run(e, w, cx);
            assert_eq!(e.doc.save(), "one\n\ntwo\n");
            assert!(shown_on(e, cx).is_empty());
        });
    }

    /// The toolbar is drawn again for a caret step only when that changes what
    /// it shows, and over the Source pane it shows no style.
    #[cfg(feature = "shot")]
    #[test]
    fn a_caret_step_inside_a_style_leaves_the_toolbar_as_drawn() {
        use marklore_core::edit::{Caret, TextPath};
        in_edit("a **bold** c\n", |e, w, cx| {
            let place = |at| Caret { path: TextPath::top(0), at };
            e.move_to(place(4), false, cx);
            let drawn = e.toolbar_appearance(cx);
            e.move_to(place(5), false, cx);
            assert!(e.toolbar_appearance(cx) == drawn);
            e.move_to(place(1), false, cx);
            assert!(e.toolbar_appearance(cx) != drawn);
            e.move_to(place(4), false, cx);
            e.set_mode(crate::modes::Mode::Source, w, cx);
            assert!(shown_on(e, cx).is_empty());
        });
    }

    /// Closes the open formula box with `tex` typed in it.
    #[cfg(feature = "shot")]
    fn commit_formula(e: &mut Editor, tex: &str, cx: &mut Context<Editor>) {
        let input = e.math_pop.as_ref().expect("the box is open").input.clone();
        input.update(cx, |input, _| input.buf.text = tex.into());
        assert!(e.finish_math_pop(true, cx));
    }

    /// With an image picked and its caption being typed in, a rule or a formula
    /// goes beside the image, which stays.
    #[cfg(feature = "shot")]
    #[test]
    fn a_rule_or_formula_goes_beside_the_picked_image() {
        use marklore_core::edit::TextPath;
        use marklore_core::imglayout::ImagePlace;
        for (action, saved) in [
            (Action::Rule, "![p](a.png)\n\n---\n"),
            (Action::Math, "![p](a.png)\n\n$$\nx\n$$\n"),
            (Action::Inline(BubbleAction::InlineMath), "![p](a.png)$x$\n"),
        ] {
            in_edit("![p](a.png)\n", |e, w, cx| {
                e.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                let (_, focus) = e.image_box_script_field("title", cx).unwrap();
                w.focus(&focus, cx);
                action.run(e, w, cx);
                if !matches!(action, Action::Rule) {
                    commit_formula(e, "x", cx);
                }
                assert_eq!(e.doc.save(), saved);
                e.undo(&crate::editor::Undo, w, cx);
                assert_eq!(e.doc.save(), "![p](a.png)\n");
            });
        }
    }

    /// A rule over the whole note takes its place, blocks without text too, as
    /// one undo step, and the page has one row for each block that is left.
    #[cfg(feature = "shot")]
    #[test]
    fn a_rule_over_the_whole_note_takes_the_place_of_all_its_blocks() {
        let source = "```\nx\n```\n\none\n\n$$\ny\n$$\n";
        in_edit(source, |e, w, cx| {
            e.set_node_sel(None);
            Action::Rule.run(e, w, cx);
            assert_eq!(e.doc.save(), "---\n");
            assert_eq!(e.list.item_count(), e.doc.blocks.len());
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.doc.save(), source);
            assert_eq!(e.list.item_count(), e.doc.blocks.len());
        });
    }

    /// Over a whole note of one paragraph the inline formula takes in its text;
    /// over several blocks, as over any such selection, the button is grey.
    #[cfg(feature = "shot")]
    #[test]
    fn inline_math_over_the_whole_note_takes_in_the_text_of_its_one_paragraph() {
        let action = Action::Inline(BubbleAction::InlineMath);
        in_edit("one two\n", |e, w, cx| {
            e.set_node_sel(None);
            action.run(e, w, cx);
            assert!(e.math_pop.is_some());
            assert!(e.finish_math_pop(false, cx));
            assert_eq!(e.doc.save(), "one two\n");
            assert_eq!(e.node_selection(), Some(None));
            action.run(e, w, cx);
            assert!(e.math_pop.is_some());
            assert!(e.finish_math_pop(true, cx));
            assert_eq!(e.doc.save(), "$one two$\n");
        });
        in_edit("one\n\ntwo\n", |e, w, cx| {
            e.set_node_sel(None);
            assert!(!action.enabled(e, cx));
            action.run(e, w, cx);
            assert!(e.math_pop.is_none());
            assert_eq!(e.doc.save(), "one\n\ntwo\n");
        });
    }

    /// The formula goes into the cell with the caret; the others are not selected any more.
    #[cfg(feature = "shot")]
    #[test]
    fn inline_math_with_cells_selected_clears_that_selection() {
        use marklore_core::edit::TextPath;
        let source = "| a | b |\n| --- | --- |\n| c | d |\n";
        in_edit(source, |e, w, cx| {
            let rect = marklore_core::cell::CellRect { table: TextPath::top(0), anchor: (0, 0), head: (1, 1) };
            e.select_cells(rect, cx);
            Action::Inline(BubbleAction::InlineMath).run(e, w, cx);
            assert!(e.math_pop.is_some());
            assert!(e.cells.sel.is_none());
            assert!(e.finish_math_pop(false, cx));
            assert_eq!(e.doc.save(), source);
            assert!(e.cells.sel.is_some());
        });
    }

    /// While typing would go on below a rule, the buttons that bring their own
    /// text put it there; those that work on text are grey.
    #[cfg(feature = "shot")]
    #[test]
    fn buttons_act_at_the_place_below_a_rule() {
        use marklore_core::edit::{Caret, TextPath};
        let inline = Action::Inline(BubbleAction::InlineMath);
        let source = "one\n\n---\n";
        for (what, saved) in [
            ("rule", "one\n\n---\n\n---\n"),
            ("math", "one\n\n---\n\n$$\nx\n$$\n"),
            ("inline math", "one\n\n---\n\n$x$\n"),
            ("link", "one\n\n---\n\n[a](https://b.example)\n"),
        ] {
            in_edit(source, |e, w, cx| {
                let place = Some((TextPath::top(1), true));
                e.move_to(Caret { path: TextPath::top(1), at: 0 }, false, cx);
                e.block_gap = place.clone();
                for action in [Action::Rule, Action::Math, Action::Code, Action::Table, Action::Image, inline, Action::Inline(BubbleAction::Link)] {
                    assert!(action.enabled(e, cx), "{what}");
                }
                for action in [Action::Inline(BubbleAction::Bold), Action::Style, Action::BlockStyle(Structure::Quote), Action::Details, Action::Footnote] {
                    assert!(!action.enabled(e, cx), "{what}");
                }
                match what {
                    "rule" => Action::Rule.run(e, w, cx),
                    "link" => e.insert_toolbar_link("a", "https://b.example", cx),
                    _ => {
                        let action = if what == "math" { Action::Math } else { inline };
                        action.run(e, w, cx);
                        assert!(e.finish_math_pop(false, cx));
                        assert_eq!((e.doc.save().as_str(), &e.block_gap), (source, &place), "{what}");
                        action.run(e, w, cx);
                        commit_formula(e, "x", cx);
                    }
                }
                assert_eq!(e.doc.save(), saved, "{what}");
                assert_eq!(e.list.item_count(), e.doc.blocks.len(), "{what}");
                e.undo(&crate::editor::Undo, w, cx);
                assert_eq!((e.doc.save().as_str(), &e.block_gap), (source, &place), "{what}");
            });
        }
    }

    /// Undo with a new formula's box still empty closes the box; the edit
    /// before it goes with the next press.
    #[cfg(feature = "shot")]
    #[test]
    fn undo_with_an_empty_formula_box_closes_the_box_alone() {
        use gpui::EntityInputHandler as _;
        for action in [Action::Math, Action::Inline(BubbleAction::InlineMath)] {
            in_edit("one\n", |e, w, cx| {
                e.replace_text_in_range(None, "two", w, cx);
                action.run(e, w, cx);
                assert!(e.math_pop.is_some());
                Action::Undo.run(e, w, cx);
                assert!(e.math_pop.is_none());
                assert_eq!(e.doc.save(), "twoone\n");
                Action::Undo.run(e, w, cx);
                assert_eq!(e.doc.save(), "one\n");
            });
        }
    }

    /// `$` typed at the place below a block opens the formula box there,
    /// whatever that block is.
    #[cfg(feature = "shot")]
    #[test]
    fn a_dollar_below_any_block_opens_the_formula_box() {
        use gpui::EntityInputHandler as _;
        for source in ["```\nx\n```\n", "<div>raw</div>\n", "$$\ny\n$$\n"] {
            in_edit(source, |e, w, cx| {
                e.block_gap = Some((marklore_core::edit::TextPath::top(0), true));
                e.replace_text_in_range(None, "$", w, cx);
                assert!(e.math_pop.is_some(), "{source:?}");
                commit_formula(e, "a", cx);
                assert_eq!(e.doc.save(), format!("{source}\n$a$\n"));
            });
        }
    }

    /// A match in the block the caret is beside is what typing then replaces.
    #[cfg(feature = "shot")]
    #[test]
    fn typing_after_a_find_in_the_block_beside_replaces_the_match() {
        use gpui::EntityInputHandler as _;
        in_edit("```\none\n```\n", |e, w, cx| {
            e.block_gap = Some((marklore_core::edit::TextPath::top(0), true));
            e.reveal_find_match_at("one", None, w, cx);
            e.step_find(true, w, cx);
            e.close_find(w, cx);
            assert!(e.block_gap.is_none());
            e.replace_text_in_range(None, "X", w, cx);
            assert_eq!(e.doc.save(), "```\nX\n```\n");
        });
    }

    /// A note read again after a change outside keeps the place below a rule
    /// as long as that rule is still there.
    #[cfg(feature = "shot")]
    #[test]
    fn a_note_read_again_keeps_the_place_below_its_rule() {
        use gpui::EntityInputHandler as _;
        use marklore_core::edit::{Caret, TextPath};
        for (text, saved) in [("one more\n\n---\n", Some("one more\n\n---\n\ntwo\n")), ("one\n", None), ("one\n\n```\nx\n```\n", None)] {
            in_edit("one\n", |e, w, cx| {
                e.move_to(Caret { path: TextPath::top(0), at: 3 }, false, cx);
                Action::Rule.run(e, w, cx);
                e.apply_document_text(text.into(), false, cx);
                assert_eq!(e.block_gap.is_some(), saved.is_some(), "{text:?}");
                if let Some(saved) = saved {
                    e.replace_text_in_range(None, "two", w, cx);
                    assert_eq!(e.doc.save(), saved);
                }
            });
        }
    }

    /// The Code form keeps the whole note selected until its block is really
    /// put in: closed, or refused for a picture, it leaves all as it was.
    #[cfg(feature = "shot")]
    #[test]
    fn code_over_the_whole_note_takes_the_selection_only_with_its_block() {
        use marklore_core::edit::{Caret, TextPath};
        for (source, saved) in [
            ("# Title\n\ntext\n", "```\nTitle\n\ntext\n```\n"),
            ("```\nx\n```\n\n![p](a.png)\n", "```\nx\n```\n\n![p](a.png)\n"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        e.move_to(Caret { path: TextPath::top(0), at: 0 }, false, cx);
                        e.set_node_sel(None);
                        Action::Code.run(e, w, cx);
                        assert!(e.toolbar.form.is_some());
                        e.close_editing_tools(w, cx);
                        assert_eq!(e.node_selection(), Some(None), "{source}");
                        Action::Code.run(e, w, cx);
                        e.submit_toolbar_form(w, cx);
                        assert_eq!(e.doc.save(), saved);
                        if saved != source {
                            assert!(e.sel().is_some());
                            e.undo(&crate::editor::Undo, w, cx);
                            assert_eq!(e.doc.save(), source);
                        }
                        assert_eq!(e.node_selection(), Some(None), "{source}");
                    });
                })
                .unwrap();
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_style_menu_window_geometry_keys_and_click_away() {
        use std::path::PathBuf;

        struct Host(Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        enable_toolbar_control_recording();
        let saved_theme = crate::theme::current();
        crate::theme::set(crate::theme::Theme::Light);

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            crate::editor::bind_keys(cx);
            bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::from("Note.md"),
                "Paragraph text.\n\n## Second\n",
                cx,
            );
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();

        let painted_menu = |vcx: &mut gpui::VisualTestContext, ed: &Entity<Editor>| -> Bounds<Pixels> {
            vcx.update(|_, cx| {
                let hits = ed.read(cx).toolbar.bounds.hits.borrow();
                let top_row = hits["body"];
                let bot_row = hits["h6"];
                let left = top_row.left() - px(space::S1);
                let top = top_row.top() - px(space::S1);
                let right = top_row.right() + px(space::S1);
                let bottom = bot_row.bottom() + px(space::S1);
                Bounds::from_corners(point(left, top), point(right, bottom))
            })
        };

        // 1. Room below: sits 4 px below stored origin.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu(point(px(120.0), px(68.0)), w, cx)));
        vcx.run_until_parked();
        let b_room = painted_menu(vcx, &ed);
        assert_eq!(b_room.origin, point(px(120.0), px(72.0)));
        assert!(b_room.size.width >= px(STYLE_MENU_MIN_W));
        let (menu_w, menu_h) = (b_room.size.width, b_room.size.height);

        // 2. No room below: GPUI snaps bottom edge to 8 px window margin (no flip above).
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu(point(px(120.0), px(760.0)), w, cx)));
        vcx.run_until_parked();
        assert_eq!(painted_menu(vcx, &ed).origin, point(px(120.0), px(800.0) - menu_h - px(layout::POPUP_CLAMP_MARGIN)));

        // 3. Near/past left and right window edges: GPUI snaps inside 8 px margin.
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu(point(px(-12.0), px(68.0)), w, cx)));
        vcx.run_until_parked();
        assert_eq!(painted_menu(vcx, &ed).origin, point(px(layout::POPUP_CLAMP_MARGIN), px(72.0)));

        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu(point(px(960.0), px(68.0)), w, cx)));
        vcx.run_until_parked();
        assert_eq!(painted_menu(vcx, &ed).origin, point(px(1000.0) - menu_w - px(layout::POPUP_CLAMP_MARGIN), px(72.0)));

        // 4. Long list relative to a short 160 px window: GPUI snaps top edge to 8 px margin.
        vcx.simulate_resize(size(px(1000.0), px(160.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu(point(px(120.0), px(68.0)), w, cx)));
        vcx.run_until_parked();
        assert_eq!(painted_menu(vcx, &ed).origin, point(px(120.0), px(layout::POPUP_CLAMP_MARGIN)));

        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.close_style_menu(false, w, cx)));
        vcx.run_until_parked();

        // 5. Keyboard navigation: open from "style" button, wrap arrows, Home/End, Escape and Tab/Shift-Tab.
        let style_ix = tool_index_by_id("style").unwrap();
        let is_style_btn_focused = |vcx: &mut gpui::VisualTestContext, ed: &Entity<Editor>| -> bool {
            vcx.update(|w, cx| {
                ed.read(cx)
                    .toolbar
                    .bar
                    .as_ref()
                    .is_some_and(|bar| bar.read(cx).focuses[style_ix].is_focused(w))
            })
        };

        assert!(vcx.update(|w, cx| ed.update(cx, |e, cx| e.focus_toolbar_button("style", w, cx))));
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.as_ref().map(|m| m.selected)), Some(0));

        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.as_ref().map(|m| m.selected)), Some(6));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.as_ref().map(|m| m.selected)), Some(0));
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.as_ref().map(|m| m.selected)), Some(6));
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.as_ref().map(|m| m.selected)), Some(0));

        // Escape, Tab, and Shift-Tab each close the menu and restore focus to the "style" trigger button.
        for close_key in ["escape", "tab", "shift-tab"] {
            if vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_none()) {
                vcx.simulate_keystrokes("down");
                vcx.run_until_parked();
            }
            assert!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_some()));
            vcx.simulate_keystrokes(close_key);
            vcx.run_until_parked();
            assert!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_none()), "{close_key} closed");
            assert!(is_style_btn_focused(vcx, &ed), "{close_key} restored trigger focus");
        }

        // 6. Trigger-aware click-away: clicking the "style" button while open toggles it closed cleanly;
        // clicking elsewhere outside closes it via on_mouse_down_out.
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        let style_rect = vcx.update(|_, cx| ed.read(cx).toolbar.bounds.style.get().expect("style button bounds"));
        vcx.simulate_click(style_rect.center(), gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_none()));

        vcx.update(|w, cx| ed.update(cx, |e, cx| e.open_style_menu_from_button(w, cx)));
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_some()));
        vcx.simulate_mouse_down(point(px(700.0), px(500.0)), MouseButton::Left, gpui::Modifiers::default());
        vcx.simulate_mouse_up(point(px(700.0), px(500.0)), MouseButton::Left, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).toolbar.style_menu.is_none()));

        crate::theme::set(saved_theme);
    }
}
