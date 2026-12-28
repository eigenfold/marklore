// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Copy-adapted from quiet-md/src/editor/find.rs and quiet-md/src/input.rs.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! Find in the note (Ctrl+F / F3 / Shift+F3 / Esc): floating top-right bar,
//! lazy per-block search across editable text and rendered raw blocks,
//! non-destructive highlight painting, and IME-capable single-line input.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, Hsla,
    InspectorElementId, KeyBinding, LayoutId, ListOffset, MouseButton, MouseDownEvent,
    Pixels, Point, ShapedLine, SharedString, Style, TextAlign, TextRun,
    UTF16Selection, UnderlineStyle, WeakEntity, Window, actions, div, fill, point, px,
    size,
};
#[cfg(test)]
use marklore_core::edit::ATOM;
use marklore_core::edit::{Caret, Flat, TextPath};

use crate::editor::Editor;
use crate::find_replace::FindIndex;
pub use crate::find_replace::{FindMatch, HitSpan, MatchLocation, find_in_str};
#[cfg(test)]
pub(crate) use crate::find_replace::search_document;
use crate::find_replace::{search_blocks_with, search_document_with};
use crate::libsearch::hit_target;
use crate::textblock::TextStyle;

#[path = "input_drag.rs"]
pub(crate) mod input_drag;
use input_drag::{Drag, DragInput};

#[path = "find_input_text.rs"]
mod input_text;
use input_text::*;
#[cfg(test)]
pub(crate) use input_text::committed_input_text;

#[path = "find_incremental.rs"]
mod incremental;

#[path = "search_field.rs"]
pub(crate) mod search_field;
pub(crate) use search_field::{SearchEvent, SearchField};

/// Maximum collected matches per query, matching Electron (`src/find-bar.js`).
pub const MAX_MATCHES: usize = 5000;

/// Highlight fill for non-current matches (`#e5b93a` at 38% alpha).
pub fn match_bg() -> Hsla {
    crate::theme::palette().find_match
}

/// Highlight fill for the active match (`#e58a1f` at 70% alpha).
pub fn current_match_bg() -> Hsla {
    crate::theme::palette().find_current
}

pub struct FindState {
    pub matches: Vec<FindMatch>,
    pub current: Option<usize>,
    pub capped: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub invalid_regex: bool,
    pub replace_open: bool,
    pub replace_input: gpui::Entity<FindInput>,
    /// True once the user has jumped to a match (open with non-empty query,
    /// typing, F3, Enter, prev/next). Cleared if the user moves/clicks in the
    /// note. On close, only navigated text matches move the editor selection.
    pub navigated: bool,
    pub reveal: Option<(usize, u8)>,
    pub bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub bar_focus: FocusHandle,
    pub focused_control: Option<FindBarFocus>,
    index: FindIndex,
    hits: incremental::BlockHitMaps,
    pending_scan: Option<gpui::Task<()>>,
    pending_full: bool,
    scan_gen: u64,
    bar_view: gpui::Entity<incremental::FindBarView>,
    last_bar_sig: Cell<u64>,
    /// In Source mode: the matches in the note's text (`source.rs`).
    pub source: Option<Rc<Vec<Range<usize>>>>,
    /// Whether this find session targets the source buffer (`Source` mode,
    /// split source pane, or plain Edit where `rich_active` is false).
    pub(crate) source_target: bool,
    /// Rises when the bar moves to a match in the source, which is then
    /// brought into sight; 0 before the first ([`crate::source::next_find_reveal`]).
    pub(crate) source_reveal: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindBarFocus {
    Expand,
    Query,
    Case,
    Word,
    Regex,
    Prev,
    Next,
    Source,
    Close,
    Replace,
    ReplaceOne,
    ReplaceAll,
}

impl FindBarFocus {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Expand => "expand",
            Self::Query => "query",
            Self::Case => "case",
            Self::Word => "word",
            Self::Regex => "regex",
            Self::Prev => "prev",
            Self::Next => "next",
            Self::Source => "source",
            Self::Close => "close",
            Self::Replace => "replace",
            Self::ReplaceOne => "replace-one",
            Self::ReplaceAll => "replace-all",
        }
    }
}

pub(crate) fn find_bar_stops(
    is_read: bool,
    can_replace: bool,
    replace_open: bool,
    replace_disabled: bool,
) -> Vec<FindBarFocus> {
    let mut stops = Vec::with_capacity(12);
    if can_replace {
        stops.push(FindBarFocus::Expand);
    }
    stops.push(FindBarFocus::Query);
    if !is_read {
        stops.push(FindBarFocus::Case);
        stops.push(FindBarFocus::Word);
        stops.push(FindBarFocus::Regex);
    }
    stops.push(FindBarFocus::Prev);
    stops.push(FindBarFocus::Next);
    if is_read {
        stops.push(FindBarFocus::Source);
    }
    stops.push(FindBarFocus::Close);
    if can_replace && replace_open {
        stops.push(FindBarFocus::Replace);
        if !replace_disabled {
            stops.push(FindBarFocus::ReplaceOne);
            stops.push(FindBarFocus::ReplaceAll);
        }
    }
    stops
}

pub(crate) fn step_find_focus(
    stops: &[FindBarFocus],
    current: Option<FindBarFocus>,
    forward: bool,
) -> Option<FindBarFocus> {
    if stops.is_empty() {
        return None;
    }
    let idx = current.and_then(|c| stops.iter().position(|&s| s == c));
    let next = match idx {
        Some(i) if forward => (i + 1) % stops.len(),
        Some(i) => (i + stops.len() - 1) % stops.len(),
        None if forward => 0,
        None => stops.len() - 1,
    };
    Some(stops[next])
}

impl FindState {
    fn new(
        doc_rev: u64,
        num_blocks: usize,
        editor: WeakEntity<Editor>,
        find_input: &gpui::Entity<FindInput>,
        style: TextStyle,
        cx: &mut Context<Editor>,
    ) -> Self {
        let ed_cb = editor.clone();
        let replace_input = cx.new(|cx| {
            FindInput::new_single_line(
                "find-replace-input",
                "ReplaceInput",
                marklore_core::i18n::t("替换为"),
                false,
                style,
                editor.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(ed) = ed_cb.upgrade() {
                        ed.update(cx, |e, cx| e.on_replace_input_event(ev, window, cx));
                    }
                }),
                cx,
            )
        });
        let bar_view = cx.new(|bcx| {
            incremental::FindBarView::new(editor, find_input, &replace_input, bcx)
        });
        Self {
            matches: Vec::new(),
            current: None,
            capped: false,
            case_sensitive: false,
            whole_word: false,
            regex: false,
            invalid_regex: false,
            replace_open: false,
            replace_input,
            navigated: false,
            reveal: None,
            bar_bounds: Rc::new(Cell::new(None)),
            bar_focus: cx.focus_handle(),
            focused_control: None,
            index: FindIndex::new(doc_rev, num_blocks),
            hits: incremental::BlockHitMaps::new(),
            pending_scan: None,
            pending_full: false,
            scan_gen: 0,
            bar_view,
            last_bar_sig: Cell::new(0),
            source: None,
            source_target: false,
            source_reveal: 0,
        }
    }

    pub fn options(&self) -> crate::find_replace::FindOptions {
        crate::find_replace::FindOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
        }
    }

    /// How many matches the bar counts.
    pub fn count(&self) -> usize {
        self.source.as_ref().map_or(self.matches.len(), |h| h.len())
    }

    fn toggle_current_flag(&mut self, index: usize, value: bool) -> Option<usize> {
        self.hits.toggle_current_flag(&self.matches, index, value)
    }
}

// ---------------------------------------------------------------------------
// Single-line FindInput (adapted from quiet-md/src/input.rs, MIT)
// ---------------------------------------------------------------------------

actions!(
    find_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordLeft,
        DeleteWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Submit,
        ShiftSubmit,
        Cancel,
        FindNext,
        FindPrev,
        OpenFind,
        OpenReplace,
        ReplaceAll,
        Up,
        Down,
        Tab,
        ShiftTab,
        BarActivate,
        Save,
        Swallow
    ]
);

pub(crate) fn bind_swallow(cx: &mut App, c: Option<&str>, keys: &[&'static str]) {
    crate::keys::bind_keys(cx, keys.iter().map(|&k| KeyBinding::new(k, Swallow, c)));
}

pub(crate) fn bind_common_input_keys(cx: &mut App, c: Option<&str>) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("ctrl-left", WordLeft, c),
        KeyBinding::new("ctrl-right", WordRight, c),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
        KeyBinding::new("ctrl-delete", DeleteWordRight, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("ctrl-insert", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("shift-delete", Cut, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("shift-insert", Paste, c),
        KeyBinding::new("enter", Submit, c),
        KeyBinding::new("escape", Cancel, c),
    ]);
    bind_swallow(cx, c, &["pageup", "pagedown", "ctrl-home", "ctrl-end", "ctrl-z", "ctrl-y", "ctrl-shift-z", "ctrl-k", "shift-up", "shift-down"]);
}

pub fn bind_keys(cx: &mut App) {
    for ctx in ["FindInput", "ReplaceInput"] {
        let c = Some(ctx);
        bind_common_input_keys(cx, c);
        crate::keys::bind_keys(cx, [
            KeyBinding::new("shift-enter", ShiftSubmit, c),
            KeyBinding::new("ctrl-alt-enter", ReplaceAll, c),
            KeyBinding::new("f3", FindNext, c),
            KeyBinding::new("shift-f3", FindPrev, c),
            KeyBinding::new("ctrl-h", OpenReplace, c),
            KeyBinding::new("tab", Tab, c),
            KeyBinding::new("shift-tab", ShiftTab, c),
        ]);
        bind_swallow(cx, c, &["up", "down"]);
    }
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-f", OpenFind, Some("FindInput")),
        KeyBinding::new("ctrl-f", crate::editor::OpenFind, Some("ReplaceInput")),
    ]);
    let fb = Some("FindBar && !FindInput && !ReplaceInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", Tab, fb),
        KeyBinding::new("shift-tab", ShiftTab, fb),
        KeyBinding::new("enter", BarActivate, fb),
        KeyBinding::new("space", BarActivate, fb),
        KeyBinding::new("escape", Cancel, fb),
        KeyBinding::new("f3", FindNext, fb),
        KeyBinding::new("shift-f3", FindPrev, fb),
        KeyBinding::new("ctrl-f", OpenFind, fb),
        KeyBinding::new("ctrl-h", OpenReplace, fb),
        KeyBinding::new("ctrl-alt-enter", ReplaceAll, fb),
    ]);
    bind_swallow(cx, fb, &["backspace", "delete", "up", "down", "left", "right", "pageup", "pagedown", "ctrl-z", "ctrl-y", "ctrl-shift-z"]);
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-h", OpenReplace, Some("Editor")),
        KeyBinding::new("ctrl-h", OpenReplace, Some("SourceView")),
    ]);
    for ctx in ["LinkInput", "PropInput", "ColorInput", "SettingsSearch", "TreeInput"] {
        let c = Some(ctx);
        bind_common_input_keys(cx, c);
        bind_swallow(cx, c, &["shift-enter", "f3", "shift-f3", "ctrl-f"]);
    }
    crate::keys::bind_keys(cx, [
        KeyBinding::new("ctrl-s", Save, Some("LinkInput")),
        KeyBinding::new("up", Up, Some("LinkInput")),
        KeyBinding::new("down", Down, Some("LinkInput")),
        KeyBinding::new("tab", Tab, Some("LinkInput")),
        KeyBinding::new("shift-tab", Tab, Some("LinkInput")),
        KeyBinding::new("tab", Tab, Some("PropInput")),
        KeyBinding::new("ctrl-s", Save, Some("PropInput")),
        KeyBinding::new("tab", Tab, Some("SettingsSearch")),
        KeyBinding::new("tab", Tab, Some("TreeInput")),
    ]);
    bind_swallow(cx, Some("PropInput"), &["up", "down", "shift-tab"]);
    bind_swallow(cx, Some("ColorInput"), &["ctrl-s", "up", "down", "tab", "shift-tab"]);
    bind_swallow(cx, Some("SettingsSearch"), &["ctrl-s", "up", "down"]);
    bind_swallow(cx, Some("TreeInput"), &["ctrl-s", "shift-tab"]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindInputEvent {
    Changed,
    Submit,
    ShiftSubmit,
    Cancel,
    Up,
    Down,
    Tab,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputTextSize {
    Step(crate::shell_style::typography::ScaleStep),
    Fixed { size: f32, line_height: f32 },
}

fn resolve_input_size(
    text_size: Option<InputTextSize>,
    use_mono: bool,
    ui: &crate::shell_style::UiScale,
) -> (f32, f32) {
    match text_size {
        Some(InputTextSize::Step(step)) => {
            let t = ui.step(step);
            (t.size, t.line_height)
        }
        Some(InputTextSize::Fixed { size, line_height }) => (size, line_height),
        None => {
            let t = if use_mono { ui.sm } else { ui.md };
            (t.size, t.line_height)
        }
    }
}

pub struct FindInput {
    id: SharedString,
    key_ctx: &'static str,
    use_mono: bool,
    text_size: Option<InputTextSize>,
    custom_bold: bool,
    custom_font: Option<gpui::Font>,
    custom_color: Option<Hsla>,
    on_event: Option<Rc<dyn Fn(FindInputEvent, &mut Window, &mut App)>>,
    focus: FocusHandle,
    pub text: String,
    sel: Range<usize>,
    reversed: bool,
    pub marked: Option<Range<usize>>,
    /// What the IME showed when `marked` was last written.
    #[cfg(windows)]
    native_preedit: Option<crate::win_ime::Composition>,
    placeholder: SharedString,
    editor: Option<WeakEntity<Editor>>,
    scroll_x: Rc<Cell<Pixels>>,
    last_layout: Rc<RefCell<Option<(Bounds<Pixels>, ShapedLine)>>>,
    drag: Drag,
    /// Text cannot change (a name waiting for its write); selecting and
    /// copying still work.
    read_only: bool,
    /// Saving the note takes this field's text by itself, so Ctrl+S leaves the
    /// field as it is typed in.
    read_by_save: bool,
}

impl Focusable for FindInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FindInput {
    fn new_inner(
        id: SharedString,
        key_ctx: &'static str,
        placeholder: SharedString,
        use_mono: bool,
        editor: Option<WeakEntity<Editor>>,
        on_event: Option<Rc<dyn Fn(FindInputEvent, &mut Window, &mut App)>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id,
            key_ctx,
            use_mono,
            text_size: None,
            custom_bold: false,
            custom_font: None,
            custom_color: None,
            on_event,
            focus: cx.focus_handle(),
            text: String::new(),
            sel: 0..0,
            reversed: false,
            marked: None,
            #[cfg(windows)]
            native_preedit: None,
            placeholder,
            editor,
            scroll_x: Rc::new(Cell::new(px(0.0))),
            last_layout: Rc::new(RefCell::new(None)),
            drag: Drag::default(),
            read_only: false,
            read_by_save: false,
        }
    }

    pub fn new(_style: TextStyle, editor: WeakEntity<Editor>, cx: &mut Context<Self>) -> Self {
        Self::new_inner("find-input-box".into(), "FindInput", marklore_core::i18n::t("在笔记中查找").into(), false, Some(editor), None, cx)
    }

    pub fn new_single_line(
        id: impl Into<SharedString>,
        key_ctx: &'static str,
        placeholder: impl Into<SharedString>,
        use_mono: bool,
        _style: TextStyle,
        editor: WeakEntity<Editor>,
        on_event: Rc<dyn Fn(FindInputEvent, &mut Window, &mut App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(id.into(), key_ctx, placeholder.into(), use_mono, Some(editor), Some(on_event), cx)
    }

    pub fn new_standalone(
        id: impl Into<SharedString>,
        key_ctx: &'static str,
        placeholder: impl Into<SharedString>,
        _style: TextStyle,
        on_event: Rc<dyn Fn(FindInputEvent, &mut Window, &mut App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner(id.into(), key_ctx, placeholder.into(), false, None, Some(on_event), cx)
    }

    pub(crate) fn read_by_save(mut self) -> Self {
        self.read_by_save = true;
        self
    }

    #[cfg(any(feature = "shot", test))]
    pub(crate) fn bounds_for_script(&self) -> Option<Bounds<Pixels>> {
        self.last_layout.borrow().as_ref().map(|(b, _)| *b)
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn set_placeholder(&mut self, s: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = s.into();
        cx.notify();
    }

    pub fn set_text_style(&mut self, size: Option<InputTextSize>, bold: bool, cx: &mut Context<Self>) {
        self.text_size = size;
        self.custom_bold = bold;
        cx.notify();
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn name_style(&self) -> (Option<f32>, bool) {
        let ui = crate::shell_style::ui_scale();
        let size = self.text_size.map(|s| match s {
            InputTextSize::Step(step) => ui.step(step).size,
            InputTextSize::Fixed { size, .. } => size,
        });
        (size, self.custom_bold)
    }

    /// Puts the caret at the other end of the selection.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn turn_selection(&mut self) {
        self.reversed = !self.reversed;
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn caret_at_start(&self) -> bool {
        self.reversed
    }

    pub fn set_custom_font(&mut self, font: Option<gpui::Font>, cx: &mut Context<Self>) {
        self.custom_font = font;
        cx.notify();
    }

    pub fn set_text_color(&mut self, color: Option<Hsla>, cx: &mut Context<Self>) {
        self.custom_color = color;
        cx.notify();
    }

    pub fn committed_text(&self) -> std::borrow::Cow<'_, str> {
        committed_input_text(&self.text, &self.marked)
    }

    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        self.read_only = read_only;
        cx.notify();
    }

    pub fn set_text(&mut self, s: &str, cx: &mut Context<Self>) {
        self.end_composition(cx);
        self.drag.stop();
        self.last_layout.borrow_mut().take();
        self.text = s.replace(['\r', '\n'], " ");
        self.sel = self.text.len()..self.text.len();
        self.reversed = false;
        self.scroll_x.set(px(0.0));
        cx.notify();
    }

    /// Ends an open composition with its text as it stands, in the field and in the IME: a later
    /// result of the IME would be typed a second time, wherever the caret is by then.
    pub(crate) fn end_composition(&mut self, cx: &mut Context<Self>) {
        if !ime_unmark(&mut self.marked) {
            return;
        }
        #[cfg(windows)]
        if let Some(ime) = self.native_preedit.take() {
            cx.spawn(async move |_, _| ime.cancel()).detach();
        }
        cx.notify();
    }

    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.sel = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    /// Selects a byte range (clamped to char boundaries), as an input's
    /// setSelectionRange.
    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let fit = |o: usize| {
            let mut o = o.min(self.text.len());
            while !self.text.is_char_boundary(o) { o -= 1; }
            o
        };
        self.sel = fit(range.start)..fit(range.end.max(range.start));
        self.reversed = false;
        cx.notify();
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn selected_text(&self) -> &str {
        &self.text[self.sel.clone()]
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.sel.start
        } else {
            self.sel.end
        }
    }

    fn move_to(&mut self, o: usize, cx: &mut Context<Self>) {
        let o = o.min(self.text.len());
        self.sel = o..o;
        self.reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, o: usize, cx: &mut Context<Self>) {
        let o = o.min(self.text.len());
        if self.reversed {
            self.sel.start = o;
        } else {
            self.sel.end = o;
        }
        if self.sel.end < self.sel.start {
            self.reversed = !self.reversed;
            self.sel = self.sel.end..self.sel.start;
        }
        cx.notify();
    }

    fn prev_char(&self, o: usize) -> usize {
        self.text[..o.min(self.text.len())]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_char(&self, o: usize) -> usize {
        let o = o.min(self.text.len());
        self.text[o..]
            .chars()
            .next()
            .map(|c| o + c.len_utf8())
            .unwrap_or(self.text.len())
    }

    fn emit_editor(&self, ev: FindInputEvent, window: &mut Window, cx: &mut App) {
        if let Some(cb) = self.on_event.clone() {
            window.defer(cx, move |window, cx| cb(ev, window, cx));
            return;
        }
        if let Some(editor) = self.editor.clone() {
            window.defer(cx, move |window, cx| {
                if let Some(ed) = editor.upgrade() {
                    ed.update(cx, |e, cx| e.on_find_event(ev, window, cx));
                }
            });
        }
    }

    fn replace(&mut self, range: Range<usize>, s: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !input_replace(&mut self.text, &mut self.sel, &mut self.reversed, self.read_only, range, s) {
            return;
        }
        self.drag.stop();
        self.emit_editor(FindInputEvent::Changed, window, cx);
        cx.notify();
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if self.sel.is_empty() {
            if self.cursor() == 0 {
                return;
            }
            let p = self.prev_char(self.cursor());
            self.select_to(p, cx);
        }
        self.replace(self.sel.clone(), "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if self.sel.is_empty() {
            if self.cursor() >= self.text.len() {
                return;
            }
            let n = self.next_char(self.cursor());
            self.select_to(n, cx);
        }
        self.replace(self.sel.clone(), "", window, cx);
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let o = if self.sel.is_empty() {
            self.prev_char(self.cursor())
        } else {
            self.sel.start
        };
        self.move_to(o, cx);
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let o = if self.sel.is_empty() {
            self.next_char(self.cursor())
        } else {
            self.sel.end
        };
        self.move_to(o, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let p = self.prev_char(self.cursor());
        self.select_to(p, cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let n = self.next_char(self.cursor());
        self.select_to(n, cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let o = if self.sel.is_empty() {
            crate::words::word_left(&self.text, self.cursor())
        } else {
            self.sel.start
        };
        self.move_to(o, cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let o = if self.sel.is_empty() {
            crate::words::word_right(&self.text, self.cursor())
        } else {
            self.sel.end
        };
        self.move_to(o, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let p = crate::words::word_left(&self.text, self.cursor());
        self.select_to(p, cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let n = crate::words::word_right(&self.text, self.cursor());
        self.select_to(n, cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if self.sel.is_empty() {
            let p = crate::words::word_left(&self.text, self.cursor());
            self.select_to(p, cx);
        }
        if !self.sel.is_empty() {
            self.replace(self.sel.clone(), "", window, cx);
        }
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if self.sel.is_empty() {
            let n = crate::words::word_right(&self.text, self.cursor());
            self.select_to(n, cx);
        }
        if !self.sel.is_empty() {
            self.replace(self.sel.clone(), "", window, cx);
        }
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.move_to(self.text.len(), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.select_to(self.text.len(), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.select_all_text(cx);
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.sel.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.sel.clone()].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if !self.sel.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.sel.clone()].to_string()));
            self.replace(self.sel.clone(), "", window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
            self.replace(self.sel.clone(), &t, window, cx);
        }
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        if ime_submit_consumes_key(&self.marked) {
            self.finish_ime_composition(window, cx);
            return;
        }
        self.emit_editor(FindInputEvent::Submit, window, cx);
    }

    fn shift_submit(&mut self, _: &ShiftSubmit, window: &mut Window, cx: &mut Context<Self>) {
        if ime_submit_consumes_key(&self.marked) {
            self.finish_ime_composition(window, cx);
            return;
        }
        self.emit_editor(FindInputEvent::ShiftSubmit, window, cx);
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.drag.stop();
        #[cfg(windows)]
        if let Some(ime) = self.native_preedit.take().filter(|_| self.marked.is_some()) {
            cx.spawn(async move |_, _| ime.cancel()).detach();
        }
        let ev = ime_cancel(&mut self.text, &mut self.sel, &mut self.reversed, &mut self.marked);
        self.emit_editor(ev, window, cx);
        cx.notify();
    }

    fn find_next(&mut self, _: &FindNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.emit_editor(FindInputEvent::Submit, window, cx);
    }

    fn find_prev(&mut self, _: &FindPrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.emit_editor(FindInputEvent::ShiftSubmit, window, cx);
    }

    fn open_find(&mut self, _: &OpenFind, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.select_all_text(cx);
    }

    fn swallow(&mut self, _: &Swallow, _: &mut Window, _: &mut Context<Self>) {}

    fn tab_pressed(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if matches!(self.key_ctx, "FindInput" | "ReplaceInput")
            && let Some(ed) = self.editor.clone()
        {
            window.defer(cx, move |w, cx| {
                if let Some(ed) = ed.upgrade() {
                    ed.update(cx, |e, cx| e.step_find_bar_focus(true, w, cx));
                }
            });
            return;
        }
        self.emit_editor(FindInputEvent::Tab, window, cx);
    }

    fn shift_tab_pressed(&mut self, _: &ShiftTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if matches!(self.key_ctx, "FindInput" | "ReplaceInput")
            && let Some(ed) = self.editor.clone()
        {
            window.defer(cx, move |w, cx| {
                if let Some(ed) = ed.upgrade() {
                    ed.update(cx, |e, cx| e.step_find_bar_focus(false, w, cx));
                }
            });
            return;
        }
        self.emit_editor(FindInputEvent::Tab, window, cx);
    }

    fn open_replace(&mut self, _: &OpenReplace, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if let Some(ed) = self.editor.clone() {
            window.defer(cx, move |w, cx| {
                if let Some(ed) = ed.upgrade() {
                    ed.update(cx, |e, cx| e.open_find_replace(w, cx));
                }
            });
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_by_save {
            window.dispatch_action(Box::new(crate::editor::Save), cx);
            return;
        }
        self.end_composition(cx);
        if self.key_ctx == "PropInput" {
            if let Some(ed) = self.editor.clone() {
                window.defer(cx, move |w, cx| {
                    if let Some(ed) = ed.upgrade() {
                        ed.update(cx, |e, cx| {
                            e.commit_prop_edit(true, w, cx);
                            e.request_save(w, cx);
                        });
                    }
                });
            }
        } else if self.key_ctx == "LinkInput" {
            if let Some(ed) = self.editor.clone() {
                window.defer(cx, move |w, cx| {
                    if let Some(ed) = ed.upgrade() {
                        ed.update(cx, |e, cx| {
                            if e.link_box.is_some() {
                                e.apply_link_box(w, cx);
                            } else if e.toolbar.is_link_form() {
                                e.on_link_input_event(FindInputEvent::Submit, w, cx);
                            }
                            e.request_save(w, cx);
                        });
                    }
                });
            } else if self.on_event.is_some() {
                // The host reads this field: it takes the text once this update is over, then the save runs.
                self.emit_editor(FindInputEvent::Submit, window, cx);
                window.defer(cx, |w, cx| {
                    w.dispatch_action(Box::new(crate::editor::Save), cx);
                });
            }
        }
    }

    fn up_pressed(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.emit_editor(FindInputEvent::Up, window, cx);
    }

    fn down_pressed(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        self.emit_editor(FindInputEvent::Down, window, cx);
    }

    fn finish_ime_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if let Some(ime) = crate::win_ime::Composition::current() {
            let any_win = window.window_handle();
            cx.spawn(async move |this, cx| {
                // Run outside `Entity::update`: `ImmNotifyIME` sends `WM_IME_COMPOSITION` synchronously.
                let completed = ime.complete();
                let _ = cx.update_window(any_win, |_, window, cx| {
                    let _ = this.update(cx, |f, cx| {
                        if !completed || f.marked.is_some() {
                            f.unmark_text(window, cx);
                        }
                    });
                });
            })
            .detach();
            return;
        }
        self.unmark_text(window, cx);
    }

    fn index_for(&self, p: Point<Pixels>) -> usize {
        if self.text.is_empty() {
            return 0;
        }
        let guard = self.last_layout.borrow();
        let Some((bounds, shaped)) = guard.as_ref() else {
            return 0;
        };
        let rel_x = p.x - bounds.origin.x + self.scroll_x.get();
        shaped.closest_index_for_x(rel_x).min(self.text.len())
    }

    fn on_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag.stop();
        window.focus(&self.focus, cx);
        if self.marked.is_some() {
            self.end_composition(cx);
            self.emit_editor(FindInputEvent::Changed, window, cx);
        }
        let i = self.index_for(ev.position);
        if ev.click_count >= 3 {
            self.select_all_text(cx);
            return;
        }
        if ev.click_count == 2 {
            let r = crate::words::word_at(&self.text, i);
            self.sel = r;
            self.reversed = false;
            cx.notify();
            return;
        }
        self.drag.start(&self.focus, window, cx);
        if ev.modifiers.shift {
            self.select_to(i, cx);
        } else {
            self.move_to(i, cx);
        }
    }

    fn to16(&self, o: usize) -> usize {
        to16(&self.text, o)
    }

    fn range16(&self, r: &Range<usize>) -> Range<usize> {
        range16(&self.text, r)
    }

    fn range8(&self, r: &Range<usize>) -> Range<usize> {
        range8(&self.text, r)
    }
}

impl DragInput for FindInput {
    fn drag(&mut self) -> &mut Drag {
        &mut self.drag
    }

    fn extend(&mut self, pos: Point<Pixels>, seconds: f32, cx: &mut Context<Self>) -> bool {
        let (at, more) = {
            let layout = self.last_layout.borrow();
            let Some((bounds, line)) = layout.as_ref() else { return false };
            if self.text.is_empty() || &*line.text != self.text.as_str() {
                return false;
            }
            self.drag.horizontal(*bounds, line, self.scroll_x.get(), pos.x, seconds)
        };
        if at != self.cursor() {
            self.select_to(at, cx);
        }
        more
    }
}

impl EntityInputHandler for FindInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.range8(&range);
        actual.replace(self.range16(&r));
        Some(self.text[r].to_string())
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.text.encode_utf16().count())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range16(&self.sel),
            reversed: self.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range16(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        { self.native_preedit = None; }
        if ime_unmark(&mut self.marked) {
            self.emit_editor(FindInputEvent::Changed, window, cx);
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        s: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        self.drag.stop();
        #[cfg(windows)]
        { self.native_preedit = None; }
        if ime_replace_commit(
            &mut self.text,
            &mut self.sel,
            &mut self.reversed,
            &mut self.marked,
            range,
            s,
        ) {
            self.emit_editor(FindInputEvent::Changed, window, cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        s: &str,
        new_sel: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        self.drag.stop();
        #[cfg(windows)]
        { self.native_preedit = if s.is_empty() { None } else { crate::win_ime::Composition::current() }; }
        if ime_replace_and_mark(
            &mut self.text,
            &mut self.sel,
            &mut self.reversed,
            &mut self.marked,
            range,
            s,
            new_sel,
        ) {
            self.emit_editor(FindInputEvent::Changed, window, cx);
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let r = self.range8(&range);
        let guard = self.last_layout.borrow();
        let (bounds, shaped) = guard.as_ref()?;
        let sx = self.scroll_x.get();
        let x0 = bounds.origin.x - sx + shaped.x_for_index(r.start.min(shaped.text.len()));
        let x1 = bounds.origin.x - sx + shaped.x_for_index(r.end.min(shaped.text.len()));
        Some(Bounds::from_corners(
            point(x0, bounds.origin.y),
            point(x1.max(x0 + px(2.0)), bounds.origin.y + bounds.size.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.to16(self.index_for(p)))
    }
}

fn placeholder_x_offset(show_placeholder: bool, focused: bool) -> f32 {
    if show_placeholder && focused {
        crate::shell_style::space::S1
    } else {
        0.0
    }
}

struct FindInputElement {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    id: SharedString,
    text: String,
    placeholder: SharedString,
    sel: Range<usize>,
    caret: usize,
    marked: Option<Range<usize>>,
    focused: bool,
    use_mono: bool,
    ui: crate::shell_style::UiScale,
    text_size: Option<InputTextSize>,
    custom_bold: bool,
    custom_font: Option<gpui::Font>,
    custom_color: Option<Hsla>,
    scroll_x: Rc<Cell<Pixels>>,
    last_layout: Rc<RefCell<Option<(Bounds<Pixels>, ShapedLine)>>>,
}

impl Element for FindInputElement {
    type RequestLayoutState = ();
    type PrepaintState = ShapedLine;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut s = Style::default();
        s.size.width = gpui::relative(1.).into();
        let (_, h) = resolve_input_size(self.text_size, self.use_mono, &self.ui);
        s.size.height = px(h).into();
        let id = window.request_layout(s, [], cx);
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> ShapedLine {
        let (size_px, _) = resolve_input_size(self.text_size, self.use_mono, &self.ui);
        let font_size = px(size_px);
        let ui = crate::shell_style::ui_font(cx);
        let mut font = if self.use_mono {
            crate::shell_style::mono_font(cx)
        } else {
            self.custom_font.clone().unwrap_or_else(|| ui.clone())
        };
        if self.custom_bold {
            font.weight = gpui::FontWeight::BOLD;
        }
        let placeholder_font = self.custom_font.clone().unwrap_or(ui);
        let p = crate::theme::palette();
        let ui_ink = self.custom_color.unwrap_or(p.ink);
        let ui_muted = p.muted;
        let show_placeholder = self.text.is_empty() && self.marked.is_none();
        #[cfg(feature = "shot")]
        if self.custom_font.is_none() {
            let used = if show_placeholder { &placeholder_font } else { &font };
            crate::chromefont::record(
                &format!("input:{}", self.id),
                used.family.as_ref(),
                self.use_mono && !show_placeholder,
            );
        }
        let shaped = if show_placeholder {
            let run = TextRun {
                len: self.placeholder.len(),
                font: placeholder_font,
                color: ui_muted,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window
                .text_system()
                .shape_line(self.placeholder.clone(), font_size, &[run], None)
        } else {
            let mut cuts = vec![0usize, self.text.len()];
            if let Some(m) = &self.marked {
                cuts.push(m.start.min(self.text.len()));
                cuts.push(m.end.min(self.text.len()));
            }
            cuts.sort_unstable();
            cuts.dedup();
            let runs: Vec<TextRun> = cuts
                .windows(2)
                .filter(|w| w[0] < w[1])
                .map(|w| {
                    let (a, b) = (w[0], w[1]);
                    let underline = self.marked.as_ref().is_some_and(|m| a >= m.start && b <= m.end).then_some(
                        UnderlineStyle {
                            color: Some(ui_ink),
                            thickness: px(1.0),
                            wavy: false,
                        },
                    );
                    TextRun {
                        len: b - a,
                        font: font.clone(),
                        color: ui_ink,
                        background_color: None,
                        underline,
                        strikethrough: None,
                    }
                })
                .collect();
            window.text_system().shape_line(
                SharedString::from(self.text.clone()),
                font_size,
                &runs,
                None,
            )
        };

        if show_placeholder {
            self.scroll_x.set(px(0.0));
        } else {
            input_drag::reveal(bounds, &shaped, self.caret, &self.scroll_x);
        }

        *self.last_layout.borrow_mut() = Some((bounds, shaped.clone()));
        shaped
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        shaped: &mut ShapedLine,
        window: &mut Window,
        cx: &mut App,
    ) {
        let sx = self.scroll_x.get();
        let text_h = shaped.ascent + shaped.descent;
        let top = bounds.origin.y + ((bounds.size.height - text_h) / 2.0).max(px(0.0));
        let show_placeholder = self.text.is_empty() && self.marked.is_none();
        let text_x =
            bounds.origin.x - sx + px(placeholder_x_offset(show_placeholder, self.focused));
        let origin = point(text_x, top);

        let p = crate::theme::palette();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if !show_placeholder && self.focused && !self.sel.is_empty() {
                let x0 = shaped.x_for_index(self.sel.start.min(self.text.len()));
                let x1 = shaped.x_for_index(self.sel.end.min(self.text.len()));
                window.paint_quad(fill(
                    Bounds {
                        origin: point(bounds.origin.x - sx + x0, bounds.origin.y + px(1.0)),
                        size: size((x1 - x0).max(px(1.0)), bounds.size.height - px(2.0)),
                    },
                    p.selection,
                ));
            }
            let _ = shaped.paint(origin, text_h, TextAlign::Left, None, window, cx);
            if self.focused && self.sel.is_empty() {
                let cx_pos = if show_placeholder {
                    px(0.0)
                } else {
                    shaped.x_for_index(self.caret.min(self.text.len()))
                };
                window.paint_quad(fill(
                    Bounds {
                        origin: point(bounds.origin.x - sx + cx_pos, bounds.origin.y + px(2.0)),
                        size: size(px(1.5), (bounds.size.height - px(4.0)).max(px(12.0))),
                    },
                    p.accent,
                ));
            }
        });
    }
}

impl Render for FindInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let ui = crate::shell_style::ui_scale();
        let (_, h) = resolve_input_size(self.text_size, self.use_mono, &ui);
        let el = FindInputElement {
            id: self.id.clone(),
            text: self.text.clone(),
            placeholder: self.placeholder.clone(),
            sel: self.sel.clone(),
            caret: self.cursor(),
            marked: self.marked.clone(),
            focused,
            use_mono: self.use_mono,
            ui,
            text_size: self.text_size,
            custom_bold: self.custom_bold,
            custom_font: self.custom_font.clone(),
            custom_color: self.custom_color,
            scroll_x: self.scroll_x.clone(),
            last_layout: self.last_layout.clone(),
        };
        div()
            .id(self.id.clone())
            .track_focus(&self.focus)
            .key_context(self.key_ctx)
            .cursor(CursorStyle::IBeam)
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(h))
            .overflow_hidden()
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::shift_submit))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::open_find))
            .on_action(cx.listener(Self::up_pressed))
            .on_action(cx.listener(Self::down_pressed))
            .on_action(cx.listener(Self::tab_pressed))
            .on_action(cx.listener(Self::shift_tab_pressed))
            .on_action(cx.listener(Self::open_replace))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::swallow))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .child(el.into_any())
            .child(Drag::handlers(cx.entity()))
    }
}

// ---------------------------------------------------------------------------
// Editor integration
// ---------------------------------------------------------------------------

pub(crate) fn seed_query_from_flat_opts(
    f: &Flat,
    start: usize,
    end: usize,
    trim: bool,
    max_utf16: usize,
) -> Option<String> {
    let a = start.min(end).min(f.text.len());
    let b = start.max(end).min(f.text.len());
    let selected = f.text.get(a..b)?;
    let mut clean = String::with_capacity(selected.len());
    let mut objects = f.objects().skip_while(|&(at, _)| at < a).peekable();
    for (rel, c) in selected.char_indices() {
        let abs = a + rel;
        if objects.next_if(|&(at, _)| at == abs).is_some() {
            continue;
        }
        clean.push(c);
    }
    let text = if trim {
        marklore_index::js::trim(&clean)
    } else {
        clean.as_str()
    };
    (!text.is_empty()
        && !text.contains(['\n', '\r'])
        && marklore_index::js::len16(text) <= max_utf16)
        .then(|| text.to_string())
}

#[cfg(test)]
fn seed_query_from_flat(f: &Flat, start: usize, end: usize) -> Option<String> {
    seed_query_from_flat_opts(f, start, end, false, 200)
}

impl Editor {
    pub(crate) fn clear_find_navigated(&mut self) {
        if let Some(f) = &mut self.find {
            f.navigated = false;
        }
    }

    pub(crate) fn find_can_replace(&self) -> bool {
        if self.is_generated_index() || (self.is_diff() && !self.modes.is_source()) {
            return false;
        }
        let in_edit = self.modes.mode == crate::modes::Mode::Edit || self.modes.banner_suppressed;
        (in_edit && (self.editable || self.modes.source.is_some())) || self.modes.is_source()
    }

    pub(crate) fn find_targets_source(&self, window: &Window, cx: &App) -> bool {
        if self.modes.is_source() {
            return true;
        }
        if !self.is_split_shown() {
            return false;
        }
        if !self.editable {
            return true;
        }
        if self
            .modes
            .source
            .as_ref()
            .is_some_and(|s| s.read(cx).focus.is_focused(window))
        {
            return true;
        }
        if self.focus.is_focused(window) {
            return false;
        }
        if let Some(f) = &self.find
            && self.find_bar_focused(window, cx)
        {
            return f.source_target;
        }
        self.modes.last_pane() == crate::editsplit::ActivePane::Source
    }

    /// Whether a field or button of the open find bar has the keyboard.
    pub(crate) fn find_bar_focused(&self, window: &Window, cx: &App) -> bool {
        self.find_focused_input(window, cx).is_some()
            || self.find.as_ref().is_some_and(|f| f.bar_focus.is_focused(window))
    }

    /// The note is shown in another view (reading, editing, with or without the
    /// source pane): the open bar keeps its text and counts, marks and steps
    /// through the matches of that view. The caret and the page stay.
    /// `in_bar`: the bar had the keyboard before the change, and keeps it.
    pub(crate) fn find_follows_view(&mut self, in_bar: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target_source = self.find_targets_source(window, cx);
        let Some(f) = &mut self.find else { return };
        let other_text = f.source_target != target_source;
        f.source_target = target_source;
        let navigated = f.navigated;
        // A match keeps its place only within the text it was found in.
        self.refresh_find(other_text, cx);
        if let Some(f) = &mut self.find {
            f.navigated &= navigated;
        }
        self.show_find_placeholder(cx);
        if in_bar && self.find_focused_input(window, cx).is_none() {
            // The button or field that had it may not be part of the bar here.
            self.focus_find_stop(FindBarFocus::Query, window, cx);
        }
        self.notify_find_bar(cx);
        self.notify_source_view(cx);
    }

    fn show_find_placeholder(&self, cx: &mut Context<Self>) {
        let ph = if self.modes.is_read() { marklore_core::i18n::t("在笔记中查找") } else { marklore_core::i18n::t("查找") };
        self.find_input.update(cx, |input, cx| input.set_placeholder(ph, cx));
    }

    fn notify_source_view(&self, cx: &mut Context<Self>) {
        if let Some(src) = &self.modes.source {
            src.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn find_replace_open(&self) -> bool {
        self.find
            .as_ref()
            .is_some_and(|f| f.replace_open && self.find_can_replace())
    }

    pub(crate) fn selection_seed_rendered(
        &self,
        trim: bool,
        max_utf16: usize,
    ) -> Option<String> {
        let (s, e) = self.sel()?;
        if s.path != e.path {
            return None;
        }
        let flat = self.doc.flat(&s.path)?;
        seed_query_from_flat_opts(&flat, s.at, e.at, trim, max_utf16)
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Seed the query with a single-line visible selection (<= 200 chars),
        // matching Electron `find-bar.js` and `rich/editor.js`.
        self.show_find_placeholder(cx);
        let target_source = self.find_targets_source(window, cx);
        if target_source && self.is_split_shown() {
            self.modes.set_last_pane(crate::editsplit::ActivePane::Source);
        }
        let seeded = self.seed_find_from_source(target_source, cx);
        if !seeded
            && let Some(clean) = self.selection_seed_rendered(self.modes.is_read(), 200)
        {
            self.find_input.update(cx, |input, cx| input.set_text(&clean, cx));
        }
        if self.find.is_none() {
            let fi = self.find_input.clone();
            self.find = Some(FindState::new(
                self.doc_rev(),
                self.doc.blocks.len(),
                cx.weak_entity(),
                &fi,
                self.style.clone(),
                cx,
            ));
        }
        if let Some(f) = &mut self.find {
            f.source_target = target_source;
            f.focused_control = None;
        }
        let input = self.find_input.clone();
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        input.update(cx, |f, cx| f.select_all_text(cx));

        let has_query = !input.read(cx).text.is_empty();
        if has_query {
            self.refresh_find(true, cx);
            self.scroll_to_current_match(window);
        } else if let Some(f) = &mut self.find {
            f.navigated = false;
        }
        if target_source {
            self.notify_source_view(cx);
        }
        cx.notify();
    }

    /// Read-mode "源码" button handoff: switches to Source mode and opens the
    /// find bar with the current Read-mode query.
    pub fn open_find_in_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_find(cx);
        let query = self.find_input.read(cx).text.clone();
        self.find = None;
        self.set_mode(crate::modes::Mode::Source, window, cx);
        if !self.modes.is_source() {
            return;
        }
        self.find_input.update(cx, |input, cx| {
            input.set_placeholder(marklore_core::i18n::t("查找"), cx);
            input.set_text(&query, cx);
            input.select_all_text(cx);
        });
        let fi = self.find_input.clone();
        let mut state = FindState::new(
            self.doc_rev(),
            self.doc.blocks.len(),
            cx.weak_entity(),
            &fi,
            self.style.clone(),
            cx,
        );
        state.source_target = true;
        self.find = Some(state);
        let focus = self.find_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        if !query.is_empty() {
            self.refresh_find(true, cx);
            self.scroll_to_current_match(window);
        }
        self.notify_source_view(cx);
        cx.notify();
    }

    pub fn open_find_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(window, cx);
        if !self.find_can_replace() {
            return;
        }
        let replace_input = if let Some(f) = &mut self.find {
            f.replace_open = true;
            f.focused_control = None;
            f.replace_input.clone()
        } else {
            return;
        };
        if !self.find_input.read(cx).text.is_empty() {
            let focus = replace_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            replace_input.update(cx, |r, cx| r.select_all_text(cx));
        }
        cx.notify();
    }

    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_find(cx);
        let Some(f) = self.find.take() else { return };
        if f.navigated && !self.select_source_match(&f, cx) {
            if let Some(MatchLocation::Text { path, flat_range, .. }) =
                f.current.and_then(|i| f.matches.get(i)).map(|m| &m.loc)
            {
                let max_len = self.doc.flat(path).map(|fl| fl.text.len()).unwrap_or(0);
                let start = flat_range.start.min(max_len);
                let end = flat_range.end.min(max_len);
                self.anchor = Some(Caret { path: path.clone(), at: start });
                self.caret = Caret { path: path.clone(), at: end };
                self.block_gap = None;
                self.upstream = false;
                self.active = None;
                self.settle();
            }
        }
        if (self.modes.is_source() || (self.is_split_shown() && f.source_target))
            && let Some(src) = &self.modes.source
        {
            let focus = src.read(cx).focus.clone();
            if self.is_split_shown() {
                self.modes.set_last_pane(crate::editsplit::ActivePane::Source);
            }
            window.focus(&focus, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        if f.source_target || f.source.is_some() {
            self.notify_source_view(cx);
        }
        cx.notify();
    }

    fn notify_find_bar(&self, cx: &mut Context<Self>) {
        if let Some(f) = &self.find {
            f.bar_view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn flush_pending_find(&mut self, cx: &App) {
        if self.find.as_ref().is_some_and(|f| f.pending_full) {
            self.refresh_find(true, cx);
        }
    }

    fn pick_match_index(
        &self,
        matches: &[FindMatch],
        from_caret: bool,
        prev_pos: Option<(usize, TextPath, (usize, usize))>,
        was_navigated: bool,
        query_empty: bool,
    ) -> (Option<usize>, bool) {
        let current = if matches.is_empty() {
            None
        } else if from_caret {
            let target = (self.caret.path.block, &self.caret.path, self.caret.at);
            let idx = matches
                .iter()
                .position(|m| (m.block, m.path(), m.sort_offset().1) >= target)
                .unwrap_or(0);
            Some(idx)
        } else if let Some(prev) = prev_pos {
            let idx = matches
                .iter()
                .position(|m| (m.block, m.path(), m.sort_offset()) >= (prev.0, &prev.1, prev.2))
                .unwrap_or(0);
            Some(idx)
        } else {
            Some(0)
        };
        let navigated = if query_empty || matches.is_empty() {
            false
        } else if from_caret {
            true
        } else {
            was_navigated
        };
        (current, navigated)
    }

    pub(crate) fn on_find_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Changed => self.on_find_query_changed(window, cx),
            FindInputEvent::Submit => self.step_find(true, window, cx),
            FindInputEvent::ShiftSubmit => self.step_find(false, window, cx),
            FindInputEvent::Cancel => self.close_find(window, cx),
            FindInputEvent::Tab => self.step_find_bar_focus(true, window, cx),
            FindInputEvent::Up | FindInputEvent::Down => {}
        }
    }

    fn on_find_query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.find_input.read(cx).committed_text().into_owned();
        let Some((opts, source_target, scan_gen)) = self.find.as_mut().map(|f| {
            f.pending_scan = None;
            f.pending_full = false;
            f.scan_gen = f.scan_gen.wrapping_add(1);
            (f.options(), f.source_target, f.scan_gen)
        }) else {
            return;
        };
        let opts = if self.modes.is_read() {
            crate::find_replace::FindOptions::default()
        } else {
            opts
        };

        if query.is_empty() {
            let mut need_ed_notify = false;
            let mut need_src_notify = false;
            if let Some(f) = &mut self.find {
                f.matches.clear();
                f.current = None;
                f.capped = false;
                f.invalid_regex = false;
                f.navigated = false;
                f.reveal = None;
                if f.source_target {
                    need_src_notify = f.source.as_ref().is_some_and(|s| !s.is_empty());
                    f.source = Some(Rc::new(Vec::new()));
                } else {
                    f.source = None;
                    need_ed_notify = !f.hits.clear().is_empty();
                }
            }
            self.notify_find_bar(cx);
            if need_src_notify {
                self.notify_source_view(cx);
            }
            if need_ed_notify {
                cx.notify();
            }
            return;
        }

        if source_target
            && (self.modes.is_source() || self.is_split_shown())
            && self.modes.source.is_some()
        {
            self.on_source_find_changed(&query, opts, scan_gen, window, cx);
            return;
        }

        let compiled = crate::find_replace::CompiledQuery::compile(&query, opts);
        if compiled.is_invalid() {
            let need_ed_notify = if let Some(f) = &mut self.find {
                f.matches.clear();
                f.current = None;
                f.capped = false;
                f.invalid_regex = true;
                f.navigated = false;
                f.reveal = None;
                f.source = None;
                !f.hits.clear().is_empty()
            } else {
                false
            };
            self.notify_find_bar(cx);
            if need_ed_notify {
                cx.notify();
            }
            return;
        }

        let vis_blocks = incremental::visible_find_blocks(self);
        if vis_blocks.len() >= self.doc.blocks.len() {
            let (changed, _) = self.refresh_find_inner(true, &vis_blocks, cx);
            self.scroll_to_current_match(window);
            self.notify_find_bar(cx);
            if !changed.is_empty() || self.find.as_ref().is_some_and(|f| f.reveal.is_some()) {
                cx.notify();
            }
            return;
        }

        let Some(mut state) = self.find.take() else { return };
        let (matches, capped) = search_blocks_with(
            &self.doc,
            self.doc_rev(),
            &mut state.index,
            vis_blocks.iter().copied(),
            &compiled,
            MAX_MATCHES,
        );
        let (current, navigated) = self.pick_match_index(&matches, true, None, state.navigated, false);
        let changed = state.hits.apply_visible_matches(&vis_blocks, &matches, current);
        state.matches = matches;
        state.current = current;
        state.capped = capped;
        state.invalid_regex = false;
        state.navigated = navigated;
        state.reveal = None;
        state.source = None;
        state.pending_full = true;
        self.find = Some(state);

        self.notify_find_bar(cx);
        if !changed.is_empty() {
            cx.notify();
        }

        let wait_ms = incremental::debounce_ms_for_query(&query);
        let weak = cx.weak_entity();
        let any_win = window.window_handle();
        let task = cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(wait_ms))
                .await;
            let _ = cx.update_window(any_win, |_, window, cx| {
                let _ = weak.update(cx, |ed, cx| {
                    let Some(f) = &ed.find else { return };
                    if f.scan_gen != scan_gen || !f.pending_full {
                        return;
                    }
                    let prev_cur = f.current.and_then(|i| f.matches.get(i)).map(|m| {
                        (m.block, m.path().clone(), m.sort_offset())
                    });
                    let vis_now = incremental::visible_find_blocks(ed);
                    let (changed, cur_after) = ed.refresh_find_inner(true, &vis_now, cx);
                    let cur_changed = cur_after != prev_cur;
                    let needs_scroll = cur_changed || ed.current_match_band().is_none();
                    if needs_scroll {
                        ed.scroll_to_current_match(window);
                    }
                    ed.notify_find_bar(cx);
                    if !changed.is_empty() || needs_scroll {
                        cx.notify();
                    }
                });
            });
        });
        if let Some(f) = &mut self.find {
            f.pending_scan = Some(task);
        }
    }

    fn on_source_find_changed(
        &mut self,
        query: &str,
        opts: crate::find_replace::FindOptions,
        scan_gen: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compiled = crate::find_replace::CompiledQuery::compile(query, opts);
        if compiled.is_invalid() {
            let need_src_notify = if let Some(f) = &mut self.find {
                let had = f.source.as_ref().is_some_and(|s| !s.is_empty());
                f.matches.clear();
                f.current = None;
                f.capped = false;
                f.invalid_regex = true;
                f.navigated = false;
                f.reveal = None;
                let _ = f.hits.clear();
                f.source = Some(Rc::new(Vec::new()));
                had
            } else {
                false
            };
            self.notify_find_bar(cx);
            if need_src_notify {
                self.notify_source_view(cx);
            }
            return;
        }

        let top_off = self.modes.source.as_ref().map(|s| s.read(cx).top_offset()).unwrap_or(0);
        let caret_at = self.modes.source.as_ref().map(|s| s.read(cx).buf.sel().start).unwrap_or(0);
        let (win, total_len, vis_hits, capped) = {
            let text = self.modes.source_text.borrow();
            let win = incremental::source_visible_window(&text, top_off);
            if win.start == 0 && win.end == text.len() {
                drop(text);
                self.refresh_find(true, cx);
                self.scroll_to_current_match(window);
                self.notify_find_bar(cx);
                self.notify_source_view(cx);
                return;
            }
            let mut hits = compiled.find_in(&text[win.clone()], MAX_MATCHES + 1);
            let capped = hits.len() > MAX_MATCHES;
            hits.truncate(MAX_MATCHES);
            for r in &mut hits {
                r.start += win.start;
                r.end += win.start;
            }
            (win, text.len(), hits, capped)
        };
        let _ = total_len;
        let current = (!vis_hits.is_empty())
            .then(|| vis_hits.iter().position(|r| r.start >= caret_at).unwrap_or(0));

        let mut need_src_notify = true;
        if let Some(f) = &mut self.find {
            let prev_in_win: Vec<Range<usize>> = f
                .source
                .as_deref()
                .map(|s| incremental::source_hits_in_window(s, &win).into_iter().cloned().collect())
                .unwrap_or_default();
            let prev_cur = f.current.and_then(|i| f.source.as_deref()?.get(i).cloned());
            let new_cur = current.and_then(|i| vis_hits.get(i).cloned());
            need_src_notify = prev_in_win != vis_hits || prev_cur != new_cur;
            f.matches.clear();
            f.current = current;
            f.capped = capped;
            f.invalid_regex = false;
            f.navigated = !vis_hits.is_empty();
            f.reveal = None;
            let _ = f.hits.clear();
            f.source = Some(Rc::new(vis_hits));
            f.pending_full = true;
        }
        self.notify_find_bar(cx);
        if need_src_notify {
            self.notify_source_view(cx);
        }

        let wait_ms = incremental::debounce_ms_for_query(query);
        let weak = cx.weak_entity();
        let any_win = window.window_handle();
        let task = cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(wait_ms))
                .await;
            let _ = cx.update_window(any_win, |_, window, cx| {
                let _ = weak.update(cx, |ed, cx| {
                    let Some(f) = &ed.find else { return };
                    if f.scan_gen != scan_gen || !f.pending_full {
                        return;
                    }
                    let top_now = ed.modes.source.as_ref().map(|s| s.read(cx).top_offset()).unwrap_or(0);
                    let win_now = {
                        let text = ed.modes.source_text.borrow();
                        incremental::source_visible_window(&text, top_now)
                    };
                    let prev_in_win: Vec<Range<usize>> = f
                        .source
                        .as_deref()
                        .map(|s| incremental::source_hits_in_window(s, &win_now).into_iter().cloned().collect())
                        .unwrap_or_default();
                    let prev_cur = f.current.and_then(|i| f.source.as_deref()?.get(i).cloned());

                    ed.refresh_find(true, cx);
                    let (new_in_win, new_cur) = ed
                        .find
                        .as_ref()
                        .map(|f| {
                            let in_w: Vec<Range<usize>> = f
                                .source
                                .as_deref()
                                .map(|s| incremental::source_hits_in_window(s, &win_now).into_iter().cloned().collect())
                                .unwrap_or_default();
                            let cur = f.current.and_then(|i| f.source.as_deref()?.get(i).cloned());
                            (in_w, cur)
                        })
                        .unwrap_or_default();
                    let cur_changed = new_cur != prev_cur;
                    if cur_changed {
                        ed.scroll_to_current_match(window);
                    }
                    ed.notify_find_bar(cx);
                    if new_in_win != prev_in_win || cur_changed {
                        ed.notify_source_view(cx);
                    }
                });
            });
        });
        if let Some(f) = &mut self.find {
            f.pending_scan = Some(task);
        }
    }

    pub(crate) fn on_replace_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Changed => self.notify_find_bar(cx),
            FindInputEvent::Submit => self.replace_current_find(window, cx),
            FindInputEvent::ShiftSubmit => self.step_find(false, window, cx),
            FindInputEvent::Cancel => self.close_find(window, cx),
            FindInputEvent::Tab => self.step_find_bar_focus(true, window, cx),
            FindInputEvent::Up | FindInputEvent::Down => {}
        }
    }

    pub(crate) fn on_find_doc_edited(&mut self, cx: &App) {
        if self.find.is_some() {
            self.refresh_find(false, cx);
        }
    }

    pub fn refresh_find(&mut self, from_caret: bool, cx: &App) {
        let vis_blocks = incremental::visible_find_blocks(self);
        let _ = self.refresh_find_inner(from_caret, &vis_blocks, cx);
    }

    fn refresh_find_inner(
        &mut self,
        from_caret: bool,
        vis_blocks: &[usize],
        cx: &App,
    ) -> (Vec<usize>, Option<(usize, TextPath, (usize, usize))>) {
        let query = self.find_input.read(cx).committed_text().into_owned();
        let Some(mut state) = self.find.take() else {
            return (Vec::new(), None);
        };
        state.pending_scan = None;
        state.pending_full = false;
        state.scan_gen = state.scan_gen.wrapping_add(1);
        let opts = if self.modes.is_read() {
            crate::find_replace::FindOptions::default()
        } else {
            state.options()
        };
        if let Some((hits, capped, current, navigated, invalid_regex)) =
            self.source_find(&query, &state, from_caret, cx)
        {
            state.matches.clear();
            state.current = current;
            state.capped = capped;
            state.invalid_regex = invalid_regex;
            state.navigated = navigated;
            state.reveal = None;
            let changed = state.hits.clear();
            state.source = Some(Rc::new(hits));
            self.find = Some(state);
            return (changed, None);
        }
        let compiled = crate::find_replace::CompiledQuery::compile(&query, opts);
        let invalid_regex = compiled.is_invalid();
        let (matches, capped) =
            search_document_with(&self.doc, self.doc_rev(), &mut state.index, &compiled, MAX_MATCHES);

        let prev_pos = state.current.and_then(|i| state.matches.get(i)).map(|m| {
            (m.block, m.path().clone(), m.sort_offset())
        });
        let (current, navigated) =
            self.pick_match_index(&matches, from_caret, prev_pos, state.navigated, query.is_empty());
        let cur_pos = current.and_then(|i| matches.get(i)).map(|m| {
            (m.block, m.path().clone(), m.sort_offset())
        });
        let changed = state.hits.apply_full_matches(vis_blocks, &matches, current);

        state.matches = matches;
        state.current = current;
        state.capped = capped;
        state.invalid_regex = invalid_regex;
        state.navigated = navigated;
        state.reveal = None;
        state.source = None;
        self.find = Some(state);
        (changed, cur_pos)
    }

    pub fn step_find(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_find(cx);
        let Some(f) = &mut self.find else { return };
        let n = f.count();
        if n == 0 {
            return;
        }
        let prev = f.current;
        let next = match prev {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        };
        if let Some(p) = prev {
            let _ = f.toggle_current_flag(p, false);
        }
        f.current = Some(next);
        let _ = f.toggle_current_flag(next, true);
        f.navigated = true;
        let source_target = f.source_target;
        self.scroll_to_current_match(window);
        if source_target {
            self.notify_source_view(cx);
        }
        self.notify_find_bar(cx);
        cx.notify();
    }

    fn toggle_find_option(
        &mut self,
        mutate: impl FnOnce(&mut FindState),
        refocus_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_pending_find(cx);
        if let Some(f) = &mut self.find {
            mutate(f);
            if refocus_input {
                f.focused_control = None;
            }
        } else {
            return;
        }
        self.refresh_find(true, cx);
        self.scroll_to_current_match(window);
        if self.find.as_ref().is_some_and(|f| f.source_target) {
            self.notify_source_view(cx);
        }
        if refocus_input {
            let focus = self.find_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        self.notify_find_bar(cx);
        cx.notify();
    }

    pub fn toggle_find_case(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_find_option(|f| f.case_sensitive = !f.case_sensitive, true, window, cx);
    }

    pub fn toggle_find_word(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_find_option(|f| f.whole_word = !f.whole_word, true, window, cx);
    }

    pub fn toggle_find_regex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_find_option(|f| f.regex = !f.regex, true, window, cx);
    }

    fn toggle_find_replace_inner(&mut self, refocus_input: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_can_replace() {
            return;
        }
        let Some(f) = &mut self.find else { return };
        f.replace_open = !f.replace_open;
        if refocus_input {
            f.focused_control = None;
            if f.replace_open {
                let input = f.replace_input.clone();
                let focus = input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                input.update(cx, |r, cx| r.select_all_text(cx));
            } else {
                let focus = self.find_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
        }
        cx.notify();
    }

    pub fn toggle_find_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_find_replace_inner(true, window, cx);
    }

    fn find_replace_actions_disabled(&self, cx: &App) -> bool {
        let Some(f) = &self.find else { return true };
        let query_empty = self.find_input.read(cx).committed_text().is_empty();
        let invalid_regex = !self.modes.is_read() && f.invalid_regex && !query_empty;
        query_empty || f.count() == 0 || invalid_regex
    }

    fn focus_find_stop(&mut self, stop: FindBarFocus, window: &mut Window, cx: &mut Context<Self>) {
        match stop {
            FindBarFocus::Query => {
                if let Some(f) = &mut self.find {
                    f.focused_control = None;
                }
                let focus = self.find_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
            FindBarFocus::Replace => {
                let replace_focus = if let Some(f) = &mut self.find {
                    f.focused_control = None;
                    f.replace_input.read(cx).focus_handle(cx)
                } else {
                    return;
                };
                window.focus(&replace_focus, cx);
            }
            btn => {
                let bar_focus = if let Some(f) = &mut self.find {
                    f.focused_control = Some(btn);
                    f.bar_focus.clone()
                } else {
                    return;
                };
                window.focus(&bar_focus, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn step_find_bar_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &self.find else { return };
        let is_read = self.modes.is_read();
        let can_replace = self.find_can_replace();
        let replace_open = can_replace && f.replace_open;
        let replace_disabled = self.find_replace_actions_disabled(cx);
        let stops = find_bar_stops(is_read, can_replace, replace_open, replace_disabled);
        let current = if self.find_input.read(cx).is_focused(window) {
            Some(FindBarFocus::Query)
        } else if replace_open && f.replace_input.read(cx).is_focused(window) {
            Some(FindBarFocus::Replace)
        } else if f.bar_focus.is_focused(window) {
            f.focused_control
        } else {
            None
        };
        if let Some(next) = step_find_focus(&stops, current, forward) {
            self.focus_find_stop(next, window, cx);
        }
    }

    pub(crate) fn activate_focused_find_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ctrl) = self.find.as_ref().and_then(|f| f.focused_control) else {
            return;
        };
        match ctrl {
            FindBarFocus::Expand => self.toggle_find_replace_inner(false, window, cx),
            FindBarFocus::Case => self.toggle_find_option(|f| f.case_sensitive = !f.case_sensitive, false, window, cx),
            FindBarFocus::Word => self.toggle_find_option(|f| f.whole_word = !f.whole_word, false, window, cx),
            FindBarFocus::Regex => self.toggle_find_option(|f| f.regex = !f.regex, false, window, cx),
            FindBarFocus::Prev => self.step_find(false, window, cx),
            FindBarFocus::Next => self.step_find(true, window, cx),
            FindBarFocus::Source => self.open_find_in_source(window, cx),
            FindBarFocus::Close => self.close_find(window, cx),
            FindBarFocus::ReplaceOne => {
                self.replace_current_find(window, cx);
                if self.find_replace_actions_disabled(cx) {
                    self.focus_find_stop(FindBarFocus::Replace, window, cx);
                }
            }
            FindBarFocus::ReplaceAll => {
                self.replace_all_find(window, cx);
                if self.find_replace_actions_disabled(cx) {
                    self.focus_find_stop(FindBarFocus::Replace, window, cx);
                }
            }
            FindBarFocus::Query | FindBarFocus::Replace => {}
        }
    }

    pub fn replace_current_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_find(cx);
        if !self.find_can_replace() {
            return;
        }
        if self.find_input.read(cx).marked.is_some()
            || self.find.as_ref().is_some_and(|f| f.replace_input.read(cx).marked.is_some())
        {
            return;
        }
        if self.find.as_ref().is_some_and(|f| f.source_target || f.source.is_some()) {
            self.source_replace_one(window, cx);
            return;
        }
        let Some((cur_idx, opts, replace_template, invalid)) = self.find.as_ref().map(|f| {
            (
                f.current,
                f.options(),
                f.replace_input.read(cx).text.clone(),
                f.invalid_regex,
            )
        }) else {
            return;
        };
        if invalid {
            return;
        }
        let query_text = self.find_input.read(cx).text.clone();
        let compiled = crate::find_replace::CompiledQuery::compile(&query_text, opts);
        if matches!(
            compiled,
            crate::find_replace::CompiledQuery::Empty
                | crate::find_replace::CompiledQuery::InvalidRegex
        ) {
            return;
        }
        let Some(cur) = cur_idx else {
            self.step_find(true, window, cx);
            return;
        };
        let (path, flat_range, next_editable) = {
            let Some(f) = &self.find else { return };
            match f.matches.get(cur).map(|m| &m.loc) {
                Some(MatchLocation::Text { path, flat_range, .. }) => {
                    (Some(path.clone()), Some(flat_range.clone()), None)
                }
                Some(MatchLocation::Raw { .. }) => {
                    let next = (1..=f.matches.len())
                        .map(|off| (cur + off) % f.matches.len())
                        .find(|&i| matches!(f.matches[i].loc, MatchLocation::Text { .. }));
                    (None, None, next)
                }
                None => (None, None, None),
            }
        };
        let (Some(path), Some(flat_range)) = (path, flat_range) else {
            if let Some(next) = next_editable
                && let Some(f) = &mut self.find
            {
                f.toggle_current_flag(cur, false);
                f.current = Some(next);
                f.toggle_current_flag(next, true);
                f.navigated = true;
                self.scroll_to_current_match(window);
                cx.notify();
            }
            return;
        };
        let Some(flat) = self.doc.flat(&path) else {
            return;
        };
        if flat_range.end > flat.text.len()
            || !flat.text.is_char_boundary(flat_range.start)
            || !flat.text.is_char_boundary(flat_range.end)
        {
            return;
        }
        let matched = &flat.text[flat_range.clone()];
        let repl = compiled.expand_replacement(matched, &replace_template);
        let clean_len = repl.replace(['\r', '\n'], " ").len();
        let path_c = path.clone();
        let range_c = flat_range.clone();
        let repl_c = repl.clone();
        let changed = self.edit_blocks_isolated(
            path.block,
            path.block + 1,
            |doc| {
                let Some(mut f) = doc.flat(&path_c) else {
                    return false;
                };
                if !crate::find_replace::replace_flat_range(
                    &mut f,
                    range_c.start,
                    range_c.end,
                    &repl_c,
                ) {
                    return false;
                }
                doc.set_flat(&path_c, &f);
                true
            },
            cx,
        );
        if changed {
            let max_len = self.doc.flat(&path).map(|fl| fl.text.len()).unwrap_or(0);
            self.caret = Caret {
                path,
                at: (flat_range.start + clean_len).min(max_len),
            };
            self.block_gap = None;
            self.anchor = None;
            self.settle();
            self.refresh_find(true, cx);
            self.scroll_to_current_match(window);
            cx.notify();
        }
    }

    pub fn replace_all_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_pending_find(cx);
        if !self.find_can_replace() {
            return;
        }
        if self.find_input.read(cx).marked.is_some()
            || self.find.as_ref().is_some_and(|f| f.replace_input.read(cx).marked.is_some())
        {
            return;
        }
        if self.find.as_ref().is_some_and(|f| f.source_target || f.source.is_some()) {
            self.source_replace_all(window, cx);
            return;
        }
        let Some((opts, replace_template, invalid)) = self.find.as_ref().map(|f| {
            (
                f.options(),
                f.replace_input.read(cx).text.clone(),
                f.invalid_regex,
            )
        }) else {
            return;
        };
        if invalid {
            return;
        }
        let query_text = self.find_input.read(cx).text.clone();
        let compiled = crate::find_replace::CompiledQuery::compile(&query_text, opts);
        if matches!(
            compiled,
            crate::find_replace::CompiledQuery::Empty
                | crate::find_replace::CompiledQuery::InvalidRegex
        ) {
            return;
        }
        let mut index = FindIndex::new(self.doc_rev(), self.doc.blocks.len());
        let (all_matches, _) =
            search_document_with(&self.doc, self.doc_rev(), &mut index, &compiled, usize::MAX);
        let mut grouped: Vec<(TextPath, Vec<Range<usize>>)> = Vec::new();
        let mut pos_map: HashMap<TextPath, usize> = HashMap::new();
        for m in all_matches {
            if let MatchLocation::Text { path, flat_range, .. } = m.loc {
                if let Some(&idx) = pos_map.get(&path) {
                    grouped[idx].1.push(flat_range);
                } else {
                    let idx = grouped.len();
                    pos_map.insert(path.clone(), idx);
                    grouped.push((path, vec![flat_range]));
                }
            }
        }
        if grouped.is_empty() {
            return;
        }
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        for (path, ranges) in &mut grouped {
            lo = lo.min(path.block);
            hi = hi.max(path.block + 1);
            ranges.sort_by(|a, b| b.start.cmp(&a.start));
        }
        let changed = self.edit_blocks_isolated(
            lo,
            hi,
            |doc| {
                let mut any = false;
                for (path, ranges) in &grouped {
                    let Some(mut flat) = doc.flat(path) else {
                        continue;
                    };
                    let mut path_changed = false;
                    let mut last_start = usize::MAX;
                    for r in ranges {
                        if r.end > last_start || r.end > flat.text.len() {
                            continue;
                        }
                        if !flat.text.is_char_boundary(r.start)
                            || !flat.text.is_char_boundary(r.end)
                        {
                            continue;
                        }
                        let matched = flat.text[r.clone()].to_string();
                        let repl = compiled.expand_replacement(&matched, &replace_template);
                        if crate::find_replace::replace_flat_range(
                            &mut flat,
                            r.start,
                            r.end,
                            &repl,
                        ) {
                            path_changed = true;
                            any = true;
                            last_start = r.start;
                        }
                    }
                    if path_changed {
                        doc.set_flat(path, &flat);
                    }
                }
                any
            },
            cx,
        );
        if changed {
            self.anchor = None;
            self.settle();
            self.refresh_find(false, cx);
            cx.notify();
        }
    }

    fn current_match_band(&self) -> Option<(usize, Pixels, Pixels)> {
        let f = self.find.as_ref()?;
        let m = f.matches.get(f.current?)?;
        match &m.loc {
            MatchLocation::Text { path, spans, .. } => {
                if let Some((bounds, lay)) = self.painted.get(path) {
                    if let Some(span) = spans.first() {
                        if let Some(rect) = lay.span_rects(span).into_iter().next() {
                            let top = bounds.origin.y + rect.origin.y;
                            return Some((m.block, top, top + rect.size.height));
                        }
                    }
                    return Some((m.block, bounds.top(), bounds.bottom()));
                }
                None
            }
            MatchLocation::Raw { slot, .. } => {
                let item_ix = self.find_match_list_item(m.block, Some(*slot))?;
                self.list.bounds_for_item(item_ix).map(|b| (item_ix, b.top() + if item_ix == 0 { self.note_top_inset } else { px(0.0) }, b.bottom()))
            }
        }
    }

    pub(crate) fn reveal_painted_find_match(&self, window: &mut Window) -> bool {
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            return false;
        }
        let Some((_, top, bottom)) = self.current_match_band() else {
            return false;
        };
        let cover = if self.modes.is_read() { px(0.0) } else { px(self.toolbar_note_top(window)) };
        let clearance = (cover + px(crate::shell_style::space::S4)).max(px(56.0));
        let min_y = (view.top() + clearance).min(view.bottom());
        let target_y = (view.top() + cover + (view.size.height - cover) * 0.33).max(min_y);
        if top < min_y || bottom > view.bottom() - px(40.0) {
            self.list.scroll_by(top - target_y);
            window.refresh();
        }
        if let Some(m) = self.find.as_ref().and_then(|f| f.matches.get(f.current?))
            && let MatchLocation::Text { path, spans, .. } = &m.loc
            && path.cell.is_some()
            && let Some((bounds, lay)) = self.painted.get(path)
            && crate::rawdraw::hscroll::reveal_table_match(self.table_hits.scope_id(), path, bounds, spans, lay)
        {
            window.refresh();
        }
        true
    }

    pub(crate) fn scroll_to_current_match(&mut self, window: &mut Window) {
        if let Some(f) = self.find.as_mut().filter(|f| f.source.is_some()) {
            f.source_reveal = crate::source::next_find_reveal();
            window.refresh();
            return;
        }
        if self.scroll_to_index_find_match(window) {
            return;
        }
        let Some((block, path)) = self
            .find
            .as_ref()
            .and_then(|f| f.matches.get(f.current?))
            .map(|m| (m.block, m.text_path(&self.doc)))
        else {
            return;
        };
        let unfolded = self.reveal_path_for_navigation(&path);
        self.smooth_scroll.cancel();
        if !unfolded && self.reveal_painted_find_match(window) {
            if let Some(f) = &mut self.find {
                f.reveal = None;
            }
            return;
        }
        let mut jumped_to_table_row = false;
        if let Some((r, _)) = path.cell {
            let table_path = TextPath { cell: None, ..path.clone() };
            let view = self.list.viewport_bounds();
            if view.size.height > px(0.0)
                && let Some(rb) = self.table_hits.row_bounds(&table_path, r)
            {
                let cover = if self.modes.is_read() { px(0.0) } else { px(self.toolbar_note_top(window)) };
                let clearance = (cover + px(crate::shell_style::space::S4)).max(px(56.0));
                let min_y = (view.top() + clearance).min(view.bottom());
                let target_y = (view.top() + cover + (view.size.height - cover) * 0.33).max(min_y);
                self.list.scroll_by(rb.top() - target_y);
                jumped_to_table_row = true;
            }
        }
        if !jumped_to_table_row && (!unfolded || self.list.bounds_for_item(block).is_none()) {
            self.list.scroll_to(ListOffset {
                item_ix: block.saturating_sub(2),
                offset_in_item: px(0.0),
            });
        }
        if let Some(f) = &mut self.find {
            f.reveal = Some((block, 0));
        }
        window.refresh();
    }

    /// app.js `openSearchResult`: the caret to the hit's line and the find
    /// bar opened on its word, marking the occurrence found (`Enter` goes
    /// on to the next).
    pub(crate) fn reveal_search_hit(&mut self, line: u32, column: u32, term: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.modes.is_source()
            && self.jump_source_to_line_col(line as usize, column as usize, window, cx)
        {
            self.anchor = None;
            self.reveal_find_match_at(term, None, window, cx);
            return;
        }
        let source = self.doc.save();
        let target = hit_target(&self.doc, &source, line as usize, column as usize, term);
        if let Some((block, _)) = target {
            self.put_caret_on_link(block, usize::MAX);
        }
        self.anchor = None;
        self.reveal_find_match_at(term, target, window, cx);
    }

    pub(crate) fn reveal_find_match_at(
        &mut self,
        term: &str,
        target: Option<(usize, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ph = if self.modes.is_read() { marklore_core::i18n::t("在笔记中查找") } else { marklore_core::i18n::t("查找") };
        self.find_input.update(cx, |input, cx| {
            input.set_placeholder(ph, cx);
            input.set_text(term, cx);
        });
        if self.find.is_none() {
            let fi = self.find_input.clone();
            self.find = Some(FindState::new(
                self.doc_rev(),
                self.doc.blocks.len(),
                cx.weak_entity(),
                &fi,
                self.style.clone(),
                cx,
            ));
        }
        let source_target = self.modes.is_source() || (self.is_split_shown() && !self.editable);
        if let Some(f) = &mut self.find {
            f.source_target = source_target;
        }
        let focus = self.find_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.find_input.update(cx, |f, cx| f.select_all_text(cx));
        self.refresh_find(true, cx);
        if self.find.as_ref().is_some_and(|f| f.source_target) {
            self.notify_source_view(cx);
        }
        if self.find.as_ref().is_some_and(|f| f.source.is_some()) {
            self.select_source_match_at_caret(cx);
            self.scroll_to_current_match(window);
        } else if let Some((block, k)) = target {
            let want = self.find.as_ref().and_then(|f| {
                let first = f.matches.iter().position(|m| m.block == block)?;
                let in_block = f.matches[first..].iter().take_while(|m| m.block == block).count();
                Some(first + k.min(in_block.saturating_sub(1)))
            });
            if let (Some(want), Some(f)) = (want, &mut self.find) {
                if let Some(prev) = f.current {
                    f.toggle_current_flag(prev, false);
                }
                f.current = Some(want);
                f.toggle_current_flag(want, true);
                f.navigated = true;
                self.scroll_to_current_match(window);
            } else {
                self.reveal_path_for_navigation(&TextPath::top(block));
                self.scroll_block_to_reveal(block);
                window.refresh();
            }
        } else if !term.is_empty() {
            self.scroll_to_current_match(window);
        } else if let Some(f) = &mut self.find {
            f.navigated = false;
        }
        cx.notify();
    }

    /// Completes off-screen reveal in the post-list canvas without animating
    /// from inside list rows.
    pub(crate) fn step_find_reveal(&mut self, window: &mut Window) {
        let Some((block, tries)) = self.find.as_ref().and_then(|f| f.reveal) else {
            return;
        };
        let block = self.resolve_find_reveal_item(block);
        if self.reveal_painted_find_match(window) {
            if let Some(f) = &mut self.find {
                f.reveal = None;
            }
            // A table that scrolled sideways to the match is painted already.
            window.request_animation_frame();
            return;
        }
        if tries < incremental::MAX_FIND_REVEAL_TRIES {
            let target_ix = if tries == 0 {
                block
            } else {
                block.saturating_sub(1)
            };
            self.list.scroll_to(ListOffset {
                item_ix: target_ix,
                offset_in_item: px(0.0),
            });
            if let Some(f) = &mut self.find {
                f.reveal = Some((block, tries + 1));
            }
            window.request_animation_frame();
        } else if let Some(f) = &mut self.find {
            f.reveal = None;
        }
    }

    pub(crate) fn find_text_hits(&self, path: &TextPath) -> Vec<(Vec<HitSpan>, bool)> {
        let Some(f) = self.find.as_ref() else { return Vec::new() };
        let hits = f.hits.text_hits_for(path);
        if !hits.is_empty() {
            return hits;
        }
        if let Some((raw_path, slot)) = self.doc.raw_html_slot(path) {
            return f
                .hits
                .raw_hits_for(&raw_path)
                .and_then(|m| m.get(&slot))
                .cloned()
                .unwrap_or_default();
        }
        Vec::new()
    }

    pub(crate) fn find_raw_hits(&self, path: &TextPath) -> Option<&HashMap<usize, Vec<(Vec<HitSpan>, bool)>>> {
        self.find.as_ref().and_then(|f| f.hits.raw_hits_for(path))
    }

    pub(crate) fn find_bar_bounds(&self) -> Option<Bounds<Pixels>> {
        self.find.as_ref().and_then(|f| f.bar_bounds.get())
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn find_focused_input(&self, window: &Window, cx: &App) -> Option<gpui::Entity<FindInput>> {
        let f = self.find.as_ref()?;
        if self.find_input.read(cx).is_focused(window) {
            Some(self.find_input.clone())
        } else if self.find_replace_open() && f.replace_input.read(cx).is_focused(window) {
            Some(f.replace_input.clone())
        } else {
            None
        }
    }

    pub(crate) fn render_find_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.find.as_ref()?;
        let sig = incremental::compute_bar_render_sig(self, window, cx);
        if f.last_bar_sig.get() != sig {
            f.last_bar_sig.set(sig);
            f.bar_view.update(cx, |_, cx| cx.notify());
        }
        Some(
            f.bar_view
                .clone()
                .cached(gpui::StyleRefinement::default().absolute().inset_0())
                .into_any_element(),
        )
    }
}

pub(crate) fn find_bar_layout_with_chrome(
    insets: crate::shell_style::ChromeInsets,
    chrome_w: f32,
) -> (f32, f32) {
    use crate::shell_style::{layout, space};
    let base_left = insets.left_toggle_clear.max(space::S2);
    let base_right = insets.right_toggle_clear.max(space::S3);
    let right_overlay = insets.right_overlay_w + space::S2;
    let right = if insets.right_overlay_w > 0.0
        && insets.editor_w - right_overlay - base_left >= chrome_w + layout::FIND_INPUT_MIN_W
    {
        right_overlay
    } else {
        base_right
    };
    // Too narrow for both, the field gives way: a wider one would only reach
    // further under the left dock.
    let left_clear = if insets.left_overlay_w > 0.0 {
        (insets.left_overlay_w + space::S2).max(base_left)
    } else {
        base_left
    };
    let input_w = if insets.editor_w > 0.0 {
        (insets.editor_w - right - left_clear - chrome_w)
            .clamp(layout::FIND_INPUT_MIN_W, layout::FIND_INPUT_W)
    } else {
        layout::FIND_INPUT_W
    };
    (right, input_w)
}


#[cfg(test)]
#[path = "find_tests.rs"]
mod tests;
