use gpui::prelude::*;
use gpui::{App, AvailableSpace, Bounds, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, Font, FontFallbacks, GlobalElementId, InspectorElementId, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, WeakEntity, Window, WrappedLine, canvas, div, fill, point, px, relative, size};
use crate::shell::Shell;
use crate::shell_style::ui_font;
use crate::source::{SourceView, from16, to16};
use crate::sourcebuf::{Buffer, Kind, Splice};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::ops::Range;
use std::time::Instant;

pub(super) fn template_input_font(cx: &App) -> Font {
    let mut f = crate::shell_style::mono_font(cx);
    let ui = ui_font(cx);
    f.fallbacks = Some(FontFallbacks::from_fonts(vec![ui.family.to_string()]));
    f
}

const REASON_MAX_CHARS: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Template,
    Mark(&'static str),
    ProposalReason(&'static str),
}

fn single_line(text: &str, max_chars: usize) -> String {
    text.replace(['\r', '\n'], " ").chars().take(max_chars).collect()
}

fn clamp_char_boundary(s: &str, at: usize) -> usize {
    let mut i = at.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Multi-line monospace editor for `Settings.property_template` (`Settings -> Editing`).
pub struct TemplateInput {
    shell: WeakEntity<Shell>,
    kind: InputKind,
    pub focus: FocusHandle,
    pub buf: Buffer,
    marked: Option<Range<usize>>,
    compose: Option<(usize, String, (usize, usize))>,
    goal_x: Option<Pixels>,
    font: Font,
    size: Pixels,
    line_h: Pixels,
    painted: Rc<RefCell<Vec<Option<(Bounds<Pixels>, Rc<WrappedLine>)>>>>,
    rev: u64,
    painted_rev: Rc<Cell<u64>>,
    dragging: bool,
}

impl Focusable for TemplateInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TemplateInput {
    pub fn new(shell: WeakEntity<Shell>, text: String, font: Font, cx: &mut Context<Self>) -> Self {
        let mut buf = Buffer::new(crate::settings::normalize_property_template(&text));
        let n = buf.text.len();
        buf.move_to(n, false);
        let sm = crate::shell_style::typography::CHROME_SM;
        Self {
            shell,
            kind: InputKind::Template,
            focus: cx.focus_handle(),
            buf,
            marked: None,
            compose: None,
            goal_x: None,
            font,
            size: px(sm.size),
            line_h: px(sm.line_height),
            painted: Rc::new(RefCell::new(Vec::new())),
            rev: 0,
            painted_rev: Rc::new(Cell::new(u64::MAX)),
            dragging: false,
        }
    }

    fn invalidate_painted(&mut self) {
        self.rev = self.rev.wrapping_add(1);
        self.painted.borrow_mut().clear();
        self.painted_rev.set(u64::MAX);
    }

    pub(crate) fn for_mark(
        shell: WeakEntity<Shell>,
        text: String,
        hint: &'static str,
        font: Font,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::new(shell, String::new(), font, cx);
        input.buf = Buffer::new(text);
        input.buf.move_to(input.buf.text.len(), false);
        input.kind = InputKind::Mark(hint);
        let md = crate::shell_style::typography::CHROME_MD;
        input.size = px(md.size);
        input.line_h = px(md.line_height);
        input
    }

    pub(crate) fn for_proposal_reason(
        shell: WeakEntity<Shell>,
        text: String,
        hint: &'static str,
        font: Font,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::new(shell, String::new(), font, cx);
        input.buf = Buffer::new(single_line(&text, REASON_MAX_CHARS));
        input.buf.move_to(input.buf.text.len(), false);
        input.kind = InputKind::ProposalReason(hint);
        let md = crate::shell_style::typography::CHROME_MD;
        input.size = px(md.size);
        input.line_h = px(md.line_height);
        input
    }

    pub(crate) fn commit_ime_composition(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
    ) -> bool {
        if marked.is_none() && compose.is_none() {
            return false;
        }
        if let Some((at, old, before)) = compose.take() {
            let new = marked
                .take()
                .map(|m| {
                    let start = clamp_char_boundary(&buf.text, m.start);
                    let end = clamp_char_boundary(&buf.text, m.end).max(start);
                    buf.text[start..end].to_string()
                })
                .unwrap_or_default();
            buf.record_composition(at, old, new, before, Instant::now());
        }
        *marked = None;
        true
    }

    pub(crate) fn cancel_ime_composition(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
    ) -> bool {
        if marked.is_none() && compose.is_none() {
            return false;
        }
        let m = marked.take();
        let c = compose.take();
        match (m, c) {
            (Some(m), Some((_, old, (orig_anchor, orig_head)))) => {
                let start = clamp_char_boundary(&buf.text, m.start);
                let end = clamp_char_boundary(&buf.text, m.end).max(start);
                buf.replace_raw(start..end, &old);
                buf.anchor = clamp_char_boundary(&buf.text, orig_anchor);
                buf.head = clamp_char_boundary(&buf.text, orig_head);
            }
            (Some(m), None) => {
                let start = clamp_char_boundary(&buf.text, m.start);
                let end = clamp_char_boundary(&buf.text, m.end).max(start);
                buf.replace_raw(start..end, "");
            }
            _ => {}
        }
        true
    }

    pub(crate) fn ime_move_to(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
        at: usize,
        select: bool,
    ) -> bool {
        let committed = Self::commit_ime_composition(buf, marked, compose);
        buf.move_to(at, select);
        committed
    }

    pub(crate) fn ime_sideways(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
        right: bool,
        select: bool,
    ) -> bool {
        let committed = Self::commit_ime_composition(buf, marked, compose);
        let at = if !select && buf.has_sel() {
            if right { buf.sel().end } else { buf.sel().start }
        } else if right {
            buf.next(buf.head)
        } else {
            buf.prev(buf.head)
        };
        buf.move_to(at, select);
        committed
    }

    pub(crate) fn ime_word(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
        right: bool,
        select: bool,
    ) -> bool {
        let committed = Self::commit_ime_composition(buf, marked, compose);
        let at = buf.word_edge(buf.head, right);
        buf.move_to(at, select);
        committed
    }

    pub(crate) fn ime_select_all(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
    ) -> bool {
        let committed = Self::commit_ime_composition(buf, marked, compose);
        buf.move_to(0, false);
        let n = buf.text.len();
        buf.move_to(n, true);
        committed
    }

    pub(crate) fn ime_mouse_click(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
        at: usize,
        click_count: usize,
        shift: bool,
    ) -> (bool, bool) {
        let committed = Self::commit_ime_composition(buf, marked, compose);
        let mut start_dragging = false;
        match click_count {
            2 => {
                let w = buf.word_at(at);
                buf.move_to(w.start, false);
                buf.move_to(w.end, true);
            }
            n if n >= 3 => {
                let line = buf.line_of(at);
                let r = buf.line_range(line);
                buf.move_to(r.start, false);
                buf.move_to(r.end, true);
            }
            _ => {
                buf.move_to(at, shift);
                start_dragging = true;
            }
        }
        (committed, start_dragging)
    }

    #[allow(dead_code)]
    pub(crate) fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    pub(crate) fn cancel_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let cancelled = Self::cancel_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        if cancelled {
            self.changed(window, cx);
        }
        cancelled
    }

    #[allow(dead_code)]
    pub(crate) fn commit_composition_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let committed = Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        if committed {
            self.changed(window, cx);
        }
        committed
    }

    #[allow(dead_code)]
    pub(crate) fn marked_range_for_script(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        let norm = crate::settings::normalize_property_template(&text);
        if self.buf.text == norm {
            return;
        }
        let mut buf = Buffer::new(norm);
        let n = buf.text.len();
        buf.move_to(n, false);
        self.buf = buf;
        self.marked = None;
        self.compose = None;
        self.goal_x = None;
        self.invalidate_painted();
        cx.notify();
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_painted();
        self.goal_x = None;
        match self.kind {
            InputKind::Mark(_) => {
                cx.notify();
                return;
            }
            InputKind::ProposalReason(_) => {
                let clean = single_line(&self.buf.text, REASON_MAX_CHARS);
                if clean != self.buf.text {
                    let head = self.buf.head.min(clean.len());
                    let mut buf = Buffer::new(clean);
                    buf.move_to(head, false);
                    self.buf = buf;
                    self.marked = None;
                    self.compose = None;
                }
                cx.notify();
                return;
            }
            InputKind::Template => {}
        }
        let normalized = crate::settings::normalize_property_template(&self.buf.text);
        if normalized != self.buf.text {
            let mut buf = Buffer::new(normalized.clone());
            let n = buf.text.len();
            buf.move_to(n, false);
            self.buf = buf;
            self.marked = None;
            self.compose = None;
        }
        cx.notify();
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |s, cx| {
                let mut next = crate::settings::current();
                if next.property_template != normalized {
                    next.property_template = normalized;
                    s.apply_settings(next, window, cx);
                }
            });
        });
    }

    fn edit(
        &mut self,
        f: impl FnOnce(&mut Buffer, Instant) -> Option<Splice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.is_some() {
            return;
        }
        if f(&mut self.buf, Instant::now()).is_some() {
            self.changed(window, cx);
        }
    }

    fn go(&mut self, at: usize, select: bool, cx: &mut Context<Self>) {
        Self::ime_move_to(&mut self.buf, &mut self.marked, &mut self.compose, at, select);
        self.goal_x = None;
        cx.notify();
    }

    fn sideways(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        Self::ime_sideways(&mut self.buf, &mut self.marked, &mut self.compose, right, select);
        self.goal_x = None;
        cx.notify();
    }

    fn word(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        Self::ime_word(&mut self.buf, &mut self.marked, &mut self.compose, right, select);
        self.goal_x = None;
        cx.notify();
    }

    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let committed = Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let painted = self.painted.borrow();
        let Some((at, x)) = vertical_target(
            &self.buf,
            self.goal_x,
            &painted,
            self.painted_rev.get(),
            self.rev,
            down,
        ) else {
            if committed {
                cx.notify();
            }
            return;
        };
        drop(painted);
        self.buf.move_to(at, select);
        self.goal_x = Some(x);
        cx.notify();
    }

    fn row_edge(&mut self, end: bool, select: bool, cx: &mut Context<Self>) {
        Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let at = {
            let painted = self.painted.borrow();
            row_edge_offset(&self.buf, &painted, self.painted_rev.get(), self.rev, end)
        };
        self.go(at, select, cx);
    }

    fn index_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let painted = self.painted.borrow();
        painted_index_at(
            &self.buf,
            self.line_h,
            &painted,
            self.painted_rev.get(),
            self.rev,
            pos,
        )
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        let committed = Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        let Some(at) = self.index_at(ev.position) else {
            if committed {
                cx.notify();
            }
            return;
        };
        let (_, start_drag) = Self::ime_mouse_click(
            &mut self.buf,
            &mut self.marked,
            &mut self.compose,
            at,
            ev.click_count,
            ev.modifiers.shift,
        );
        if start_drag {
            self.dragging = true;
        }
        self.goal_x = None;
        cx.notify();
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.dragging || ev.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            return;
        }
        let committed = Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
        if let Some(at) = self.index_at(ev.position).filter(|&at| at != self.buf.head) {
            self.buf.move_to(at, true);
            cx.notify();
        } else if committed {
            cx.notify();
        }
    }

    fn copy(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.buf.has_sel() {
            return;
        }
        crate::editor::copy_text_or_test(&self.buf.text[self.buf.sel()], cx);
        if cut {
            self.edit(|b, now| b.backspace(now), window, cx);
        }
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "shot")]
        let test = crate::editor::read_test_clipboard_text();
        #[cfg(not(feature = "shot"))]
        let test: Option<String> = None;
        let Some(raw) = test.or_else(|| cx.read_from_clipboard().and_then(|i| i.text())) else {
            return;
        };
        self.edit(|b, now| Some(b.insert(&raw, now)), window, cx);
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;
        if key == "escape" && self.marked.is_some() {
            self.cancel_composition(window, cx);
            cx.stop_propagation();
            return;
        }
        if matches!(self.kind, InputKind::Mark(_)) && (key == "escape" || (ctrl && key == "enter")) {
            if self.marked.is_none() {
                let shell = self.shell.clone();
                let save = key == "enter";
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |s, cx| {
                        if save {
                            s.save_ai_mark(window, cx);
                        } else {
                            s.close_ai_marks(true, window, cx);
                        }
                    });
                });
            }
            cx.stop_propagation();
            return;
        }
        if matches!(self.kind, InputKind::ProposalReason(_))
            && (key == "escape" || (key == "enter" && !ctrl && !mods.alt && !mods.shift))
        {
            if self.marked.is_none() {
                let shell = self.shell.clone();
                let save = key == "enter";
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |s, cx| {
                        if save {
                            s.submit_proposal_reason(window, cx);
                        } else {
                            s.cancel_proposal_reason(window, cx);
                        }
                    });
                });
            }
            cx.stop_propagation();
            return;
        }
        if key == "escape" || (ctrl && !mods.alt && !mods.shift && matches!(key, "pageup" | "pagedown")) {
            return;
        }
        if mods.alt {
            return;
        }
        if ctrl {
            let handled = match key {
                "a" => {
                    Self::ime_select_all(&mut self.buf, &mut self.marked, &mut self.compose);
                    self.goal_x = None;
                    cx.notify();
                    true
                }
                "c" => {
                    self.copy(false, window, cx);
                    true
                }
                "x" => {
                    self.copy(true, window, cx);
                    true
                }
                "v" => {
                    self.paste(window, cx);
                    true
                }
                "z" => {
                    if self.marked.is_none() {
                        let moved = if mods.shift {
                            self.buf.redo().is_some()
                        } else {
                            self.buf.undo().is_some()
                        };
                        if moved {
                            self.changed(window, cx);
                        }
                    }
                    true
                }
                "y" => {
                    if self.marked.is_none() && self.buf.redo().is_some() {
                        self.changed(window, cx);
                    }
                    true
                }
                "backspace" => {
                    let at = self.buf.word_edge(self.buf.head, false);
                    self.edit(
                        |b, now| {
                            let r = if b.has_sel() { b.sel() } else { at..b.head };
                            (!r.is_empty()).then(|| b.replace(r, "", Kind::Deleting, now))
                        },
                        window,
                        cx,
                    );
                    true
                }
                "delete" => {
                    let at = self.buf.word_edge(self.buf.head, true);
                    self.edit(
                        |b, now| {
                            let r = if b.has_sel() { b.sel() } else { b.head..at };
                            (!r.is_empty()).then(|| b.replace(r, "", Kind::Deleting, now))
                        },
                        window,
                        cx,
                    );
                    true
                }
                "left" => {
                    self.word(false, mods.shift, cx);
                    true
                }
                "right" => {
                    self.word(true, mods.shift, cx);
                    true
                }
                "home" => {
                    self.go(0, mods.shift, cx);
                    true
                }
                "end" => {
                    let n = self.buf.text.len();
                    self.go(n, mods.shift, cx);
                    true
                }
                _ => false,
            };
            if handled {
                cx.stop_propagation();
            }
            return;
        }
        let handled = match key {
            "backspace" => {
                self.edit(|b, now| b.backspace(now), window, cx);
                true
            }
            "delete" => {
                self.edit(|b, now| b.delete(now), window, cx);
                true
            }
            "enter" => {
                if !matches!(self.kind, InputKind::ProposalReason(_)) {
                    self.edit(|b, now| Some(b.insert("\n", now)), window, cx);
                }
                true
            }
            "left" => {
                self.sideways(false, mods.shift, cx);
                true
            }
            "right" => {
                self.sideways(true, mods.shift, cx);
                true
            }
            "up" => {
                self.vertical(false, mods.shift, cx);
                true
            }
            "down" => {
                self.vertical(true, mods.shift, cx);
                true
            }
            "home" => {
                self.row_edge(false, mods.shift, cx);
                true
            }
            "end" => {
                self.row_edge(true, mods.shift, cx);
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    fn shape(&self, ix: usize, width: Pixels, window: &mut Window) -> Rc<WrappedLine> {
        let p = crate::theme::palette();
        let r = self.buf.line_range(ix);
        let line = &self.buf.text[r.clone()];
        let shown: SharedString = if line.contains(['\t', '\r']) {
            line.replace(['\t', '\r'], " ").into()
        } else {
            line.to_string().into()
        };
        let marked = self
            .marked
            .clone()
            .map(|m| m.start.max(r.start) - r.start..m.end.min(r.end).saturating_sub(r.start))
            .filter(|m| m.start < m.end);
        let run = |len: usize, under: bool| TextRun {
            len,
            font: self.font.clone(),
            color: p.ink,
            background_color: None,
            underline: under.then(|| UnderlineStyle {
                thickness: px(1.0),
                color: Some(p.ink),
                wavy: false,
            }),
            strikethrough: None,
        };
        let runs = match marked {
            Some(m) => [(0, m.start, false), (m.start, m.end, true), (m.end, line.len(), false)]
                .into_iter()
                .filter(|(a, b, _)| b > a)
                .map(|(a, b, u)| run(b - a, u))
                .collect(),
            None => vec![run(line.len(), false)],
        };
        let shaped = window
            .text_system()
            .shape_text(shown, self.size, &runs, Some(width), None)
            .ok()
            .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)))
            .unwrap_or_default();
        Rc::new(shaped)
    }

    fn ime_line(&self) -> Range<usize> {
        let at = self.marked.as_ref().map(|m| m.start).unwrap_or(self.buf.head);
        self.buf.line_range(self.buf.line_of(at))
    }

    fn abs(&self, r16: &Range<usize>) -> Range<usize> {
        let l = self.ime_line();
        let s = &self.buf.text[l.clone()];
        l.start + from16(s, r16.start)..l.start + from16(s, r16.end)
    }

    fn rel16(&self, r: &Range<usize>) -> Range<usize> {
        let l = self.ime_line();
        let s = &self.buf.text[l.clone()];
        to16(s, r.start.clamp(l.start, l.end) - l.start)..to16(s, r.end.clamp(l.start, l.end) - l.start)
    }

    fn compose_into(&mut self, r: Range<usize>, s: &str) {
        if self.compose.is_none() {
            self.compose = Some((r.start, self.buf.text[r.clone()].to_string(), (self.buf.anchor, self.buf.head)));
        }
        self.buf.replace_raw(r, s);
    }

    fn commit_composition(&mut self) {
        Self::commit_ime_composition(&mut self.buf, &mut self.marked, &mut self.compose);
    }
}

impl EntityInputHandler for TemplateInput {
    fn text_for_range(
        &mut self,
        r16: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.abs(&r16);
        actual.replace(self.rel16(&r));
        Some(self.buf.text[r].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let l = self.ime_line();
        let sel = self.buf.sel();
        let r = if sel.start >= l.start && sel.end <= l.end {
            sel
        } else {
            self.buf.head..self.buf.head
        };
        Some(UTF16Selection {
            range: self.rel16(&r),
            reversed: self.buf.anchor > self.buf.head,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.rel16(m))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition();
        self.changed(window, cx);
    }

    fn replace_text_in_range(
        &mut self,
        r16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        if self.compose.is_some() {
            let text = self.buf.normalize(text);
            self.compose_into(r.clone(), &text);
            self.marked = Some(r.start..r.start + text.len());
            self.commit_composition();
            self.changed(window, cx);
            return;
        }
        self.marked = None;
        if r == self.buf.sel() {
            self.edit(|b, now| Some(b.insert(text, now)), window, cx);
        } else {
            self.edit(
                |b, now| {
                    let t = b.normalize(text);
                    Some(b.replace(r, &t, Kind::Typing, now))
                },
                window,
                cx,
            );
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        r16: Option<Range<usize>>,
        text: &str,
        new_sel: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        let text = text.replace(['\r', '\n'], " ");
        self.compose_into(r.clone(), &text);
        self.marked = (!text.is_empty()).then(|| r.start..r.start + text.len());
        if let Some(ns) = new_sel {
            self.buf.anchor = r.start + from16(&text, ns.start);
            self.buf.head = r.start + from16(&text, ns.end);
        }
        if text.is_empty() {
            self.commit_composition();
        }
        self.changed(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        r16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if crate::editor::is_preview_paint_stale(false, self.painted_rev.get(), self.rev) {
            return None;
        }
        let r = self.abs(&r16);
        let line = self.buf.line_of(r.start);
        let (b, w) = self.painted.borrow().get(line).cloned().flatten()?;
        let p = w.position_for_index(r.start - self.buf.starts[line], self.line_h)?;
        Some(Bounds {
            origin: b.origin + p,
            size: size(px(2.0), self.line_h),
        })
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let at = self.index_at(p)?;
        let l = self.ime_line();
        (at >= l.start && at <= l.end).then(|| to16(&self.buf.text[l.clone()], at - l.start))
    }
}

impl Render for TemplateInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::palette();
        let focused = self.focus.is_focused(window);
        let this = cx.entity();
        let post = this.clone();
        let lines = self.buf.lines();
        let single = matches!(self.kind, InputKind::ProposalReason(_));
        let hint: Option<SharedString> = match self.kind {
            InputKind::Template => None,
            InputKind::Mark(h) if self.buf.text.is_empty() => Some(SharedString::from(
                crate::keys::adapt_shortcuts_in_text(h).into_owned(),
            )),
            InputKind::ProposalReason(h) if self.buf.text.is_empty() => Some(SharedString::from(h)),
            _ => None,
        };
        let el_id = match self.kind {
            InputKind::Template => "property-template-editor",
            InputKind::Mark(_) => "ai-mark-request",
            InputKind::ProposalReason(_) => "proposal-reason-input",
        };
        {
            let mut painted = self.painted.borrow_mut();
            painted.clear();
            painted.resize(lines, None);
        }
        self.painted_rev.set(self.rev);
        let box_div = div()
            .id(el_id)
            .track_focus(&self.focus)
            .w_full()
            .min_h(px(if single { 32.0 } else { 80.0 }))
            .max_h(px(if single { 32.0 } else { 160.0 }))
            .when(!single, |d| d.overflow_y_scroll())
            .when(single, |d| d.overflow_hidden())
            .px(px(crate::shell_style::space::S2))
            .py(px(if single { crate::shell_style::space::S1 } else { crate::shell_style::space::S2 }))
            .rounded(px(crate::shell_style::radius::SM))
            .border_1()
            .border_color(if focused { p.accent } else { p.line })
            .bg(p.bg)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, w, cx| v.mouse_down(ev, w, cx)))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| v.mouse_move(ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, _| v.dragging = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _, _, _| v.dragging = false))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| v.on_key_down(ev, w, cx)))
            .child(
                div()
                    .relative()
                    .w_full()
                    .min_h(px(if single { 20.0 } else { 64.0 }))
                    .flex()
                    .flex_col()
                    .children((0..lines).map(|ix| TemplateLine {
                        input: this.clone(),
                        ix,
                        cell: Rc::new(RefCell::new(None)),
                    }))
                    .children(hint.map(|hint| div().absolute().top_0().left_0()
                        .text_size(self.size).line_height(self.line_h).text_color(p.muted).child(hint)))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let focus = post.read(cx).focus.clone();
                                if focus.is_focused(window) {
                                    window.handle_input(&focus, ElementInputHandler::new(bounds, post.clone()), cx);
                                }
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            );
        let inner = if single {
            box_div.into_any_element()
        } else {
            crate::smooth_scroll::smooth_div(format!("{el_id}-smooth"), box_div).into_any_element()
        };
        inner
    }
}

struct TemplateLine {
    input: Entity<TemplateInput>,
    ix: usize,
    cell: Rc<RefCell<Option<Rc<WrappedLine>>>>,
}

impl Element for TemplateLine {
    type RequestLayoutState = ();
    type PrepaintState = Option<Rc<WrappedLine>>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (input, ix, cell) = (self.input.clone(), self.ix, self.cell.clone());
        let id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(crate::shell_style::layout::SETTINGS_CONTROL_W),
            });
            let v = input.read(cx);
            let w = v.shape(ix, width, window);
            let rows = w.wrap_boundaries().len() + 1;
            let h = v.line_h * rows as f32;
            *cell.borrow_mut() = Some(w);
            size(width, h)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Rc<WrappedLine>> {
        let cached = self.cell.borrow().clone();
        Some(match cached {
            Some(w) if w.wrap_width.is_none_or(|ww| ww == bounds.size.width) => w,
            _ => self.input.read(cx).shape(self.ix, bounds.size.width, window),
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Option<Rc<WrappedLine>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(w) = state.clone() else { return };
        let p = crate::theme::palette();
        let (r, sel, head, caret_here, line_h, size_px, painted, painted_rev, rev) = {
            let v = self.input.read(cx);
            if self.ix >= v.buf.lines() {
                return;
            }
            let head = v.buf.head;
            (
                v.buf.line_range(self.ix),
                v.buf.sel(),
                head,
                v.focus.is_focused(window) && v.buf.line_of(head) == self.ix,
                v.line_h,
                v.size,
                v.painted.clone(),
                v.painted_rev.clone(),
                v.rev,
            )
        };
        let rows = SourceView::rows(&w);
        if sel.start < sel.end && sel.start <= r.end && sel.end >= r.start {
            let a = sel.start.max(r.start) - r.start;
            let b = sel.end.min(r.end) - r.start;
            let runs_on = sel.end > r.end;
            for row in 0..rows.len() - 1 {
                let (rs, re) = (rows[row], rows[row + 1]);
                let last_row = row + 2 == rows.len();
                if b < rs || a > re || (a == re && !last_row) {
                    continue;
                }
                let x0 = SourceView::x_in_row(&w, &rows, row, a.max(rs));
                let x1 = if last_row && runs_on {
                    bounds.size.width
                } else {
                    SourceView::x_in_row(&w, &rows, row, b.min(re))
                };
                if x1 > x0 {
                    let top = bounds.top() + line_h * row as f32;
                    window.paint_quad(fill(
                        Bounds {
                            origin: point(bounds.left() + x0, top),
                            size: size(x1 - x0, line_h),
                        },
                        p.selection,
                    ));
                }
            }
        }
        let _ = w.paint(bounds.origin, line_h, TextAlign::Left, None, window, cx);
        if caret_here {
            let rel = head - r.start;
            let row = SourceView::row_of(&rows, rel);
            let x = SourceView::x_in_row(&w, &rows, row, rel);
            let caret_h = (size_px * 1.2).min(line_h);
            let y = bounds.top() + line_h * row as f32 + (line_h - caret_h) / 2.0;
            window.paint_quad(fill(
                Bounds {
                    origin: point(bounds.left() + x, y),
                    size: size(px(1.0), caret_h),
                },
                p.accent,
            ));
        }
        if painted_rev.get() == rev {
            if let Some(slot) = painted.borrow_mut().get_mut(self.ix) {
                *slot = Some((bounds, w));
            }
        }
    }
}

fn painted_layout(
    painted: &[Option<(Bounds<Pixels>, Rc<WrappedLine>)>],
    painted_rev: u64,
    rev: u64,
    line: usize,
) -> Option<Rc<WrappedLine>> {
    if crate::editor::is_preview_paint_stale(false, painted_rev, rev) {
        return None;
    }
    painted.get(line).cloned().flatten().map(|(_, w)| w)
}

fn painted_index_at(
    buf: &Buffer,
    line_h: Pixels,
    painted: &[Option<(Bounds<Pixels>, Rc<WrappedLine>)>],
    painted_rev: u64,
    rev: u64,
    pos: Point<Pixels>,
) -> Option<usize> {
    if crate::editor::is_preview_paint_stale(false, painted_rev, rev) {
        return None;
    }
    let (ix, bounds, w) = painted
        .iter()
        .enumerate()
        .filter_map(|(ix, p)| p.as_ref().map(|(b, w)| (ix, *b, w.clone())))
        .min_by(|(_, a, _), (_, b, _)| {
            let d = |r: &Bounds<Pixels>| {
                if pos.y < r.top() {
                    r.top() - pos.y
                } else if pos.y > r.bottom() {
                    pos.y - r.bottom()
                } else {
                    px(0.0)
                }
            };
            d(a).partial_cmp(&d(b)).unwrap_or(std::cmp::Ordering::Equal)
        })?;
    let local = point(
        (pos.x - bounds.left()).max(px(0.0)),
        (pos.y - bounds.top()).clamp(px(0.0), (bounds.size.height - px(1.0)).max(px(0.0))),
    );
    let rows = SourceView::rows(&w);
    let row = ((local.y / line_h) as usize).min(rows.len() - 2);
    let i = SourceView::index_in_row(&w, &rows, row, local.x);
    crate::source::resolve_painted_source_index(
        painted_rev,
        rev,
        ix,
        &buf.starts,
        |l| buf.line_range(l).len(),
        i,
    )
}

fn vertical_target(
    buf: &Buffer,
    goal_x: Option<Pixels>,
    painted: &[Option<(Bounds<Pixels>, Rc<WrappedLine>)>],
    painted_rev: u64,
    rev: u64,
    down: bool,
) -> Option<(usize, Pixels)> {
    let line = buf.line_of(buf.head);
    let rel = buf.head - buf.starts[line];
    let w = painted_layout(painted, painted_rev, rev, line)?;
    let rows = SourceView::rows(&w);
    let row = SourceView::row_of(&rows, rel);
    let x = goal_x.unwrap_or_else(|| SourceView::x_in_row(&w, &rows, row, rel));
    let target = if down {
        if row + 2 < rows.len() {
            Some((line, row + 1))
        } else if line + 1 < buf.lines() {
            Some((line + 1, 0))
        } else {
            None
        }
    } else if row > 0 {
        Some((line, row - 1))
    } else if line > 0 {
        Some((
            line - 1,
            painted_layout(painted, painted_rev, rev, line - 1)
                .map(|w| SourceView::rows(&w).len() - 2)
                .unwrap_or(0),
        ))
    } else {
        None
    };
    let at = match target {
        Some((l, r)) => {
            let s = buf.starts[l];
            match painted_layout(painted, painted_rev, rev, l) {
                Some(w) => s + SourceView::index_in_row(&w, &SourceView::rows(&w), r, x),
                None => s,
            }
        }
        None if down => buf.text.len(),
        None => 0,
    };
    Some((at, x))
}

fn row_edge_offset(
    buf: &Buffer,
    painted: &[Option<(Bounds<Pixels>, Rc<WrappedLine>)>],
    painted_rev: u64,
    rev: u64,
    end: bool,
) -> usize {
    let line = buf.line_of(buf.head);
    let r = buf.line_range(line);
    let rel = buf.head - r.start;
    match painted_layout(painted, painted_rev, rev, line) {
        Some(w) => {
            let rows = SourceView::rows(&w);
            let row = SourceView::row_of(&rows, rel);
            if end {
                r.start + SourceView::row_end(&w, &rows, row)
            } else {
                r.start + rows[row]
            }
        }
        None if end => r.end,
        None => r.start,
    }
}

#[cfg(test)]
mod tests {
    use super::{TemplateInput, painted_index_at, row_edge_offset, vertical_target};
    use crate::sourcebuf::Buffer;
    use gpui::{Bounds, WrappedLine, point, px, size};
    use std::ops::Range;
    use std::rc::Rc;

    fn begin_compose(
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        compose: &mut Option<(usize, String, (usize, usize))>,
        text: &str,
    ) {
        let r = buf.sel();
        if compose.is_none() {
            *compose = Some((r.start, buf.text[r.clone()].to_string(), (buf.anchor, buf.head)));
        }
        buf.replace_raw(r.clone(), text);
        *marked = (!text.is_empty()).then(|| r.start..r.start + text.len());
    }

    #[test]
    fn ime_cancel_restores_replaced_text_and_caret() {
        let mut buf = Buffer::new("hello world".into());
        buf.move_to(6, false);
        buf.move_to(11, true);
        let mut marked = None;
        let mut compose = None;
        begin_compose(&mut buf, &mut marked, &mut compose, "nihao");
        assert_eq!(buf.text, "hello nihao");
        assert_eq!(marked, Some(6..11));

        assert!(TemplateInput::cancel_ime_composition(&mut buf, &mut marked, &mut compose));
        assert_eq!(buf.text, "hello world");
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!((buf.anchor, buf.head), (6, 11));
        assert!(!TemplateInput::cancel_ime_composition(&mut buf, &mut marked, &mut compose));
    }

    #[test]
    fn ime_arrows_mouse_and_select_all_commit_before_moving_caret() {
        let mut buf = Buffer::new("ab".into());
        buf.move_to(2, false);
        let mut marked = None;
        let mut compose = None;
        begin_compose(&mut buf, &mut marked, &mut compose, "nihao");
        assert!(TemplateInput::ime_sideways(&mut buf, &mut marked, &mut compose, false, false));
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!(buf.text, "abnihao");
        assert_eq!(buf.head, 6);
        assert!(!buf.has_sel());

        // Committed composition is undoable.
        assert!(buf.undo().is_some());
        assert_eq!(buf.text, "ab");

        // Mouse click during composition commits and moves caret cleanly.
        buf.move_to(2, false);
        begin_compose(&mut buf, &mut marked, &mut compose, "xyz");
        let (committed, drag) = TemplateInput::ime_mouse_click(&mut buf, &mut marked, &mut compose, 1, 1, false);
        assert!(committed);
        assert!(drag);
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!(buf.text, "abxyz");
        assert_eq!(buf.head, 1);

        // Word/move_to/select_all during composition commit without stale marked range.
        begin_compose(&mut buf, &mut marked, &mut compose, "Q");
        assert!(TemplateInput::ime_word(&mut buf, &mut marked, &mut compose, true, false));
        assert_eq!(marked, None);
        assert_eq!(buf.head, buf.text.len());

        begin_compose(&mut buf, &mut marked, &mut compose, "Z");
        assert!(TemplateInput::ime_select_all(&mut buf, &mut marked, &mut compose));
        assert_eq!(marked, None);
        assert!(compose.is_none());
        assert_eq!(buf.sel(), 0..buf.text.len());

        buf.move_to(0, false);
        begin_compose(&mut buf, &mut marked, &mut compose, "P");
        assert!(TemplateInput::ime_move_to(&mut buf, &mut marked, &mut compose, 2, false));
        assert_eq!(marked, None);
        assert_eq!(buf.head, 2);
    }

    #[test]
    fn stale_painted_rows_after_shortening_do_not_panic() {
        let mut buf = Buffer::new("line0\nline1\nline2\nline3".into());
        let line_h = px(20.0);
        let painted: Vec<Option<(Bounds<gpui::Pixels>, Rc<WrappedLine>)>> = (0..4)
            .map(|i| {
                Some((
                    Bounds::new(point(px(0.0), px(i as f32 * 20.0)), size(px(120.0), line_h)),
                    Rc::new(WrappedLine::default()),
                ))
            })
            .collect();
        // Fresh paint hits row 3 ("line3" starts at byte 18).
        assert_eq!(
            painted_index_at(&buf, line_h, &painted, 0, 0, point(px(4.0), px(70.0))),
            Some(18)
        );

        // Shorten buffer to 1 line and advance rev before next paint.
        buf = Buffer::new("short".into());
        buf.move_to(2, false);
        assert_eq!(
            painted_index_at(&buf, line_h, &painted, 0, 1, point(px(4.0), px(70.0))),
            None
        );
        assert_eq!(
            painted_index_at(&buf, line_h, &painted, 0, 1, point(px(4.0), px(10.0))),
            None
        );
        assert_eq!(vertical_target(&buf, None, &painted, 0, 1, true), None);
        assert_eq!(row_edge_offset(&buf, &painted, 0, 1, false), 0);
        assert_eq!(row_edge_offset(&buf, &painted, 0, 1, true), 5);

        // After repainting the 1-line buffer at rev 1, hit-testing succeeds.
        let repainted = vec![Some((
            Bounds::new(point(px(0.0), px(0.0)), size(px(120.0), line_h)),
            Rc::new(WrappedLine::default()),
        ))];
        assert_eq!(
            painted_index_at(&buf, line_h, &repainted, 1, 1, point(px(4.0), px(10.0))),
            Some(0)
        );
    }
}
