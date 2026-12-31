use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, EntityId, FocusHandle, Focusable, KeyBinding, MouseButton,
    Window, actions, div, px,
};
use marklore_core::i18n::t;
use marklore_core::{Block, RawKind};

use super::{Editor, markdown};
use crate::dialog::{
    ButtonTone, Dialog, dialog_focus_ring, modal_footer, render_dialog_button,
};
use crate::find::{FindInput, FindInputEvent};
use crate::shell_style::focus::{self, Kind};
use crate::shell_style::{radius, space};

actions!(
    insert_form,
    [FormTab, FormShiftTab, FormActivate, FormCancel, FormSwallow]
);

struct ToolbarFormKeysBound;
impl gpui::Global for ToolbarFormKeysBound {}

pub(crate) fn ensure_keys_bound(cx: &mut App) {
    if cx.has_global::<ToolbarFormKeysBound>() {
        return;
    }
    cx.set_global(ToolbarFormKeysBound);
    let f = Some("InsertForm && !LinkInput");
    let fi = Some("InsertForm > LinkInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", FormTab, f),
        KeyBinding::new("shift-tab", FormShiftTab, f),
        KeyBinding::new("enter", FormActivate, f),
        KeyBinding::new("space", FormActivate, f),
        KeyBinding::new("escape", FormCancel, f),
        // Overrides find::bind_keys LinkInput tab/shift-tab when inside InsertForm.
        KeyBinding::new("tab", FormTab, fi),
        KeyBinding::new("shift-tab", FormShiftTab, fi),
    ]);
    for key in [
        "backspace",
        "delete",
        "up",
        "down",
        "left",
        "right",
        "home",
        "end",
        "pageup",
        "pagedown",
        "ctrl-z",
        "ctrl-y",
        "ctrl-shift-z",
        "ctrl-f",
        "ctrl-k",
        "ctrl-b",
        "ctrl-i",
        "ctrl-s",
    ] {
        crate::keys::bind_keys(cx, [KeyBinding::new(key, FormSwallow, f)]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormFocus {
    First,
    Second,
    /// `首行为表头`, `首列为表头` (the table form).
    Header,
    RowHeader,
    Lang(usize),
    Cancel,
    Submit,
}

impl FormFocus {
    #[cfg(feature = "shot")]
    fn name(self) -> String {
        match self {
            Self::First => "first".into(),
            Self::Second => "second".into(),
            Self::Header => "header".into(),
            Self::RowHeader => "row-header".into(),
            Self::Lang(i) => format!("lang:{i}"),
            Self::Cancel => "cancel".into(),
            Self::Submit => "submit".into(),
        }
    }
}

pub(crate) fn filtered_languages(query: &str) -> Vec<&'static str> {
    let q = query.to_ascii_lowercase();
    LANGUAGES
        .iter()
        .copied()
        .filter(|s| s.starts_with(&q) && *s != q)
        .collect()
}

pub(crate) fn form_stops(kind: FormKind, lang_count: usize) -> Vec<FormFocus> {
    let mut stops = Vec::with_capacity(4 + lang_count);
    stops.push(FormFocus::First);
    if matches!(kind, FormKind::Link | FormKind::Table) {
        stops.push(FormFocus::Second);
    }
    if kind == FormKind::Table {
        stops.extend([FormFocus::Header, FormFocus::RowHeader]);
    }
    if kind == FormKind::Code {
        for i in 0..lang_count {
            stops.push(FormFocus::Lang(i));
        }
    }
    stops.push(FormFocus::Cancel);
    stops.push(FormFocus::Submit);
    stops
}

pub(crate) fn step_form_focus(
    stops: &[FormFocus],
    current: Option<FormFocus>,
    forward: bool,
) -> Option<FormFocus> {
    if stops.is_empty() {
        return None;
    }
    let ix = current.and_then(|c| stops.iter().position(|&s| s == c));
    let next = match ix {
        Some(i) if forward => (i + 1) % stops.len(),
        Some(i) => (i + stops.len() - 1) % stops.len(),
        None if forward => 0,
        None => stops.len() - 1,
    };
    Some(stops[next])
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FormKind {
    Link,
    Table,
    Code,
    Anchor,
}

impl FormKind {
    fn title(self) -> &'static str {
        match self {
            Self::Link => t("插入链接"),
            Self::Table => t("插入表格"),
            Self::Code => t("代码块"),
            Self::Anchor => t("复制指向这里的链接"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Revision {
    Rich(u64),
    Source(EntityId, u64),
}

impl Revision {
    pub(super) fn read(e: &Editor, cx: &App) -> Self {
        match e.toolbar_source() {
            Some(src) => Self::Source(src.entity_id(), src.read(cx).edit_revision()),
            None => Self::Rich(e.doc_rev),
        }
    }
}

pub(crate) struct InsertForm {
    pub(super) kind: FormKind,
    pub(super) first: Entity<FindInput>,
    pub(super) second: Option<Entity<FindInput>>,
    focus: FocusHandle,
    focused_control: Option<FormFocus>,
    revision: Revision,
    error: Option<&'static str>,
    /// The table form's `首行为表头` and `首列为表头`.
    header: bool,
    row_header: bool,
    anchor: Option<crate::ctxprops::AnchorPrompt>,
    /// Where the context menu was opened (`自定义尺寸…` there): the table goes
    /// after that block and no selection is replaced.
    table_spot: Option<marklore_core::edit::TextPath>,
    bounds: crate::floating::BoundsCell,
    fields_bounds: crate::floating::BoundsCell,
}

enum Insert {
    Link { label: String, dest: String },
    Table(markdown::TableShape),
    Code { language: String },
}

const LANGUAGES: &[&str] = &[
    "python",
    "javascript",
    "typescript",
    "r",
    "julia",
    "cpp",
    "sql",
    "bash",
    "json",
    "markdown",
    "mermaid",
];

impl Editor {
    fn toolbar_field(
        &self,
        id: &'static str,
        placeholder: &'static str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> Entity<FindInput> {
        let weak = cx.weak_entity();
        cx.new(|cx| {
            let mut input = FindInput::new_standalone(
                id,
                "LinkInput",
                placeholder,
                self.style.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(editor) = weak.upgrade() {
                        editor.update(cx, |e, cx| match ev {
                            FindInputEvent::Submit => e.submit_toolbar_form(window, cx),
                            FindInputEvent::Cancel => e.close_editing_tools(window, cx),
                            FindInputEvent::Changed => e.toolbar_form_changed(cx),
                            FindInputEvent::Tab => e.step_toolbar_form_field(window, cx),
                            _ => {}
                        });
                    }
                }),
                cx,
            );
            input.set_text(value, cx);
            input.select_all_text(cx);
            input
        })
    }

    pub(super) fn open_toolbar_form(
        &mut self,
        kind: FormKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ensure_keys_bound(cx);
        self.close_ctx_menu(false, window, cx);
        self.close_breadcrumb_menu(cx);
        self.close_backlinks_card(cx);
        self.dismiss_link_preview(false, cx);
        self.dismiss_link_tooltip(false, cx);
        self.close_link_box(false, window, cx);
        self.bubble.clear_shown();
        let (first, second) = match kind {
            FormKind::Link => {
                let label = self.toolbar_selected_text(cx);
                let url = self.link_input.clone();
                url.update(cx, |input, cx| {
                    input.set_text("", cx);
                    input.set_placeholder(t("https://… 或 chapter.md#标题"), cx);
                });
                (
                    self.toolbar_field("toolbar-link-label", "", &label, cx),
                    Some(url),
                )
            }
            FormKind::Table => (
                self.toolbar_field("toolbar-columns", "", "3", cx),
                Some(self.toolbar_field("toolbar-rows", "", "3", cx)),
            ),
            FormKind::Code => (
                self.toolbar_field("toolbar-language", "text / python / javascript…", "", cx),
                None,
            ),
            FormKind::Anchor => return,
        };
        let initial = if kind == FormKind::Link {
            second.as_ref().unwrap_or(&first)
        } else {
            &first
        };
        let focus = initial.read(cx).focus_handle(cx);
        self.toolbar.form = Some(InsertForm {
            kind,
            first,
            second,
            focus: cx.focus_handle(),
            focused_control: None,
            revision: Revision::read(self, cx),
            error: None,
            anchor: None,
            header: crate::settings::current().table_insert_header,
            row_header: crate::settings::current().table_insert_row_header,
            table_spot: None,
            bounds: Default::default(),
            fields_bounds: Default::default(),
        });
        window.focus(&focus, cx);
        if kind == FormKind::Link {
            self.open_link_picker(cx);
        }
        cx.notify();
    }

    pub(crate) fn open_anchor_dialog(
        &mut self,
        prompt: crate::ctxprops::AnchorPrompt,
        suggested: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ensure_keys_bound(cx);
        self.close_ctx_menu(false, window, cx);
        self.close_breadcrumb_menu(cx);
        self.close_backlinks_card(cx);
        self.dismiss_link_preview(false, cx);
        self.dismiss_link_tooltip(false, cx);
        self.close_link_box(false, window, cx);
        self.bubble.clear_shown();
        let first = self.toolbar_field("anchor-id-input", t("锚点名称"), suggested, cx);
        let focus = first.read(cx).focus_handle(cx);
        self.toolbar.form = Some(InsertForm {
            kind: FormKind::Anchor,
            first,
            second: None,
            focus: cx.focus_handle(),
            focused_control: None,
            revision: Revision::read(self, cx),
            error: None,
            anchor: Some(prompt),
            header: false,
            row_header: false,
            table_spot: None,
            bounds: Default::default(),
            fields_bounds: Default::default(),
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn anchor_dialog_debug_state(&self, window: &Window, cx: &App) -> String {
        let Some(form) = self.toolbar.form.as_ref().filter(|f| f.kind == FormKind::Anchor) else {
            return "closed".to_string();
        };
        let what = form.anchor.as_ref().map_or("", |a| a.label.as_str());
        let field = form.first.read(cx);
        format!(
            "open what={:?} value={:?} error={:?} focused={}",
            what,
            field.text,
            form.error,
            field.is_focused(window)
        )
    }

    pub(crate) fn toolbar_form_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.toolbar.form {
            form.error = None;
            cx.notify();
        }
    }

    pub(crate) fn step_toolbar_form_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.toolbar.form else {
            return;
        };
        if form.first.read(cx).marked.is_some()
            || form.second.as_ref().is_some_and(|s| s.read(cx).marked.is_some())
        {
            return;
        }
        let lang_count = if form.kind == FormKind::Code {
            filtered_languages(form.first.read(cx).committed_text().as_ref()).len()
        } else {
            0
        };
        let stops = form_stops(form.kind, lang_count);
        let current = if form.first.read(cx).is_focused(window) {
            Some(FormFocus::First)
        } else if form.second.as_ref().is_some_and(|s| s.read(cx).is_focused(window)) {
            Some(FormFocus::Second)
        } else if form.focus.is_focused(window) {
            form.focused_control
        } else {
            None
        };
        let Some(next) = step_form_focus(&stops, current, forward) else {
            return;
        };
        match next {
            FormFocus::First => {
                form.focused_control = None;
                let fh = form.first.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            FormFocus::Second => {
                form.focused_control = None;
                if let Some(sec) = &form.second {
                    let fh = sec.read(cx).focus_handle(cx);
                    window.focus(&fh, cx);
                }
            }
            ctrl => {
                form.focused_control = Some(ctrl);
                let fh = form.focus.clone();
                window.focus(&fh, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn step_toolbar_form_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_toolbar_form_focus(true, window, cx);
    }

    pub(crate) fn activate_toolbar_form_control(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ctrl = self.toolbar.form.as_ref().and_then(|f| f.focused_control);
        match ctrl {
            Some(FormFocus::Cancel) => self.close_editing_tools(window, cx),
            Some(FormFocus::Submit) => self.submit_toolbar_form(window, cx),
            Some(FormFocus::Lang(ix)) => {
                let chosen = self.toolbar.form.as_ref().and_then(|form| {
                    let langs = filtered_languages(form.first.read(cx).committed_text().as_ref());
                    langs.get(ix).copied().map(|lang| (form.first.clone(), lang))
                });
                if let Some((field, lang)) = chosen {
                    field.update(cx, |input, cx| input.set_text(lang, cx));
                    let fh = field.read(cx).focus_handle(cx);
                    if let Some(form) = &mut self.toolbar.form {
                        form.focused_control = None;
                    }
                    window.focus(&fh, cx);
                    self.toolbar_form_changed(cx);
                }
            }
            Some(which @ (FormFocus::Header | FormFocus::RowHeader)) => self.toggle_table_form_header(which, cx),
            Some(FormFocus::First | FormFocus::Second) | None => {}
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn toolbar_input_at_focus(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<Entity<FindInput>> {
        let form = self.toolbar.form.as_ref()?;
        std::iter::once(&form.first)
            .chain(form.second.iter())
            .find(|input| input.read(cx).is_focused(window))
            .cloned()
    }

    pub(crate) fn toolbar_form_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.toolbar.form.as_ref().and_then(|f| f.bounds.get())
    }

    pub(crate) fn toolbar_form_owns_focus(&self, handle: &FocusHandle, cx: &App) -> bool {
        self.toolbar.form.as_ref().is_some_and(|form| {
            form.focus == *handle
                || gpui::Focusable::focus_handle(form.first.read(cx), cx) == *handle
                || form
                    .second
                    .as_ref()
                    .is_some_and(|s| gpui::Focusable::focus_handle(s.read(cx), cx) == *handle)
        })
    }

    pub(crate) fn close_toolbar_form(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.toolbar.form.take() {
            if form.kind == FormKind::Link {
                self.close_link_picker(cx);
                self.link_input
                    .update(cx, |input, cx| input.set_placeholder(t("链接地址"), cx));
            }
            if restore_focus {
                self.focus_toolbar_target(window, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn close_editing_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let menu = self.toolbar.style_menu.take().is_some() | self.toolbar.table_picker.take().is_some();
        if self.toolbar.form.is_some() {
            self.close_toolbar_form(true, window, cx);
        } else if menu {
            cx.notify();
        }
    }

    pub(crate) fn fill_toolbar_link_label(&mut self, label: &str, cx: &mut Context<Self>) {
        let Some(form) = self
            .toolbar
            .form
            .as_ref()
            .filter(|form| form.kind == FormKind::Link)
        else {
            return;
        };
        let text = &form.first.read(cx).text;
        if text.is_empty() || self.link_picker.filled_label.as_ref() == Some(text) {
            form.first.update(cx, |input, cx| input.set_text(label, cx));
            self.link_picker.filled_label = Some(label.to_string());
        }
    }

    fn toolbar_form_value(&self, form: &InsertForm, cx: &App) -> Result<Insert, &'static str> {
        if form.revision != Revision::read(self, cx) || self.modes.is_read() {
            return Err(t("笔记已改变，请关闭此窗口后重新插入。"));
        }
        let a = form.first.read(cx).committed_text();
        let b = form
            .second
            .as_ref()
            .map(|input| input.read(cx).committed_text())
            .unwrap_or_default();
        match form.kind {
            FormKind::Table => {
                let columns = a.trim().parse().ok().filter(|n| (1..=12).contains(n));
                let rows = b.trim().parse().ok().filter(|n| (1..=30).contains(n));
                match (columns, rows) {
                    (Some(columns), Some(rows)) => Ok(Insert::Table(markdown::TableShape {
                        columns,
                        rows,
                        header: form.header,
                        row_header: form.row_header,
                    })),
                    _ => Err(t("表格范围：1–12 列，1–30 行")),
                }
            }
            FormKind::Link => markdown::destination(&self.link_field_target(cx))
                .map(|dest| Insert::Link {
                    label: a.chars().take(2000).collect(),
                    dest,
                })
                .ok_or_else(|| t("请输入有效的链接或本地路径")),
            FormKind::Code => markdown::language(a.as_ref())
                .map(|s| Insert::Code {
                    language: s.to_string(),
                })
                .ok_or_else(|| t("请输入有效的代码语言")),
            FormKind::Anchor => Err(t("这里无法加入锚点")),
        }
    }

    pub(crate) fn submit_toolbar_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.toolbar.form else {
            return;
        };
        if form.first.read(cx).marked.is_some()
            || form.second.as_ref().is_some_and(|s| s.read(cx).marked.is_some())
        {
            return;
        }
        if form.kind == FormKind::Anchor {
            let err = if form.revision != Revision::read(self, cx) {
                Some(t("笔记已改变，请关闭此窗口后重新插入。"))
            } else {
                let raw = form.first.read(cx).committed_text().into_owned();
                let res = form.anchor.as_ref().map_or_else(
                    || Err(t("这里无法加入锚点")),
                    |a| marklore_core::ctxanchor::validate_anchor_id(&raw, &a.taken),
                );
                match res {
                    Ok(id) => {
                        let prompt = self.toolbar.form.as_mut().and_then(|f| f.anchor.take());
                        self.close_editing_tools(window, cx);
                        if let Some(prompt) = prompt {
                            self.apply_anchor_insertion(prompt, id, cx);
                        }
                        return;
                    }
                    Err(msg) => Some(msg),
                }
            };
            if let Some(form) = &mut self.toolbar.form {
                form.error = err;
            }
            cx.notify();
            return;
        }
        let insert = match self.toolbar_form_value(form, cx) {
            Ok(insert) => insert,
            Err(error) => {
                if let Some(form) = &mut self.toolbar.form {
                    form.error = Some(error);
                }
                cx.notify();
                return;
            }
        };
        let table_spot = self.toolbar.form.as_ref().and_then(|f| f.table_spot.clone());
        self.close_editing_tools(window, cx);
        if let (Insert::Table(shape), Some(spot)) = (&insert, &table_spot) {
            if let Some(new) = markdown::table(*shape, "\n") {
                let path = self.place_new_table(new.markdown.clone(), spot, cx);
                self.select_new_table(&path, &new);
                cx.notify();
            }
            return;
        }
        if let Some(src) = self.toolbar_source() {
            // Ctrl+S from the form (find.rs) saves after this: keep it queued before the save.
            cx.defer(move |cx| {
                src.update(cx, |view, cx| {
                    view.markdown_key(
                        |b| match insert {
                            Insert::Link { label, dest } => Some(markdown::link(b, &label, &dest)),
                            Insert::Table(shape) => {
                                let new = markdown::table(shape, b.eol)?;
                                Some(markdown::block(b, &new.markdown, new.offset, new.select))
                            }
                            Insert::Code { language } => {
                                let text = &b.text[b.sel()];
                                let text = if text.is_empty() { t("代码") } else { text };
                                let (body, start) = markdown::code(&language, text, b.eol);
                                Some(markdown::block(b, &body, start, text.len()))
                            }
                        },
                        cx,
                    );
                })
            });
            return;
        }
        match insert {
            Insert::Link { label, dest } => {
                let label = if label.trim().is_empty() {
                    &dest
                } else {
                    label.trim()
                };
                self.insert_toolbar_link(label, &dest, cx);
            }
            Insert::Code { language } => {
                let text = self.toolbar_block_text(cx);
                let (source, _) = markdown::code(&language, &text, "\n");
                let placed = self.insert_toolbar_block(
                    Block::raw(source, RawKind::Code),
                    false,
                    cx,
                );
                if placed.is_some() && self.doc.is_code(&self.caret.path) && !text.is_empty() {
                    self.anchor = Some(self.caret.clone());
                    self.caret.at = self.doc.flat(&self.caret.path).map_or(0, |f| f.text.len());
                }
            }
            Insert::Table(shape) => self.insert_shaped_table(shape, cx),
        }
    }

    /// Inserts a table of `shape` at the caret (the toolbar's picker and
    /// form), in the note or in Source.
    pub(crate) fn insert_shaped_table(&mut self, shape: markdown::TableShape, cx: &mut Context<Self>) {
        if let Some(src) = self.toolbar_source() {
            cx.defer(move |cx| {
                src.update(cx, |view, cx| {
                    view.markdown_key(
                        |b| {
                            let new = markdown::table(shape, b.eol)?;
                            Some(markdown::block(b, &new.markdown, new.offset, new.select))
                        },
                        cx,
                    );
                })
            });
            return;
        }
        let Some(new) = markdown::table(shape, "\n") else {
            return;
        };
        let block = Block::raw(new.markdown.clone(), RawKind::Table);
        if let Some(path) = self.insert_toolbar_block(block, true, cx) {
            self.select_new_table(&path, &new);
        }
    }

    /// The caret in a new table's cell, over the text `markdown::table` asks
    /// for (`列 1`, `行 1`), or at the start of an empty cell.
    pub(crate) fn select_new_table(&mut self, table: &marklore_core::edit::TextPath, new: &markdown::NewTable) {
        let path = marklore_core::edit::TextPath { cell: Some(new.cell), ..table.clone() };
        if self.doc.flat(&path).is_none() {
            return;
        }
        self.caret = marklore_core::edit::Caret { path, at: 0 };
        self.anchor = None;
        if new.select > 0 {
            self.anchor = Some(self.caret.clone());
            self.caret.at = new.select;
        }
    }

    /// The table form's `首行为表头` or `首列为表头`, remembered for the picker too.
    fn toggle_table_form_header(&mut self, which: FormFocus, cx: &mut Context<Self>) {
        let Some(form) = self.toolbar.form.as_mut().filter(|f| f.kind == FormKind::Table) else {
            return;
        };
        match which {
            FormFocus::Header => form.header = !form.header,
            FormFocus::RowHeader => form.row_header = !form.row_header,
            _ => return,
        }
        crate::tablepicker::remember(form.header, form.row_header);
        cx.notify();
    }

    /// `自定义尺寸…`: the table size form.
    pub(crate) fn open_table_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_toolbar_form(FormKind::Table, window, cx);
    }

    /// The size form from the context menu: it inserts after `spot` (the
    /// menu's block) and replaces no selection.
    pub(crate) fn open_table_form_at(&mut self, spot: marklore_core::edit::TextPath, window: &mut Window, cx: &mut Context<Self>) {
        self.open_toolbar_form(FormKind::Table, window, cx);
        if let Some(form) = self.toolbar.form.as_mut().filter(|f| f.kind == FormKind::Table) {
            form.table_spot = Some(spot);
        }
    }

    /// Where the open size form puts its table.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn table_form_spot(&self) -> Option<marklore_core::edit::TextPath> {
        self.toolbar.form.as_ref().and_then(|f| f.table_spot.clone())
    }

    pub(crate) fn render_toolbar_form(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.has_l3_modal() {
            return None;
        }
        let form = self.toolbar.form.as_ref()?;
        let focused_ctrl = form.focus.is_focused(window).then_some(form.focused_control).flatten();
        let active_ctrl = focused_ctrl.filter(|_| focus::visible(window));
        let form_focus = form.focus.clone();
        // The anchor dialog keeps its own button ids and label; the insert
        // forms record their buttons for scripts.
        let (card, cancel_id, submit_id, submit_label, recorded) = if form.kind == FormKind::Anchor {
            let prompt = form.anchor.as_ref()?;
            let card = crate::ctxprops::render_anchor_dialog_card(prompt, &form.first, form.error, window, cx);
            (card, "anchor-dlg-cancel", "anchor-dlg-ok", t("加入锚点并复制"), false)
        } else {
            let card = self.render_insert_form_card(form, focused_ctrl, window, cx)?;
            (card, "toolbar-cancel", "toolbar-insert", t("插入"), true)
        };
        let button = |id: &'static str,
                      record_as: &'static str,
                      label: &'static str,
                      tone: ButtonTone,
                      which: FormFocus,
                      press: Rc<dyn Fn(&mut Window, &mut App)>| {
            let el = render_dialog_button(id, label, tone, false, press);
            let el = if recorded { self.record_toolbar_control(record_as, el) } else { el };
            el.relative().when(active_ctrl == Some(which), |d| d.child(dialog_focus_ring()))
        };
        let ed_cancel = cx.weak_entity();
        let ed_submit = cx.weak_entity();
        let footer = modal_footer()
            .child(button(
                cancel_id,
                "cancel",
                t("取消"),
                ButtonTone::Secondary,
                FormFocus::Cancel,
                Rc::new(move |w, cx| {
                    if let Some(ed) = ed_cancel.upgrade() {
                        ed.update(cx, |e, cx| e.close_editing_tools(w, cx));
                    }
                }),
            ))
            .child(button(
                submit_id,
                "insert",
                submit_label,
                ButtonTone::Primary,
                FormFocus::Submit,
                Rc::new(move |w, cx| {
                    if let Some(ed) = ed_submit.upgrade() {
                        ed.update(cx, |e, cx| e.submit_toolbar_form(w, cx));
                    }
                }),
            ));
        let viewport = window.viewport_size();
        let inset = crate::shell_style::layout::MODAL_VIEWPORT_INSET;
        let top = (f32::from(viewport.height) * crate::shell_style::layout::MODAL_TOP_SHARE)
            .max(inset);
        let max_h = (f32::from(viewport.height) - top - inset).max(0.0);
        let max_w = (f32::from(viewport.width) - 2.0 * inset).max(0.0);
        let card_w = crate::shell_style::layout::DIALOG_W.min(max_w);
        let left = ((f32::from(viewport.width) - card_w) * 0.5).max(inset);
        let card = attach_form_keys(card.footer(footer), &form_focus, cx)
            .record_bounds(form.bounds.clone())
            .max_w(px(max_w))
            .max_h(px(max_h));
        Some(crate::floating::mount_with_margin(
            gpui::point(px(left), px(top)),
            inset,
            crate::shell_style::elevation::z::FLOAT_CARD,
            card,
        ))
    }

    /// The link, table and code insert forms' card, without its footer.
    fn render_insert_form_card(
        &self,
        form: &InsertForm,
        focused_ctrl: Option<FormFocus>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Dialog> {
        let p = crate::theme::palette();
        let active_ctrl = focused_ctrl.filter(|_| focus::visible(window));
        let input = |label: &'static str, field: &Entity<FindInput>| {
            let focused = field.read(cx).is_focused(window);
            let border = if focused {
                p.accent
            } else {
                p.line
            };
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(space::S1))
                .child(div().child(label))
                .child(
                    div()
                        .h(px(crate::shell_style::ui_scale().control_h))
                        .px(px(space::S2))
                        .bg(p.bg)
                        .border_1()
                        .border_color(border)
                        .rounded(px(radius::SM))
                        .flex()
                        .items_center()
                        .relative()
                        .debug_selector(|| if field.entity_id() == form.first.entity_id() {
                            "toolbar-first".into()
                        } else {
                            "toolbar-second".into()
                        })
                        .children(crate::dialog::focus_target_for(focused, Some(field.entity_id())))
                        .child(field.clone()),
                )
        };
        let fields = match form.kind {
            FormKind::Link => div()
                .relative()
                .flex_col()
                .gap(px(space::S3))
                .flex()
                .child(input(t("显示文字"), &form.first))
                .child(input(t("链接或文件路径"), form.second.as_ref()?))
                .child(crate::floating::record_bounds(form.fields_bounds.clone(), None)),
            FormKind::Table => div()
                .flex()
                .gap(px(space::S3))
                .child(input(t("列数"), &form.first))
                .child(input(t("行数"), form.second.as_ref()?)),
            FormKind::Code => input(t("语言"), &form.first),
            FormKind::Anchor => return None,
        };
        let mut card = Dialog::new("toolbar-form")
            .title(form.kind.title())
            .child(fields);
        if form.kind == FormKind::Table {
            let mut checks = div().flex().flex_col();
            for (which, id, checked, label) in [
                (FormFocus::Header, "toolbar-table-header", form.header, t("首行为表头")),
                (FormFocus::RowHeader, "toolbar-table-row-header", form.row_header, t("首列为表头")),
            ] {
                checks = checks.child(
                    crate::tablepicker::check_row(id, checked, label, active_ctrl == Some(which))
                        .debug_selector(|| id.into())
                        .children(crate::dialog::focus_target(focused_ctrl == Some(which)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |e, _, _, cx| e.toggle_table_form_header(which, cx))),
                );
            }
            card = card.child(checks);
        }
        if form.kind == FormKind::Link && self.link_picker.open {
            card = card.child(
                div()
                    .bg(p.panel)
                    .rounded(px(radius::MD))
                    .p(px(space::S1))
                    .child(self.render_link_picker_list(
                        128.0,
                        form.bounds.clone(),
                        Some(form.fields_bounds.clone()),
                        true,
                        cx,
                    )),
            );
        }
        if form.kind == FormKind::Code {
            let langs = filtered_languages(form.first.read(cx).committed_text().as_ref());
            let mut suggestions = div().flex().flex_wrap().gap(px(space::S1));
            for (ix, language) in langs.into_iter().enumerate() {
                let field = form.first.clone();
                suggestions = suggestions.child(
                    div()
                        .id(language)
                        .relative()
                        .rounded(px(radius::SM))
                        .bg(p.panel)
                        .px(px(space::S2))
                        .py(px(space::S1))
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .children(crate::dialog::focus_target(focused_ctrl == Some(FormFocus::Lang(ix))))
                        .when(active_ctrl == Some(FormFocus::Lang(ix)), |d| {
                            d.child(focus::ring(radius::SM, Kind::Button))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |e, _, window, cx| {
                            field.update(cx, |input, cx| input.set_text(language, cx));
                            let focus = field.read(cx).focus_handle(cx);
                            if let Some(form) = &mut e.toolbar.form {
                                form.focused_control = None;
                            }
                            window.focus(&focus, cx);
                            e.toolbar_form_changed(cx);
                        }))
                        .child(language),
                );
            }
            card = card.child(suggestions);
        }
        if let Some(error) = form.error {
            card = card.child(div().text_color(p.danger).child(error));
        }
        Some(card)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn open_toolbar_form_by_name(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let kind = match name.trim().to_ascii_lowercase().as_str() {
            "link" => FormKind::Link,
            "table" => FormKind::Table,
            "code" => FormKind::Code,
            other => return Err(format!("expected link, table or code, got {other:?}")),
        };
        self.open_toolbar_form(kind, window, cx);
        Ok(())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn toolbar_form_focus_state(&self, window: &Window, cx: &App) -> String {
        let Some(form) = &self.toolbar.form else {
            return "closed".into();
        };
        let focused = if form.first.read(cx).is_focused(window) {
            "first".to_string()
        } else if form.second.as_ref().is_some_and(|s| s.read(cx).is_focused(window)) {
            "second".to_string()
        } else if form.focus.is_focused(window) {
            form.focused_control.map(|c| c.name()).unwrap_or_else(|| "card".into())
        } else {
            "other".to_string()
        };
        let langs = if form.kind == FormKind::Code {
            filtered_languages(form.first.read(cx).committed_text().as_ref()).len()
        } else {
            0
        };
        format!("open focus={focused} langs={langs} err={:?}", form.error)
    }
}

fn attach_form_keys(card: Dialog, focus: &FocusHandle, cx: &mut Context<Editor>) -> Dialog {
    card.key_context("InsertForm")
        .track_focus(focus)
        .on_action(cx.listener(|e, _: &FormTab, w, cx| {
            cx.stop_propagation();
            e.step_toolbar_form_focus(true, w, cx);
        }))
        .on_action(cx.listener(|e, _: &FormShiftTab, w, cx| {
            cx.stop_propagation();
            e.step_toolbar_form_focus(false, w, cx);
        }))
        .on_action(cx.listener(|e, _: &FormActivate, w, cx| {
            cx.stop_propagation();
            e.activate_toolbar_form_control(w, cx);
        }))
        .on_action(cx.listener(|e, _: &FormCancel, w, cx| {
            cx.stop_propagation();
            e.close_editing_tools(w, cx);
        }))
        .on_action(|_: &FormSwallow, _, cx| cx.stop_propagation())
        .on_key_down(crate::dialog::keep_commands_inside)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_stops_and_step_cover_all_form_kinds_with_wraparound() {
        let link = form_stops(FormKind::Link, 0);
        assert_eq!(link, vec![FormFocus::First, FormFocus::Second, FormFocus::Cancel, FormFocus::Submit]);
        assert_eq!(step_form_focus(&link, Some(FormFocus::Second), true), Some(FormFocus::Cancel));
        assert_eq!(step_form_focus(&link, Some(FormFocus::Submit), true), Some(FormFocus::First));
        assert_eq!(step_form_focus(&link, Some(FormFocus::First), false), Some(FormFocus::Submit));

        let table = form_stops(FormKind::Table, 0);
        assert_eq!(
            table,
            vec![
                FormFocus::First,
                FormFocus::Second,
                FormFocus::Header,
                FormFocus::RowHeader,
                FormFocus::Cancel,
                FormFocus::Submit
            ]
        );
        assert_eq!(step_form_focus(&table, Some(FormFocus::Second), true), Some(FormFocus::Header));
        assert_eq!(step_form_focus(&table, Some(FormFocus::RowHeader), true), Some(FormFocus::Cancel));

        let code = form_stops(FormKind::Code, 2);
        assert_eq!(
            code,
            vec![
                FormFocus::First,
                FormFocus::Lang(0),
                FormFocus::Lang(1),
                FormFocus::Cancel,
                FormFocus::Submit
            ]
        );
        assert_eq!(step_form_focus(&code, Some(FormFocus::First), true), Some(FormFocus::Lang(0)));
        assert_eq!(step_form_focus(&code, Some(FormFocus::Lang(1)), false), Some(FormFocus::Lang(0)));

        let anchor = form_stops(FormKind::Anchor, 0);
        assert_eq!(anchor, vec![FormFocus::First, FormFocus::Cancel, FormFocus::Submit]);
    }
}
