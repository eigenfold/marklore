//! Input method (IME) handling shared by the multi-line `Buffer` fields:
//! `SourceView`, `MathInput`, and `TemplateInput`. All UTF-16 conversions go
//! through `marklore_core::utf16`, so ranges from the system can never panic.

use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui::{Bounds, Context, Pixels, UTF16Selection, WrappedLine, px, size};
use marklore_core::utf16::{
    byte_to_utf16, clamp_range, range_from_utf16, range_to_utf16,
};

use crate::sourcebuf::{Buffer, Splice};

/// A composition under way: where it started, what it replaced, and the
/// selection before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComposeState {
    pub(crate) at: usize,
    pub(crate) old: String,
    pub(crate) before: (usize, usize),
}

/// Result of `BufIme::replace_and_mark`.
pub(crate) enum MarkStep {
    /// Empty text cancelled the active composition (or did nothing when idle).
    Cancelled(Option<Splice>),
    /// Non-empty preedit replaced the target range and updated `marked`.
    Updated(Splice),
}

/// Per-field IME composition state shared across multi-line `Buffer` inputs.
#[derive(Default)]
pub(crate) struct BufIme {
    compose: Option<ComposeState>,
    #[cfg(windows)]
    native_preedit: Option<crate::win_ime::Composition>,
}

/// The line the input method sees: the active composition's, else the caret's.
pub(crate) fn ime_line(buf: &Buffer, marked: &Option<Range<usize>>) -> Range<usize> {
    let at = marked.as_ref().map(|m| m.start).unwrap_or(buf.head);
    let at = buf.text.floor_char_boundary(at);
    buf.line_range(buf.line_of(at))
}

/// Converts a UTF-16 range on `ime_line` into a valid UTF-8 byte range in `buf.text`.
pub(crate) fn abs_range(buf: &Buffer, marked: &Option<Range<usize>>, r16: Range<usize>) -> Range<usize> {
    let l = ime_line(buf, marked);
    let rel = range_from_utf16(&buf.text[l.clone()], r16);
    (l.start + rel.start)..(l.start + rel.end)
}

/// Converts a UTF-8 byte range in `buf.text` into a UTF-16 range relative to `ime_line`.
pub(crate) fn rel16_range(buf: &Buffer, marked: &Option<Range<usize>>, r: Range<usize>) -> Range<usize> {
    let l = ime_line(buf, marked);
    let start = r.start.clamp(l.start, l.end) - l.start;
    let end = r.end.clamp(l.start, l.end) - l.start;
    range_to_utf16(&buf.text[l.clone()], start..end)
}

/// Resolves the byte range an IME replacement acts on: explicit range, else
/// active composition, else current selection.
pub(crate) fn target_range(
    buf: &Buffer,
    marked: &Option<Range<usize>>,
    r16: Option<Range<usize>>,
) -> Range<usize> {
    let r = r16
        .map(|r| abs_range(buf, marked, r))
        .or_else(|| marked.clone())
        .unwrap_or_else(|| buf.sel());
    clamp_range(&buf.text, r)
}

/// Shared `EntityInputHandler::text_for_range`.
pub(crate) fn text_for_range(
    buf: &Buffer,
    marked: &Option<Range<usize>>,
    r16: Range<usize>,
    actual: &mut Option<Range<usize>>,
) -> Option<String> {
    let r = abs_range(buf, marked, r16);
    actual.replace(rel16_range(buf, marked, r.clone()));
    Some(buf.text[r].to_string())
}

/// Shared `EntityInputHandler::selected_text_range`: a cross-line selection
/// reports the caret's offset on `ime_line`.
pub(crate) fn selected_text_range(buf: &Buffer, marked: &Option<Range<usize>>) -> UTF16Selection {
    let l = ime_line(buf, marked);
    let sel = buf.sel();
    let r = if sel.start >= l.start && sel.end <= l.end {
        sel
    } else {
        buf.head..buf.head
    };
    UTF16Selection {
        range: rel16_range(buf, marked, r),
        reversed: buf.anchor > buf.head,
    }
}

/// Shared `EntityInputHandler::marked_text_range`.
pub(crate) fn marked_text_range(buf: &Buffer, marked: &Option<Range<usize>>) -> Option<Range<usize>> {
    marked.as_ref().map(|m| rel16_range(buf, marked, m.clone()))
}

/// Shared `EntityInputHandler::bounds_for_range`: returns a `2px`-wide caret
/// rect at `r.start` using the caller's fresh painted-line lookup.
pub(crate) fn bounds_for_range(
    buf: &Buffer,
    marked: &Option<Range<usize>>,
    r16: Range<usize>,
    line_h: Pixels,
    line_at: impl FnOnce(usize) -> Option<(Bounds<Pixels>, Rc<WrappedLine>)>,
) -> Option<Bounds<Pixels>> {
    let r = abs_range(buf, marked, r16);
    let line = buf.line_of(r.start);
    let (b, w) = line_at(line)?;
    let rel = w.text.floor_char_boundary(r.start.saturating_sub(buf.starts[line]));
    let p = w.position_for_index(rel, line_h)?;
    Some(Bounds {
        origin: b.origin + p,
        size: size(px(2.0), line_h),
    })
}

/// Shared `EntityInputHandler::character_index_for_point`: maps a hit-tested
/// byte offset back to a UTF-16 offset when it lies on `ime_line`.
pub(crate) fn character_index_for_point(
    buf: &Buffer,
    marked: &Option<Range<usize>>,
    at: Option<usize>,
) -> Option<usize> {
    let at = at?;
    let l = ime_line(buf, marked);
    (at >= l.start && at <= l.end).then(|| byte_to_utf16(&buf.text[l.clone()], at - l.start))
}

impl BufIme {
    pub(crate) fn compose_state(&self) -> Option<&ComposeState> {
        self.compose.as_ref()
    }

    pub(crate) fn clear(&mut self, marked: &mut Option<Range<usize>>) {
        *marked = None;
        self.compose = None;
        #[cfg(windows)]
        {
            self.native_preedit = None;
        }
    }

    /// Cancels the OS composition window on Windows when the field ends a
    /// preedit locally (e.g. blur, navigation, or external text replacement).
    pub(crate) fn end_native_preedit<V: 'static>(
        &mut self,
        marked: &Option<Range<usize>>,
        cx: &mut Context<V>,
    ) {
        #[cfg(windows)]
        if marked.is_some()
            && let Some(ime) = self.native_preedit.take()
        {
            cx.spawn(async move |_, _| ime.cancel()).detach();
        }
        #[cfg(not(windows))]
        let _ = (marked, cx);
    }

    /// Replaces `r` with `s` without recording an undo step, capturing the
    /// original text and selection on the first update of a composition.
    pub(crate) fn compose_into(&mut self, buf: &mut Buffer, r: Range<usize>, s: &str) -> (Range<usize>, Splice) {
        let r = clamp_range(&buf.text, r);
        if self.compose.is_none() {
            self.compose = Some(ComposeState {
                at: r.start,
                old: buf.text[r.clone()].to_string(),
                before: (buf.anchor, buf.head),
            });
        }
        let new_r = r.start..r.start + s.len();
        let splice = buf.replace_raw(r, s);
        (new_r, splice)
    }

    /// Applies the final replacement of an active composition before `commit`.
    /// Returns `None` when no composition is active.
    pub(crate) fn finish_replace(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        r: Range<usize>,
        text: &str,
    ) -> Option<Splice> {
        self.compose.as_ref()?;
        let text = buf.normalize(text);
        let (new_r, splice) = self.compose_into(buf, r, &text);
        *marked = Some(new_r);
        Some(splice)
    }

    /// Shared `EntityInputHandler::replace_and_mark_text_in_range`. Empty text
    /// cancels the composition and restores the prior selection with no undo step.
    pub(crate) fn replace_and_mark(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        r16: Option<Range<usize>>,
        text: &str,
        new_sel: Option<Range<usize>>,
    ) -> MarkStep {
        let text = text.replace(['\r', '\n'], " ");
        if text.is_empty() {
            return MarkStep::Cancelled(self.cancel(buf, marked));
        }
        let r = target_range(buf, marked, r16);
        #[cfg(windows)]
        {
            self.native_preedit = crate::win_ime::Composition::current();
        }
        let (new_r, splice) = self.compose_into(buf, r, &text);
        *marked = Some(new_r.clone());
        if let Some(ns) = new_sel {
            let sel = range_from_utf16(&text, ns);
            buf.anchor = new_r.start + sel.start;
            buf.head = new_r.start + sel.end;
        }
        MarkStep::Updated(splice)
    }

    /// Commits the active composition as one undo step (called when the OS
    /// IME has already ended its preedit).
    pub(crate) fn commit(&mut self, buf: &mut Buffer, marked: &mut Option<Range<usize>>) -> bool {
        #[cfg(windows)]
        {
            self.native_preedit = None;
        }
        if marked.is_none() && self.compose.is_none() {
            return false;
        }
        if let Some(c) = self.compose.take() {
            let new = marked
                .take()
                .map(|m| {
                    let m = clamp_range(&buf.text, m);
                    buf.text[m].to_string()
                })
                .unwrap_or_default();
            let at = buf.text.floor_char_boundary(c.at);
            buf.record_composition(at, c.old, new, c.before, Instant::now());
        }
        *marked = None;
        true
    }

    /// Ends the OS preedit on Windows and commits the composition locally.
    pub(crate) fn commit_local<V: 'static>(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        cx: &mut Context<V>,
    ) -> bool {
        self.end_native_preedit(marked, cx);
        self.commit(buf, marked)
    }

    /// Cancels the active composition, restoring the replaced text and
    /// selection with no undo step.
    pub(crate) fn cancel(&mut self, buf: &mut Buffer, marked: &mut Option<Range<usize>>) -> Option<Splice> {
        #[cfg(windows)]
        {
            self.native_preedit = None;
        }
        if marked.is_none() && self.compose.is_none() {
            return None;
        }
        let m = marked.take();
        let c = self.compose.take();
        match (m, c) {
            (Some(m), Some(c)) => {
                let m = clamp_range(&buf.text, m);
                let splice = buf.replace_raw(m, &c.old);
                buf.anchor = buf.text.floor_char_boundary(c.before.0);
                buf.head = buf.text.floor_char_boundary(c.before.1);
                Some(splice)
            }
            (None, Some(c)) => {
                let at = buf.text.floor_char_boundary(c.at);
                let splice = buf.replace_raw(at..at, &c.old);
                buf.anchor = buf.text.floor_char_boundary(c.before.0);
                buf.head = buf.text.floor_char_boundary(c.before.1);
                Some(splice)
            }
            (Some(m), None) => {
                let m = clamp_range(&buf.text, m);
                Some(buf.replace_raw(m, ""))
            }
            (None, None) => None,
        }
    }

    /// Ends the OS preedit on Windows and cancels the composition locally.
    pub(crate) fn cancel_local<V: 'static>(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        cx: &mut Context<V>,
    ) -> Option<Splice> {
        self.end_native_preedit(marked, cx);
        self.cancel(buf, marked)
    }

    pub(crate) fn move_to(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        at: usize,
        select: bool,
    ) -> bool {
        let committed = self.commit(buf, marked);
        buf.move_to(at, select);
        committed
    }

    pub(crate) fn sideways(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        right: bool,
        select: bool,
    ) -> bool {
        let committed = self.commit(buf, marked);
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

    pub(crate) fn word(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        right: bool,
        select: bool,
    ) -> bool {
        let committed = self.commit(buf, marked);
        let at = buf.word_edge(buf.head, right);
        buf.move_to(at, select);
        committed
    }

    pub(crate) fn select_all(&mut self, buf: &mut Buffer, marked: &mut Option<Range<usize>>) -> bool {
        let committed = self.commit(buf, marked);
        buf.move_to(0, false);
        let n = buf.text.len();
        buf.move_to(n, true);
        committed
    }

    pub(crate) fn mouse_click(
        &mut self,
        buf: &mut Buffer,
        marked: &mut Option<Range<usize>>,
        at: usize,
        click_count: usize,
        shift: bool,
    ) -> (bool, bool) {
        let committed = self.commit(buf, marked);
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

    #[cfg(all(windows, test, feature = "shot"))]
    pub(crate) fn seed_native_preedit_for_test(&mut self) {
        self.native_preedit = Some(Default::default());
    }

    #[cfg(all(windows, test, feature = "shot"))]
    pub(crate) fn has_native_preedit_for_test(&self) -> bool {
        self.native_preedit.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_utf16_table_matches_bufime_ranges() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/utf16-offsets.tsv");
        let mut actual = None;
        for row in table.lines().skip(1) {
            let cols: Vec<&str> = row.split('\t').collect();
            let [case, kind, text, in_a, in_b, out_a, out_b] = cols[..] else {
                panic!("{cols:?}");
            };
            let a: usize = in_a.parse().unwrap();
            let b: usize = in_b.parse().unwrap();
            let wa: usize = out_a.parse().unwrap();
            let wb: usize = out_b.parse().unwrap();
            let buf = Buffer::new(text.to_string());
            let marked = None;
            match kind {
                "rfrom16" => {
                    assert_eq!(abs_range(&buf, &marked, a..b), wa..wb, "{case}");
                    let got = text_for_range(&buf, &marked, a..b, &mut actual).unwrap();
                    assert_eq!(got, &text[wa..wb], "{case}");
                    assert_eq!(actual, Some(range_to_utf16(text, wa..wb)), "{case}");
                }
                "rto16" => {
                    assert_eq!(rel16_range(&buf, &marked, a..b), wa..wb, "{case}");
                }
                _ => {}
            }
        }
    }

    #[cfg(feature = "shot")]
    mod shot {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::{
            Bounds, Context, Entity, EntityInputHandler, Focusable, Render, TestAppContext,
            VisualTestContext, WeakEntity, font, point, px, size,
        };

        use crate::mathpop::MathInput;
        use crate::settings_ui::TemplateInput;
        use crate::source::SourceView;
        use crate::sourcebuf::Buffer;

        trait ImeField: EntityInputHandler + Focusable + Render + Sized + 'static {
            fn buf(&self) -> &Buffer;
            fn buf_mut(&mut self) -> &mut Buffer;
            fn marked(&self) -> Option<std::ops::Range<usize>>;
            fn reset_text(&mut self, text: &str, cx: &mut Context<Self>);
            fn first_line_origin(&self) -> Option<gpui::Point<gpui::Pixels>>;
            #[cfg(windows)]
            fn seed_native_preedit(&mut self);
            #[cfg(windows)]
            fn has_native_preedit(&self) -> bool;
        }

        impl ImeField for SourceView {
            fn buf(&self) -> &Buffer {
                &self.buf
            }
            fn buf_mut(&mut self) -> &mut Buffer {
                &mut self.buf
            }
            fn marked(&self) -> Option<std::ops::Range<usize>> {
                self.marked.clone()
            }
            fn reset_text(&mut self, text: &str, cx: &mut Context<Self>) {
                self.set_text(text.to_string(), cx);
            }
            fn first_line_origin(&self) -> Option<gpui::Point<gpui::Pixels>> {
                self.painted.get(self.rev).and_then(|p| p.get(&0).map(|(b, _)| b.origin))
            }
            #[cfg(windows)]
            fn seed_native_preedit(&mut self) {
                self.seed_native_preedit_for_test();
            }
            #[cfg(windows)]
            fn has_native_preedit(&self) -> bool {
                self.has_native_preedit_for_test()
            }
        }

        impl ImeField for MathInput {
            fn buf(&self) -> &Buffer {
                &self.buf
            }
            fn buf_mut(&mut self) -> &mut Buffer {
                &mut self.buf
            }
            fn marked(&self) -> Option<std::ops::Range<usize>> {
                self.marked.clone()
            }
            fn reset_text(&mut self, text: &str, cx: &mut Context<Self>) {
                self.reset_text_for_test(text, cx);
            }
            fn first_line_origin(&self) -> Option<gpui::Point<gpui::Pixels>> {
                self.first_line_origin_for_test()
            }
            #[cfg(windows)]
            fn seed_native_preedit(&mut self) {
                self.seed_native_preedit_for_test();
            }
            #[cfg(windows)]
            fn has_native_preedit(&self) -> bool {
                self.has_native_preedit_for_test()
            }
        }

        impl ImeField for TemplateInput {
            fn buf(&self) -> &Buffer {
                &self.buf
            }
            fn buf_mut(&mut self) -> &mut Buffer {
                &mut self.buf
            }
            fn marked(&self) -> Option<std::ops::Range<usize>> {
                self.marked_range_for_script()
            }
            fn reset_text(&mut self, text: &str, cx: &mut Context<Self>) {
                self.set_text(text.to_string(), cx);
            }
            fn first_line_origin(&self) -> Option<gpui::Point<gpui::Pixels>> {
                self.first_line_origin_for_test()
            }
            #[cfg(windows)]
            fn seed_native_preedit(&mut self) {
                self.seed_native_preedit_for_test();
            }
            #[cfg(windows)]
            fn has_native_preedit(&self) -> bool {
                self.has_native_preedit_for_test()
            }
        }

        fn paint(vcx: &mut VisualTestContext) {
            vcx.run_until_parked();
            vcx.update(|w, cx| w.draw(cx).clear(cx));
            vcx.run_until_parked();
        }

        fn check_field<V: ImeField>(name: &str, make: impl FnOnce(&mut Context<V>) -> V) {
            let mut app = TestAppContext::single();
            let (view, vcx): (Entity<V>, &mut VisualTestContext) = app.add_window_view(move |_, cx| make(cx));
            vcx.simulate_resize(size(px(400.0), px(200.0)));
            vcx.update(|w, cx| {
                w.activate_window();
                let focus = view.read(cx).focus_handle(cx);
                w.focus(&focus, cx);
            });
            paint(vcx);

            // 1. Compose -> change -> commit (single undo step).
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                v.buf_mut().move_to(1, false);
                v.buf_mut().move_to(8, true); // select "中😀"
                v.replace_and_mark_text_in_range(None, "zh", None, w, cx);
                assert_eq!(v.buf().text, "azhb", "{name}");
                assert_eq!(v.marked_text_range(w, cx), Some(1..3), "{name}");

                v.replace_and_mark_text_in_range(None, "zhong", Some(1..3), w, cx);
                assert_eq!(v.buf().text, "azhongb", "{name}");
                assert_eq!(v.marked_text_range(w, cx), Some(1..6), "{name}");
                assert_eq!(v.selected_text_range(false, w, cx).unwrap().range, 2..4, "{name}");

                v.replace_text_in_range(None, "文", w, cx);
                assert_eq!(v.buf().text, "a文b", "{name}");
                assert_eq!(v.marked(), None, "{name}");
                assert!(v.buf_mut().undo().is_some(), "{name}");
                assert_eq!(v.buf().text, "a中😀b", "{name}");
                assert!(!v.buf().can_undo(), "{name}: one undo step");
            }));

            // 2. Empty preedit cancels and restores the selection with no undo step.
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                v.buf_mut().move_to(1, false);
                v.buf_mut().move_to(8, true);
                v.replace_and_mark_text_in_range(None, "z", None, w, cx);
                assert_eq!(v.buf().text, "azb", "{name}");
                v.replace_and_mark_text_in_range(None, "", None, w, cx);
                assert_eq!(v.buf().text, "a中😀b", "{name}: cancel restores text");
                assert_eq!(v.buf().sel(), 1..8, "{name}: cancel restores selection");
                assert_eq!(v.marked(), None, "{name}: cancel clears marked");
                assert!(!v.buf().can_undo(), "{name}: cancel adds no undo step");
            }));

            // 3. Reversed, past-the-end, and mid-surrogate ranges never panic.
            paint(vcx);
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                v.buf_mut().move_to(0, false);
                let mut actual = None;
                assert_eq!(v.text_for_range(4..2, &mut actual, w, cx).as_deref(), Some(""), "{name}");
                assert_eq!(actual, Some(4..4), "{name}");
                assert_eq!(v.text_for_range(3..1, &mut actual, w, cx).as_deref(), Some(""), "{name}");
                assert_eq!(actual, Some(4..4), "{name}");
                assert_eq!(v.text_for_range(2..3, &mut actual, w, cx).as_deref(), Some("😀"), "{name}");
                assert_eq!(actual, Some(2..4), "{name}");
                assert_eq!(v.text_for_range(2..99, &mut actual, w, cx).as_deref(), Some("😀b"), "{name}");
                assert_eq!(actual, Some(2..5), "{name}");
                assert_eq!(v.text_for_range(50..99, &mut actual, w, cx).as_deref(), Some(""), "{name}");
                assert_eq!(actual, Some(5..5), "{name}");

                let b = v.bounds_for_range(4..2, Bounds::default(), w, cx).expect("reversed bounds");
                assert_eq!(b.size.width, px(2.0), "{name}");
                assert!(v.bounds_for_range(2..99, Bounds::default(), w, cx).is_some(), "{name}");
                assert!(v.bounds_for_range(50..99, Bounds::default(), w, cx).is_some(), "{name}");

                v.replace_and_mark_text_in_range(Some(4..2), "x", Some(1..0), w, cx);
                assert_eq!(v.buf().text, "a中😀xb", "{name}");
                v.replace_and_mark_text_in_range(None, "", None, w, cx);
                assert_eq!(v.buf().text, "a中😀b", "{name}");
                assert!(!v.buf().can_undo(), "{name}");
            }));

            // 4. Loss of focus commits the composition and clears Windows native_preedit.
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                let n = v.buf().text.len();
                v.buf_mut().move_to(n, false);
                v.replace_and_mark_text_in_range(None, "pi", None, w, cx);
                #[cfg(windows)]
                v.seed_native_preedit();
                assert!(v.marked().is_some(), "{name}");
            }));
            vcx.update(|w, cx| w.blur(cx));
            vcx.run_until_parked();
            vcx.update(|_, cx| view.update(cx, |v, _| {
                assert_eq!(v.marked(), None, "{name}: blur commits");
                assert_eq!(v.buf().text, "a中😀bpi", "{name}: blur keeps text");
                #[cfg(windows)]
                assert!(!v.has_native_preedit(), "{name}: blur clears native_preedit");
                assert!(v.buf_mut().undo().is_some(), "{name}: blur records undo step");
                assert_eq!(v.buf().text, "a中😀b", "{name}");
            }));

            // 5. Multiline: cross-line selection collapses to caret; other-line point returns None.
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                v.reset_text("line0\na中😀b", cx);
                let line1 = v.buf().starts[1];
                v.buf_mut().move_to(0, false);
                v.buf_mut().move_to(line1 + 1, true);
                assert_eq!(v.selected_text_range(false, w, cx).unwrap().range, 1..1, "{name}");
            }));
            paint(vcx);
            vcx.update(|w, cx| view.update(cx, |v, cx| {
                let origin = v.first_line_origin().expect("line 0 painted");
                assert_eq!(v.character_index_for_point(point(origin.x, origin.y), w, cx), None, "{name}");
            }));
        }

        #[test]
        fn multiline_ime_rows_pass_through_all_three_fields() {
            check_field("SourceView", |cx| {
                SourceView::new(
                    WeakEntity::new_invalid(),
                    "a中😀b".into(),
                    Rc::new(RefCell::new(String::new())),
                    crate::editor::state_tests::test_style(),
                    false,
                    false,
                    cx,
                )
            });
            check_field("MathInput", |cx| {
                MathInput::new(
                    WeakEntity::new_invalid(),
                    "a中😀b".into(),
                    true,
                    font("sans"),
                    px(16.0),
                    Rc::new(RefCell::new(String::new())),
                    cx,
                )
            });
            check_field("TemplateInput", |cx| {
                TemplateInput::new(WeakEntity::new_invalid(), "a中😀b".into(), font("sans"), cx)
            });
        }
    }
}
