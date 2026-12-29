//! Source mode's editor: the note's Markdown as its file holds it, in the
//! code font, as Electron's source pane shows it (CodeMirror with
//! `basicSetup`, `markdown()` and `editingHighlight`; `src/style.css`
//! `.cm-*` and `src/editing.css`): line numbers on `--panel`, the text on
//! `--bg` at 0.87 of the note size with line height 1.7, the caret's line
//! washed with the accent, Markdown marks in the comment colour. What is
//! typed is saved exactly (`sourcebuf.rs`); the input method goes through
//! GPUI's input handler on the caret's line, as in the editor.

#[path = "wrapgeom.rs"]
pub(crate) mod wrapgeom;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, FontStyle, FontWeight, GlobalElementId, Hsla, InspectorElementId, LayoutId, ListAlignment, ListOffset, ListState, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, Rgba, SharedString, StrikethroughStyle, Style, Task, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, WeakEntity, Window, WrappedLine, canvas, div, fill, list, point, px, relative, size,
};

use crate::editor::{
    Backspace, Copy, Cut, Delete, DeleteWordLeft, DeleteWordRight, DocEnd, DocStart, Down, EditLink, Editor, End, Enter, Home, Left, PageDown, PageUp,
    Paste, Redo, Right, Save, SelectAll, SelectDocEnd, SelectDocStart, SelectDown, SelectEnd, SelectHome, SelectLeft, SelectRight, SelectUp, SelectWordLeft,
    SelectWordRight, ShiftEnter, ShiftTab, Tab, ToggleBold, ToggleItalic, Undo, Up, WordLeft, WordRight,
};
use crate::editor::hitmap::HitMap;
use crate::modes::SourceUndo;
use crate::sourceedit::Format;

gpui::actions!(source, [FormatCode, IndentLines, OutdentLines, SelectPageUp, SelectPageDown, SourceSave]);

/// The last number [`next_find_reveal`] gave out.
static FIND_REVEAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "shot")]
static SOURCE_SHAPE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "shot")]
pub(crate) fn source_shape_count() -> u64 {
    SOURCE_SHAPE_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "shot")]
static SOURCE_RENDER_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "shot")]
pub(crate) fn source_render_count() -> u64 {
    SOURCE_RENDER_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// A number above all earlier ones, for a note's find bar that moves to a
/// match: that note's source view brings the match into sight.
pub(crate) fn next_find_reveal() -> u64 {
    FIND_REVEAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Ctrl+E (inline code), Ctrl+]/Ctrl+[ (indent/outdent), and Shift+PageUp/PageDown
/// in Source mode, matching Electron's CodeMirror setup (`src/app.js`).
pub fn bind_keys(cx: &mut App) {
    let c = Some("SourceView");
    crate::keys::bind_keys(cx, [
        gpui::KeyBinding::new("ctrl-e", FormatCode, c),
        gpui::KeyBinding::new("ctrl-]", IndentLines, c),
        gpui::KeyBinding::new("ctrl-[", OutdentLines, c),
        gpui::KeyBinding::new("shift-pageup", SelectPageUp, c),
        gpui::KeyBinding::new("shift-pagedown", SelectPageDown, c),
        gpui::KeyBinding::new("ctrl-s", SourceSave, c),
    ]);
}
use crate::sourcebuf::{Buffer, Splice, clamp_char_boundary, clamp_range};
use crate::textblock::TextStyle;

/// `.cm-editor { font-size: calc(var(--note-size) * 0.87) }`.
const SIZE_SCALE: f32 = 0.87;
/// `.cm-scroller { line-height: 1.7 }`.
const LINE_SCALE: f32 = 1.7;
/// `.cm-content { padding: 24px 14px 60px }`.
const PAD_BOTTOM: f32 = 60.0;
const PAD_X: f32 = 14.0;
/// `.cm-line { padding: 0 2px 0 6px }`.
const LINE_PAD_L: f32 = 6.0;
const LINE_PAD_R: f32 = 2.0;
/// `.cm-gutterElement` in the line numbers: `padding: 0 3px 0 5px`,
/// `min-width: 20px`; the gutter's `1px` right border.
const GUTTER_PAD_L: f32 = 5.0;
const GUTTER_PAD_R: f32 = 3.0;
const GUTTER_MIN: f32 = 20.0;
/// `.cm-cursor`: `border-left: 1.2px`, about the text's height.
const CARET_W: f32 = 1.2;
const CARET_EM: f32 = 1.2;
/// `.cm-activeLine`: the accent at 7 %; `.cm-selectionBackground`: 25 %.
const ACTIVE_ALPHA: f32 = 0.07;
const SELECTION_ALPHA: f32 = 0.25;
/// The view keeps the caret this far from its edges.
const MARGIN_LINES: f32 = 1.0;
/// After typing stops, the editor's tree follows the text (outline, export).
const SYNC_MS: u64 = 300;
pub(crate) const SYNC_DELAY: Duration = Duration::from_millis(SYNC_MS);
const MAX_SHAPED: usize = 2000;

/// `src/editing.css` `--editor-*`, light and dark.
const LIGHT: [u32; 3] = [0x68716e, 0x246d5d, 0x6e601e];
const DARK: [u32; 3] = [0x8fae7e, 0x9cdcfe, 0xdcdcaa];

fn hex(c: u32) -> Hsla {
    Rgba { r: ((c >> 16) & 0xff) as f32 / 255.0, g: ((c >> 8) & 0xff) as f32 / 255.0, b: (c & 0xff) as f32 / 255.0, a: 1.0 }.into()
}

#[derive(Clone)]
struct Look {
    style: TextStyle,
    size: Pixels,
    line_h: Pixels,
    ink: Hsla,
    muted: Hsla,
    comment: Hsla,
    link: Hsla,
    label: Hsla,
    paper: Hsla,
    active: Hsla,
    selection: Hsla,
    dark: bool,
}

fn look(style: &TextStyle) -> Look {
    let p = crate::theme::palette();
    let dark = crate::theme::current().is_dark();
    let c = if dark { DARK } else { LIGHT };
    let size = style.size * SIZE_SCALE;
    Look {
        style: style.clone(),
        size,
        line_h: size * LINE_SCALE,
        ink: p.ink,
        muted: p.muted,
        comment: hex(c[0]),
        link: hex(c[1]),
        label: hex(c[1]),
        paper: p.bg,
        active: p.accent.opacity(ACTIVE_ALPHA),
        selection: p.accent.opacity(SELECTION_ALPHA),
        dark,
    }
}

// --- Markdown colouring (`editingHighlight` over `markdown()`) -------------

/// Where a line sits: plain Markdown or inside a fenced code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Text,
    Fence,
    Code,
}

/// Fenced code blocks, line by line (an open fence runs to the end).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FenceOpen {
    ch: u8,
    len: u16,
}

impl FenceOpen {
    const NONE: Self = Self { ch: 0, len: 0 };

    fn is_open(self) -> bool {
        self.ch != 0
    }
}

fn step_fence(line: &str, open: FenceOpen) -> (LineKind, FenceOpen) {
    let lead = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[lead..];
    let fence = (lead <= 3)
        .then(|| rest.bytes().next().filter(|c| *c == b'`' || *c == b'~'))
        .flatten()
        .map(|c| (c, rest.bytes().take_while(|b| *b == c).count()))
        .filter(|(_, n)| *n >= 3);
    match (open.is_open(), fence) {
        (false, Some((c, n))) if !(c == b'`' && rest[n..].contains('`')) => {
            (LineKind::Fence, FenceOpen { ch: c, len: n.min(u16::MAX as usize) as u16 })
        }
        (true, Some((c2, n2)))
            if open.ch == c2 && n2 >= open.len as usize && rest[n2..].trim().is_empty() =>
        {
            (LineKind::Fence, FenceOpen::NONE)
        }
        (true, _) => (LineKind::Code, open),
        _ => (LineKind::Text, FenceOpen::NONE),
    }
}

#[cfg(test)]
pub fn line_kinds(buf: &Buffer) -> Vec<LineKind> {
    let mut out = Vec::with_capacity(buf.lines());
    let mut open = FenceOpen::NONE;
    for i in 0..buf.lines() {
        let (kind, next) = step_fence(buf.line(i), open);
        open = next;
        out.push(kind);
    }
    out
}

pub(crate) fn update_kinds_for_splice(
    buf: &Buffer,
    kinds: &mut Vec<LineKind>,
    fence_after: &mut Vec<FenceOpen>,
    range: Range<usize>,
    count: usize,
) -> Option<Range<usize>> {
    if kinds.is_empty() || kinds.len() != fence_after.len() {
        return None;
    }
    let expected_new = kinds.len().saturating_sub(range.len()) + count;
    if expected_new != buf.lines() || range.end > kinds.len() {
        kinds.clear();
        fence_after.clear();
        return None;
    }
    let mut open = if range.start == 0 {
        FenceOpen::NONE
    } else {
        fence_after[range.start - 1]
    };
    let prev_exit = if range.end > 0 {
        fence_after[range.end - 1]
    } else {
        FenceOpen::NONE
    };
    if range.len() == count {
        for i in range.start..range.start + count {
            let (k, next) = step_fence(buf.line(i), open);
            kinds[i] = k;
            fence_after[i] = next;
            open = next;
        }
    } else {
        let mut new_kinds = Vec::with_capacity(count);
        let mut new_after = Vec::with_capacity(count);
        for i in range.start..range.start + count {
            let (k, next) = step_fence(buf.line(i), open);
            new_kinds.push(k);
            new_after.push(next);
            open = next;
        }
        kinds.splice(range.clone(), new_kinds);
        fence_after.splice(range.clone(), new_after);
    }
    if open == prev_exit {
        return None;
    }
    let mut i = range.start + count;
    while i < buf.lines() {
        let (k, next) = step_fence(buf.line(i), open);
        let unchanged = kinds[i] == k && fence_after[i] == next;
        kinds[i] = k;
        fence_after[i] = next;
        open = next;
        if unchanged {
            break;
        }
        i += 1;
    }
    Some(range.start..i)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attr {
    /// 0 plain, 1 comment (marks), 2 link, 3 label.
    pub tone: u8,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

/// The colouring of one line, per byte.
pub fn attrs(line: &str, kind: LineKind) -> Vec<Attr> {
    let b = line.as_bytes();
    let mut a = vec![Attr::default(); b.len()];
    let set = |a: &mut Vec<Attr>, r: Range<usize>, f: &dyn Fn(&mut Attr)| {
        for x in &mut a[r.start.min(b.len())..r.end.min(b.len())] {
            f(x);
        }
    };
    match kind {
        LineKind::Code => return a,
        LineKind::Fence => {
            let lead = line.len() - line.trim_start().len();
            let c = b.get(lead).copied().unwrap_or(b'`');
            let n = b[lead..].iter().take_while(|x| **x == c).count();
            set(&mut a, lead..lead + n, &|x| x.tone = 1);
            let info = line[lead + n..].trim();
            if !info.is_empty() {
                let s = line.len() - line[lead + n..].trim_start().len();
                set(&mut a, s..s + info.len(), &|x| x.tone = 3);
            }
            return a;
        }
        LineKind::Text => {}
    }
    let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
    let mut i = lead;
    // Block marks: quotes, then a heading or a list item.
    while b.get(i) == Some(&b'>') {
        set(&mut a, i..i + 1, &|x| x.tone = 1);
        i += 1;
        while b.get(i) == Some(&b' ') {
            i += 1;
        }
    }
    let hashes = b[i..].iter().take_while(|c| **c == b'#').count();
    if (1..=6).contains(&hashes) && matches!(b.get(i + hashes), None | Some(b' ') | Some(b'\t')) {
        set(&mut a, i..b.len(), &|x| x.bold = true);
        set(&mut a, i..i + hashes, &|x| x.tone = 1);
        i += hashes;
    } else {
        let bullet = matches!(b.get(i), Some(b'-' | b'*' | b'+')) && matches!(b.get(i + 1), None | Some(b' ') | Some(b'\t'));
        let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        let ordered = (1..=9).contains(&digits) && matches!(b.get(i + digits), Some(b'.' | b')')) && matches!(b.get(i + digits + 1), None | Some(b' ') | Some(b'\t'));
        let rule = {
            let mut kind_byte = 0u8;
            let mut count = 0usize;
            let mut ok = true;
            for &c in &b[lead..] {
                if c == b' ' {
                    continue;
                }
                if matches!(c, b'-' | b'*' | b'_') && (kind_byte == 0 || c == kind_byte) {
                    kind_byte = c;
                    count += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            ok && count >= 3
        };
        if rule {
            return a;
        }
        if bullet {
            set(&mut a, i..i + 1, &|x| x.tone = 1);
            i += 1;
        } else if ordered {
            set(&mut a, i..i + digits + 1, &|x| x.tone = 1);
            i += digits + 1;
        }
    }
    inline_attrs(line, i, &mut a);
    a
}

const INLINE_LOOKAHEAD: usize = 512;

fn inline_attrs(line: &str, from: usize, a: &mut [Attr]) {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = from;
    while i < n {
        match b[i] {
            b'\\' if i + 1 < n && b[i + 1].is_ascii_punctuation() => {
                a[i].tone = 1;
                i += 2;
            }
            b'`' => {
                let run = b[i..].iter().take_while(|c| **c == b'`').count();
                let lim = (i + run + INLINE_LOOKAHEAD).min(n);
                let close = (i + run..lim).find(|&k| b[k..].starts_with(&b[i..i + run]) && b.get(k + run) != Some(&b'`') && (k == 0 || b[k - 1] != b'`'));
                match close {
                    Some(k) => {
                        for x in &mut a[i..i + run] {
                            x.tone = 1;
                        }
                        for x in &mut a[k..k + run] {
                            x.tone = 1;
                        }
                        i = k + run;
                    }
                    None => i += run,
                }
            }
            b'<' if line[i..].starts_with("<!--") => {
                let end = line[i..].find("-->").map(|k| i + k + 3).unwrap_or(n);
                for x in &mut a[i..end] {
                    x.tone = 1;
                }
                i = end;
            }
            b'<' => {
                // An autolink.
                let lim = clamp_char_boundary(line, i + INLINE_LOOKAHEAD);
                let end = line[i..lim].find('>').map(|k| i + k);
                match end {
                    Some(e) if line[i + 1..e].contains("://") && !line[i + 1..e].contains(' ') => {
                        a[i].tone = 1;
                        a[e].tone = 1;
                        for x in &mut a[i + 1..e] {
                            x.tone = 2;
                            x.underline = true;
                        }
                        i = e + 1;
                    }
                    _ => i += 1,
                }
            }
            b'!' | b'[' => {
                let open = if b[i] == b'!' { i + 1 } else { i };
                if b.get(open) != Some(&b'[') {
                    i += 1;
                    continue;
                }
                let lim1 = clamp_char_boundary(line, open + INLINE_LOOKAHEAD);
                let Some(close) = line[open..lim1].find("](").map(|k| open + k) else {
                    i += 1;
                    continue;
                };
                let lim2 = clamp_char_boundary(line, close + 2 + INLINE_LOOKAHEAD);
                let Some(end) = line[close + 2..lim2].find(')').map(|k| close + 2 + k) else {
                    i += 1;
                    continue;
                };
                for x in &mut a[i..open + 1] {
                    x.tone = 1;
                }
                for x in &mut a[open + 1..close] {
                    x.tone = 2;
                    x.underline = true;
                }
                for x in &mut a[close..close + 2] {
                    x.tone = 1;
                }
                for x in &mut a[close + 2..end] {
                    x.tone = 2;
                    x.underline = true;
                }
                a[end].tone = 1;
                i = end + 1;
            }
            c @ (b'*' | b'_' | b'~') => {
                let run = b[i..].iter().take_while(|x| **x == c).count();
                let want = if c == b'~' { 2 } else { run.min(2) };
                if run > 3 || (c == b'~' && run != 2) || i + run >= n || b[i + run] == b' ' {
                    i += run;
                    continue;
                }
                let pat = &b[i..i + want];
                let lim = (i + run + INLINE_LOOKAHEAD).min(n.saturating_sub(want));
                let close = (i + run + 1..=lim).find(|&k| &b[k..k + want] == pat && b[k - 1] != b' ');
                match close {
                    Some(k) => {
                        for x in &mut a[i..i + want] {
                            x.tone = 1;
                        }
                        for x in &mut a[k..k + want] {
                            x.tone = 1;
                        }
                        for x in &mut a[i + want..k] {
                            match (c, want) {
                                (b'~', _) => x.strike = true,
                                (_, 2) => x.bold = true,
                                _ => x.italic = true,
                            }
                        }
                        i += want;
                    }
                    None => i += run,
                }
            }
            _ => i += 1,
        }
    }
}

// --- The view -------------------------------------------------------------

pub(crate) struct SourceCompositionEdit {
    pub(crate) kind: crate::sourcebuf::Kind,
    pub(crate) at: usize,
    pub(crate) old_len: usize,
    pub(crate) new_len: usize,
    pub(crate) before_sel: (usize, usize),
    pub(crate) before_text: String,
}

pub struct SourceView {
    editor: WeakEntity<Editor>,
    read_only: bool,
    plain_text: bool,
    pub focus: FocusHandle,
    pub buf: Buffer,
    /// The text, for the editor to read without this view (saving, tabs).
    shared: Rc<RefCell<String>>,
    pub marked: Option<Range<usize>>,
    /// A composition under way: where it started, what it replaced, the
    /// selection before it.
    compose: Option<(usize, String, (usize, usize))>,
    #[cfg(windows)]
    native_preedit: Option<crate::win_ime::Composition>,
    goal_x: Option<Pixels>,
    pub list: ListState,
    top_inset: Pixels,
    toolbar_cover: Pixels,
    style: TextStyle,
    kinds: Vec<LineKind>,
    fence_after: Vec<FenceOpen>,
    pub(crate) rev: u64,
    shaped: RefCell<HashMap<usize, (u64, Rc<WrappedLine>)>>,
    /// Each line painted in the last frame (at `rev`): its text box and layout.
    pub(crate) painted: HitMap<HashMap<usize, (Bounds<Pixels>, Rc<WrappedLine>)>>,
    wrap_w: Rc<Cell<Pixels>>,
    dragging: bool,
    /// The last move, applied before the next frame or key.
    pending_drag: Option<(u64, Point<Pixels>, gpui::Subscription)>,
    /// Where the pointer was last seen in this drag.
    drag_pos: Point<Pixels>,
    /// A wheel moves the page under a drag: `follow_scroll` runs each frame.
    following_scroll: bool,
    /// Counts presses: `follow_scroll` ends with the drag it was asked for in.
    press_no: u64,
    /// A drag held at or past the top or bottom edge: where, and whether its next frame is asked for.
    edge_drag: Option<Point<Pixels>>,
    edge_frame: bool,
    reveal: bool,
    reveal_center: bool,
    reveal_tries: u8,
    sync: Option<Task<()>>,
    /// The view losing the keys, and the window going inactive.
    leave_subs: Option<[gpui::Subscription; 2]>,
    pub(crate) scrollbar: Rc<crate::scrollbar::Scrollbar>,
    pub(crate) smooth: Rc<crate::smooth_scroll::SmoothScroller>,
    /// The find bar's matches and the current one, as the editor last had them.
    find_hits: Option<(Rc<Vec<Range<usize>>>, Option<usize>)>,
    find_seen: u64,
    find_reveal: Option<usize>,
}

impl Focusable for SourceView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub(crate) fn validate_captured_source_range(
    text: &str,
    current_rev: u64,
    captured_rev: u64,
    range: &Range<usize>,
) -> bool {
    current_rev == captured_rev
        && range.start <= range.end
        && range.end <= text.len()
        && text.is_char_boundary(range.start)
        && text.is_char_boundary(range.end)
}

impl SourceView {
    pub fn new(editor: WeakEntity<Editor>, text: String, shared: Rc<RefCell<String>>, style: TextStyle, read_only: bool, plain_text: bool, cx: &mut Context<Self>) -> SourceView {
        let buf = Buffer::with_shared(text, shared.clone());
        let list = ListState::new(buf.lines(), ListAlignment::Top, px(crate::scrollbar::OVERDRAW));
        let smooth = Rc::new(crate::smooth_scroll::SmoothScroller::new(list.clone(), editor.clone()));
        SourceView {
            editor,
            read_only,
            plain_text,
            focus: cx.focus_handle(),
            buf,
            shared,
            marked: None,
            compose: None,
            #[cfg(windows)]
            native_preedit: None,
            goal_x: None,
            list,
            top_inset: px(0.0),
            toolbar_cover: px(0.0),
            style,
            kinds: Vec::new(),
            fence_after: Vec::new(),
            rev: 0,
            shaped: RefCell::new(HashMap::new()),
            painted: HitMap::default(),
            wrap_w: Rc::new(Cell::new(px(0.0))),
            dragging: false,
            pending_drag: None,
            drag_pos: Point::default(),
            following_scroll: false,
            press_no: 0,
            edge_drag: None,
            edge_frame: false,
            reveal: false,
            reveal_center: false,
            reveal_tries: 0,
            sync: None,
            leave_subs: None,
            scrollbar: Rc::new(crate::scrollbar::Scrollbar::default()),
            smooth,
            find_hits: None,
            find_seen: FIND_REVEAL.load(std::sync::atomic::Ordering::Relaxed),
            find_reveal: None,
        }
    }

    /// The find bar's matches from the editor; the current one brought
    /// into view after the bar moved to it.
    fn pull_find(&mut self, cx: &App) {
        self.find_hits = self.editor.upgrade().and_then(|e| e.read(cx).find.as_ref().and_then(|f| f.source.clone().map(|h| (h, f.current))));
        let seen = self.editor.upgrade().and_then(|e| e.read(cx).find.as_ref().map(|f| f.source_reveal)).unwrap_or(0);
        if seen > self.find_seen {
            self.find_seen = seen;
            if let Some(at) = self.find_hits.as_ref().and_then(|(h, c)| h.get((*c)?)).map(|r| r.start.min(self.buf.text.len())) {
                self.find_reveal = Some(at);
                self.reveal = true;
                self.reveal_tries = 0;
            }
        }
    }

    pub fn text(&self) -> &str {
        &self.buf.text
    }

    pub fn set_style(&mut self, style: TextStyle) {
        let changed = style.size != self.style.size || style.mono.family != self.style.mono.family;
        self.style = style;
        if changed {
            self.shaped.borrow_mut().clear();
            self.stop_scrolling();
            crate::scrollbar::forget_heights(&self.list);
        }
    }

    pub(crate) fn set_top_inset(&mut self, inset: Pixels, cover: Pixels) {
        crate::smooth_scroll::set_first_item_inset(&self.list, &mut self.top_inset, inset);
        self.toolbar_cover = cover;
    }

    /// The note's text replaced from outside (read again from disk) without
    /// calling back into the editor.
    pub fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.sync = None;
        self.reveal = false;
        self.reveal_center = false;
        if text == self.buf.text {
            *self.shared.borrow_mut() = self.buf.text.clone();
            return;
        }
        let top = self.top_offset();
        let (anchor, head) = (self.buf.anchor, self.buf.head);
        self.buf = Buffer::with_shared(text, self.shared.clone());
        self.buf.move_to(anchor, false);
        self.buf.move_to(head, true);
        self.marked = None;
        self.compose = None;
        self.kinds.clear();
        self.fence_after.clear();
        self.shaped.borrow_mut().clear();
        self.stop_scrolling();
        self.list.reset(self.buf.lines());
        self.scroll_to_offset_quiet(top);
        self.rev += 1;
        self.goal_x = None;
        cx.notify();
    }

    /// The first line shown, as a byte offset.
    pub fn top_offset(&self) -> usize {
        let top = self.list.logical_scroll_top();
        self.buf.starts.get(top.item_ix).copied().unwrap_or(0)
    }

    pub(crate) fn top_line(&self) -> usize {
        self.list.logical_scroll_top().item_ix
    }

    /// Ends the page's glide and lets go of its scrollbar thumb: either would
    /// pull the page back from where it is put next. Whether a thumb was held
    /// ([`crate::scrollbar::Scrollbar::cancel`]).
    pub(crate) fn stop_scrolling(&self) -> bool {
        self.smooth.cancel();
        self.scrollbar.cancel(&self.list)
    }

    /// Puts the page at `top`; every jump goes through here.
    pub(crate) fn jump_to(&self, top: ListOffset) {
        self.stop_scrolling();
        self.list.scroll_to(top);
    }

    /// `stop_scrolling` for a caret or a match about to be scrolled into view.
    /// Under a text drag the wheel says where the page is, and its glide goes on.
    fn stop_for_reveal(&self) {
        if !self.dragging {
            self.stop_scrolling();
        }
    }

    /// Shows the line holding `at` at the top, the caret at its start.
    pub fn show_offset(&mut self, at: usize) {
        self.commit();
        let line = self.buf.line_of(at.min(self.buf.text.len()));
        self.buf.move_to(self.buf.starts[line], false);
        self.jump_to(ListOffset { item_ix: line, offset_in_item: px(0.0) });
    }

    /// Shows the line holding `at` and places the caret at `at` (clamped to char boundary).
    pub fn show_caret_at(&mut self, at: usize) {
        self.commit();
        let clamped = clamp_char_boundary(&self.buf.text, at);
        let line = self.buf.line_of(clamped);
        self.buf.move_to(clamped, false);
        self.goal_x = None;
        self.reveal = true;
        self.reveal_center = false;
        self.jump_to(ListOffset { item_ix: line, offset_in_item: px(0.0) });
    }

    /// Scrolls the source pane quietly without moving the caret or looping back.
    pub(crate) fn scroll_to_offset_quiet(&mut self, at: usize) {
        let line = self.buf.line_of(at.min(self.buf.text.len()));
        if self.top_line() == line {
            return;
        }
        self.jump_to(ListOffset { item_ix: line, offset_in_item: px(0.0) });
    }

    #[cfg(feature = "shot")]
    pub(crate) fn scroll_by_lines(&mut self, delta: isize, cx: &mut Context<Self>) {
        let max_line = self.buf.lines().saturating_sub(1);
        let next = (self.top_line() as isize + delta).clamp(0, max_line as isize) as usize;
        self.jump_to(ListOffset { item_ix: next, offset_in_item: px(0.0) });
        cx.notify();
    }

    pub(crate) fn select_range_quiet(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        self.buf.move_to(from, false);
        self.buf.move_to(to, true);
        self.goal_x = None;
        self.reveal = true;
        self.reveal_center = false;
        cx.notify();
    }

    pub(crate) fn center_row_shift(
        word_top: f32,
        line_h: f32,
        uncovered_top: f32,
        view_bottom: f32,
    ) -> f32 {
        let target_y = uncovered_top + (view_bottom - uncovered_top) * 0.5;
        (word_top + line_h * 0.5) - target_y
    }

    pub(crate) fn select_range_and_center(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        self.buf.move_to(from, false);
        self.buf.move_to(to, true);
        let line = self.buf.line_of(self.buf.sel().start);
        self.jump_to(ListOffset { item_ix: line, offset_in_item: px(0.0) });
        self.goal_x = None;
        self.reveal = true;
        self.reveal_center = true;
        self.reveal_tries = 0;
        cx.notify();
    }

    pub(crate) fn cancel_pending_sync(&mut self) {
        self.sync = None;
    }

    /// Applies an edit made in the rich editor without recording an undo step or
    /// echoing back to the editor.
    pub(crate) fn apply_from_rich(&mut self, text: &str, cx: &mut Context<Self>) {
        self.sync = None;
        if let Some(s) = self.buf.sync_from_rich(text) {
            self.marked = None;
            self.compose = None;
            self.reveal_center = false;
            self.splice(s);
            self.rev += 1;
            cx.notify();
        }
    }

    /// Applies disjoint text edits in reverse byte order while remapping caret,
    /// selection, and undo history around each edit.
    pub(crate) fn apply_text_edits(
        &mut self,
        edits: &[marklore_core::treeops::TextPatchEdit],
        cx: &mut Context<Self>,
    ) {
        self.sync = None;
        let mut changed = false;
        for edit in edits.iter().rev() {
            if self.buf.text.get(edit.start..edit.end) != Some(edit.old.as_str()) {
                continue;
            }
            let mut next = self.buf.text.clone();
            next.replace_range(edit.start..edit.end, &edit.new);
            if let Some(s) = self.buf.sync_from_rich(&next) {
                self.splice(s);
                changed = true;
            }
        }
        if changed {
            self.marked = None;
            self.compose = None;
            self.reveal_center = false;
            self.rev += 1;
            cx.notify();
        }
    }

    pub(crate) fn apply_replace_from_editor(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        caret: Option<usize>,
        normalize: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only
            || range.start > range.end
            || range.end > self.buf.text.len()
            || !self.buf.text.is_char_boundary(range.start)
            || !self.buf.text.is_char_boundary(range.end)
        {
            return false;
        }
        self.commit();
        let text = if normalize {
            std::borrow::Cow::Owned(self.buf.normalize(replacement))
        } else {
            std::borrow::Cow::Borrowed(replacement)
        };
        let pos = caret.unwrap_or(range.start + text.len());
        let s = self.buf.apply(range, &text, (pos, pos), Instant::now());
        self.splice(s);
        self.rev += 1;
        self.goal_x = None;
        self.reveal = true;
        self.reveal_center = false;
        let ed = self.editor.clone();
        self.sync = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SYNC_DELAY).await;
            let _ = ed.update(cx, |e, cx| e.sync_from_source(cx));
        }));
        cx.notify();
        true
    }

    fn splice(&mut self, (range, count): Splice) {
        let n = self.list.item_count();
        let range = range.start.min(n)..range.end.min(n);
        self.list.splice(range.clone(), count);
        let extra = if self.plain_text {
            None
        } else {
            update_kinds_for_splice(&self.buf, &mut self.kinds, &mut self.fence_after, range.clone(), count)
        };
        let extra_end = extra.map_or(range.start + count, |r| r.end);
        let mut shaped = self.shaped.borrow_mut();
        shift_shaped_cache(&mut shaped, range, count, extra_end);
    }

    /// Heading level at the caret, and whether a composition is open.
    pub(crate) fn toolbar_state(&self) -> (usize, bool) {
        (crate::editor::toolbar::markdown::heading_level(&self.buf), self.marked.is_some())
    }

    fn sync_toolbar_mirror(&self, cx: &App) -> bool {
        let state = self.toolbar_state();
        self.editor.upgrade().is_some_and(|ed| ed.read(cx).modes.mirror_source_toolbar(state))
    }

    /// One edit, told to the editor in one lease (`Editor::source_edited`):
    /// `undo` is recorded against the text before `apply` changes it; then
    /// the caret is shown and the tree follows after the editor's delay.
    fn edit(&mut self, undo: Option<SourceUndo>, apply: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        let step = |v: &mut Self| {
            apply(v);
            v.rev += 1;
            v.goal_x = None;
            v.reveal = true;
            v.reveal_center = false;
        };
        let delay = match self.editor.upgrade() {
            Some(ed) => Some(ed.update(cx, |e, ecx| e.source_edited(undo, self, step, ecx))),
            None => {
                step(self);
                None
            }
        };
        if let Some(delay) = delay {
            let ed = self.editor.clone();
            self.sync = Some(cx.spawn(async move |_, cx| {
                cx.background_executor().timer(delay).await;
                let _ = ed.update(cx, |e, cx| e.sync_from_source(cx));
            }));
        }
        cx.notify();
    }

    fn replace_recorded(
        &mut self,
        r: Range<usize>,
        s: &str,
        kind: crate::sourcebuf::Kind,
        now: Instant,
        cx: &mut Context<Self>,
    ) {
        if self.read_only || self.marked.is_some() {
            return;
        }
        let r = clamp_range(&self.buf.text, r);
        let undo = SourceUndo {
            kind,
            at: r.start,
            old_len: r.end - r.start,
            new_len: s.len(),
            now,
            before_sel: (self.buf.anchor, self.buf.head),
            before_text: None,
        };
        self.edit(
            Some(undo),
            |v| {
                let splice = v.buf.replace(r, s, kind, now);
                v.splice(splice);
            },
            cx,
        );
    }

    fn insert_recorded(&mut self, s: &str, cx: &mut Context<Self>) {
        let s = self.buf.normalize(s);
        let kind = if s.contains('\n') {
            crate::sourcebuf::Kind::Other
        } else {
            crate::sourcebuf::Kind::Typing
        };
        let sel = self.buf.sel();
        self.replace_recorded(sel, &s, kind, Instant::now(), cx);
    }

    /// A Markdown key's edit (`sourceedit.rs`), as one undo step; false
    /// when the key does what it does in plain text.
    pub(crate) fn markdown_key(&mut self, f: impl FnOnce(&Buffer) -> Option<crate::sourceedit::Change>, cx: &mut Context<Self>) -> bool {
        if self.read_only || self.marked.is_some() {
            return true;
        }
        let Some(c) = f(&self.buf) else { return false };
        if self.buf.text.get(c.range.clone()) == Some(c.insert.as_str()) {
            self.buf.move_to(c.anchor, false);
            self.go(c.head, true, cx);
            return true;
        }
        let now = Instant::now();
        let undo = SourceUndo {
            kind: crate::sourcebuf::Kind::Other,
            at: c.range.start,
            old_len: c.range.end.saturating_sub(c.range.start),
            new_len: c.insert.len(),
            now,
            before_sel: (self.buf.anchor, self.buf.head),
            before_text: None,
        };
        self.edit(
            Some(undo),
            |v| {
                let s = v.buf.apply(c.range, &c.insert, (c.anchor, c.head), now);
                v.splice(s);
            },
            cx,
        );
        true
    }

    /// Ctrl+B, Ctrl+I, Ctrl+E: the selection wrapped or unwrapped.
    pub(crate) fn format(&mut self, f: Format, cx: &mut Context<Self>) {
        self.markdown_key(|b| Some(crate::sourceedit::format(&b.text, b.sel().start, b.sel().end, f)), cx);
    }

    pub(crate) fn edit_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.read_only || self.marked.is_some() {
            return;
        }
        self.sync = None;
        let cur_text = self.buf.text.clone();
        let cur_sel = (self.buf.anchor, self.buf.head);
        let stepped = self
            .editor
            .update(cx, |e, cx| e.travel_from_source(redo, &cur_text, cur_sel, cx))
            .ok()
            .flatten();
        if let Some((next_text, next_sel)) = stepped {
            if let Some(s) = self.buf.sync_from_rich(&next_text) {
                self.splice(s);
            }
            if let Some((a, h)) = next_sel {
                self.buf.anchor = clamp_char_boundary(&self.buf.text, a);
                self.buf.head = clamp_char_boundary(&self.buf.text, h);
            }
            self.marked = None;
            self.compose = None;
            self.rev += 1;
            self.goal_x = None;
            self.reveal = true;
            self.reveal_center = false;
            let _ = self.sync_toolbar_mirror(cx);
            cx.notify();
        }
    }

    /// Tab and Shift+Tab: step between table cells inside a pipe table, or
    /// indent/outdent lines elsewhere (kept as one undo step).
    fn tab_key(&mut self, dir: isize, cx: &mut Context<Self>) {
        if self.read_only || self.marked.is_some() {
            return;
        }
        if let Some((a, h)) = crate::sourceedit::table_cell(&self.buf.text, self.buf.anchor, self.buf.head, dir) {
            self.buf.move_to(a, false);
            self.buf.move_to(h, true);
            self.goal_x = None;
            self.moved(cx);
            return;
        }
        if crate::sourceedit::in_table_cell(&self.buf.text, self.buf.anchor, self.buf.head) {
            return;
        }
        self.indent_key(dir > 0, cx);
    }

    fn indent_key(&mut self, indent: bool, cx: &mut Context<Self>) {
        self.markdown_key(|b| crate::sourceedit::indent_lines(&b.text, b.anchor, b.head, indent), cx);
    }

    fn save_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        self.cancel_pending_sync();
        let ed = self.editor.clone();
        window.defer(cx, move |w, cx| {
            let _ = ed.update(cx, |e, cx| {
                e.flush_source_before_save(cx);
                e.request_save(w, cx);
            });
        });
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        self.reveal = true;
        self.reveal_center = false;
        let toolbar = self.toolbar_state();
        let _ = self.editor.update(cx, |e, ecx| e.source_caret_moved(toolbar, ecx));
        cx.notify();
    }

    pub(crate) fn go(&mut self, at: usize, select: bool, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        self.buf.move_to(at, select);
        self.goal_x = None;
        self.moved(cx);
    }

    pub(crate) fn edit_revision(&self) -> u64 {
        self.rev
    }

    // --- Lines as shaped -----------------------------------------------------

    fn ensure_kinds(&mut self) {
        if self.plain_text || self.kinds.len() == self.buf.lines() {
            return;
        }
        let n = self.buf.lines();
        self.kinds.clear();
        self.fence_after.clear();
        self.kinds.reserve(n);
        self.fence_after.reserve(n);
        let mut open = FenceOpen::NONE;
        for i in 0..n {
            let (kind, next) = step_fence(self.buf.line(i), open);
            open = next;
            self.kinds.push(kind);
            self.fence_after.push(next);
        }
    }

    fn runs(&self, ix: usize, look: &Look) -> (SharedString, Vec<TextRun>) {
        let r = self.buf.line_range(ix);
        let line = &self.buf.text[r.clone()];
        // Tabs and lone carriage returns as spaces (same length: offsets hold).
        let shown: SharedString = if line.contains(['\t', '\r']) { line.replace(['\t', '\r'], " ").into() } else { line.to_string().into() };
        let kind = if self.plain_text { LineKind::Code } else { self.kinds.get(ix).copied().unwrap_or(LineKind::Text) };
        let a = attrs(line, kind);
        let marked = self.marked.as_ref().and_then(|m| {
            let m = clamp_range(&self.buf.text, m.clone());
            let s = m.start.max(r.start);
            let e = m.end.min(r.end);
            (s < e).then(|| s - r.start..e - r.start)
        });
        let mut runs: Vec<TextRun> = Vec::new();
        let mut i = 0;
        while i < line.len() {
            let mut j = i + 1;
            while j < line.len() && (!line.is_char_boundary(j) || a[j] == a[i]) {
                j += 1;
            }
            // Split at the composition's edges.
            if let Some(m) = marked.as_ref().filter(|m| m.start < m.end) {
                for edge in [m.start, m.end] {
                    if edge > i && edge < j {
                        j = edge;
                    }
                }
            }
            let at = a[i];
            let mut font = look.style.mono.clone();
            if at.bold {
                font.weight = FontWeight::SEMIBOLD;
            }
            if at.italic {
                font.style = FontStyle::Italic;
            }
            let color = match at.tone {
                1 => look.comment,
                2 => look.link,
                3 => look.label,
                _ => look.ink,
            };
            let in_mark = marked.as_ref().is_some_and(|m| i >= m.start && i < m.end);
            runs.push(TextRun {
                len: j - i,
                font,
                color,
                background_color: None,
                underline: (at.underline || in_mark).then(|| UnderlineStyle { thickness: px(1.0), color: Some(color), wavy: false }),
                strikethrough: at.strike.then(|| StrikethroughStyle { thickness: px(1.0), color: Some(color) }),
            });
            i = j;
        }
        if runs.is_empty() {
            runs.push(TextRun { len: 0, font: look.style.mono.clone(), color: look.ink, background_color: None, underline: None, strikethrough: None });
        }
        (shown, runs)
    }

    fn shape(&self, ix: usize, width: Pixels, look: &Look, window: &mut Window) -> Rc<WrappedLine> {
        let r = self.buf.line_range(ix);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.buf.text[r.clone()].hash(&mut h);
        f32::from(width).to_bits().hash(&mut h);
        f32::from(look.size).to_bits().hash(&mut h);
        look.style.mono.family.hash(&mut h);
        look.dark.hash(&mut h);
        self.kinds.get(ix).map(|k| *k as u8).hash(&mut h);
        self.marked.clone().filter(|m| m.start <= r.end && m.end >= r.start).map(|m| (m.start, m.end)).hash(&mut h);
        let key = h.finish();
        if let Some((k, w)) = self.shaped.borrow().get(&ix) {
            if *k == key {
                return w.clone();
            }
        }
        let (text, runs) = self.runs(ix, look);
        #[cfg(feature = "shot")]
        SOURCE_SHAPE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let shaped = window
            .text_system()
            .shape_text(text, look.size, &runs, Some(width), None)
            .ok()
            .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)))
            .unwrap_or_default();
        let shaped = Rc::new(shaped);
        let mut cache = self.shaped.borrow_mut();
        if cache.len() > MAX_SHAPED {
            cache.clear();
        }
        cache.insert(ix, (key, shaped.clone()));
        shaped
    }

    /// Line `ix` laid out at the width last painted (for keys on lines not
    /// on screen).
    fn layout_of(&self, ix: usize, window: &mut Window) -> Option<Rc<WrappedLine>> {
        if let Some(painted) = self.painted.get(self.rev)
            && let Some((_, w)) = painted.get(&ix)
        {
            return Some(w.clone());
        }
        let width = self.wrap_w.get();
        (width > px(0.0)).then(|| self.shape(ix, width, &look(&self.style), window))
    }

    // --- Moving ---------------------------------------------------------------

    // The wrapped-row helpers live in `wrapgeom`; these names stay for the test scripts.
    pub(crate) fn rows(w: &WrappedLine) -> Vec<usize> {
        wrapgeom::rows(w)
    }

    pub(crate) fn row_of(rows: &[usize], at: usize) -> usize {
        wrapgeom::row_of(rows, at)
    }

    pub(crate) fn x_in_row(w: &WrappedLine, rows: &[usize], row: usize, at: usize) -> Pixels {
        wrapgeom::x_in_row(w, rows, row, at)
    }

    pub(crate) fn row_end(w: &WrappedLine, rows: &[usize], row: usize) -> usize {
        wrapgeom::row_end(w, rows, row)
    }

    pub(crate) fn index_in_row(w: &WrappedLine, rows: &[usize], row: usize, x: Pixels) -> usize {
        wrapgeom::index_in_row(w, rows, row, x)
    }

    fn vertical(&mut self, down: bool, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        let line = self.buf.line_of(self.buf.head);
        let start = self.buf.starts[line];
        let rel = self.buf.head - start;
        let Some(w) = self.layout_of(line, window) else { return };
        let rows = Self::rows(&w);
        let row = Self::row_of(&rows, rel);
        let x = self.goal_x.unwrap_or_else(|| Self::x_in_row(&w, &rows, row, rel));
        let target = if down {
            if row + 2 < rows.len() {
                Some((line, row + 1))
            } else if line + 1 < self.buf.lines() {
                Some((line + 1, 0))
            } else {
                None
            }
        } else if row > 0 {
            Some((line, row - 1))
        } else if line > 0 {
            let w2 = self.layout_of(line - 1, window);
            Some((line - 1, w2.map(|w| Self::rows(&w).len() - 2).unwrap_or(0)))
        } else {
            None
        };
        let at = match target {
            Some((l, r)) => {
                let s = self.buf.starts[l];
                match self.layout_of(l, window) {
                    Some(w) => s + Self::index_in_row(&w, &Self::rows(&w), r, x),
                    None => s,
                }
            }
            None if down => self.buf.text.len(),
            None => 0,
        };
        self.buf.move_to(at, select);
        self.goal_x = Some(x);
        self.moved(cx);
    }

    fn row_edge(&mut self, end: bool, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        let line = self.buf.line_of(self.buf.head);
        let r = self.buf.line_range(line);
        let rel = self.buf.head - r.start;
        let at = if end {
            match self.layout_of(line, window) {
                Some(w) => {
                    let rows = Self::rows(&w);
                    let row = Self::row_of(&rows, rel);
                    r.start + Self::row_end(&w, &rows, row)
                }
                None => r.end,
            }
        } else {
            let row_start = match self.layout_of(line, window) {
                Some(w) => {
                    let rows = Self::rows(&w);
                    rows[Self::row_of(&rows, rel)]
                }
                None => 0,
            };
            r.start + crate::sourceedit::smart_home_offset(&self.buf.text[r.clone()], rel, row_start)
        };
        self.go(at, select, cx);
    }

    fn page(&mut self, down: bool, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        let view = f32::from(self.list.viewport_bounds().size.height);
        let line_h = f32::from(look(&self.style).line_h).max(1.0);
        let n = ((view / line_h) as usize).saturating_sub(1).max(1);
        let goal = self.goal_x;
        for _ in 0..n {
            self.vertical(down, select, window, cx);
        }
        self.goal_x = goal.or(self.goal_x);
    }

    fn word(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        let at = self.buf.word_edge(self.buf.head, right);
        self.go(at, select, cx);
    }

    fn sideways(&mut self, right: bool, select: bool, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        let at = if !select && self.buf.has_sel() {
            if right { self.buf.sel().end } else { self.buf.sel().start }
        } else if right {
            self.buf.next(self.buf.head)
        } else {
            self.buf.prev(self.buf.head)
        };
        self.go(at, select, cx);
    }

    // --- Mouse ----------------------------------------------------------------

    pub(crate) fn index_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let painted = self.painted.get(self.rev)?;
        let line_h = look(&self.style).line_h;
        let hit = painted
            .iter()
            .min_by(|(_, (a, _)), (_, (b, _))| {
                let da = if pos.y < a.top() { a.top() - pos.y } else if pos.y > a.bottom() { pos.y - a.bottom() } else { px(0.0) };
                let db = if pos.y < b.top() { b.top() - pos.y } else if pos.y > b.bottom() { pos.y - b.bottom() } else { px(0.0) };
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(ix, (b, w))| (*ix, *b, w.clone()))?;
        drop(painted);
        let (ix, bounds, w) = hit;
        let local = point((pos.x - bounds.left()).max(px(0.0)), (pos.y - bounds.top()).clamp(px(0.0), (bounds.size.height - px(1.0)).max(px(0.0))));
        let rows = Self::rows(&w);
        let row = ((local.y / line_h) as usize).min(rows.len() - 2);
        let i = Self::index_in_row(&w, &rows, row, local.x);
        let start = *self.buf.starts.get(ix)?;
        Some(start + i.min(self.buf.line_range(ix).len()))
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.end_drag();
        self.following_scroll = false;
        self.press_no += 1;
        self.drag_pos = ev.position;
        window.focus(&self.focus, cx);
        let _ = self.editor.update(cx, |e, cx| {
            e.close_ctx_menu(false, window, cx);
            if e.source_pane_used() {
                cx.notify();
            }
        });
        let hit = self.index_at(ev.position);
        self.commit_composition(cx);
        let Some(at) = hit else { return };
        match ev.click_count {
            2 => {
                let w = self.buf.word_at(at);
                self.buf.move_to(w.start, false);
                self.buf.move_to(w.end, true);
                let range = if w.start < w.end { w } else { at..at };
                let captured_rev = self.rev;
                let ed = self.editor.clone();
                let src = cx.entity().downgrade();
                window.defer(cx, move |_, cx| {
                    let valid = src
                        .read_with(cx, |s, _| {
                            validate_captured_source_range(
                                &s.buf.text,
                                s.rev,
                                captured_rev,
                                &range,
                            )
                        })
                        .unwrap_or(false);
                    if !valid {
                        return;
                    }
                    let _ = ed.update(cx, |e, cx| {
                        e.clear_find_navigated();
                        e.seal_source_undo();
                        if e.is_split_shown() {
                            e.sync_source_dblclick_to_preview(range, cx);
                        }
                    });
                });
                self.goal_x = None;
                self.reveal = true;
                cx.notify();
                return;
            }
            n if n >= 3 => {
                let line = self.buf.line_of(at);
                let r = self.buf.line_range(line);
                let end = self.buf.starts.get(line + 1).copied().unwrap_or(r.end);
                self.buf.move_to(r.start, false);
                self.buf.move_to(end, true);
            }
            _ => {
                self.buf.move_to(at, ev.modifiers.shift);
                self.dragging = true;
            }
        }
        self.goal_x = None;
        self.moved(cx);
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        if !self.dragging || ev.pressed_button != Some(MouseButton::Left) {
            self.flush_drag(cx);
            self.dragging = false;
            return;
        }
        if ev.position == self.drag_pos {
            return;
        }
        self.drag_pos = ev.position;
        let before_keys = self.pending_drag.take().map(|(_, _, keys)| keys)
            .unwrap_or_else(|| crate::editor::hitmap::before_frame_or_key(Self::flush_drag, window, cx));
        self.pending_drag = Some((self.rev, ev.position, before_keys));
        if self.smooth.is_animating() && !self.following_scroll {
            self.follow_scroll(None, window, cx);
        }
    }

    fn flush_drag(&mut self, cx: &mut Context<Self>) {
        if let Some((rev, pos, _)) = self.pending_drag.take()
            && self.dragging && rev == self.rev
        {
            self.drag_to(pos, cx);
        }
    }

    /// Every move in the window during a drag, also outside the view and the
    /// window, where no element of the view sees it: the selection's end follows,
    /// and held at or past the top or bottom edge the page scrolls that way.
    fn drag_edge(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        self.mouse_move(ev, window, cx);
        let view = self.list.viewport_bounds();
        let top = (view.top() + self.toolbar_cover).min(view.bottom());
        let y = ev.position.y;
        let held = self.dragging && view.size.height > px(0.0) && (y < top + px(1.0) || y >= view.bottom() - px(1.0));
        self.edge_drag = held.then_some(ev.position);
        self.edge_scroll(0.0, window, cx);
    }

    /// A held edge drag, frame by frame until the pointer comes back, the button
    /// is let go or the note ends: the editing view's pace (`input_drag::step`)
    /// for the time since the last frame; the selection's end follows after the paint.
    fn edge_scroll(&mut self, seconds: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.edge_drag.filter(|_| self.dragging) else { return };
        let view = self.list.viewport_bounds();
        let top = (view.top() + self.toolbar_cover).min(view.bottom());
        let up = pos.y < top + px(1.0);
        let out = if up { (pos.y - top).min(px(-1.0)) } else { (pos.y - view.bottom()).max(px(1.0)) };
        let step = crate::find::input_drag::step(out, seconds);
        let (_, content, shown) = self.list.estimated_scroll_metrics();
        let at_end = |list: &ListState| {
            let t = list.logical_scroll_top();
            if up { t.item_ix == 0 && t.offset_in_item <= px(0.0) } else {
                content <= shown || list.is_scrolled_to_end() == Some(true) || t.item_ix >= list.item_count()
            }
        };
        if at_end(&self.list) {
            self.edge_drag = None;
        } else if step != px(0.0) {
            let before = self.list.logical_scroll_top();
            self.stop_scrolling();
            self.list.scroll_by(step);
            if self.list.logical_scroll_top() == before || at_end(&self.list) {
                self.edge_drag = None;
            }
            if !self.following_scroll {
                self.follow_scroll(None, window, cx);
            }
            cx.notify();
        }
        if self.edge_drag.is_none() || self.edge_frame {
            return;
        }
        self.edge_frame = true;
        let (this, since) = (cx.weak_entity(), cx.background_executor().now());
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |v, cx| {
                v.edge_frame = false;
                let seconds = (cx.background_executor().now() - since).as_secs_f32();
                v.edge_scroll(seconds, window, cx);
            });
        });
    }

    fn mouse_up(&mut self, ev: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        // A press may scroll its line clear of the edge: the text under a
        // pointer that did not move is then another line, which is not selected.
        let queued = self.pending_drag.take();
        let moved = queued.is_some() || ev.position != self.drag_pos || self.following_scroll;
        if self.dragging && moved && queued.is_none_or(|(rev, ..)| rev == self.rev) {
            self.drag_to(ev.position, cx);
        }
        self.end_drag();
    }

    /// Lets go of a held selection and its edge scroll; what is selected stays.
    pub(crate) fn end_drag(&mut self) {
        self.dragging = false;
        self.pending_drag = None;
        self.edge_drag = None;
    }

    /// Keeps the selection's end at the pointer while the page glides under a
    /// drag: runs after each step of the glide (deferred, so whichever was asked
    /// for first), before that frame is drawn, and once more after the last one,
    /// for lines drawn only then. The wheel says where the page is, so the
    /// selection's end is not scrolled into view.
    fn follow_scroll(&mut self, seen: Option<ListOffset>, window: &Window, cx: &mut Context<Self>) {
        self.following_scroll = true;
        let (view, press_no) = (cx.weak_entity(), self.press_no);
        window.on_next_frame(move |window, cx| window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |v, cx| {
                if v.press_no != press_no { return; }
                let top = v.list.logical_scroll_top();
                v.following_scroll = false;
                if v.dragging {
                    let reveal = v.reveal;
                    v.sync_painted(window.scale_factor());
                    v.drag_to(window.mouse_position(), cx);
                    v.reveal = reveal;
                    if seen != Some(top) || v.smooth.is_animating() {
                        v.follow_scroll(Some(top), window, cx);
                    }
                }
            });
        }));
    }

    /// Moves the recorded lines to where the list has them now. A frame that
    /// only scrolled paints just the lines that came into view (the others stay
    /// on the list's layer), so what is recorded is kept from frame to frame.
    /// Run after the paint too: lines the layout moved out of view (a narrower
    /// window) are dropped before anything is looked up.
    fn sync_painted(&self, dpr: f32) {
        if self.painted.get(self.rev).is_none() {
            self.painted.begin(self.rev);
            return;
        }
        let kept = self.list.retained_item_range();
        self.painted.record(self.rev, |lines| {
            lines.retain(|&ix, (b, _)| {
                let span = self.list.item_span_snapped_untracked(ix, dpr).filter(|_| kept.contains(&ix));
                if let Some((y, _)) = span {
                    b.origin.y = y + if ix == 0 { self.top_inset } else { px(0.0) };
                }
                span.is_some()
            });
        });
    }

    /// The selection's end to the pointer; past the top or bottom edge, to the
    /// line shown there. While the page scrolls at an edge, only that moves it.
    fn drag_to(&mut self, mut pos: Point<Pixels>, cx: &mut Context<Self>) {
        let view = self.list.viewport_bounds();
        if view.size.height > px(0.0) {
            let top = (view.top() + self.toolbar_cover).min(view.bottom());
            pos.y = pos.y.max(top + px(2.0)).min((view.bottom() - px(2.0)).max(top));
        }
        let hit = self.index_at(pos);
        self.commit_composition(cx);
        if let Some(at) = hit {
            #[cfg(all(windows, feature = "shot"))]
            crate::script::latency::drag_applied(cx.entity_id(), pos);
            if at != self.buf.head {
                let reveal = self.reveal;
                self.buf.move_to(at, true);
                self.moved(cx);
                if self.edge_drag.is_some() {
                    self.reveal = reveal;
                }
            }
        }
    }

    fn right_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        let hit = self.index_at(ev.position);
        self.commit_composition(cx);
        if let Some(at) = hit {
            let preserve = self.buf.has_sel() && {
                let sel = self.buf.sel();
                at >= sel.start && at <= sel.end
            };
            if !preserve {
                self.buf.move_to(at, false);
                self.goal_x = None;
                self.moved(cx);
            }
        }
        let pos = ev.position;
        let ed = self.editor.clone();
        window.defer(cx, move |w, cx| {
            let _ = ed.update(cx, |e, cx| e.open_source_ctx_menu(pos, w, cx));
        });
    }

    fn caret_bounds_for_offset(&self, at: usize) -> Option<Bounds<Pixels>> {
        let painted = self.painted.get(self.rev)?;
        let at = at.min(self.buf.text.len());
        let line = self.buf.line_of(at);
        let (b, w) = painted.get(&line).cloned()?;
        drop(painted);
        let item_b = self.list.bounds_for_item(line)?;
        let rel = at.saturating_sub(self.buf.starts[line]);
        let line_h = look(&self.style).line_h;
        let pos = w
            .position_for_index(rel, line_h)
            .unwrap_or_else(|| point(px(0.0), px(0.0)));
        let top = item_b.top() + if line == 0 { self.top_inset } else { px(0.0) };
        Some(Bounds {
            origin: point(b.left() + pos.x, top + pos.y),
            size: size(px(1.0), line_h),
        })
    }

    fn caret_menu_anchor(&self) -> Point<Pixels> {
        let vb = self.list.viewport_bounds();
        let uncovered_top = (vb.top() + self.toolbar_cover).min(vb.bottom());
        let visible = Bounds::from_corners(point(vb.left(), uncovered_top), vb.bottom_right());
        self.caret_bounds_for_offset(self.buf.head)
            .filter(|cb| bounds_intersects_viewport(*cb, visible))
            .map(crate::ctxmenu::anchor_point_for_bounds)
            .unwrap_or_else(|| {
                point(
                    vb.origin.x + px(crate::shell_style::space::S6),
                    uncovered_top + px(crate::shell_style::space::S6),
                )
            })
    }

    fn open_ctx_menu_at_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        self.commit_composition(cx);
        let pos = self.caret_menu_anchor();
        let ed = self.editor.clone();
        window.defer(cx, move |w, cx| {
            let _ = ed.update(cx, |e, cx| {
                if e.has_l3_modal() {
                    return;
                }
                e.open_source_ctx_menu(pos, w, cx);
                if let Some(menu) = &e.ctx_menu {
                    let first = crate::ctxmenu::edge_menu_index(&menu.items, false, |entry| {
                        matches!(
                            entry,
                            crate::ctxmenu::MenuEntry::Item { disabled: false, .. }
                                | crate::ctxmenu::MenuEntry::Submenu { disabled: false, .. }
                        )
                    });
                    let view = menu.view.clone();
                    view.update(cx, |v, cx| v.set_selected(first, cx));
                }
                cx.notify();
            });
        });
    }

    #[cfg(feature = "shot")]
    pub(crate) fn point_for_offset(&self, at: usize) -> Option<Point<Pixels>> {
        let b = self.caret_bounds_for_offset(at)?;
        Some(point(b.left(), b.top() + b.size.height * 0.5))
    }

    // --- Clipboard ------------------------------------------------------------

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub(crate) fn has_text(&self) -> bool {
        !self.buf.text.is_empty()
    }

    pub(crate) fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.commit_composition(cx);
        self.buf.move_to(0, false);
        let n = self.buf.text.len();
        self.buf.move_to(n, true);
        self.goal_x = None;
        self.moved(cx);
    }

    pub(crate) fn copy(&mut self, cut: bool, cx: &mut Context<Self>) -> bool {
        if (cut && self.read_only) || !self.buf.has_sel() {
            return false;
        }
        let sel = clamp_range(&self.buf.text, self.buf.sel());
        crate::editor::copy_text_or_test(&self.buf.text[sel.clone()], cx);
        if cut {
            self.replace_recorded(sel, "", crate::sourcebuf::Kind::Deleting, Instant::now(), cx);
        }
        true
    }

    pub(crate) fn paste(&mut self, cx: &mut Context<Self>) {
        if self.read_only || self.marked.is_some() {
            return;
        }
        let Some(ed) = self.editor.upgrade() else { return };
        let (item, note_path) = ed.update(cx, |e, cx| (Editor::read_clipboard_item(cx), e.file.clone()));
        let Some(item) = item else { return };
        match crate::imginsert::classify_clipboard(&item, crate::htmlclip::read_clipboard_html().as_deref()) {
            crate::imginsert::ClipboardAction::ImageFiles(paths) => {
                cx.defer(move |cx| {
                    let _ = ed.update(cx, |e, cx| {
                        e.source_pane_used();
                        e.insert_image_paths(&paths, cx);
                    });
                });
            }
            crate::imginsert::ClipboardAction::Bitmap => {
                if let Some(img) = item.entries().iter().find_map(|e| match e {
                    gpui::ClipboardEntry::Image(im) => Some(im.clone()),
                    _ => None,
                }) {
                    cx.defer(move |cx| {
                        let _ = ed.update(cx, |e, cx| {
                            e.source_pane_used();
                            e.insert_clipboard_image(&img, cx);
                        });
                    });
                }
            }
            crate::imginsert::ClipboardAction::Text => {
                let Some(text) = item.text() else { return };
                self.paste_text(&text, &note_path, cx);
            }
            crate::imginsert::ClipboardAction::Empty => {}
        }
    }

    /// Ctrl+Shift+V: the clipboard's text goes in as Ctrl+V puts it; a picture alone pastes nothing.
    pub(crate) fn paste_plain(&mut self, cx: &mut Context<Self>) {
        if self.read_only || self.marked.is_some() {
            return;
        }
        let Some(ed) = self.editor.upgrade() else { return };
        let (item, note_path) = ed.update(cx, |e, cx| (Editor::read_clipboard_item(cx), e.file.clone()));
        let Some(text) = item.and_then(|item| item.text()) else { return };
        self.paste_text(&text, &note_path, cx);
    }

    fn paste_text(&mut self, text: &str, note_path: &std::path::Path, cx: &mut Context<Self>) {
        let rewritten = marklore_core::ctxanchor::pasted_link(text, note_path);
        let pasted = rewritten.as_deref().unwrap_or(text);
        self.insert_recorded(pasted, cx);
    }

    // --- Painting ---------------------------------------------------------------

    fn gutter_width(&self, look: &Look, window: &mut Window) -> Pixels {
        let digits = self.buf.lines().to_string().len().max(2);
        let probe: SharedString = "0".repeat(digits).into();
        let run = TextRun { len: probe.len(), font: look.style.mono.clone(), color: look.muted, background_color: None, underline: None, strikethrough: None };
        let w = window.text_system().shape_line(probe, look.size, &[run], None).width();
        (w + px(GUTTER_PAD_L + GUTTER_PAD_R)).max(px(GUTTER_MIN))
    }

    fn render_row(&self, this: &Entity<SourceView>, ix: usize, look: &Look, gutter_w: Pixels) -> AnyElement {
        let last = ix + 1 == self.buf.lines();
        let active = self.buf.line_of(self.buf.head) == ix;
        div()
            .w_full()
            .flex()
            .when(ix == 0, |d| d.pt(self.top_inset))
            .when(last, |d| d.pb(px(PAD_BOTTOM)))
            .child(
                div()
                    .w(gutter_w)
                    .flex_none()
                    .pl(px(GUTTER_PAD_L))
                    .pr(px(GUTTER_PAD_R))
                    .flex()
                    .justify_end()
                    .when(active, |d| d.bg(look.active))
                    .text_color(look.muted)
                    .font(look.style.mono.clone())
                    .text_size(look.size)
                    .line_height(look.line_h)
                    .child(SharedString::from((ix + 1).to_string())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(PAD_X))
                    .pr(px(PAD_X))
                    .child(
                        div()
                            .w_full()
                            .pl(px(LINE_PAD_L))
                            .pr(px(LINE_PAD_R))
                            .when(active, |d| d.bg(look.active))
                            .child(SourceLine { view: this.clone(), ix, look: look.clone(), cell: Rc::new(RefCell::new(None)) }),
                    ),
            )
            .into_any_element()
    }

    /// After the frame: the caret brought into view (or centered after layout).
    fn after_paint(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        self.sync_painted(window.scale_factor());
        if self.reveal {
            let at = self
                .find_reveal
                .unwrap_or_else(|| {
                    if self.reveal_center {
                        self.buf.sel().start
                    } else {
                        self.buf.head
                    }
                })
                .min(self.buf.text.len());
            let line = self.buf.line_of(at);
            let view = self.list.viewport_bounds();
            let painted = self.painted.get(self.rev).and_then(|p| p.get(&line).cloned());
            let look = look(&self.style);
            match painted {
                Some((b, w)) => {
                    let rel = at - self.buf.starts[line];
                    let rows = Self::rows(&w);
                    let row = Self::row_of(&rows, rel);
                    let word_top = b.top() + look.line_h * row as f32;
                    let uncovered_top = (view.top() + self.toolbar_cover).min(view.bottom());
                    if self.reveal_center && view.size.height > px(0.0) {
                        let shift_f = Self::center_row_shift(
                            f32::from(word_top),
                            f32::from(look.line_h),
                            f32::from(uncovered_top),
                            f32::from(view.bottom()),
                        );
                        let top = self.list.logical_scroll_top();
                        let at_top = top.item_ix == 0 && top.offset_in_item <= px(0.0);
                        let at_bottom = self
                            .buf
                            .lines()
                            .checked_sub(1)
                            .and_then(|last| {
                                self.painted
                                    .get(self.rev)?
                                    .get(&last)
                                    .map(|(lb, _)| lb.bottom() <= view.bottom() + px(1.0))
                            })
                            .unwrap_or(false);
                        let clamped =
                            (at_top && shift_f < 0.0) || (at_bottom && shift_f > 0.0);
                        if shift_f.abs() > 1.5 && !clamped && self.reveal_tries < 4 {
                            self.reveal_tries += 1;
                            self.stop_for_reveal();
                            self.list.scroll_by(px(shift_f));
                            window.refresh();
                            window.request_animation_frame();
                            return;
                        }
                        self.reveal = false;
                        self.reveal_center = false;
                        self.reveal_tries = 0;
                        self.find_reveal = None;
                    } else {
                        self.reveal = false;
                        self.reveal_center = false;
                        self.reveal_tries = 0;
                        // A match stepped to stays in view: a glide would carry it out.
                        let found = self.find_reveal.take().is_some();
                        let margin = look.line_h * MARGIN_LINES;
                        let shift = crate::smooth_scroll::bring_into_view_shift(
                            word_top,
                            word_top + look.line_h,
                            uncovered_top,
                            view.bottom(),
                            margin,
                        );
                        if shift != px(0.0) || found {
                            self.stop_for_reveal();
                        }
                        if shift != px(0.0) {
                            self.list.scroll_by(shift);
                            window.request_animation_frame();
                        }
                    }
                }
                None if self.reveal_tries < 6 => {
                    self.reveal_tries += 1;
                    self.stop_for_reveal();
                    self.list.scroll_to_reveal_item(line);
                    window.request_animation_frame();
                }
                None => {
                    self.reveal = false;
                    self.reveal_center = false;
                    self.reveal_tries = 0;
                    self.find_reveal = None;
                }
            }
        }
    }
}

/// One line of the source: wrapped to the view, coloured, with the
/// selection and the caret.
struct SourceLine {
    view: Entity<SourceView>,
    ix: usize,
    look: Look,
    cell: Rc<RefCell<Option<Rc<WrappedLine>>>>,
}

impl Element for SourceLine {
    type RequestLayoutState = ();
    type PrepaintState = Option<Rc<WrappedLine>>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, _: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (view, ix, look, cell) = (self.view.clone(), self.ix, self.look.clone(), self.cell.clone());
        let id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(640.0),
            });
            let w = view.read(cx).shape(ix, width, &look, window);
            let rows = w.wrap_boundaries().len() + 1;
            *cell.borrow_mut() = Some(w);
            size(width, look.line_h * rows as f32)
        });
        (id, ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Option<Rc<WrappedLine>> {
        let cached = self.cell.borrow().clone();
        Some(match cached {
            Some(w) if w.wrap_width.is_none_or(|ww| ww == bounds.size.width) => w,
            _ => self.view.read(cx).shape(self.ix, bounds.size.width, &self.look, window),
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
        let look = &self.look;
        let (r, sel, head, caret_here, wrap_w, painted, rev, find) = {
            let v = self.view.read(cx);
            if self.ix >= v.buf.lines() {
                return;
            }
            let head = v.buf.head;
            let focused = v.focus.is_focused(window) && v.buf.line_of(head) == self.ix;
            (v.buf.line_range(self.ix), v.buf.sel(), head, focused, v.wrap_w.clone(), v.painted.clone(), v.rev, v.find_hits.clone())
        };
        let rows = SourceView::rows(&w);
        // A stretch of the line on its rows (past the end when it runs on).
        let band = |a: usize, b: usize, runs_on: bool, color: Hsla, window: &mut Window| {
            for row in 0..rows.len() - 1 {
                let (rs, re) = (rows[row], rows[row + 1]);
                let last_row = row + 2 == rows.len();
                if b < rs || a > re || (a == re && !last_row) {
                    continue;
                }
                let x0 = SourceView::x_in_row(&w, &rows, row, a.max(rs));
                let x1 = if last_row && runs_on { bounds.size.width } else { SourceView::x_in_row(&w, &rows, row, b.min(re)) };
                if x1 > x0 {
                    let top = bounds.top() + look.line_h * row as f32;
                    window.paint_quad(fill(Bounds { origin: point(bounds.left() + x0, top), size: size(x1 - x0, look.line_h) }, color));
                }
            }
        };
        // The find bar's matches on this line.
        if let Some((hits, current)) = &find {
            let first = hits.partition_point(|h| h.end <= r.start);
            for (i, h) in hits.iter().enumerate().skip(first).take_while(|(_, h)| h.start < r.end) {
                let color = if *current == Some(i) { crate::find::current_match_bg() } else { crate::find::match_bg() };
                band(h.start.max(r.start) - r.start, h.end.min(r.end) - r.start, false, color, window);
            }
        }
        if sel.start < sel.end && sel.start <= r.end && sel.end >= r.start {
            band(sel.start.max(r.start) - r.start, sel.end.min(r.end) - r.start, sel.end > r.end, look.selection, window);
        }
        let _ = w.paint(bounds.origin, look.line_h, TextAlign::Left, None, window, cx);
        if caret_here {
            let rel = head - r.start;
            let row = SourceView::row_of(&rows, rel);
            let x = SourceView::x_in_row(&w, &rows, row, rel);
            let caret_h = look.size * CARET_EM;
            let y = bounds.top() + look.line_h * row as f32 + (look.line_h - caret_h) / 2.0;
            #[cfg(all(windows, feature = "shot"))]
            crate::script::latency::painted_head(self.view.entity_id(), || (
                crate::script::latency::Head::Source(head),
                Bounds::new(point(bounds.left() + x, y), size(px(CARET_W), caret_h)),
                !sel.is_empty(),
            ));
            window.paint_quad(fill(Bounds { origin: point(bounds.left() + x, y), size: size(px(CARET_W), caret_h) }, look.ink));
        }
        wrap_w.set(bounds.size.width);
        painted.record(rev, |lines| {
            lines.insert(self.ix, (bounds, w));
        });
    }
}

impl Render for SourceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "shot")]
        SOURCE_RENDER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.leave_subs.is_none() {
            let focus = self.focus.clone();
            let blur = cx.on_blur(&focus, window, |v, window, cx| {
                v.end_drag();
                let committed = v.commit_composition(cx);
                if v.sync.take().is_some() || committed {
                    let ed = v.editor.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = ed.update(cx, |e, cx| {
                            e.commit_pending_source(cx);
                        });
                    });
                }
            });
            let activation = cx.observe_window_activation(window, |v, window, _| {
                if !window.is_window_active() {
                    v.end_drag();
                }
            });
            self.leave_subs = Some([blur, activation]);
        }
        if let Some((style, inset, cover)) = self
            .editor
            .upgrade()
            .and_then(|ed| ed.read(cx).modes.take_source_layout())
        {
            self.set_style(style);
            self.set_top_inset(inset, cover);
        }
        let _ = self.sync_toolbar_mirror(cx);
        self.ensure_kinds();
        self.pull_find(cx);
        self.sync_painted(window.scale_factor());
        let look = look(&self.style);
        let gutter_w = self.gutter_width(&look, window);
        let (gutter, gutter_rule) = crate::theme::chrome_surface(
            "source-gutter-theme", |p| p.panel, window, cx,
        );
        let this = cx.entity();
        let rows = this.clone();
        let rows_look = look.clone();
        let post = this.clone();
        div()
            .id("source-view")
            .key_context("SourceView")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(look.paper)
            .text_color(look.ink)
            .cursor(gpui::CursorStyle::IBeam)
            .on_action(cx.listener(|v, _: &Backspace, _, cx| {
                if v.plain_text || !v.markdown_key(|b| crate::sourceedit::delete_markup(&b.text, b.anchor, b.head), cx) {
                    let r = if v.buf.has_sel() { v.buf.sel() } else { v.buf.prev(v.buf.head)..v.buf.head };
                    if !r.is_empty() {
                        v.replace_recorded(r, "", crate::sourcebuf::Kind::Deleting, Instant::now(), cx);
                    }
                }
            }))
            .on_action(cx.listener(|v, _: &Delete, _, cx| {
                let r = if v.buf.has_sel() { v.buf.sel() } else { v.buf.head..v.buf.next(v.buf.head) };
                if !r.is_empty() {
                    v.replace_recorded(r, "", crate::sourcebuf::Kind::Deleting, Instant::now(), cx);
                }
            }))
            .on_action(cx.listener(|v, _: &Enter, _, cx| {
                if v.plain_text || v.buf.has_sel() {
                    v.insert_recorded("\n", cx);
                } else if !v.markdown_key(|b| crate::sourceedit::continue_markup(&b.text, b.head, b.eol), cx) {
                    let line_break = format!("\n{}", crate::sourceedit::leading_blanks(&v.buf.text, v.buf.head));
                    v.insert_recorded(&line_break, cx);
                }
            }))
            .on_action(cx.listener(|v, _: &ShiftEnter, _, cx| v.insert_recorded("\n", cx)))
            .on_action(cx.listener(|v, _: &ToggleBold, _, cx| v.format(Format::Bold, cx)))
            .on_action(cx.listener(|v, _: &ToggleItalic, _, cx| v.format(Format::Italic, cx)))
            .on_action(cx.listener(|v, _: &FormatCode, _, cx| v.format(Format::Code, cx)))
            .on_action(cx.listener(|v, _: &crate::editor::toolbar::ToggleDetails, _, cx| {
                v.markdown_key(|b| Some(crate::editor::toolbar::markdown::details(b)), cx);
            }))
            .on_action(cx.listener(|v, _: &crate::editor::toolbar::InsertFootnote, _, cx| {
                v.markdown_key(|b| Some(crate::editor::toolbar::markdown::footnote(b)), cx);
            }))
            .on_action(cx.listener(|v, _: &crate::editor::CloseFind, _, cx| {
                if v.cancel_composition(cx) {
                    return;
                }
                cx.propagate();
            }))
            .on_action(cx.listener(|v, _: &crate::find::OpenReplace, window, cx| {
                v.commit_composition(cx);
                let ed = v.editor.clone();
                window.defer(cx, move |w, cx| {
                    let _ = ed.update(cx, |e, cx| e.open_find_replace(w, cx));
                });
            }))
            .on_action(cx.listener(|v, _: &EditLink, window, cx| {
                if v.read_only || v.plain_text {
                    return;
                }
                v.commit_composition(cx);
                let ed = v.editor.clone();
                window.defer(cx, move |w, cx| {
                    let _ = ed.update(cx, |e, cx| {
                        e.source_pane_used();
                        e.open_source_link_form(w, cx);
                    });
                });
            }))
            .on_action(cx.listener(|v, _: &Tab, _, cx| v.tab_key(1, cx)))
            .on_action(cx.listener(|v, _: &ShiftTab, _, cx| v.tab_key(-1, cx)))
            .on_action(cx.listener(|v, _: &IndentLines, _, cx| v.indent_key(true, cx)))
            .on_action(cx.listener(|v, _: &OutdentLines, _, cx| v.indent_key(false, cx)))
            .on_action(cx.listener(|v, _: &DeleteWordLeft, _, cx| {
                let r = if v.buf.has_sel() {
                    v.buf.sel()
                } else {
                    v.buf.word_edge(v.buf.head, false)..v.buf.head
                };
                if !r.is_empty() {
                    v.replace_recorded(r, "", crate::sourcebuf::Kind::Deleting, Instant::now(), cx);
                }
            }))
            .on_action(cx.listener(|v, _: &DeleteWordRight, _, cx| {
                let r = if v.buf.has_sel() {
                    v.buf.sel()
                } else {
                    v.buf.head..v.buf.word_edge(v.buf.head, true)
                };
                if !r.is_empty() {
                    v.replace_recorded(r, "", crate::sourcebuf::Kind::Deleting, Instant::now(), cx);
                }
            }))
            .on_action(cx.listener(|v, _: &Left, _, cx| v.sideways(false, false, cx)))
            .on_action(cx.listener(|v, _: &Right, _, cx| v.sideways(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectLeft, _, cx| v.sideways(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectRight, _, cx| v.sideways(true, true, cx)))
            .on_action(cx.listener(|v, _: &Up, w, cx| v.vertical(false, false, w, cx)))
            .on_action(cx.listener(|v, _: &Down, w, cx| v.vertical(true, false, w, cx)))
            .on_action(cx.listener(|v, _: &SelectUp, w, cx| v.vertical(false, true, w, cx)))
            .on_action(cx.listener(|v, _: &SelectDown, w, cx| v.vertical(true, true, w, cx)))
            .on_action(cx.listener(|v, _: &Home, w, cx| v.row_edge(false, false, w, cx)))
            .on_action(cx.listener(|v, _: &End, w, cx| v.row_edge(true, false, w, cx)))
            .on_action(cx.listener(|v, _: &SelectHome, w, cx| v.row_edge(false, true, w, cx)))
            .on_action(cx.listener(|v, _: &SelectEnd, w, cx| v.row_edge(true, true, w, cx)))
            .on_action(cx.listener(|v, _: &PageUp, w, cx| v.page(false, false, w, cx)))
            .on_action(cx.listener(|v, _: &PageDown, w, cx| v.page(true, false, w, cx)))
            .on_action(cx.listener(|v, _: &SelectPageUp, w, cx| v.page(false, true, w, cx)))
            .on_action(cx.listener(|v, _: &SelectPageDown, w, cx| v.page(true, true, w, cx)))
            .on_action(cx.listener(|v, _: &DocStart, _, cx| v.go(0, false, cx)))
            .on_action(cx.listener(|v, _: &DocEnd, _, cx| { let n = v.buf.text.len(); v.go(n, false, cx) }))
            .on_action(cx.listener(|v, _: &SelectDocStart, _, cx| v.go(0, true, cx)))
            .on_action(cx.listener(|v, _: &SelectDocEnd, _, cx| { let n = v.buf.text.len(); v.go(n, true, cx) }))
            .on_action(cx.listener(|v, _: &WordLeft, _, cx| v.word(false, false, cx)))
            .on_action(cx.listener(|v, _: &WordRight, _, cx| v.word(true, false, cx)))
            .on_action(cx.listener(|v, _: &SelectWordLeft, _, cx| v.word(false, true, cx)))
            .on_action(cx.listener(|v, _: &SelectWordRight, _, cx| v.word(true, true, cx)))
            .on_action(cx.listener(|v, _: &SelectAll, _, cx| v.select_all_text(cx)))
            .on_action(cx.listener(|v, _: &Copy, _, cx| { v.copy(false, cx); }))
            .on_action(cx.listener(|v, _: &Cut, _, cx| { v.copy(true, cx); }))
            .on_action(cx.listener(|v, _: &Paste, _, cx| v.paste(cx)))
            .on_action(cx.listener(|v, _: &crate::htmlclip::PastePlain, _, cx| v.paste_plain(cx)))
            .on_action(cx.listener(|v, _: &Undo, _, cx| v.edit_history(false, cx)))
            .on_action(cx.listener(|v, _: &Redo, _, cx| v.edit_history(true, cx)))
            .on_action(cx.listener(|v, _: &Save, window, cx| v.save_source(window, cx)))
            .on_action(cx.listener(|v, _: &SourceSave, window, cx| v.save_source(window, cx)))
            .on_action(cx.listener(|v, _: &crate::ctxmenu::OpenContextMenu, w, cx| {
                v.open_ctx_menu_at_caret(w, cx);
            }))
            .on_scroll(cx.listener(|v, _, window, cx| {
                let _ = v.editor.update(cx, |e, cx| {
                    e.close_ctx_menu(false, window, cx);
                    if e.source_pane_used() {
                        cx.notify();
                    }
                });
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, w, cx| v.mouse_down(ev, w, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|v, ev: &MouseDownEvent, w, cx| v.right_mouse_down(ev, w, cx)))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, w, cx| v.mouse_move(ev, w, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            // The line numbers' column, down the whole view (`.cm-gutters`).
            .child(div().absolute().top_0().bottom_0().left_0().w(gutter_w).bg(gutter).border_r_1().border_color(gutter_rule))
            .child(
                list(self.list.clone(), move |ix, _, cx| {
                    let v = rows.read(cx);
                    v.render_row(&rows, ix, &rows_look, gutter_w)
                })
                .size_full(),
            )
            .child(crate::smooth_scroll::wheel_for_scroller(
                "source-smooth",
                self.list.clone(),
                self.smooth.clone(),
                Some({
                    let ed = self.editor.clone();
                    let view = cx.weak_entity();
                    Rc::new(move |window, cx| {
                        let _ = view.update(cx, |v, cx| {
                            if v.dragging && !v.following_scroll {
                                v.follow_scroll(None, window, cx);
                            }
                        });
                        let _ = ed.update(cx, |e, cx| {
                            if e.source_pane_used() {
                                cx.notify();
                            }
                        });
                    })
                }),
            ))
            .child(self.scrollbar.render(self.list.clone(), look.ink, self.smooth.clone()))
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hit, window, cx| {
                        // Asked while capturing, as the editor does, before the list scrolls.
                        let zoomer = post.read(cx).editor.clone();
                        crate::smooth_scroll::on_ctrl_wheel_zoom(window, hit, move |step, window, cx| {
                            let _ = zoomer.update(cx, |e, cx| {
                                e.dismiss_link_preview(false, cx);
                                e.close_ctx_menu(true, window, cx);
                                e.step_body_size(step, cx);
                            });
                        });
                        let focus = post.read(cx).focus.clone();
                        if focus.is_focused(window) {
                            window.handle_input(&focus, ElementInputHandler::new(bounds, post.clone()), cx);
                        }
                        let mover = post.downgrade();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if crate::smooth_scroll::is_capture(phase) {
                                let _ = mover.update(cx, |v, cx| v.drag_edge(ev, window, cx));
                            }
                        });
                        post.update(cx, |v, cx| v.after_paint(window, cx));
                    },
                )
                .absolute()
                // Without a place it would come to lie below the list, outside the view.
                .top_0()
                .left_0()
                .size_full(),
            )
    }
}

// --- The input method, on the caret's line ----------------------------------------

pub(crate) fn to16(s: &str, at: usize) -> usize {
    s[..clamp_char_boundary(s, at)].encode_utf16().count()
}

pub(crate) fn from16(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.len()
}

pub(crate) fn ime_compose_into(
    buf: &mut Buffer,
    compose: &mut Option<(usize, String, (usize, usize))>,
    r: Range<usize>,
    s: &str,
) -> (Range<usize>, Splice) {
    let r = clamp_range(&buf.text, r);
    if compose.is_none() {
        *compose = Some((r.start, buf.text[r.clone()].to_string(), (buf.anchor, buf.head)));
    }
    let new_r = r.start..r.start + s.len();
    let splice = buf.replace_raw(r, s);
    (new_r, splice)
}

pub(crate) fn ime_commit(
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
                let m = clamp_range(&buf.text, m);
                buf.text[m].to_string()
            })
            .unwrap_or_default();
        let at = clamp_char_boundary(&buf.text, at);
        let before = (clamp_char_boundary(&buf.text, before.0), clamp_char_boundary(&buf.text, before.1));
        buf.record_composition(at, old, new, before, Instant::now());
    }
    *marked = None;
    true
}

pub(crate) fn ime_cancel(
    buf: &mut Buffer,
    marked: &mut Option<Range<usize>>,
    compose: &mut Option<(usize, String, (usize, usize))>,
) -> Option<Splice> {
    if marked.is_none() && compose.is_none() {
        return None;
    }
    let m = marked.take();
    let c = compose.take();
    match (m, c) {
        (Some(m), Some((_, old, (orig_anchor, orig_head)))) => {
            let m = clamp_range(&buf.text, m);
            let splice = buf.replace_raw(m, &old);
            buf.anchor = clamp_char_boundary(&buf.text, orig_anchor);
            buf.head = clamp_char_boundary(&buf.text, orig_head);
            Some(splice)
        }
        (None, Some((at, old, (orig_anchor, orig_head)))) => {
            let at = clamp_char_boundary(&buf.text, at);
            let splice = buf.replace_raw(at..at, &old);
            buf.anchor = clamp_char_boundary(&buf.text, orig_anchor);
            buf.head = clamp_char_boundary(&buf.text, orig_head);
            Some(splice)
        }
        (Some(m), None) => {
            let m = clamp_range(&buf.text, m);
            Some(buf.replace_raw(m, ""))
        }
        (None, None) => None,
    }
}

impl SourceView {
    /// The line the input method sees: the composition's, else the caret's.
    fn ime_line(&self) -> Range<usize> {
        let at = self.marked.as_ref().map(|m| m.start).unwrap_or(self.buf.head);
        let at = clamp_char_boundary(&self.buf.text, at);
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

    fn compose_into(&mut self, r: Range<usize>, s: &str) -> Range<usize> {
        let (new_r, splice) = ime_compose_into(&mut self.buf, &mut self.compose, r, s);
        self.splice(splice);
        new_r
    }

    fn take_ime_edit(&self) -> Option<SourceCompositionEdit> {
        let (at, old, before_sel) = self.compose.as_ref()?;
        let new_range = self
            .marked
            .as_ref()
            .map(|m| clamp_range(&self.buf.text, m.clone()))
            .unwrap_or_else(|| {
                let c = clamp_char_boundary(&self.buf.text, *at);
                c..c
            });
        let new = &self.buf.text[new_range.clone()];
        if old == new {
            return None;
        }
        let mut before_text = self.buf.text.clone();
        before_text.replace_range(new_range, old);
        let kind = if old.is_empty() {
            crate::sourcebuf::Kind::Typing
        } else {
            crate::sourcebuf::Kind::Other
        };
        Some(SourceCompositionEdit {
            kind,
            at: clamp_char_boundary(&self.buf.text, *at),
            old_len: old.len(),
            new_len: new.len(),
            before_sel: *before_sel,
            before_text,
        })
    }

    fn commit(&mut self) -> bool {
        #[cfg(windows)]
        { self.native_preedit = None; }
        ime_commit(&mut self.buf, &mut self.marked, &mut self.compose)
    }

    /// Commits the open composition as one edit with its undo step. When
    /// nothing was committed, the editor is told only if `always`. True when
    /// a composition was committed.
    fn commit_edit(&mut self, always: bool, cx: &mut Context<Self>) -> bool {
        let ime = self.take_ime_edit();
        if !self.commit() {
            if always {
                self.edit(None, |_| {}, cx);
            }
            return false;
        }
        let undo = ime.map(|ed| SourceUndo {
            kind: ed.kind,
            at: ed.at,
            old_len: ed.old_len,
            new_len: ed.new_len,
            now: Instant::now(),
            before_sel: ed.before_sel,
            before_text: Some(ed.before_text),
        });
        self.edit(undo, |_| {}, cx);
        true
    }

    // Only local commits end the OS preedit. A native result or unmark
    // already ended it and goes straight to commit_edit.
    #[cfg(windows)]
    fn end_native_preedit(&mut self, cx: &mut Context<Self>) {
        if self.marked.is_some() && let Some(ime) = self.native_preedit.take() {
            cx.spawn(async move |_, _| ime.cancel()).detach();
        }
    }

    pub(crate) fn commit_composition(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(windows)]
        self.end_native_preedit(cx);
        self.commit_edit(false, cx)
    }

    pub(crate) fn commit_composition_for_editor(&mut self, cx: &mut Context<Self>) -> Option<SourceCompositionEdit> {
        #[cfg(windows)]
        self.end_native_preedit(cx);
        let edit = self.take_ime_edit();
        if self.commit() {
            self.rev += 1;
            self.sync = None;
            cx.notify();
            edit
        } else {
            None
        }
    }

    pub(crate) fn cancel_composition(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(windows)]
        { self.native_preedit = None; }
        if let Some(splice) = ime_cancel(&mut self.buf, &mut self.marked, &mut self.compose) {
            self.splice(splice);
            self.edit(None, |_| {}, cx);
            true
        } else {
            false
        }
    }
}

impl EntityInputHandler for SourceView {
    fn text_for_range(&mut self, r16: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let r = clamp_range(&self.buf.text, self.abs(&r16));
        actual.replace(self.rel16(&r));
        Some(self.buf.text[r].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let l = self.ime_line();
        let sel = self.buf.sel();
        let r = if sel.start >= l.start && sel.end <= l.end { sel } else { self.buf.head..self.buf.head };
        Some(UTF16Selection { range: self.rel16(&r), reversed: self.buf.anchor > self.buf.head })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.rel16(m))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only { return; }
        self.commit_edit(false, cx);
    }

    fn replace_text_in_range(&mut self, r16: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only { return; }
        // Later moves leave the new text (or its composition) alone.
        self.flush_drag(cx);
        self.dragging = false;
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        let r = clamp_range(&self.buf.text, r);
        if self.compose.is_some() {
            let text = self.buf.normalize(text);
            let new_r = self.compose_into(r, &text);
            self.marked = Some(new_r);
            self.commit_edit(true, cx);
            return;
        }
        self.marked = None;
        if r == self.buf.sel() {
            self.insert_recorded(text, cx);
        } else {
            let t = self.buf.normalize(text);
            self.replace_recorded(r, &t, crate::sourcebuf::Kind::Typing, Instant::now(), cx);
        }
    }

    fn replace_and_mark_text_in_range(&mut self, r16: Option<Range<usize>>, text: &str, new_sel: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        if self.read_only { return; }
        // Later moves leave the new text (or its composition) alone.
        self.flush_drag(cx);
        self.dragging = false;
        let text = text.replace(['\r', '\n'], " ");
        if text.is_empty() {
            self.cancel_composition(cx);
            return;
        }
        let r = r16.map(|r| self.abs(&r)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.buf.sel());
        #[cfg(windows)]
        { self.native_preedit = crate::win_ime::Composition::current(); }
        let new_r = self.compose_into(r, &text);
        self.marked = Some(new_r.clone());
        if let Some(ns) = new_sel {
            let s = &text;
            let a = new_r.start + from16(s, ns.start);
            let b = new_r.start + from16(s, ns.end);
            self.buf.anchor = a;
            self.buf.head = b;
        }
        self.edit(None, |_| {}, cx);
    }

    fn bounds_for_range(&mut self, r16: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let painted = self.painted.get(self.rev)?;
        let r = self.abs(&r16);
        let line = self.buf.line_of(r.start);
        let (b, w) = painted.get(&line).cloned()?;
        drop(painted);
        let line_h = look(&self.style).line_h;
        let p = w.position_for_index(r.start - self.buf.starts[line], line_h)?;
        Some(Bounds { origin: b.origin + p, size: size(px(2.0), line_h) })
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let at = self.index_at(p)?;
        let l = self.ime_line();
        (at >= l.start && at <= l.end).then(|| to16(&self.buf.text[l.clone()], at - l.start))
    }
}

// --- Find in Source: the editor's find bar over the text ----------------------

impl Editor {
    pub(crate) fn selection_seed_source(
        &self,
        trim: bool,
        max_utf16: usize,
        cx: &App,
    ) -> Option<String> {
        let src = self.modes.source.as_ref()?;
        let b = &src.read(cx).buf;
        let selected = b.text.get(b.sel())?;
        let text = if trim {
            marklore_index::js::trim(selected)
        } else {
            selected
        };
        (!text.is_empty()
            && !text.contains(['\n', '\r'])
            && marklore_index::js::len16(text) <= max_utf16)
            .then(|| text.to_string())
    }

    /// Ctrl+F in Source (or split source pane): the query from a short one-line
    /// selection, as CodeMirror's search takes it (up to 100 UTF-16 units).
    /// Returns `true` when source targeting handled seeding (so caller should not
    /// overwrite with a rendered selection unless `!self.editable` and source had no selection).
    pub(crate) fn seed_find_from_source(&mut self, target_source: bool, cx: &mut Context<Editor>) -> bool {
        if !target_source || self.modes.source.is_none() {
            return false;
        }
        if let Some(selected) = self.selection_seed_source(false, 100, cx) {
            self.find_input.update(cx, |input, cx| input.set_text(&selected, cx));
            return true;
        }
        self.editable
    }

    /// The bar's matches in Source (or split source pane): the hits, whether
    /// capped, the current one (the first at or after the caret, or the one
    /// before an edit), whether the bar has moved to one, and whether regex
    /// compilation failed. `None` when targeting the rendered document.
    pub(crate) fn source_find(&self, query: &str, old: &crate::find::FindState, from_caret: bool, cx: &App) -> Option<(Vec<Range<usize>>, bool, Option<usize>, bool, bool)> {
        if !(self.modes.is_source() || (self.is_split_shown() && old.source_target)) || self.modes.source.is_none() {
            return None;
        }
        const MAX: usize = crate::find::MAX_MATCHES;
        let compiled = crate::find_replace::CompiledQuery::compile(query, old.options());
        if compiled.is_invalid() {
            return Some((Vec::new(), false, None, false, true));
        }
        let mut hits = compiled.find_in(&self.modes.source_text.borrow(), MAX + 1);
        let capped = hits.len() > MAX;
        hits.truncate(MAX);
        // Typing in the bar reads the caret; an edit in the text (the view
        // busy) keeps the match it was on.
        let at = if from_caret {
            self.modes.source.as_ref().map(|s| s.read(cx).buf.sel().start).unwrap_or(0)
        } else {
            old.current.and_then(|i| old.source.as_ref()?.get(i)).map(|r| r.start).unwrap_or(0)
        };
        let current = (!hits.is_empty()).then(|| hits.iter().position(|r| r.start >= at).unwrap_or(0));
        let navigated = !query.is_empty() && !hits.is_empty() && (from_caret || old.navigated);
        Some((hits, capped, current, navigated, false))
    }

    pub(crate) fn source_replace_one(&mut self, window: &mut Window, cx: &mut Context<Editor>) {
        let (Some(f), Some(src)) = (self.find.as_ref(), self.modes.source.clone()) else {
            return;
        };
        if f.invalid_regex {
            return;
        }
        let Some(hits) = f.source.as_ref() else {
            return;
        };
        if hits.is_empty() {
            return;
        }
        let Some(cur) = f.current else {
            self.step_find(true, window, cx);
            return;
        };
        let Some(range) = hits.get(cur).cloned() else {
            return;
        };
        let query_text = self.find_input.read(cx).text.clone();
        let replace_template = f.replace_input.read(cx).text.clone();
        let compiled = crate::find_replace::CompiledQuery::compile(&query_text, f.options());
        let (repl, before_text, before_sel) = {
            let s = src.read(cx);
            let text = s.text();
            if range.end > text.len()
                || !text.is_char_boundary(range.start)
                || !text.is_char_boundary(range.end)
            {
                return;
            }
            (
                compiled.expand_replacement(&text[range.clone()], &replace_template),
                text.to_string(),
                (s.buf.anchor, s.buf.head),
            )
        };
        let (r_start, r_old_len) = (range.start, range.len());
        if src.update(cx, |s, cx| s.apply_replace_from_editor(range, &repl, None, true, cx)) {
            self.record_source_edit(
                crate::sourcebuf::Kind::Other,
                r_start,
                r_old_len,
                repl.len(),
                std::time::Instant::now(),
                before_sel,
                || before_text,
            );
            self.source_replaced();
            self.refresh_find(true, cx);
            self.scroll_to_current_match(window);
            cx.notify();
        }
    }

    pub(crate) fn source_replace_all(&mut self, _window: &mut Window, cx: &mut Context<Editor>) {
        let (Some(f), Some(src)) = (self.find.as_ref(), self.modes.source.clone()) else {
            return;
        };
        if f.invalid_regex {
            return;
        }
        let query_text = self.find_input.read(cx).text.clone();
        let replace_template = f.replace_input.read(cx).text.clone();
        let compiled = crate::find_replace::CompiledQuery::compile(&query_text, f.options());
        if matches!(
            compiled,
            crate::find_replace::CompiledQuery::Empty
                | crate::find_replace::CompiledQuery::InvalidRegex
        ) {
            return;
        }
        let built = {
            let s = src.read(cx);
            let hits = compiled.find_in(s.text(), usize::MAX);
            crate::find_replace::build_source_replace_all(
                s.text(),
                &hits,
                &compiled,
                &replace_template,
                s.buf.eol,
            )
            .map(|res| (res, s.text().to_string(), (s.buf.anchor, s.buf.head)))
        };
        if let Some(((span, replacement, caret), before_text, before_sel)) = built
            && {
                let (s_start, s_old_len) = (span.start, span.len());
                if src.update(cx, |s, cx| s.apply_replace_from_editor(span, &replacement, Some(caret), false, cx)) {
                    self.record_source_edit(
                        crate::sourcebuf::Kind::Other,
                        s_start,
                        s_old_len,
                        replacement.len(),
                        std::time::Instant::now(),
                        before_sel,
                        || before_text,
                    );
                    true
                } else {
                    false
                }
            }
        {
            self.source_replaced();
            self.refresh_find(false, cx);
            cx.notify();
        }
    }

    /// Selects the Source match containing or following the current caret.
    pub(crate) fn select_source_match_at_caret(&mut self, cx: &App) {
        let (Some(src), Some(f)) = (&self.modes.source, &mut self.find) else {
            return;
        };
        let Some(hits) = f.source.as_ref() else {
            return;
        };
        let at = src.read(cx).buf.sel().start;
        if let Some(ix) = hits
            .iter()
            .position(|r| r.start <= at && at < r.end)
            .or_else(|| hits.iter().position(|r| r.start >= at))
        {
            f.current = Some(ix);
            f.navigated = true;
        }
    }

    /// The bar closed after moving through matches: the current one
    /// selected in the text. False outside Source.
    pub(crate) fn select_source_match(&mut self, f: &crate::find::FindState, cx: &mut Context<Editor>) -> bool {
        let (Some(hits), Some(src)) = (f.source.as_ref(), self.modes.source.clone()) else { return false };
        if let Some(r) = f.current.and_then(|i| hits.get(i)).cloned() {
            src.update(cx, |s, cx| {
                s.select_range_quiet(r.start, r.end, cx);
            });
        }
        true
    }
}

/// 1-based `(line, col)` of the caret in `buf` (character count on the line).
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn caret_line_col(buf: &Buffer) -> (usize, usize) {
    let head = clamp_char_boundary(&buf.text, buf.head);
    let line = buf.line_of(head);
    let start = buf.starts[line];
    let col = buf.text[start..head].chars().count() + 1;
    (line + 1, col)
}

/// The caret position as Electron keeps it for screen readers (`#editor-position`,
/// not shown: Electron removes the visible pane caption, `src/editing.js`).
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn caption_text(buf: &Buffer) -> String {
    let (line, col) = caret_line_col(buf);
    marklore_core::i18n::tf!("MARKDOWN · 行 {line}, 列 {col}", line => line, col => col)
}

/// `source-state` in scripts.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) fn state(v: &SourceView) -> String {
    let sel = v.buf.sel();
    format!(
        "lines={} len={} eol={} caret={} sel={}..{} line={} marked={:?}",
        v.buf.lines(),
        v.buf.text.len(),
        if v.buf.eol == "\r\n" { "crlf" } else { "lf" },
        v.buf.head,
        sel.start,
        sel.end,
        v.buf.line_of(v.buf.head) + 1,
        v.marked
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tones(line: &str) -> String {
        attrs(line, LineKind::Text).iter().map(|a| match (a.tone, a.bold, a.italic, a.strike) {
            (1, _, _, _) => 'm',
            (2, _, _, _) => 'l',
            (_, true, _, _) => 'b',
            (_, _, true, _) => 'i',
            (_, _, _, true) => 's',
            _ => '.',
        }).collect()
    }

    #[test]
    fn markdown_marks_take_the_comment_colour() {
        assert_eq!(tones("## Head"), "mmbbbbb");
        assert_eq!(tones("- a **b** c"), "m...mmbmm..");
        assert_eq!(tones("> *x* ~~y~~"), "m.mim.mmsmm");
        assert_eq!(tones("see [a](b) `c`"), "....mlmmlm.m.m");
        assert_eq!(tones("1. x"), "mm..");
        assert_eq!(tones("2 * 3 * 4"), ".........");
        assert_eq!(tones("---"), "...");
    }

    #[test]
    fn fences_are_found_line_by_line() {
        let b = Buffer::new("a\n```rust\nlet *x* = 1;\n```\n~~~\nopen".to_string());
        assert_eq!(line_kinds(&b), vec![LineKind::Text, LineKind::Fence, LineKind::Code, LineKind::Fence, LineKind::Fence, LineKind::Code]);
        let f = attrs("```rust", LineKind::Fence);
        assert_eq!((f[0].tone, f[3].tone), (1, 3));
        assert!(attrs("let *x*", LineKind::Code).iter().all(|a| *a == Attr::default()));
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let s = "a中😀b";
        assert_eq!(to16(s, s.len()), 5);
        assert_eq!(from16(s, 2), 4);
        assert_eq!(from16(s, 4), 8);
    }

    #[test]
    fn center_row_shift_aligns_wrapped_row_to_viewport_midpoint() {
        // Viewport top=100, bottom=500 -> midpoint=300; line_h=20.
        // Word at row top=410 (center 420) needs +120px downward scroll.
        assert_eq!(SourceView::center_row_shift(410.0, 20.0, 100.0, 500.0), 120.0);
        // Word already centered at top=290 (center 300) needs 0px.
        assert_eq!(SourceView::center_row_shift(290.0, 20.0, 100.0, 500.0), 0.0);
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_jump_ends_the_glide_and_lets_go_of_the_thumb() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let text: String = (0..50).map(|i| format!("line {i}\n")).collect();
            let ed = crate::editor::state_tests::test_editor("a.md".into(), &text, cx);
            let src = ed.update(cx, |e, cx| {
                e.modes.mode = crate::modes::Mode::Edit;
                e.modes.rich_blocked = true;
                e.apply_edit_split_settings(window, cx);
                e.modes.source.clone().unwrap()
            });
            let at = text.find("line 20").unwrap();
            // The new text comes last: the offset is one in the old text.
            for jump in ["offset", "caret", "quiet", "lines", "range", "text"] {
                src.update(cx, |s, cx| {
                    s.list.scroll_to(ListOffset::default());
                    s.scrollbar.hold_for_test(&s.list, &s.smooth);
                    let glide = s.smooth.generation();
                    match jump {
                        "offset" => s.show_offset(at),
                        "caret" => s.show_caret_at(at),
                        "quiet" => s.scroll_to_offset_quiet(at),
                        "lines" => s.scroll_by_lines(20, cx),
                        "range" => s.select_range_and_center(at, at + 4, cx),
                        _ => s.set_text(format!("{text}more\n"), cx),
                    }
                    assert!(!s.scrollbar.is_held(), "{jump}: the thumb is let go");
                    assert_ne!(s.smooth.generation(), glide, "{jump}: the glide ends");
                    assert_eq!(s.top_line(), if jump == "text" { 0 } else { 20 }, "{jump}");
                });
            }
            // The page stays where it is: so do the thumb and the glide.
            src.update(cx, |s, cx| {
                s.scrollbar.hold_for_test(&s.list, &s.smooth);
                let glide = s.smooth.generation();
                s.scroll_to_offset_quiet(s.top_offset());
                s.set_text(s.text().to_string(), cx);
                assert!(s.scrollbar.is_held());
                assert_eq!(s.smooth.generation(), glide);
            });
        });
    }

    #[test]
    fn validate_captured_source_range_checks_rev_bounds_and_utf8() {
        let s = "a中b";
        assert!(validate_captured_source_range(s, 3, 3, &(1..4)));
        assert!(validate_captured_source_range(s, 3, 3, &(4..5)));
        assert!(!validate_captured_source_range(s, 4, 3, &(1..4)));
        assert!(!validate_captured_source_range(s, 3, 3, &(4..1)));
        assert!(!validate_captured_source_range(s, 3, 3, &(1..6)));
        assert!(!validate_captured_source_range(s, 3, 3, &(2..4)));
        assert!(!validate_captured_source_range(s, 3, 3, &(1..3)));
    }

    #[test]
    fn caption_reports_one_based_line_and_char_column_including_cjk() {
        let mut b = Buffer::new("第一行\r\nab中c\n末行".to_string());
        assert_eq!(caret_line_col(&b), (1, 1));
        assert_eq!(caption_text(&b), "MARKDOWN · 行 1, 列 1");
        b.move_to("第一行".len(), false);
        assert_eq!(caret_line_col(&b), (1, 4));
        let line2_mid = b.starts[1] + "ab中".len();
        b.move_to(line2_mid, false);
        assert_eq!(caret_line_col(&b), (2, 4));
        assert_eq!(caption_text(&b), "MARKDOWN · 行 2, 列 4");
        b.move_to(b.text.len(), true);
        assert_eq!(caret_line_col(&b), (3, 3));
    }

    #[test]
    fn ime_cancel_restores_replaced_cjk_selection_and_to16_snaps_boundaries() {
        let s = "a中😀b";
        assert_eq!(to16(s, 2), 1);
        assert_eq!(to16(s, 6), 2);
        assert_eq!(to16(s, 99), 5);

        let mut b = Buffer::new("前缀甲乙后缀".to_string());
        let sel_start = "前缀".len();
        let sel_end = "前缀甲乙".len();
        b.move_to(sel_start, false);
        b.move_to(sel_end, true);
        let mut compose = None;

        // Start composing over selected "甲乙".
        let sel = b.sel();
        let (r1, _) = ime_compose_into(&mut b, &mut compose, sel, "zh");
        let (r2, _) = ime_compose_into(&mut b, &mut compose, r1, "zhong");
        let mut marked = Some(r2);
        assert_eq!(b.text, "前缀zhong后缀");

        // Cancel composition: must restore "甲乙" and original selection without pushing an undo step.
        assert!(ime_cancel(&mut b, &mut marked, &mut compose).is_some());
        assert_eq!(b.text, "前缀甲乙后缀");
        assert_eq!((b.anchor, b.head), (sel_start, sel_end));
        assert_eq!(marked, None);
        assert_eq!(compose, None);
        assert!(!b.can_undo());

        // Mid-UTF-8 marked range during commit must clamp rather than panic.
        b.move_to(sel_end, false);
        let (r3, _) = ime_compose_into(&mut b, &mut compose, sel_end..sel_end, "文");
        marked = Some(r3.start + 1..r3.end + 1);
        assert!(ime_commit(&mut b, &mut marked, &mut compose));
        assert_eq!(marked, None);
        assert_eq!(b.text, "前缀甲乙文后缀");
        assert!(b.undo().is_some());
        assert_eq!(b.text, "前缀甲乙后缀");

        // Shared buffer holds preedit immediately so flushing before save sees committed text.
        let shared = Rc::new(RefCell::new(String::from("abc")));
        let mut sb = Buffer::with_shared("abc".to_string(), shared.clone());
        let mut s_compose = None;
        let (sr, _) = ime_compose_into(&mut sb, &mut s_compose, 3..3, "你好");
        let mut s_marked = Some(sr);
        assert!(ime_commit(&mut sb, &mut s_marked, &mut s_compose));
        assert_eq!(s_marked, None);
        assert_eq!(*shared.borrow(), "abc你好");
    }

    #[test]
    fn incremental_fence_updates_match_full_scan() {
        let mut b = Buffer::new("intro\n```rust\ncode\n```\nafter".to_string());
        let mut kinds = Vec::with_capacity(b.lines());
        let mut after = Vec::with_capacity(b.lines());
        let mut open = FenceOpen::NONE;
        for i in 0..b.lines() {
            let (k, next) = step_fence(b.line(i), open);
            open = next;
            kinds.push(k);
            after.push(next);
        }

        // Edit inside a text line: fence exit unchanged, matches full scan.
        let (r, c) = b.replace(0..0, "X", crate::sourcebuf::Kind::Typing, Instant::now());
        assert_eq!(update_kinds_for_splice(&b, &mut kinds, &mut after, r, c), None);
        assert_eq!(kinds, line_kinds(&b));

        // Break the opening fence: rest of file flips from Code/Fence to Text.
        let fence_at = b.text.find("```rust").unwrap();
        let (r, c) = b.replace(fence_at..fence_at + 1, "x", crate::sourcebuf::Kind::Other, Instant::now());
        assert!(update_kinds_for_splice(&b, &mut kinds, &mut after, r, c).is_some());
        assert_eq!(kinds, line_kinds(&b));

        // Restore the opening fence and insert a nested tilde inside it.
        let (r, c) = b.replace(fence_at..fence_at + 1, "`", crate::sourcebuf::Kind::Other, Instant::now());
        assert!(update_kinds_for_splice(&b, &mut kinds, &mut after, r, c).is_some());
        assert_eq!(kinds, line_kinds(&b));

        let body_at = b.text.find("code").unwrap();
        let (r, c) = b.replace(body_at..body_at, "line1\n~~~\n", crate::sourcebuf::Kind::Other, Instant::now());
        update_kinds_for_splice(&b, &mut kinds, &mut after, r, c);
        assert_eq!(kinds, line_kinds(&b));
    }

    #[test]
    fn long_line_inline_attrs_is_linear_and_utf8_safe() {
        const RUNS: usize = 5;
        let check_linear = |label: &str, small: &str, large: &str| {
            let mut best_small = Duration::MAX;
            let mut best_large = Duration::MAX;
            for _ in 0..RUNS {
                let t0 = Instant::now();
                let a = std::hint::black_box(attrs(small, LineKind::Text));
                best_small = best_small.min(t0.elapsed());
                assert_eq!(a.len(), small.len());

                let t1 = Instant::now();
                let b = std::hint::black_box(attrs(large, LineKind::Text));
                best_large = best_large.min(t1.elapsed());
                assert_eq!(b.len(), large.len());
            }
            assert!(
                best_large < Duration::from_secs(2),
                "{label}: 4n took {best_large:?} (n took {best_small:?})"
            );
            assert!(
                best_large <= best_small.saturating_mul(10) + Duration::from_millis(5),
                "{label}: non-linear scaling: n={best_small:?}, 4n={best_large:?}"
            );
        };

        for pat in ["*a ", "[a ", "`a ", "<a "] {
            check_linear(pat, &pat.repeat(1_675), &pat.repeat(6_700));
        }
        check_linear(
            "stars",
            &format!("{}a**", "*".repeat(5_000)),
            &format!("{}a**", "*".repeat(20_000)),
        );

        // Multi-byte CJK spanning the 512-byte lookahead boundary must not panic.
        let cjk = format!("[{}](url) <{} > {}", "中".repeat(200), "字".repeat(200), "文".repeat(200));
        let a = attrs(&cjk, LineKind::Text);
        assert_eq!(a.len(), cjk.len());
    }

    #[test]
    fn shift_shaped_cache_preserves_and_shifts_untouched_lines() {
        let mut shaped: HashMap<usize, &'static str> =
            [(0, "L0"), (1, "L1"), (2, "L2"), (3, "L3"), (4, "L4")]
                .into_iter()
                .collect();
        // Same-line edit on line 2: invalidates only line 2.
        shift_shaped_cache(&mut shaped, 2..3, 1, 3);
        assert_eq!(shaped.get(&0), Some(&"L0"));
        assert_eq!(shaped.get(&1), Some(&"L1"));
        assert!(!shaped.contains_key(&2));
        assert_eq!(shaped.get(&3), Some(&"L3"));
        assert_eq!(shaped.get(&4), Some(&"L4"));

        // Insert 2 lines at line 1 (range 1..2 -> 3 lines, delta +2): lines 3..4 shift to 5..6.
        shift_shaped_cache(&mut shaped, 1..2, 3, 4);
        assert_eq!(shaped.get(&0), Some(&"L0"));
        assert!(!shaped.contains_key(&1));
        assert!(!shaped.contains_key(&2));
        assert!(!shaped.contains_key(&3));
        assert_eq!(shaped.get(&5), Some(&"L3"));
        assert_eq!(shaped.get(&6), Some(&"L4"));

        // Delete lines 2..4 -> 1 line (delta -1) with fence extra invalidating up to 6.
        shaped.insert(7, "L5");
        shift_shaped_cache(&mut shaped, 2..4, 1, 6);
        assert_eq!(shaped.get(&0), Some(&"L0"));
        assert!(!shaped.contains_key(&5));
        assert_eq!(shaped.get(&6), Some(&"L5"));
    }

    #[test]
    fn bounds_intersects_viewport_rejects_offscreen_and_empty_viewports() {
        let vp = Bounds::new(point(px(0.0), px(80.0)), size(px(800.0), px(520.0)));
        assert!(bounds_intersects_viewport(
            Bounds::new(point(px(40.0), px(120.0)), size(px(10.0), px(20.0))),
            vp
        ));
        assert!(!bounds_intersects_viewport(
            Bounds::new(point(px(40.0), px(40.0)), size(px(10.0), px(40.0))),
            vp
        ));
        assert!(!bounds_intersects_viewport(
            Bounds::new(point(px(40.0), px(600.0)), size(px(10.0), px(20.0))),
            vp
        ));
        assert!(!bounds_intersects_viewport(
            Bounds::new(point(px(40.0), px(120.0)), size(px(10.0), px(20.0))),
            Bounds::new(point(px(0.0), px(80.0)), size(px(800.0), px(0.0)))
        ));
    }

    /// A note opened in the source view of a window, the source focused.
    #[cfg(feature = "shot")]
    fn source_window<'a>(cx: &'a mut gpui::TestAppContext, text: &str) -> (Entity<SourceView>, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let text = text.to_string();
        let (ed, vcx) = cx.add_window_view(move |_, cx| {
            let mut style = crate::editor::state_tests::test_style();
            style.size = px(f32::from(crate::settings::BODY_SIZE_DEFAULT));
            Editor::from_text("a.md".into(), text, None, style, "test", crate::settings::BODY_SIZE_DEFAULT, Default::default(), cx)
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Source, w, cx)));
        vcx.run_until_parked();
        let src = ed.read_with(vcx, |e, _| e.modes.source.clone().unwrap());
        (src, vcx)
    }

    #[cfg(feature = "shot")]
    fn frame(vcx: &mut gpui::VisualTestContext) {
        vcx.executor().advance_clock(std::time::Duration::from_millis(16));
        vcx.update(|w, cx| w.simulate_next_frame(cx));
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
    }

    #[test]
    #[cfg(feature = "shot")]
    fn the_shown_source_takes_a_changed_zoom_at_once() {
        let mut cx = gpui::TestAppContext::single();
        let (src, vcx) = source_window(&mut cx, "one\n\ntwo\n");
        let ed = src.read_with(vcx, |s, _| s.editor.upgrade().unwrap());
        let before = src.read_with(vcx, |s, _| s.style.size);
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(24, cx)));
        vcx.run_until_parked();
        let wanted = ed.read_with(vcx, |e, _| e.style.size);
        assert!(wanted > before);
        assert_eq!(src.read_with(vcx, |s, _| s.style.size), wanted);
    }

    #[test]
    #[cfg(feature = "shot")]
    fn ctrl_wheel_over_the_source_sets_the_body_size_and_does_not_scroll() {
        let mut cx = gpui::TestAppContext::single();
        let (src, vcx) = source_window(&mut cx, &"line\n\n".repeat(200));
        frame(vcx);
        let ed = src.read_with(vcx, |s, _| s.editor.upgrade().unwrap());
        let place = |vcx: &mut gpui::VisualTestContext| {
            src.read_with(vcx, |s, _| {
                let top = s.list.logical_scroll_top();
                (top.item_ix, f32::from(top.offset_in_item))
            })
        };
        let (before, top) = (ed.read_with(vcx, |e, _| e.body_size), place(vcx));
        // The source fills the window: its middle is over the source text.
        let position = point(px(500.0), px(350.0));
        vcx.simulate_mouse_move(position, None, gpui::Modifiers::default());
        vcx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0.0, -1.0)),
            modifiers: gpui::Modifiers { control: true, ..Default::default() },
            touch_phase: gpui::TouchPhase::Moved,
            source: Default::default(),
        });
        frame(vcx);
        // Both at once: a failure shows whether the wheel scrolled instead.
        assert_eq!(
            (ed.read_with(vcx, |e, _| e.body_size), src.read_with(vcx, |s, _| s.style.size), place(vcx)),
            (before - 1, px(f32::from(before - 1)), top),
        );
    }

    /// Presses in the view, then holds the button 200 px below its bottom edge.
    #[cfg(feature = "shot")]
    fn hold_below(src: &Entity<SourceView>, vcx: &mut gpui::VisualTestContext) {
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let view = src.read_with(vcx, |s, _| s.list.viewport_bounds());
        assert!(view.size.height > px(0.0));
        let m = gpui::Modifiers::default();
        let from = point(view.left() + px(120.0), view.top() + px(200.0));
        vcx.simulate_mouse_move(from, None, m);
        vcx.simulate_mouse_down(from, MouseButton::Left, m);
        vcx.run_until_parked();
        vcx.simulate_mouse_move(point(from.x, view.bottom() + px(200.0)), MouseButton::Left, m);
        vcx.run_until_parked();
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_selection_held_past_the_edge_ends_on_a_shown_line_and_the_page_keeps_the_edge_pace() {
        let mut cx = gpui::TestAppContext::single();
        let text: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let (src, vcx) = source_window(&mut cx, &text);
        hold_below(&src, vcx);
        for _ in 0..5 {
            frame(vcx);
        }
        let end = |s: &SourceView, at: usize| s.caret_bounds_for_offset(at).expect("a painted line");
        let pace = crate::find::input_drag::step(px(200.0), 0.016);
        for i in 0..10 {
            let (head, before) = src.read_with(vcx, |s, _| (s.buf.head, end(s, s.buf.head)));
            frame(vcx);
            let (after, caret, view) = src.read_with(vcx, |s, _| {
                (end(s, head), end(s, s.buf.head), s.list.viewport_bounds())
            });
            assert!(caret.top() < view.bottom() && caret.bottom() > view.top(), "frame {i}: {caret:?} in {view:?}");
            let moved = before.top() - after.top();
            assert!(moved > px(0.0) && moved <= pace + px(1.0), "frame {i}: {moved:?}, pace {pace:?}");
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_held_selection_ends_with_the_focus_the_window_or_the_tab_and_stays_as_made() {
        for way in ["focus", "window", "tab"] {
            let mut cx = gpui::TestAppContext::single();
            let text: String = (0..400).map(|i| format!("line {i}\n")).collect();
            let (src, vcx) = source_window(&mut cx, &text);
            // Only the test platform's simulated window is activated: an inactive one tells no focus change.
            vcx.update(|w, _| w.activate_window());
            vcx.run_until_parked();
            hold_below(&src, vcx);
            for _ in 0..3 {
                frame(vcx);
            }
            assert!(src.read_with(vcx, |s, _| s.dragging && s.edge_drag.is_some()), "{way}");
            match way {
                "focus" => vcx.update(|w, cx| w.blur(cx)),
                "window" => vcx.deactivate_window(),
                _ => {
                    let ed = src.read_with(vcx, |s, _| s.editor.upgrade().unwrap());
                    vcx.update(|w, cx| ed.update(cx, |e, cx| e.leave_tab(w, cx)));
                }
            }
            frame(vcx);
            let state = |s: &SourceView| (s.top_line(), s.buf.anchor, s.buf.head);
            let left = src.read_with(vcx, |s, _| state(s));
            assert_ne!(left.1, left.2, "{way}: the selection stays");
            for _ in 0..5 {
                frame(vcx);
            }
            assert_eq!(src.read_with(vcx, |s, _| state(s)), left, "{way}");
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_drag_held_past_the_bottom_edge_keeps_scrolling_until_the_button_is_let_go() {
        let mut cx = gpui::TestAppContext::single();
        let text: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let (src, vcx) = source_window(&mut cx, &text);
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let view = src.read_with(vcx, |s, _| s.list.viewport_bounds());
        assert!(view.size.height > px(0.0));
        let m = gpui::Modifiers::default();
        let from = point(view.left() + px(120.0), view.top() + px(200.0));
        vcx.simulate_mouse_move(from, None, m);
        vcx.simulate_mouse_down(from, MouseButton::Left, m);
        vcx.run_until_parked();
        let anchor = src.read_with(vcx, |s, _| s.buf.anchor);
        // Below the view and the window, the button held, the pointer still.
        let below = point(from.x, view.bottom() + px(200.0));
        vcx.simulate_mouse_move(below, MouseButton::Left, m);
        vcx.run_until_parked();
        let first = src.read_with(vcx, |s, _| (s.top_line(), s.buf.head));
        for _ in 0..10 {
            frame(vcx);
        }
        let held = src.read_with(vcx, |s, _| (s.top_line(), s.buf.head, s.buf.anchor));
        assert!(held.0 > first.0, "the page scrolls with no further move: {first:?} {held:?}");
        assert!(held.1 > first.1, "the selection's end follows: {first:?} {held:?}");
        assert_eq!(held.2, anchor);
        // Let go out there: the page stops.
        vcx.simulate_mouse_up(below, MouseButton::Left, m);
        vcx.run_until_parked();
        let stopped = src.read_with(vcx, |s, _| s.top_line());
        for _ in 0..5 {
            frame(vcx);
        }
        assert_eq!(src.read_with(vcx, |s, _| s.top_line()), stopped);
    }

    #[test]
    #[cfg(feature = "shot")]
    fn enter_in_code_or_on_an_indented_line_keeps_the_indent_up_to_the_caret() {
        let text = "```\nfn f() {\n    return x\n```\n\n\tplain\n";
        for (at, want, caret) in [
            // End of the code line: the new line starts with its four spaces.
            ("    return x", "```\nfn f() {\n    return x\n    \n```\n\n\tplain\n", "    return x\n    ".len()),
            // In the middle of its indent: only the blanks before the caret.
            ("  return x", "```\nfn f() {\n  \n    return x\n```\n\n\tplain\n", "  \n  ".len()),
            // An indented plain line, a tab.
            ("\tplain", "```\nfn f() {\n    return x\n```\n\n\tplain\n\t\n", "\tplain\n\t".len()),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (src, vcx) = source_window(&mut cx, text);
            let line = text.find(at).unwrap();
            let pos = if at.starts_with("  r") { line } else { line + at.len() };
            let start = text[..line].rfind('\n').map_or(0, |i| i + 1);
            src.update(vcx, |s, cx| s.go(pos, false, cx));
            vcx.dispatch_action(Enter);
            src.read_with(vcx, |s, _| {
                assert_eq!(s.text(), want, "{at:?}");
                assert_eq!(s.buf.head, start + caret, "{at:?}");
                assert!(!s.buf.has_sel());
            });
            // One undo step takes it back.
            vcx.dispatch_action(Undo);
            assert_eq!(src.read_with(vcx, |s, _| s.text().to_string()), text, "{at:?}");
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn paste_as_plain_text_in_the_source_pastes_the_clipboard_text() {
        let mut cx = gpui::TestAppContext::single();
        crate::editor::enable_test_clipboard();
        let (src, vcx) = source_window(&mut cx, "one\n");
        src.update(vcx, |s, cx| s.go(4, false, cx));
        crate::editor::write_test_clipboard_item(gpui::ClipboardItem::new_string("two".into()));
        vcx.dispatch_action(crate::htmlclip::PastePlain);
        vcx.run_until_parked();
        assert_eq!(src.read_with(vcx, |s, _| s.text().to_string()), "one\ntwo");
        // A picture alone on the clipboard: nothing goes in.
        let picture = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2, 3]);
        crate::editor::write_test_clipboard_item(gpui::ClipboardItem::new_image(&picture));
        vcx.dispatch_action(crate::htmlclip::PastePlain);
        vcx.run_until_parked();
        assert_eq!(src.read_with(vcx, |s, _| s.text().to_string()), "one\ntwo");
    }

    #[test]
    #[cfg(feature = "shot")]
    fn lines_not_yet_shown_count_for_the_rows_they_take() {
        // The height of the page when it opens, and with larger text.
        let heights = |text: &str| {
            let mut cx = gpui::TestAppContext::single();
            let (src, vcx) = source_window(&mut cx, text);
            let height = |vcx: &mut gpui::VisualTestContext| {
                vcx.update(|w, cx| {
                    w.refresh();
                    w.draw(cx).clear(cx);
                });
                vcx.run_until_parked();
                src.read_with(vcx, |s, _| f32::from(crate::scrollbar::estimated_metrics(&s.list).1))
            };
            let opened = height(vcx);
            let ed = src.read_with(vcx, |s, _| s.editor.upgrade().unwrap());
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(28, cx)));
            [opened, height(vcx)]
        };
        let short = heights(&"source line\n".repeat(250));
        let long = heights(&format!("source line\nsource line{}\n", " and more of it".repeat(60)).repeat(125));
        for (short, long) in short.into_iter().zip(long) {
            assert!(long > short * 2.0, "{long} for lines of several rows, {short} for short ones");
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn source_size_change_updates_the_content_height_and_keeps_anchor() {
        // Every fourth line takes several rows.
        let text: String = (0..250)
            .map(|i| format!("source line {i}{}\n", if i % 4 == 1 { " and more of it".repeat(30) } else { String::new() }))
            .collect();
        let mut cx = gpui::TestAppContext::single();
        let (src, vcx) = source_window(&mut cx, &text);
        let ed = src.read_with(vcx, |s, _| s.editor.upgrade().unwrap());
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let h0 = src.read_with(vcx, |s, _| f32::from(look(&s.style).line_h));
        vcx.update(|_, cx| {
            let s = src.read(cx);
            s.list.scroll_to(gpui::ListOffset { item_ix: 80, offset_in_item: px(h0 * 0.5) });
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.run_until_parked();
        let (content0, top0) = src.read_with(vcx, |s, _| {
            let (_, content, _) = crate::scrollbar::estimated_metrics(&s.list);
            (f32::from(content), s.list.logical_scroll_top())
        });
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.set_body_size(28, cx)));
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let (content1, top1, h1) = src.read_with(vcx, |s, _| {
            let (_, content, _) = crate::scrollbar::estimated_metrics(&s.list);
            (f32::from(content), s.list.logical_scroll_top(), f32::from(look(&s.style).line_h))
        });
        assert!(content1 > content0, "content={content0} -> {content1}");
        assert_eq!(top1.item_ix, top0.item_ix);
        assert!(top1.offset_in_item > px(0.0));
        let expected_off = f32::from(top0.offset_in_item) * (h1 / h0);
        assert!(
            (f32::from(top1.offset_in_item) - expected_off).abs() < 2.0,
            "offset={:?} expected={expected_off}",
            top1.offset_in_item
        );
    }
}

pub(crate) fn bounds_intersects_viewport(bounds: Bounds<Pixels>, viewport: Bounds<Pixels>) -> bool {
    viewport.size.width > px(0.0)
        && viewport.size.height > px(0.0)
        && bounds.right() > viewport.left()
        && bounds.left() < viewport.right()
        && bounds.bottom() > viewport.top()
        && bounds.top() < viewport.bottom()
}

fn shift_shaped_cache<V>(
    shaped: &mut HashMap<usize, V>,
    range: Range<usize>,
    count: usize,
    extra_end: usize,
) {
    let delta = count as isize - range.len() as isize;
    if delta == 0 {
        for ix in range.start..extra_end {
            shaped.remove(&ix);
        }
    } else {
        let entries: Vec<(usize, V)> = shaped.drain().collect();
        for (ix, val) in entries {
            if ix < range.start {
                shaped.insert(ix, val);
            } else if ix >= range.end {
                let new_ix = (ix as isize + delta) as usize;
                if new_ix >= extra_end {
                    shaped.insert(new_ix, val);
                }
            }
        }
    }
}
