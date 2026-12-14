//! Text edits of the one-line `FindInput`: byte and UTF-16 offsets, typed
//! and pasted replacements, and IME composition, kept free of GPUI so they
//! can be tested headlessly.

use std::ops::Range;

use super::FindInputEvent;

pub(super) fn clamp_char_boundary(text: &str, mut o: usize) -> usize {
    o = o.min(text.len());
    while o > 0 && !text.is_char_boundary(o) {
        o -= 1;
    }
    o
}

pub(super) fn clamp_range(text: &str, r: Range<usize>) -> Range<usize> {
    let a = clamp_char_boundary(text, r.start);
    let b = clamp_char_boundary(text, r.end).max(a);
    a..b
}

pub(super) fn to16(text: &str, o: usize) -> usize {
    text[..clamp_char_boundary(text, o)].encode_utf16().count()
}

pub(super) fn from16(text: &str, o16: usize) -> usize {
    let mut n = 0;
    for (i, ch) in text.char_indices() {
        if n >= o16 {
            return i;
        }
        n += ch.len_utf16();
    }
    text.len()
}

pub(super) fn range16(text: &str, r: &Range<usize>) -> Range<usize> {
    to16(text, r.start)..to16(text, r.end)
}

pub(super) fn range8(text: &str, r: &Range<usize>) -> Range<usize> {
    from16(text, r.start)..from16(text, r.end)
}

pub(crate) fn committed_input_text<'a>(
    text: &'a str,
    marked: &Option<Range<usize>>,
) -> std::borrow::Cow<'a, str> {
    let Some(m) = marked else {
        return std::borrow::Cow::Borrowed(text);
    };
    let m = clamp_range(text, m.clone());
    if m.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() - m.len());
    out.push_str(&text[..m.start]);
    out.push_str(&text[m.end..]);
    std::borrow::Cow::Owned(out)
}

pub(crate) fn ime_submit_consumes_key(marked: &Option<Range<usize>>) -> bool {
    marked.is_some()
}

pub(crate) fn ime_unmark(marked: &mut Option<Range<usize>>) -> bool {
    marked.take().is_some()
}

/// A typed or pasted edit to a one-line input: `range` becomes `s` (line
/// breaks as spaces) with the cursor after it. A read-only input keeps its
/// text and selection. Says whether the text changed.
pub(crate) fn input_replace(
    text: &mut String,
    sel: &mut Range<usize>,
    reversed: &mut bool,
    read_only: bool,
    range: Range<usize>,
    s: &str,
) -> bool {
    if read_only {
        return false;
    }
    let clean = s.replace(['\r', '\n'], " ");
    text.replace_range(range.clone(), &clean);
    let o = range.start + clean.len();
    *sel = o..o;
    *reversed = false;
    true
}

pub(crate) fn ime_replace_commit(
    text: &mut String,
    sel: &mut Range<usize>,
    reversed: &mut bool,
    marked: &mut Option<Range<usize>>,
    range16: Option<Range<usize>>,
    s: &str,
) -> bool {
    let was_marked = marked.is_some();
    let r = clamp_range(
        text,
        range16
            .map(|r| range8(text, &r))
            .or_else(|| marked.clone())
            .unwrap_or_else(|| sel.clone()),
    );
    *marked = None;
    let clean = s.replace(['\r', '\n'], " ");
    text.replace_range(r.clone(), &clean);
    let o = r.start + clean.len();
    *sel = o..o;
    *reversed = false;
    was_marked || !r.is_empty() || !clean.is_empty()
}

pub(crate) fn ime_replace_and_mark(
    text: &mut String,
    sel: &mut Range<usize>,
    reversed: &mut bool,
    marked: &mut Option<Range<usize>>,
    range16: Option<Range<usize>>,
    s: &str,
    new_sel16: Option<Range<usize>>,
) -> bool {
    let was_marked = marked.is_some();
    let r = clamp_range(
        text,
        range16
            .map(|r| range8(text, &r))
            .or_else(|| marked.clone())
            .unwrap_or_else(|| sel.clone()),
    );
    let clean = s.replace(['\r', '\n'], " ");
    text.replace_range(r.clone(), &clean);
    *marked = (!clean.is_empty()).then(|| r.start..r.start + clean.len());
    *sel = new_sel16
        .map(|ns| {
            let base16 = to16(text, r.start);
            from16(text, base16 + ns.start)..from16(text, base16 + ns.end)
        })
        .unwrap_or(r.start + clean.len()..r.start + clean.len());
    *reversed = false;
    marked.is_none() && (was_marked || !r.is_empty())
}

pub(crate) fn ime_cancel(
    text: &mut String,
    sel: &mut Range<usize>,
    reversed: &mut bool,
    marked: &mut Option<Range<usize>>,
) -> FindInputEvent {
    if let Some(m) = marked.take() {
        let m = clamp_range(text, m);
        text.replace_range(m.clone(), "");
        *sel = m.start..m.start;
        *reversed = false;
        FindInputEvent::Changed
    } else {
        FindInputEvent::Cancel
    }
}
