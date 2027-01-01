//! Editable code blocks (`Block::Raw { kind: RawKind::Code }`) in the gate:
//! cached syntax highlighting using Electron's `code-blocks.css` palette,
//! drawing code cards with `TextBlock`, click-in-padding caret placement,
//! vertical navigation into/out of code blocks, and Shift+Enter (`exitCode`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, Entity, MouseDownEvent, Pixels, Point, Window, point, px};
use marklore_core::codeblock::CodeBlock;
use marklore_core::edit::{Caret, Flat, TextPath};

use crate::editor::Editor;
use crate::highlight::{canonical_lang, spans};
use crate::quoteedit::{CodeClip, PointerTarget};
use crate::rawdraw::codetoolbar::{CodeLook, resolve_code_look};
use crate::textblock::{BlockLayout, CodeSpan, TextStyle};

const MAX_HIGHLIGHT_CHARS: usize = 100_000;
const MAX_CACHE_ENTRIES: usize = 256;
const MAX_PREWARM_ENTRIES: usize = 64;

/// Draws the editable code body inside a code card.
pub(crate) type CodeBox = Box<dyn Fn(&TextStyle) -> AnyElement>;

type PreHlCache = HashMap<u64, (&'static str, String, Vec<CodeSpan>)>;

fn pre_hl_cache() -> &'static Mutex<PreHlCache> {
    static CACHE: OnceLock<Mutex<PreHlCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    static HL_CACHE: RefCell<HashMap<u64, (&'static str, String, Rc<Vec<CodeSpan>>)>> = RefCell::new(HashMap::new());
}

fn hl_key(canon: &'static str, code: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    canon.hash(&mut h);
    code.hash(&mut h);
    h.finish()
}

/// Converts a highlight span's RGB color to GPUI `Hsla` so callers outside
/// `codeedit` share the exact run-color split used during layout.
pub(crate) fn code_span_color(sp: &CodeSpan) -> gpui::Hsla {
    gpui::rgb(sp.color).into()
}

/// Computes syntax-highlight spans off the UI thread and stages them in a
/// bounded hand-off cache consumed on first UI lookup.
pub(crate) fn prewarm_highlight_code(lang: Option<&str>, code: &str) -> Vec<CodeSpan> {
    let Some(canon) = canonical_lang(lang) else {
        return Vec::new();
    };
    if code.is_empty() || code.len() > MAX_HIGHLIGHT_CHARS {
        return Vec::new();
    }
    let key = hl_key(canon, code);
    if let Ok(map) = pre_hl_cache().lock()
        && let Some((lk, src, cached)) = map.get(&key)
        && *lk == canon
        && src == code
    {
        return cached.clone();
    }
    let highlighted = spans(canon, code);
    if let Ok(mut map) = pre_hl_cache().lock() {
        if map.len() >= MAX_PREWARM_ENTRIES {
            map.clear();
        }
        map.insert(key, (canon, code.to_string(), highlighted.clone()));
    }
    highlighted
}

/// Returns cached syntax-highlight spans for `code` in `lang` (empty for
/// unknown languages or blocks larger than 100 KB).
pub fn highlight_code(lang: Option<&str>, code: &str) -> Rc<Vec<CodeSpan>> {
    let Some(canon) = canonical_lang(lang) else {
        return Rc::new(Vec::new());
    };
    if code.is_empty() || code.len() > MAX_HIGHLIGHT_CHARS {
        return Rc::new(Vec::new());
    }
    let key = hl_key(canon, code);

    if let Some(hit) = HL_CACHE.with(|c| {
        c.borrow().get(&key).and_then(|(lk, src, cached)| {
            (*lk == canon && src == code).then(|| Rc::clone(cached))
        })
    }) {
        return hit;
    }

    let prewarmed = pre_hl_cache().lock().ok().and_then(|mut map| {
        let matches = map
            .get(&key)
            .is_some_and(|(lk, src, _)| *lk == canon && src == code);
        if matches {
            map.remove(&key).map(|(_, _, v)| v)
        } else {
            None
        }
    });
    let highlighted = if let Some(v) = prewarmed {
        Rc::new(v)
    } else {
        crate::trace::count_miss("hl");
        Rc::new(spans(canon, code))
    };
    HL_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
        map.insert(key, (canon, code.to_string(), Rc::clone(&highlighted)));
    });
    highlighted
}

/// The size of the code in a card, as a share of the text around the card.
pub(crate) const CODE_SIZE: f32 = 0.84;

pub(crate) fn readonly_code_style(style: &TextStyle) -> TextStyle {
    let p = crate::theme::palette();
    let hl = crate::theme::code_highlight();
    let mut code_style = style.clone();
    code_style.font = style.mono.clone();
    code_style.size = style.size * CODE_SIZE;
    code_style.line_height = crate::settings::current().code_line_height();
    code_style.color = p.code_ink;
    code_style.caret = hl.caret;
    code_style.selection = hl.selection;
    code_style
}

impl Editor {
    pub(crate) fn is_code_open(&self, path: &TextPath) -> bool {
        self.doc.code_key(path).is_some_and(|key| self.modes.folds.code_open.contains(&key))
    }

    pub(crate) fn set_code_open(&mut self, path: &TextPath, open: bool) -> bool {
        let changed = if open {
            let Some(key) = self.doc.ensure_code_key(path) else {
                return false;
            };
            if marklore_core::Document::split_raw_html_path(path).is_some() {
                self.undo.sync_block(&self.doc, path.block, self.doc.edit_rev());
            }
            self.modes.folds.code_open.insert(key)
        } else {
            let Some(key) = self.doc.code_key(path) else {
                return false;
            };
            self.modes.folds.code_open.remove(&key)
        };
        if changed {
            self.modes.folds.changed();
            self.invalidate_drawn_layout();
        }
        changed
    }

    pub(crate) fn is_code_wrapped(&self, path: &TextPath) -> bool {
        !self.doc.code_key(path).is_some_and(|key| self.modes.folds.code_unwrapped.contains(&key))
    }

    pub(crate) fn set_code_wrapped(&mut self, path: &TextPath, wrapped: bool) -> bool {
        let changed = if wrapped {
            let Some(key) = self.doc.code_key(path) else {
                return false;
            };
            self.modes.folds.code_unwrapped.remove(&key)
        } else {
            let Some(key) = self.doc.ensure_code_key(path) else {
                return false;
            };
            if marklore_core::Document::split_raw_html_path(path).is_some() {
                self.undo.sync_block(&self.doc, path.block, self.doc.edit_rev());
            }
            self.modes.folds.code_unwrapped.insert(key)
        };
        if changed {
            self.modes.folds.changed();
            self.invalidate_drawn_layout();
        }
        changed
    }

    /// How the note shows `block`, the code block at `path`.
    pub(crate) fn code_look(
        &self,
        path: &TextPath,
        block: &CodeBlock,
        id: Option<marklore_core::BlockId>,
    ) -> CodeLook {
        let is_diagram = crate::diagram::is_diagram(block);
        let diagram_open = self.is_diagram_open_for(path, is_diagram);
        let owner_id = self.modes.folds.owner_id();
        let diagram_owner = (is_diagram && !diagram_open)
            .then(|| owner_id.zip(id))
            .flatten()
            .map(|(editor_id, block_id)| crate::diagram_view::DiagramOwner { editor_id, block_id });
        let fold_frame = owner_id
            .and_then(|owner| crate::motion::fold_state(owner, &crate::motion::FoldKey::Code(path.clone())));
        resolve_code_look(
            self.editable,
            &block.params,
            &block.text,
            self.is_code_open(path),
            self.is_code_wrapped(path),
            fold_frame,
            f32::from(self.style.size),
            (!diagram_open).then(|| self.viewport_height(None)),
            self.style.page_scale,
            diagram_owner,
        )
        .look
    }

    /// How a code block inside raw HTML at `path` is shown (never editable or a diagram).
    pub(crate) fn raw_code_look(&self, path: &TextPath, block: &CodeBlock) -> CodeLook {
        let fold_frame = self
            .modes
            .folds
            .owner_id()
            .and_then(|owner| crate::motion::fold_state(owner, &crate::motion::FoldKey::Code(path.clone())));
        resolve_code_look(
            false,
            &block.params,
            &block.text,
            self.is_code_open(path),
            self.is_code_wrapped(path),
            fold_frame,
            f32::from(self.style.size),
            None,
            self.style.page_scale,
            None,
        )
        .look
    }

    /// Editable body renderer for a `Block::Raw { kind: RawKind::Code }` block.
    pub(crate) fn code_renderer(&self, this: &Entity<Editor>, path: &TextPath) -> Option<CodeBox> {
        let cb = self.doc.code_at(path)?;
        let highlights = highlight_code(cb.lang(), &cb.text);
        let (params, flat) = (cb.params, Rc::new(Flat::from_code(&cb.text)));
        let paint_rev = self.doc_rev();
        let editable = self.editable;
        let (editor, path) = (this.clone(), path.clone());
        Some(Box::new(move |style| {
            crate::rawdraw::codetoolbar::CodeCard {
                editor: Some(editor.clone()),
                peek: None,
                path: path.clone(),
                editable,
                paint_rev,
                params: params.clone(),
                flat: Rc::clone(&flat),
                highlights: Rc::clone(&highlights),
                style: style.clone(),
                read_text: None,
            }
            .into_any_element()
        }))
    }

    pub(crate) fn set_code_language(&mut self, path: &TextPath, value: &str, cx: &mut Context<Self>) -> bool {
        if !self.editable {
            return false;
        }
        let trimmed = value.trim();
        let Some(cb) = self.doc.code_at(path) else {
            return false;
        };
        if cb.params == trimmed {
            return false;
        }
        self.checkpoint_isolated();
        if !self.doc.mutate_if(|d| d.set_code_params(path, trimmed)) {
            return false;
        }
        self.edited(path.block, cx);
        true
    }

    pub(crate) fn click_code_padding(
        &mut self,
        path: &TextPath,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((bounds, lay)) = self.painted.get(path) else { return };
        if bounds.contains(&ev.position) {
            return;
        }
        let local = ev.position - bounds.origin;
        let y = local.y.max(px(0.0)).min((bounds.size.height - px(1.0)).max(px(0.0)));
        let at = lay.index_for(point(local.x, y));
        self.click(Caret { path: path.clone(), at }, ev.modifiers.shift, ev.click_count, None, window, cx);
    }

    /// Where the code block at `path` was painted at this document revision.
    /// Only code cards record a clip, so one of this revision is a code block's.
    pub(crate) fn code_clip(&self, path: &TextPath) -> Option<CodeClip> {
        let found = self.drag_state().code_clips.borrow().get(path).copied();
        found.filter(|&(rev, _)| rev == self.doc_rev()).map(|(_, clip)| clip)
    }

    /// The painted text blocks a pointer over, beside or between them may
    /// resolve to, with the bounds they are measured by. Unlike `painted_for`,
    /// an unwrapped code block stays in reach from beside its frame and from
    /// its toolbar, as a wrapped one does; it is as wide as its frame, not as
    /// its longest line. When `keep_folded_below` is set, a folded code block
    /// stays in reach below its frame, clamped to the frame's bottom.
    pub(crate) fn painted_beside(&self, pos: Point<Pixels>, keep_folded_below: bool) -> impl Iterator<Item = (&TextPath, Bounds<Pixels>, &BlockLayout)> {
        let clips = self.drag_state().code_clips.borrow();
        self.painted.iter().filter_map(move |(path, (text, lay))| {
            let mut shown = *text;
            match clips.get(path).filter(|(rev, _)| *rev == self.doc_rev()).map(|&(_, clip)| clip) {
                Some(CodeClip::Scroll(frame)) => {
                    let folded = text.top() + lay.height > frame.bottom();
                    if folded && pos.y >= frame.bottom() && (!keep_folded_below || frame.bottom() <= text.top()) {
                        return None;
                    }
                    let h = if folded { (frame.bottom() - text.top()).max(px(0.0)) } else { lay.height };
                    shown.origin.x = frame.left();
                    shown.size = gpui::size(frame.size.width, h);
                }
                Some(CodeClip::Folded(frame)) => {
                    if pos.y >= frame.bottom() && (!keep_folded_below || frame.bottom() <= text.top()) {
                        return None;
                    }
                    shown.size.height = (frame.bottom() - text.top()).min(lay.height).max(px(0.0));
                }
                Some(CodeClip::Body(_)) | None => {}
            }
            (!self.table_hides(path, pos)).then_some((path, shown, &**lay))
        })
    }

    /// `target` with a place in a line of an unwrapped or folded code block
    /// read inside its frame: from beside the frame it is where the line meets
    /// that edge, and below a folded card it stays on the last visible line.
    pub(crate) fn hit_in_code_frame(&self, target: Option<PointerTarget>, pos: Point<Pixels>) -> Option<PointerTarget> {
        if let Some(PointerTarget::Text(caret, _)) = &target
            && let Some(clip) = self.code_clip(&caret.path)
            && let Some((text, lay)) = self.painted.get(&caret.path)
        {
            let bottom = text.top() + lay.height;
            match clip {
                CodeClip::Scroll(frame) if pos.y >= text.top() => {
                    let folded = bottom > frame.bottom();
                    if pos.y < bottom || folded {
                        let x = pos.x.max(frame.left()).min(frame.right());
                        let y = if folded { pos.y.min((frame.bottom() - px(1.0)).max(text.top())) } else { pos.y };
                        let (at, upstream) = lay.hit_for(point(x, y) - text.origin);
                        return Some(PointerTarget::Text(Caret { path: caret.path.clone(), at }, upstream));
                    }
                }
                CodeClip::Folded(frame) if bottom > frame.bottom() && pos.y >= frame.bottom() => {
                    let y = (frame.bottom() - px(1.0)).max(text.top());
                    let (at, upstream) = lay.hit_for(point(pos.x, y) - text.origin);
                    return Some(PointerTarget::Text(Caret { path: caret.path.clone(), at }, upstream));
                }
                _ => {}
            }
        }
        target
    }

    /// Up or Down from the first or last line when a code block is involved.
    /// Moves into/out of code blocks at the current x position (for both
    /// unshifted movement and Shift-selection).
    pub(crate) fn code_vertical(&self, down: bool, select: bool) -> Option<Caret> {
        let here = self.caret.path.clone();
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        if self.doc.is_code(&here) {
            let next = if select { self.step_place(down, true) } else { self.place_beside(down) };
            let Some(next) = next else {
                return Some(Caret {
                    at: if down { len_of(&here) } else { 0 },
                    path: here,
                });
            };
            if next.cell.is_some() {
                return Some(Caret {
                    at: if down { 0 } else { len_of(&next) },
                    path: next,
                });
            }
            return Some(Caret { at: self.column_in(&next, down), path: next });
        }

        let next = if select { self.step_place(down, true)? } else { self.place_beside(down)? };
        if !self.doc.is_code(&next) {
            return None;
        }
        Some(Caret { at: self.column_in(&next, down), path: next })
    }

    /// Enter at the end of a paragraph reading ```` ```lang ```` or `~~~lang`
    /// turns it into an empty code block (`src/rich/editor.js::blockOnEnter`).
    pub(crate) fn try_enter_code_block(&mut self, cx: &mut Context<Self>) -> bool {
        let p = &self.caret.path;
        if p.cell.is_some() {
            return false;
        }
        let Some(f) = self.doc.flat(p) else {
            return false;
        };
        if !matches!(self.doc.node(p), Some(marklore_core::Block::Paragraph(_)))
            || !f.atoms.is_empty()
            || self.caret.at != f.text.len()
        {
            return false;
        }
        let fence = if f.text.starts_with("```") {
            "```"
        } else if f.text.starts_with("~~~") {
            "~~~"
        } else {
            return false;
        };
        let _ = fence;
        if !f.text[3..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '.' | '-'))
        {
            return false;
        }
        self.checkpoint_isolated();
        let block = self.caret.path.block;
        let caret = self.caret.clone();
        let Some(next) = self.doc.mutate_opt(|d| d.enter_code_block(&caret)) else {
            return false;
        };
        self.anchor = None;
        self.caret = next;
        self.edited(block, cx);
        true
    }

    /// Tab and Shift+Tab in a code block: one indent put in at the caret or
    /// before each selected line, or taken off those lines, by the rule of
    /// the Source view, with the indent the block has.
    pub(crate) fn indent_code(&mut self, back: bool, cx: &mut Context<Self>) {
        let path = self.caret.path.clone();
        let Some(cb) = self.doc.code_at(&path) else { return };
        let head = self.caret.at;
        let anchor = match &self.anchor {
            Some(a) if a.path != path => return,
            Some(a) => a.at,
            None => head,
        };
        let change = if back || anchor != head {
            crate::sourceedit::indent_lines(&cb.text, anchor, head, !back)
        } else {
            let unit = crate::sourceedit::indent_unit_of(&cb.text);
            let at = head + unit.len();
            Some(crate::sourceedit::Change { range: head..head, insert: unit.to_string(), anchor: at, head: at })
        };
        let Some(change) = change else { return };
        if cb.text.get(change.range.clone()) == Some(change.insert.as_str()) {
            return;
        }
        let snap = self.snapshot();
        self.doc.mutate(|d| d.replace_raw_range(&path, change.range.start, change.range.end, &change.insert));
        self.push_undo(snap);
        let block = path.block;
        self.anchor = self.anchor.is_some().then(|| Caret { path: path.clone(), at: change.anchor });
        self.caret = Caret { path, at: change.head };
        self.edited(block, cx);
    }

    /// Shift+Enter / Mod-Enter in a code block: leaves it into a new paragraph
    /// right after it (Electron's `exitCode`).
    pub(crate) fn exit_code(&mut self, cx: &mut Context<Self>) {
        if !self.editable || self.marked.is_some() {
            return;
        }
        if self.doc.is_frontmatter(&self.caret.path) {
            return;
        }
        if !self.doc.is_code(&self.caret.path) {
            return;
        }
        self.stored_marks = None;
        self.checkpoint_isolated();
        let block = self.caret.path.block;
        let caret = self.caret.clone();
        if let Some(next) = self.doc.mutate_opt(|d| d.exit_code(&caret)) {
            self.anchor = None;
            self.caret = next;
            self.edited(block, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tab and Shift+Tab in code, each taken back by one undo.
    #[test]
    #[cfg(feature = "shot")]
    fn tab_indents_code_at_the_caret_or_by_selected_lines() {
        let block = |body: &str| format!("- one\n\n```python\n{body}\n```\n");
        for (body, anchor, head, back, want, want_anchor, want_head) in [
            // At the caret: two spaces, or the indent the block has.
            ("def f():\n", None, 9, false, "def f():\n  ", None, 11),
            ("a\n    b", None, 1, false, "a    \n    b", None, 5),
            ("a\n\tb", None, 0, false, "\ta\n\tb", None, 1),
            // Every selected line that is not blank, the selection on the same text.
            ("a1\n\nb1\nc", Some(1), 5, false, "  a1\n\n  b1\nc", Some(3), 9),
            ("a1\n  \nb1", Some(7), 0, false, "  a1\n  \n  b1", Some(11), 2),
            ("abc", Some(1), 2, false, "  abc", Some(3), 4),
            // Back: one indent off the caret's line, or off the selected ones.
            ("a\n    b", None, 7, true, "a\nb", None, 3),
            ("  a\n  b", Some(2), 7, true, "a\nb", Some(0), 3),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), &block(body), &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        let path = TextPath::top(1);
                        let place = |at: usize| Caret { path: path.clone(), at };
                        e.move_to(place(anchor.unwrap_or(head)), false, cx);
                        if anchor.is_some() {
                            e.move_to(place(head), true, cx);
                        }
                        e.handle_tab(back, w, cx);
                        assert_eq!(e.doc.code_at(&path).unwrap().text, want, "{body:?}");
                        assert_eq!(e.anchor.as_ref().map(|a| a.at), want_anchor, "{body:?}");
                        assert_eq!(e.caret, place(want_head), "{body:?}");
                        e.undo(&crate::editor::Undo, w, cx);
                        assert_eq!(e.doc.save(), block(body));
                    });
                })
                .unwrap();
        }
    }

    /// With the caret beside a code block, or beside a quote that ends in one,
    /// Tab leaves the code as it is.
    #[test]
    #[cfg(feature = "shot")]
    fn tab_beside_a_code_block_leaves_the_code_alone() {
        use marklore_core::edit::Step;
        let in_quote = TextPath { steps: vec![Step::Quote(0)], ..TextPath::top(0) };
        for (md, path, quoted) in [
            ("```\n  a\n  b\n```\n", TextPath::top(0), false),
            ("> ```\n>   a\n>   b\n> ```\n", in_quote, true),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), md, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        assert!(e.doc.is_code(&path), "{md:?}");
                        for back in [false, true] {
                            e.move_to(Caret { path: path.clone(), at: 0 }, false, cx);
                            if quoted {
                                e.quote_gap = Some((0, true));
                            } else {
                                e.block_gap = Some((path.clone(), true));
                            }
                            e.handle_tab(back, w, cx);
                            assert_eq!(e.doc.save(), md);
                        }
                    });
                })
                .unwrap();
        }
    }

    fn assert_valid_spans(code: &str, spans: &[CodeSpan]) {
        let mut prev_end = 0usize;
        for sp in spans {
            assert!(sp.range.start < sp.range.end, "empty span {sp:?}");
            assert!(sp.range.end <= code.len(), "oob span {sp:?}");
            assert!(code.is_char_boundary(sp.range.start), "start boundary");
            assert!(code.is_char_boundary(sp.range.end), "end boundary");
            assert!(sp.range.start >= prev_end, "overlapping spans: {prev_end} vs {sp:?}");
            prev_end = sp.range.end;
        }
    }

    #[test]
    fn highlights_common_languages_cleanly() {
        let hl = crate::theme::code_highlight();

        let rust = "fn main() { // hi\n    let x = \"中文\";\n    println!(\"{}\", 42);\n}";
        let rs_spans = highlight_code(Some("rust"), rust);
        assert_valid_spans(rust, &rs_spans);
        assert!(rs_spans.iter().any(|s| &rust[s.range.clone()] == "fn" && s.color == hl.keyword));
        assert!(rs_spans.iter().any(|s| &rust[s.range.clone()] == "main" && s.color == hl.function));
        assert!(rs_spans.iter().any(|s| &rust[s.range.clone()] == "// hi" && s.color == hl.comment));
        assert!(rs_spans.iter().any(|s| &rust[s.range.clone()] == "\"中文\"" && s.color == hl.string));
        assert!(rs_spans.iter().any(|s| &rust[s.range.clone()] == "42" && s.color == hl.number));

        // Cache hit returns identical Rc across aliases
        assert!(Rc::ptr_eq(&rs_spans, &highlight_code(Some("rs"), rust)));

        let js = "const f = (x) => `a` + 10; /* c */";
        let js_spans = highlight_code(Some("ts"), js);
        assert_valid_spans(js, &js_spans);
        assert!(js_spans.iter().any(|s| &js[s.range.clone()] == "const" && s.color == hl.keyword));
        assert!(Rc::ptr_eq(&js_spans, &highlight_code(Some("typescript"), js)));

        let py = "@dec\ndef foo(x):\n    return \"hi\" # end\n";
        let py_spans = highlight_code(Some("python"), py);
        assert_valid_spans(py, &py_spans);
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "def" && s.color == hl.keyword));
        assert!(py_spans.iter().any(|s| &py[s.range.clone()] == "foo" && s.color == hl.function));

        let json = "{\"key\": \"val\", \"n\": -3.5, \"ok\": true}";
        let json_spans = highlight_code(Some("json"), json);
        assert_valid_spans(json, &json_spans);
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "\"key\"" && s.color == hl.attr));
        assert!(json_spans.iter().any(|s| &json[s.range.clone()] == "-3.5" && s.color == hl.number));

        let sh = "# comment\nif [ -n \"$HOME\" ]; then echo hi; fi";
        let sh_spans = highlight_code(Some("bash"), sh);
        assert_valid_spans(sh, &sh_spans);
        assert!(sh_spans.iter().any(|s| &sh[s.range.clone()] == "if" && s.color == hl.keyword));
        assert!(Rc::ptr_eq(&sh_spans, &highlight_code(Some("sh"), sh)));

        let md = "# Title\n> quote\n- item\n";
        let md_spans = highlight_code(Some("md"), md);
        assert_valid_spans(md, &md_spans);
        assert!(md_spans.iter().any(|s| &md[s.range.clone()] == "# Title" && s.bold));

        assert!(highlight_code(None, "abc").is_empty());
        assert!(highlight_code(Some("unknown_lang"), "abc").is_empty());
        assert!(highlight_code(Some("rust"), &"a".repeat(MAX_HIGHLIGHT_CHARS + 1)).is_empty());
    }
}
