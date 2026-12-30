//! Inline mark toggling (Electron `src/rich/commands.js`) and Markdown
//! input rules (Electron `src/rich/editor.js`), operating purely on the
//! editable document tree.

use std::ops::Range;

use crate::doc::Document;
use crate::edit::{ATOM, Caret, Flat, Step, TextPath, block_at, block_at_mut, sibling_before};
use crate::model::{Block, Inline, ListItem, Marks, RawKind, plain};
use crate::select::ordered;

/// Inline formatting marks toggled by keys and the selection bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatMark {
    Strong,
    Em,
    Strike,
    Code,
}

impl FormatMark {
    /// Whether `m` has this mark.
    pub fn get(self, m: Marks) -> bool {
        match self {
            FormatMark::Strong => m.strong,
            FormatMark::Em => m.em,
            FormatMark::Strike => m.strike,
            FormatMark::Code => m.code,
        }
    }

    fn set(self, m: &mut Marks, value: bool) {
        match self {
            FormatMark::Strong => m.strong = value,
            FormatMark::Em => m.em = value,
            FormatMark::Strike => m.strike = value,
            FormatMark::Code => m.code = value,
        }
    }
}

/// Toggles `kind` on `m` (clearing `src`), used for stored marks on an empty caret.
pub fn toggle_format_mark(mut m: Marks, kind: FormatMark) -> Marks {
    let next = !kind.get(m);
    kind.set(&mut m, next);
    m.src = false;
    m
}

/// Inserts `s` at `caret`, applying `stored` marks when present (or inheriting
/// marks at `caret.at`), matching ProseMirror's `storedMarks`.
pub fn insert_text_with_marks(doc: &mut Document, caret: &Caret, s: &str, stored: Option<Marks>) -> Caret {
    if s.chars().all(|c| c == '\r' || c == '\n') {
        return caret.clone();
    }
    replace_range_with_marks(doc, &caret.path, caret.at, caret.at, s, stored)
}

/// Replaces `from..to` with `s` in a single `set_flat` call (applying `stored`
/// marks when present, or inheriting marks at `from`), so raw HTML/quote blocks
/// remap `RawInner` once instead of through an empty intermediate source.
pub fn replace_range_with_marks(
    doc: &mut Document,
    path: &TextPath,
    from: usize,
    to: usize,
    s: &str,
    stored: Option<Marks>,
) -> Caret {
    let clean: String = s.chars().filter(|&c| c != '\r' && c != '\n').collect();
    if doc.is_code(path) || doc.is_open_raw_block(path) {
        return doc.replace_raw_range(path, from, to, &clean);
    }
    let Some(mut f) = doc.flat(path) else {
        return Caret { path: path.clone(), at: from };
    };
    let lo = from.min(f.text.len());
    let hi = to.min(f.text.len()).max(lo);
    if lo < hi {
        f.delete(lo, hi);
    }
    if !clean.is_empty() {
        let at_marks = f.marks_at(lo);
        let marks = if at_marks.src {
            at_marks
        } else {
            stored.unwrap_or(Marks { code: at_marks.code && lo > 0, ..at_marks })
        };
        let link = f.link_for_insert(lo);
        let html = f.html_marks_at(lo).to_vec();
        let piece = Flat::text_piece(&clean, marks, link, html);
        f.splice(lo, lo, &piece);
    }
    doc.set_flat(path, &f);
    Caret {
        path: path.clone(),
        at: lo + clean.len(),
    }
}

/// Marks on the character to either side of a caret, including embedded code.
pub fn inline_code_sides(flat: &Flat, at: usize) -> (Marks, Marks) {
    let before = (at > 0).then(|| flat.marks_at(at));
    let after = (at < flat.text.len()).then(|| flat.marks_at(flat.next(at)));
    (
        before.unwrap_or_else(|| Marks { code: false, ..after.unwrap_or_default() }),
        after.unwrap_or_else(|| Marks { code: false, ..before.unwrap_or_default() }),
    )
}

fn block_selection_slice(flat: &Flat, path: &TextPath, s: &Caret, e: &Caret) -> Range<usize> {
    let from = if *path == s.path { s.at } else { 0 }.min(flat.text.len());
    let to = if *path == e.path { e.at } else { flat.text.len() }.min(flat.text.len());
    from..to.max(from)
}

fn trim_ws_range(text: &str, range: Range<usize>) -> Range<usize> {
    let slice = &text[range.clone()];
    let lead = slice.len() - slice.trim_start().len();
    let trimmed_end = slice.trim_end();
    let end = range.start + trimmed_end.len();
    let start = (range.start + lead).min(end);
    start..end
}

fn set_mark_in_range(flat: &mut Flat, range: Range<usize>, kind: FormatMark, value: bool) -> bool {
    if range.start >= range.end {
        return false;
    }
    // Object offsets once, not a run walk per character.
    let objects: std::collections::HashSet<usize> = flat.objects().map(|(at, _)| at).collect();
    let mut changed = false;
    // Split marks runs at range boundaries and update non-`src`, non-atom spans.
    let mut next_marks: Vec<(usize, Marks)> = Vec::with_capacity(flat.marks.len() + 2);
    let mut cur = 0usize;
    for &(len, m) in &flat.marks {
        let run_end = cur + len;
        let parts = [
            (cur, cur.max(range.start).min(run_end), false),
            (cur.max(range.start), run_end.min(range.end), true),
            (cur.max(range.end).min(run_end), run_end, false),
        ];
        for (a, b, inside) in parts {
            if a >= b {
                continue;
            }
            if !inside || m.src {
                push_mark_run(&mut next_marks, b - a, m);
                continue;
            }
            // Keep object bytes at Marks::default() as Flat::from_inlines expects.
            let mut seg_start = a;
            for (rel, ch) in flat.text[a..b].char_indices() {
                let idx = a + rel;
                if objects.contains(&idx) || (kind == FormatMark::Code && ch == '\n') {
                    if seg_start < idx {
                        let mut nm = m;
                        if kind.get(nm) != value {
                            kind.set(&mut nm, value);
                            changed = true;
                        }
                        push_mark_run(&mut next_marks, idx - seg_start, nm);
                    }
                    push_mark_run(&mut next_marks, ch.len_utf8(), Marks::default());
                    seg_start = idx + ch.len_utf8();
                }
            }
            if seg_start < b {
                let mut nm = m;
                if kind.get(nm) != value {
                    kind.set(&mut nm, value);
                    changed = true;
                }
                push_mark_run(&mut next_marks, b - seg_start, nm);
            }
        }
        cur = run_end;
    }
    flat.marks = next_marks;
    changed
}

fn push_mark_run(runs: &mut Vec<(usize, Marks)>, len: usize, val: Marks) {
    if len == 0 {
        return;
    }
    match runs.last_mut() {
        Some((l, last)) if *last == val => *l += len,
        _ => runs.push((len, val)),
    }
}

/// Toggles `kind` over `a..b` using Electron's `toggleFormat` semantics
/// (`prosemirror-commands` `toggleMark(type, null, { removeWhenPresent: false })`):
/// adds if any non-whitespace inline content lacks the mark (trimming outer
/// whitespace per block); removes across the full range if all of it already
/// carries the mark.
pub fn toggle_format_selection(doc: &mut Document, a: &Caret, b: &Caret, kind: FormatMark) -> bool {
    let (s, e) = ordered(a, b);
    if s == e {
        return false;
    }
    let spans = selected_spans(doc, s, e);
    toggle_format_spans(doc, &spans, kind)
}

/// The text places from `s` to `e` that take inline marks (not code, front
/// matter, raw blocks or display math), found one block at a time.
/// Raw blocks are read through `read`.
fn selected_places(
    doc: &Document,
    s: &Caret,
    e: &Caret,
    read: impl Fn(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts> + Copy,
) -> impl Iterator<Item = TextPath> {
    (s.path.block..=e.path.block)
        .flat_map(move |b| doc.places_in(b))
        .filter(move |p| {
            *p >= s.path
                && *p <= e.path
                && !doc.is_code(p)
                && !doc.is_frontmatter(p)
                && !doc.is_local_raw_block_with(p, read)
                && !doc.is_math_display(p)
        })
}

/// `selected_places`, each with its text and its selected byte range.
fn selected_flats(
    doc: &Document,
    s: &Caret,
    e: &Caret,
    read: impl Fn(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts> + Copy,
) -> impl Iterator<Item = (TextPath, Flat, Range<usize>)> {
    selected_places(doc, s, e, read).filter_map(move |p| {
        let flat = doc.flat_with(&p, read)?;
        let range = block_selection_slice(&flat, &p, s, e);
        Some((p, flat, range))
    })
}

fn selected_spans(doc: &Document, s: &Caret, e: &Caret) -> Vec<(TextPath, Range<usize>)> {
    selected_flats(doc, s, e, |p, kind, source| doc.read_raw_texts(p, kind, source)).map(|(p, _, range)| (p, range)).collect()
}

/// Whether toggling `kind` over `a..b` takes it off: bold, italic and strike
/// when all the text there has it (`toggle_format_selection`), inline code
/// when any of it is code (`toggle_code_selection`).
pub fn format_on_selection(doc: &Document, a: &Caret, b: &Caret, kind: FormatMark) -> bool {
    format_on_selection_with(doc, a, b, kind, |p, kind, source| doc.read_raw_texts(p, kind, source))
}

/// `format_on_selection`, reading raw blocks through `read`.
pub fn format_on_selection_with(
    doc: &Document,
    a: &Caret,
    b: &Caret,
    kind: FormatMark,
    read: impl Fn(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts> + Copy,
) -> bool {
    let (s, e) = ordered(a, b);
    if s == e {
        return false;
    }
    let mut spans = selected_flats(doc, s, e, read).map(|(_, flat, range)| (flat, range));
    match kind {
        FormatMark::Code => spans.any(|(flat, range)| {
            let mut end = 0;
            flat.marks.iter().any(|&(len, m)| {
                let start = end;
                end += len;
                m.code && start.max(range.start) < end.min(range.end)
            })
        }),
        _ => all_marked(spans, kind) == Some(true),
    }
}

/// Whether `toggle_format_places` takes `kind` off `places`: all their text has it.
pub fn format_on_places(doc: &Document, places: &[TextPath], kind: FormatMark) -> bool {
    let spans = places.iter().filter_map(|p| {
        let flat = doc.flat(p)?;
        let range = 0..flat.text.len();
        Some((flat, range))
    });
    all_marked(spans, kind) == Some(true)
}

/// Whether all the text in `spans` that takes marks has `kind` (white space
/// and objects do not count against it); `None` when no text there has it or
/// lacks it. Stops at the first text without it.
fn all_marked(spans: impl Iterator<Item = (Flat, Range<usize>)>, kind: FormatMark) -> Option<bool> {
    let mut found = None;
    for (flat, range) in spans {
        let mut end = 0;
        for &(len, m) in &flat.marks {
            let from = end.max(range.start);
            end += len;
            let to = end.min(range.end);
            if from >= to || m.src {
                continue;
            }
            if kind.get(m) {
                found = Some(true);
            } else if flat.text[from..to]
                .char_indices()
                .any(|(i, ch)| !ch.is_whitespace() && !(ch == ATOM && flat.is_object(from + i)))
            {
                return Some(false);
            }
        }
    }
    found
}

/// Toggles `kind` over the whole text of each of `places` (the selected
/// cells of a table), as `toggle_format_selection` does over a selection.
pub fn toggle_format_places(doc: &mut Document, places: &[TextPath], kind: FormatMark) -> bool {
    let spans: Vec<(TextPath, Range<usize>)> =
        places.iter().filter_map(|p| Some((p.clone(), 0..doc.flat(p)?.text.len()))).collect();
    toggle_format_spans(doc, &spans, kind)
}

fn toggle_format_spans(doc: &mut Document, spans: &[(TextPath, Range<usize>)], kind: FormatMark) -> bool {
    let flats = spans.iter().filter_map(|(p, range)| Some((doc.flat(p)?, range.clone())));
    let add = all_marked(flats, kind) == Some(false);

    let mut changed = false;
    for (p, range) in spans {
        let Some(mut flat) = doc.flat(p) else { continue };
        let range = range.clone();
        let apply_range = if add {
            trim_ws_range(&flat.text, range)
        } else {
            range
        };
        if set_mark_in_range(&mut flat, apply_range, kind, add) {
            doc.set_flat(p, &flat);
            changed = true;
        }
    }
    changed
}

/// Toggles inline code over `a..b` using ProseMirror `toggleMark(M.code)`
/// semantics (`removeWhenPresent: true`, `dropSpace: true`), returning the
/// updated selection ends when any change occurred.
pub fn toggle_code_selection(doc: &mut Document, a: &Caret, b: &Caret) -> Option<(Caret, Caret)> {
    let (s, e) = ordered(a, b);
    if s == e {
        return None;
    }
    let paths: Vec<TextPath> = selected_places(doc, s, e, |p, kind, source| doc.read_raw_texts(p, kind, source)).collect();
    if paths.is_empty() {
        return None;
    }

    let has_code = format_on_selection(doc, s, e, FormatMark::Code);
    let mut new_s = s.clone();
    let mut new_e = e.clone();
    let mut changed = false;
    for p in &paths {
        let Some(mut flat) = doc.flat(p) else { continue };
        let range = block_selection_slice(&flat, p, s, e);
        let range = if has_code { range } else { trim_ws_range(&flat.text, range) };
        if set_mark_in_range(&mut flat, range.clone(), FormatMark::Code, !has_code) {
            doc.set_flat(p, &flat);
            if *p == new_s.path {
                new_s.at = range.start;
            }
            if *p == new_e.path {
                new_e.at = range.end;
            }
            changed = true;
        }
    }
    changed.then_some((new_s, new_e))
}

/// Links the text from `a` to `b` to `dest` in every place there that takes
/// inline marks, replacing no text: a selection over several blocks, or the
/// whole note, keeps its blocks and their marks.
pub fn set_link_selection(doc: &mut Document, a: &Caret, b: &Caret, dest: &str) -> bool {
    let (s, e) = ordered(a, b);
    let mut changed = false;
    for (p, range) in selected_spans(doc, s, e) {
        changed |= doc.set_link(&p, range.start, range.end, dest, "");
    }
    changed
}

/// Wraps the single-block selection (or inserts `$x$` at an empty caret) as an
/// open inline formula (`Marks { src: true }`), matching `commands.js::inlineMath`.
/// Returns the inner TeX range `(start, end)` so the caret stays inside `$…$`.
pub fn wrap_inline_math(doc: &mut Document, a: &Caret, b: &Caret) -> Option<(Caret, Caret)> {
    let (s, e) = ordered(a, b);
    if s.path != e.path {
        return None;
    }
    let mut flat = doc.flat(&s.path)?;
    let from = s.at.min(flat.text.len());
    let to = e.at.min(flat.text.len()).max(from);
    let selected = {
        let mut slice = flat.clone();
        slice.delete(to, slice.text.len());
        slice.delete(0, from);
        plain(&slice.to_inlines())
    };
    let inner = if selected.is_empty() { "x" } else { selected.as_str() };
    let text = format!("${inner}$");
    let piece = Flat::text_piece(&text, Marks { src: true, ..Marks::default() }, None, Vec::new());
    flat.splice(from, to, &piece);
    doc.set_flat(&s.path, &flat);
    Some((
        Caret { path: s.path.clone(), at: from + 1 },
        Caret { path: s.path.clone(), at: from + text.len() - 1 },
    ))
}

/// Replaces the single-block selection with an inline formula of its plain
/// text (an empty one at a bare caret), for the editor to open in its
/// formula popover. Gives the formula's offset.
pub fn insert_inline_formula(doc: &mut Document, a: &Caret, b: &Caret) -> Option<Caret> {
    let (s, e) = ordered(a, b);
    if s.path != e.path {
        return None;
    }
    let mut flat = doc.flat(&s.path)?;
    let from = s.at.min(flat.text.len());
    let to = e.at.min(flat.text.len()).max(from);
    let tex = {
        let mut slice = flat.clone();
        slice.delete(to, slice.text.len());
        slice.delete(0, from);
        plain(&slice.to_inlines()).replace(['\r', '\n'], " ")
    };
    let link = if from > 0 { flat.link_for_insert(from) } else { None };
    let html = if from > 0 { flat.html_marks_at(from).to_vec() } else { Vec::new() };
    flat.splice(from, to, &Flat::object_piece(Inline::math(tex), link, html));
    doc.set_flat(&s.path, &flat);
    Some(Caret { path: s.path.clone(), at: from })
}

// ---------------------------------------------------------------------------
// Input rules (src/rich/editor.js lines 452-502)
// ---------------------------------------------------------------------------

/// Result of applying a Markdown input rule after typing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleResult {
    pub caret: Caret,
    /// Top-level block range `[lo, old_hi)` affected before the rule ran.
    pub lo: usize,
    pub old_hi: usize,
}

/// Enter block rules apply to a single text child at the end of a paragraph.
pub fn paragraph_enter_text<'a>(doc: &'a Document, caret: &Caret) -> Option<&'a str> {
    let path = &caret.path;
    if path.cell.is_some() || matches!(path.steps.last(), Some(Step::Details(0))) {
        return None;
    }
    let Block::Paragraph(content) = doc.node(path)? else { return None };
    let [Inline::Text { text, .. }] = content.as_slice() else { return None };
    (caret.at == text.len()).then_some(text)
}

/// A thematic break marker at the caret, awaiting Enter.
pub fn rule_marker<'a>(doc: &'a Document, caret: &Caret) -> Option<&'a str> {
    let text = paragraph_enter_text(doc, caret)?;
    let [marker @ (b'-' | b'*' | b'_'), rest @ ..] = text.as_bytes() else { return None };
    if rest.len() < 2 || !rest.iter().all(|b| b == marker) {
        return None;
    }
    Some(text)
}

/// Enter on a paragraph containing only a thematic break marker.
pub fn enter_rule(doc: &mut Document, caret: &Caret) -> Option<RuleResult> {
    let path = &caret.path;
    let mut replacement = vec![
        Block::raw(rule_marker(doc, caret)?, RawKind::Rule),
        Block::empty_paragraph(),
    ];
    // Like ProseMirror's replace fitting, retain the required first paragraph
    // of a list item when replacing it with a block that cannot be its first child.
    if matches!(path.steps.last(), Some(Step::List(_, 0))) {
        replacement.insert(0, Block::empty_paragraph());
    }
    let next = Document::sibling_after(path, replacement.len() - 1);
    doc.replace_block_with(path, replacement);
    Some(RuleResult { caret: Caret { path: next, at: 0 }, lo: path.block, old_hi: path.block + 1 })
}

/// Enter on a paragraph containing only `<details>`.
pub fn is_details_marker(doc: &Document, caret: &Caret) -> bool {
    paragraph_enter_text(doc, caret).is_some_and(|t| t.eq_ignore_ascii_case("<details>"))
}

/// Enter on a paragraph containing only `<details>`.
pub fn enter_details(doc: &mut Document, caret: &Caret) -> Option<RuleResult> {
    if !is_details_marker(doc, caret) {
        return None;
    }
    let path = &caret.path;
    let details = Block::Details {
        fold: crate::details::Fold::new_default(),
        children: vec![Block::empty_paragraph(), Block::empty_paragraph()],
    };
    let in_list_first = matches!(path.steps.last(), Some(Step::List(_, 0)));
    let replacement = if in_list_first {
        vec![Block::empty_paragraph(), details]
    } else {
        vec![details]
    };
    let mut summary = if in_list_first {
        Document::sibling_after(path, 1)
    } else {
        path.clone()
    };
    summary.steps.push(Step::Details(0));
    doc.replace_block_with(path, replacement);
    Some(RuleResult { caret: Caret { path: summary, at: 0 }, lo: path.block, old_hi: path.block + 1 })
}

/// Shift+Enter in a text block inserts a hard break at the caret.
pub fn insert_hard_break(doc: &mut Document, caret: &Caret) -> Option<Caret> {
    let mut flat = doc.flat(&caret.path)?;
    let piece = Flat::object_piece(Inline::HardBreak, None, Vec::new());
    flat.splice(caret.at, caret.at, &piece);
    doc.set_flat(&caret.path, &flat);
    Some(Caret { path: caret.path.clone(), at: caret.at + ATOM.len_utf8() })
}

/// At the start of a heading, split off a paragraph on its left.
pub fn enter_before_heading(doc: &mut Document, caret: &Caret) -> Option<Caret> {
    let Block::Heading { content, .. } = doc.node(&caret.path)? else { return None };
    if caret.at != 0 || content.is_empty() {
        return None;
    }
    doc.insert_paragraph_beside_block(&caret.path, false);
    Some(Caret { path: Document::sibling_after(&caret.path, 1), at: 0 })
}

/// The current spelling and unescaped serialization of a block that may be
/// reparsed after a keystroke. Keep untouched escapes from its original slot.
pub fn typed_markdown_source(doc: &Document, caret: &Caret, text: &str) -> Option<(String, String)> {
    let path = &caret.path;
    if path.cell.is_none() && !matches!(doc.node(path), Some(Block::Paragraph(_) | Block::Heading { .. })) {
        return None;
    }
    let flat = doc.flat(path)?;
    let markup = |c: char| !c.is_alphanumeric() && !c.is_whitespace();
    if flat.marks_at(caret.at).src || !(text.chars().any(markup)
        || text.chars().any(|c| !c.is_whitespace())
            && (flat.text[..caret.at].chars().next_back().is_some_and(markup) && !flat.is_object(flat.prev(caret.at))
                || flat.text[caret.at..].chars().next().is_some_and(markup) && !flat.is_object(caret.at)))
    {
        return None;
    }
    if let Some((row, col)) = path.cell {
        let table = doc.table_at(path)?;
        let source = table.rows.get(row)?.get(col)?.text.clone();
        return Some((source, crate::write::write_cell(&flat.to_inlines(), false)));
    }
    let entry = doc.blocks.get(path.block)?;
    let unescaped = crate::write::write_with(&entry.block, false);
    let ref_defs = doc.ref_defs_arc();
    let source = entry.origin.and_then(|i| doc.slots().get(i)).and_then(|slot| {
        let source = slot.text.as_deref()?;
        Some(if slot.node == entry.block {
            source.to_owned()
        } else {
            crate::read::with_ref_defs_arc(ref_defs, || crate::merge::merge(source, &slot.node, &entry.block))
        })
    }).unwrap_or_else(|| crate::write::write_block(&entry.block));
    Some((source, unescaped))
}

/// Reparse newly typed Markdown when it changes inline formatting without
/// changing the block structure. The caret follows the unchanged text after it.
pub fn apply_typed_markdown(doc: &mut Document, caret: &Caret, source: &str, before: &str) -> Option<Caret> {
    let ref_defs = std::sync::Arc::clone(doc.ref_defs_arc());
    crate::read::with_ref_defs_arc(&ref_defs, || {
        let path = &caret.path;
        if path.cell.is_some() {
            let old = doc.flat(path)?.to_inlines();
            let text = crate::write::write_cell(&old, false);
            for candidate in crate::merge::splices(source, before, &text) {
                if candidate == source {
                    continue;
                }
                let next = crate::cell::paste_inlines(&candidate);
                if let Some(at) = retyped_offset(&old, &next, caret.at) {
                    doc.set_cell(path, next);
                    return Some(Caret { path: path.clone(), at });
                }
            }
            return None;
        }
        let entry = doc.blocks.get_mut(path.block)?;
        let text = crate::write::write_with(&entry.block, false);
        for candidate in crate::merge::splices(source, before, &text) {
            if candidate == source {
                continue;
            }
            let mut parsed = crate::read::parse_blocks(&candidate);
            if parsed.len() != 1 {
                continue;
            }
            let next = parsed.pop()?;
            let Some(parsed_leaf) = block_at(&next, &path.steps) else { continue };
            let Some(leaf) = block_at_mut(&mut entry.block, &path.steps) else { continue };
            let inlines = match (&*leaf, parsed_leaf) {
                (Block::Paragraph(_), Block::Paragraph(inlines)) => inlines,
                (Block::Heading { level, .. }, Block::Heading { level: new, content }) if level == new => content,
                _ => continue,
            };
            let old_inlines = match &*leaf {
                Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => inlines,
                _ => unreachable!(),
            };
            let Some(at) = retyped_offset(old_inlines, inlines, caret.at) else { continue };
            let mut checked = entry.block.clone();
            *block_at_mut(&mut checked, &path.steps)? = parsed_leaf.clone();
            if checked != next {
                continue;
            }
            entry.block = checked;
            return Some(Caret { path: path.clone(), at });
        }
        None
    })
}

fn retyped_offset(old: &[Inline], next: &[Inline], at: usize) -> Option<usize> {
    if old == next
        || next.iter().chain(old).all(|node| matches!(node, Inline::Text { .. }))
            && plain(next).trim_end() == plain(old).trim_end()
    {
        return None;
    }
    let old = Flat::from_inlines(old);
    let next = Flat::from_inlines(next);
    let suffix = old.text.get(at..)?.chars().rev().zip(next.text.chars().rev())
        .take_while(|(a, b)| a == b).map(|(ch, _)| ch.len_utf8()).sum::<usize>();
    Some(next.text.len() - suffix)
}

#[derive(Debug, Clone)]
enum Match {
    InlineMath { open: usize, tex: String },
    DisplayMath,
    BulletList { marker: char },
    OrderedList { order: u64, delim: char },
    TaskItem { checked: bool },
    Blockquote,
    Heading { level: u8 },
    CodeBlock { fence: &'static str, params: String },
}

fn is_inline_ws(c: char) -> bool {
    c.is_whitespace() && c != '\n' && c != '\r'
}

fn is_js_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn match_inline_math(prefix: &str) -> Option<(usize, String)> {
    if !prefix.ends_with('$') {
        return None;
    }
    let close = prefix.len() - 1;
    let open = prefix[..close].rfind(['$', '\n'])?;
    if prefix.as_bytes()[open] != b'$' {
        return None;
    }
    let tex = &prefix[open + 1..close];
    if tex.is_empty() {
        return None;
    }
    let first = tex.chars().next()?;
    let last = tex.chars().next_back()?;
    if first.is_whitespace() || last.is_whitespace() {
        return None;
    }
    if let Some(prev) = prefix[..open].chars().next_back() {
        if prev == '$' || prev == '\\' || is_js_word(prev) {
            return None;
        }
    }
    Some((open, tex.to_string()))
}

fn trailing_ws_char(s: &str) -> Option<(usize, char)> {
    let ch = s.chars().next_back()?;
    if is_inline_ws(ch) {
        Some((s.len() - ch.len_utf8(), ch))
    } else {
        None
    }
}

fn match_rule(doc: &Document, caret: &Caret, typed_len: usize) -> Option<Match> {
    if typed_len == 0
        || doc.is_code(&caret.path)
        || doc.is_frontmatter(&caret.path)
        || doc.is_local_raw_block(&caret.path)
        || doc.is_math_display(&caret.path)
    {
        return None;
    }
    let flat = doc.flat(&caret.path)?;
    if caret.at > flat.text.len() || !flat.text.is_char_boundary(caret.at) {
        return None;
    }
    if flat.marks_at(caret.at).src || flat.marks_at(caret.at).code {
        return None;
    }
    let insert_from = caret.at.checked_sub(typed_len)?;
    // Match against the most recent 500 UTF-16 units plus the new input.
    let mut units = 0;
    let start = flat.text.get(..insert_from)?.char_indices().rev().find_map(|(at, ch)| {
        units += ch.len_utf16();
        (units > 500).then_some(at + ch.len_utf8())
    }).unwrap_or(0);
    let prefix = &flat.text[start..caret.at];
    let block = doc.node(&caret.path)?;
    let is_para = matches!(block, Block::Paragraph(_));
    // Where a block can take another's place: the note, a quote, a fold's
    // body (not its summary line) or a list item past its first paragraph.
    let in_block_container = matches!(caret.path.steps.last(), None | Some(Step::Quote(_) | Step::Details(1..) | Step::List(_, 1..) | Step::Column(_, _)));
    let can_wrap_para = is_para && in_block_container;

    // 1. Inline formula: `/(?<![$\\\w])\$([^$\s](?:[^$]*[^$\s])?)\$$/`
    if let Some((open, tex)) = match_inline_math(prefix)
        && start + open <= insert_from
        && !flat.objects().any(|(at, _)| (start + open..caret.at).contains(&at))
    {
        return Some(Match::InlineMath { open: start + open, tex });
    }

    // A table cell holds inline content only (Electron's schema), so the
    // block rules below cannot apply there.
    if caret.path.cell.is_some() || start != 0 {
        return None;
    }

    // All remaining rules require a trailing single whitespace character and
    // start at the beginning of the block (`start = 0 <= insert_from`).
    let (before_ws_len, _) = trailing_ws_char(prefix)?;
    let head = &prefix[..before_ws_len];

    // 2. Display formula: `/^\$\$\s$/`
    if can_wrap_para && head == "$$" && flat.text[caret.at..].trim().is_empty() {
        return Some(Match::DisplayMath);
    }

    // 3. Bullet list: `/^\s*([-+*])\s$/`
    if can_wrap_para {
        let trimmed = head.trim_start_matches(is_inline_ws);
        if let Some(marker) = trimmed.chars().next().filter(|&c| trimmed.len() == c.len_utf8() && matches!(c, '-' | '+' | '*')) {
            return Some(Match::BulletList { marker });
        }
    }

    // 4. Ordered list: `/^(\d+)([.)])\s$/`
    if can_wrap_para && head.len() >= 2 {
        let last = head.chars().next_back()?;
        if matches!(last, '.' | ')') {
            let digits = &head[..head.len() - 1];
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(order) = digits.parse::<u64>() {
                    return Some(Match::OrderedList { order, delim: last });
                }
            }
        }
    }

    // 5. Task item: `/^\[([ xX])\]\s$/` (only in first paragraph of a list item)
    if is_para {
        if let Some(&Step::List(item_ix, 0)) = caret.path.steps.last() {
            let parent_steps = &caret.path.steps[..caret.path.steps.len() - 1];
            let root = &doc.blocks.get(caret.path.block)?.block;
            if let Some(Block::List { items, .. }) = block_at(root, parent_steps) {
                if items.get(item_ix).is_some_and(|it| it.task.is_none()) {
                    if let Some(checked) = match head {
                        "[ ]" => Some(false),
                        "[x]" | "[X]" => Some(true),
                        _ => None,
                    } {
                        return Some(Match::TaskItem { checked });
                    }
                }
            }
        }
    }

    // 6. Blockquote: `/^\s*>\s$/`
    let quote_depth = caret.path.steps.iter().filter(|s| matches!(s, Step::Quote(_))).count();
    if can_wrap_para && quote_depth < crate::quote::MAX_QUOTE_DEPTH && head.trim_start_matches(is_inline_ws) == ">" {
        return Some(Match::Blockquote);
    }

    // 7. Heading: `/^(#{1,6})\s$/`
    if matches!(block, Block::Paragraph(_) | Block::Heading { .. })
        && in_block_container
        && (1..=6).contains(&head.len())
        && head.bytes().all(|b| b == b'#')
    {
        return Some(Match::Heading { level: head.len() as u8 });
    }

    // 8. Code block: `/^(```|~~~)([\w+#.-]*)\s$/`
    if can_wrap_para {
        let fence = if head.starts_with("```") {
            Some("```")
        } else if head.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(fence) = fence {
            let params = &head[3..];
            if params.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '.' | '-')) {
                return Some(Match::CodeBlock { fence, params: params.to_string() });
            }
        }
    }

    None
}

/// Returns `true` when an Electron input rule matches right after inserting
/// `typed_len` bytes before `caret.at`.
pub fn has_input_rule_match(doc: &Document, caret: &Caret, typed_len: usize) -> bool {
    match_rule(doc, caret, typed_len).is_some()
}

fn wrap_or_join_list(doc: &mut Document, p: &TextPath, item: ListItem, start: Option<u64>, marker: char) -> RuleResult {
    let top = p.block;
    if let Some(prev_p) = sibling_before(p) {
        let can_join = match (doc.node(&prev_p), start) {
            (Some(Block::List { start: None, .. }), None) => true,
            (Some(Block::List { start: Some(order), items, .. }), Some(n)) => {
                order.saturating_add(items.len() as u64) == n
            }
            _ => false,
        };
        if can_join {
            let new_ix = if let Some(Block::List { items, .. }) = doc.node_mut(&prev_p) {
                items.push(item);
                items.len() - 1
            } else {
                unreachable!()
            };
            doc.remove_preserving_defs(p);
            let mut joined = prev_p;
            joined.steps.push(Step::List(new_ix, 0));
            return RuleResult {
                caret: Caret { path: joined, at: 0 },
                lo: if p.steps.is_empty() { top.saturating_sub(1) } else { top },
                old_hi: top + 1,
            };
        }
    }

    let list = Block::List {
        start,
        marker,
        tight: true,
        items: vec![item],
    };
    doc.replace_block_with(p, vec![list]);
    let mut item_path = p.clone();
    item_path.steps.push(Step::List(0, 0));
    RuleResult {
        caret: Caret { path: item_path, at: 0 },
        lo: top,
        old_hi: top + 1,
    }
}

/// Applies the first matching Electron input rule right after `typed_len` bytes
/// were inserted before `caret.at`. Returns `None` if no rule matched.
pub fn apply_input_rule(doc: &mut Document, caret: &Caret, typed_len: usize) -> Option<RuleResult> {
    let matched = match_rule(doc, caret, typed_len)?;
    let p = &caret.path;
    let top = p.block;
    match matched {
        Match::InlineMath { open, tex } => {
            let mut flat = doc.flat(p)?;
            let link = if open > 0 { flat.link_for_insert(open) } else { None };
            let html = if open > 0 { flat.html_marks_at(open).to_vec() } else { Vec::new() };
            let piece = Flat::object_piece(Inline::math(tex), link, html);
            flat.splice(open, caret.at, &piece);
            doc.set_flat(p, &flat);
            Some(RuleResult {
                caret: Caret { path: p.clone(), at: open + ATOM.len_utf8() },
                lo: top,
                old_hi: top + 1,
            })
        }
        Match::DisplayMath => {
            doc.replace_block_with(p, vec![Block::MathDisplay { tex: String::new() }]);
            doc.drop_origin(p);
            Some(RuleResult { caret: Caret { path: p.clone(), at: 0 }, lo: top, old_hi: top + 1 })
        }
        Match::BulletList { marker } => {
            let mut flat = doc.flat(p)?;
            flat.delete(0, caret.at);
            let item = ListItem::new(None, vec![Block::Paragraph(flat.to_inlines())]);
            Some(wrap_or_join_list(doc, p, item, None, marker))
        }
        Match::OrderedList { order, delim } => {
            let mut flat = doc.flat(p)?;
            flat.delete(0, caret.at);
            let item = ListItem::new(None, vec![Block::Paragraph(flat.to_inlines())]);
            Some(wrap_or_join_list(doc, p, item, Some(order), delim))
        }
        Match::TaskItem { checked } => {
            let mut flat = doc.flat(p)?;
            flat.delete(0, caret.at);
            doc.set_flat(p, &flat);
            let &Step::List(item_ix, _) = p.steps.last()? else {
                return None;
            };
            let parent = &p.steps[..p.steps.len() - 1];
            if let Some(Block::List { items, .. }) = block_at_mut(&mut doc.blocks[top].block, parent) {
                items[item_ix].task = Some(checked);
                items[item_ix].task_gap_removed = false;
            }
            Some(RuleResult {
                caret: Caret { path: p.clone(), at: 0 },
                lo: top,
                old_hi: top + 1,
            })
        }
        Match::Blockquote => {
            let mut flat = doc.flat(p)?;
            let rest = flat.split_off(caret.at);
            let paragraph = Block::Paragraph(rest.to_inlines());
            if let Some(mut prev) = sibling_before(p)
                && let Some(Block::Quote(children)) = doc.node_mut(&prev)
            {
                let index = children.len();
                children.push(paragraph);
                doc.remove_preserving_defs(p);
                let lo = prev.block;
                prev.steps.push(Step::Quote(index));
                return Some(RuleResult { caret: Caret { path: prev, at: 0 }, lo, old_hi: top + 1 });
            }
            doc.replace_block_with(p, vec![Block::Quote(vec![paragraph])]);
            let mut next_path = p.clone();
            next_path.steps.push(Step::Quote(0));
            let next = Caret { path: next_path, at: 0 };
            Some(RuleResult { caret: next, lo: top, old_hi: top + 1 })
        }
        Match::Heading { level } => {
            let mut flat = doc.flat(p)?;
            flat.delete(0, caret.at);
            doc.replace_block_with(p, vec![Block::Heading { level, content: flat.to_inlines() }]);
            Some(RuleResult {
                caret: Caret { path: p.clone(), at: 0 },
                lo: top,
                old_hi: top + 1,
            })
        }
        Match::CodeBlock { fence, params } => {
            let mut flat = doc.flat(p)?;
            let rest = flat.split_off(caret.at);
            let body = plain(&rest.to_inlines());
            let source = if body.is_empty() {
                format!("{fence}{params}\n{fence}")
            } else {
                format!("{fence}{params}\n{body}\n{fence}")
            };
            doc.replace_block_with(p, vec![Block::raw(source, RawKind::Code)]);
            Some(RuleResult { caret: Caret { path: p.clone(), at: 0 }, lo: top, old_hi: top + 1 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::Entry;

    #[test]
    fn enter_converts_each_thematic_break_spelling_and_preserves_it_on_reopen() {
        for marker in ["---", "***", "___", "-----", "*****", "_____"] {
            let mut doc = Document::open("before\n\nafter\n");
            let path = TextPath::top(1);
            doc.blocks.insert(1, Entry::new(Block::empty_paragraph(), None));
            let caret = doc.insert_text(&Caret { path: path.clone(), at: 0 }, marker);
            assert!(matches!(doc.node(&path), Some(Block::Paragraph(_))));
            let result = enter_rule(&mut doc, &caret).unwrap();
            assert_eq!(result.caret, Caret { path: TextPath::top(2), at: 0 });
            assert_eq!(doc.node(&result.caret.path), Some(&Block::empty_paragraph()));
            let rule = Block::raw(marker, RawKind::Rule);
            assert_eq!(doc.node(&path), Some(&rule));
            let saved = doc.save();
            let reopened = Document::open(&saved);
            assert_eq!(reopened.node(&path), Some(&rule));
            assert_eq!(reopened.save(), saved);
        }
    }

    #[test]
    fn enter_only_converts_a_whole_marker_in_a_paragraph() {
        for text in ["--", "*_*", " ---", "--- ", "---x", "—", "a***"] {
            let mut doc = Document::open("");
            let caret = doc.insert_text(&Caret { path: TextPath::top(0), at: 0 }, text);
            assert!(enter_rule(&mut doc, &caret).is_none(), "{text:?}");
        }
        let mut doc = Document::open("");
        let mut caret = doc.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "---");
        caret.at = 2;
        assert!(enter_rule(&mut doc, &caret).is_none());
        let doc = Document::open("**-**--\n");
        let caret = Caret { path: TextPath::top(0), at: 3 };
        assert!(rule_marker(&doc, &caret).is_none());
    }

    #[test]
    fn deleting_a_selected_only_rule_keeps_an_editable_paragraph() {
        for (source, steps) in [("---\n", vec![]), ("> ---\n", vec![Step::Quote(0)])] {
            let mut doc = Document::open(source);
            let path = TextPath { block: 0, steps, cell: None };
            doc.delete_node(&path);
            assert_eq!(doc.node(&TextPath::top(0)), Some(&Block::empty_paragraph()));
        }
    }

    #[test]
    fn shift_enter_inserts_a_hard_break_and_enter_at_heading_start_keeps_the_heading() {
        let mut doc = Document::open("before after\n");
        let caret = insert_hard_break(&mut doc, &Caret { path: TextPath::top(0), at: 6 }).unwrap();
        assert_eq!(caret.at, 6 + ATOM.len_utf8());
        let saved = doc.save();
        assert!(saved.starts_with("before\\\n"));
        assert!(matches!(Document::open(&saved).flat(&caret.path).unwrap().atom_at(6), Some(Inline::HardBreak)));

        let mut doc = Document::open("# Heading\n");
        let caret = enter_before_heading(&mut doc, &Caret { path: TextPath::top(0), at: 0 }).unwrap();
        assert_eq!(caret.path, TextPath::top(1));
        assert_eq!(doc.node(&TextPath::top(0)), Some(&Block::empty_paragraph()));
        assert!(matches!(doc.node(&caret.path), Some(Block::Heading { level: 1, .. })));
    }

    #[test]
    fn a_hard_break_at_a_block_end_writes_no_backslash() {
        // Review item 6: `a\` would read back as a literal backslash.
        let mut doc = Document::open("a\n\nb\n");
        let caret = insert_hard_break(&mut doc, &Caret { path: TextPath::top(0), at: 1 }).unwrap();
        assert_eq!(doc.save(), "a\n\nb\n");
        doc.insert_text(&caret, "c");
        assert_eq!(doc.save(), "a\\\nc\n\nb\n");
    }

    #[test]
    fn enter_details_rule_creates_empty_fold_with_caret_in_summary() {
        let mut doc = Document::open("");
        let caret = doc.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "<details>");
        let res = enter_details(&mut doc, &caret).unwrap();
        assert_eq!(res.caret, Caret { path: TextPath { block: 0, steps: vec![Step::Details(0)], cell: None }, at: 0 });
        assert_eq!(doc.save(), "<details>\n<summary></summary>\n\n</details>");

        // Does not trigger if extra text is present.
        let mut doc2 = Document::open("");
        let c2 = doc2.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "<details>x");
        assert!(enter_details(&mut doc2, &c2).is_none());

        // Inside list item keeps leading paragraph.
        let mut doc3 = Document::open("- a\n");
        let caret3 = doc3.enter(&Caret { path: TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }, at: 1 });
        let lc = doc3.insert_text(&caret3, "<details>");
        let res3 = enter_details(&mut doc3, &lc).unwrap();
        assert_eq!(res3.caret.path.steps, vec![Step::List(1, 1), Step::Details(0)]);
    }

    #[test]
    fn inline_formula_rule_looks_back_safely_through_multibyte_text() {
        let mut doc = Document::open(&"中".repeat(400));
        let path = TextPath::top(0);
        let at = doc.flat(&path).unwrap().text.len();
        let caret = doc.insert_text(&Caret { path, at }, " $x$");
        let result = apply_input_rule(&mut doc, &caret, 3).unwrap();
        assert!(matches!(doc.flat(&result.caret.path).unwrap().atom_at(at + 1), Some(Inline::Math { tex, .. }) if tex == "x"));
    }

    #[test]
    fn closing_edited_formula_marks_only_its_source_as_replaced() {
        let mut doc = Document::open("🙂 $x$ and $x$ tail\n");
        let path = TextPath::top(0);
        let at = "🙂 ".len();
        let source = doc.open_formula(&path, at).unwrap();
        let end = insert_text_with_marks(&mut doc, &Caret { path: path.clone(), at: source.end - 1 }, "+1", None);
        assert!(doc.close_formulas(&path, Some(end.at..end.at)).is_empty());
        let changes = doc.close_formulas(&path, None);
        assert_eq!(changes, vec![(at..source.end + 2, ATOM.len_utf8())]);
        let flat = doc.flat(&path).unwrap();
        assert_eq!(flat.atom_at(at), Some(&Inline::math("x+1")));
        assert_eq!(doc.save(), "🙂 $x+1$ and $x$ tail\n");
    }

    #[test]
    fn typed_markdown_preserves_literal_escapes_and_text_after_the_caret() {
        let mut doc = Document::open("\\* literal suffix\n");
        let path = TextPath::top(0);
        let start = Caret { path, at: 9 };
        let text = "**bold**";
        let (source, before) = typed_markdown_source(&doc, &start, text).unwrap();
        let caret = doc.insert_text(&start, text);
        let caret = apply_typed_markdown(&mut doc, &caret, &source, &before).unwrap();
        assert_eq!(caret.at, 13);
        assert_eq!(doc.save(), "\\* literal**bold** suffix\n");
    }

    #[test]
    fn punctuation_typed_at_a_crlf_line_end_stays_on_its_line() {
        for src in [
            "one\r\ntwo\r\n",
            "- one\r\n- two\r\n",
            "> one\r\n>\r\n> two\r\n",
            "> - one\r\n> - two\r\n",
            "<details open>\r\n<summary>S</summary>\r\n\r\none\r\n\r\ntwo\r\n\r\n</details>\r\n",
        ] {
            for typed in ["!", " Edited.", "。"] {
                let mut doc = Document::open(src);
                let path = doc.text_paths().into_iter().find(|p| doc.flat(p).is_some_and(|f| f.text.starts_with("one"))).unwrap();
                let from = Caret { path, at: 3 };
                let before = typed_markdown_source(&doc, &from, typed);
                let caret = insert_text_with_marks(&mut doc, &from, typed, None);
                if let Some((source, before)) = before {
                    apply_typed_markdown(&mut doc, &caret, &source, &before);
                }
                assert_eq!(doc.save(), src.replacen("one", &format!("one{typed}"), 1));
            }
        }
    }

    #[test]
    fn committed_inline_markdown_reparses_in_a_cell_without_losing_its_suffix() {
        let src = "| heading |\n| ------- |\n| 🙂 $x$ tail |\n";
        let mut doc = Document::open(src);
        let path = doc.places_in(0)[1].clone();
        let at = doc.flat(&path).unwrap().text.find(" tail").unwrap();
        let from = Caret { path, at };
        let text = "**中文**";
        let (source, before) = typed_markdown_source(&doc, &from, text).unwrap();
        let caret = insert_text_with_marks(&mut doc, &from, text, None);
        let caret = apply_typed_markdown(&mut doc, &caret, &source, &before).unwrap();
        let flat = doc.flat(&caret.path).unwrap();
        assert_eq!(&flat.text[caret.at..], " tail");
        assert!(flat.marks_at(caret.at).strong);
        assert!(doc.save().contains("| 🙂 $x$**中文** tail |\n"));
    }

    #[test]
    fn typed_markdown_preserves_reference_links_and_escaped_link_dests() {
        let src = "Lead mark1. Also [Area][id], [Col][], [Short], and [Draft](folder\\(draft\\).md).\n\n[id]: https://example.com/ref \"Title\"\n[Col]: https://example.com/col\n[Short]: https://example.com/short\n";
        let mut doc = Document::open(src);
        let path = TextPath::top(0);
        let at = doc.flat(&path).unwrap().text.find('.').unwrap() + 1;
        let start = Caret { path, at };
        let typed = " edited";
        let (source, before) = typed_markdown_source(&doc, &start, typed).unwrap();
        let caret = doc.insert_text(&start, typed);
        if let Some(next_caret) = apply_typed_markdown(&mut doc, &caret, &source, &before) {
            assert_eq!(doc.flat(&next_caret.path).unwrap().text, "Lead mark1. edited Also Area, Col, Short, and Draft.");
        }
        assert_eq!(
            doc.save(),
            "Lead mark1. edited Also [Area][id], [Col][], [Short], and [Draft](folder\\(draft\\).md).\n\n[id]: https://example.com/ref \"Title\"\n[Col]: https://example.com/col\n[Short]: https://example.com/short\n"
        );
    }

    #[test]
    fn inline_code_edge_edits_keep_the_span_and_insert_in_order() {
        let mut doc = Document::open("a `code` b\n");
        let caret = Caret { path: TextPath::top(0), at: 2 };
        let (plain, code) = inline_code_sides(&doc.flat(&caret.path).unwrap(), caret.at);
        assert!(!plain.code && code.code);
        let next = insert_text_with_marks(&mut doc, &caret, "你", Some(code));
        assert_eq!(next.at, 5);
        let next = insert_text_with_marks(&mut doc, &next, "y", None);
        assert_eq!(next.at, 6);
        let after = Caret { at: 10, ..caret };
        insert_text_with_marks(&mut doc, &after, "z", Some(plain));
        assert_eq!(doc.save(), "a `你ycode`z b\n");
    }

    #[test]
    fn block_shortcuts_apply_in_a_fold_body_but_not_its_summary() {
        // Review item 23.
        let src = "<details open>\n<summary>S</summary>\n\nbody\n\n</details>\n";
        for (typed, want) in [("- ", "- body"), ("1. ", "1. body"), ("> ", "> body"), ("# ", "# body")] {
            let mut doc = Document::open(src);
            let body = doc.text_paths().into_iter().find(|p| p.steps == [Step::Details(1)]).unwrap();
            let caret = doc.insert_text(&Caret { path: body, at: 0 }, typed);
            assert!(apply_input_rule(&mut doc, &caret, typed.len()).is_some(), "{typed}");
            assert!(doc.save().contains(&format!("\n{want}\n")), "{typed}: {}", doc.save());
            let mut doc = Document::open(src);
            let summary = doc.text_paths().into_iter().find(|p| p.steps == [Step::Details(0)]).unwrap();
            let caret = doc.insert_text(&Caret { path: summary, at: 0 }, typed);
            assert!(apply_input_rule(&mut doc, &caret, typed.len()).is_none(), "{typed}");
        }
    }

    #[test]
    fn adjacent_blockquote_input_joins_the_preceding_quote() {
        let mut doc = Document::open("> first\n\nsecond\n");
        let caret = doc.insert_text(&Caret { path: TextPath::top(1), at: 0 }, "> ");
        let result = apply_input_rule(&mut doc, &caret, 2).unwrap();
        assert_eq!(result.caret.path.steps, [Step::Quote(1)]);
        assert_eq!(result.lo, 0);
        assert_eq!(doc.blocks.len(), 1);
    }

    #[test]
    fn block_rules_do_not_fire_in_table_cells() {
        let src = "| a | b |\n| - | - |\n| x | y |\n";
        for seq in ["# ", "- ", "1. ", "> ", "[ ] "] {
            let mut d = Document::open(src);
            let c = Caret { path: TextPath { block: 0, steps: Vec::new(), cell: Some((1, 0)) }, at: 0 };
            assert_eq!(d.flat(&c.path).unwrap().text, "x");
            let (_, rule) = type_seq(&mut d, c, seq);
            assert!(rule.is_none(), "{seq:?} fired in a cell");
            assert!(d.save().starts_with("| a | b |"), "{seq:?}: {}", d.save());
        }
    }

    fn type_seq(doc: &mut Document, mut caret: Caret, seq: &str) -> (Caret, Option<RuleResult>) {
        let mut last_rule = None;
        for ch in seq.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            let start = caret.at;
            caret = insert_text_with_marks(doc, &caret, s, None);
            if let Some(res) = apply_input_rule(doc, &caret, caret.at - start) {
                caret = res.caret.clone();
                last_rule = Some(res);
            }
        }
        (caret, last_rule)
    }

    fn caret_at(doc: &Document, needle: &str, after: bool) -> Caret {
        for p in doc.text_paths() {
            let f = doc.flat(&p).unwrap();
            if let Some(i) = f.text.find(needle) {
                return Caret { path: p, at: if after { i + needle.len() } else { i } };
            }
        }
        panic!("{needle:?} not found");
    }

    #[test]
    fn toggle_format_matches_electron_on_plain_partly_and_fully_marked() {
        // Plain -> bold
        let mut d = Document::open("hello world\n");
        let a = caret_at(&d, "world", false);
        let b = caret_at(&d, "world", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "hello **world**\n");

        // Partly marked -> extends bold
        let mut d = Document::open("hello **bold** world\n");
        let a = caret_at(&d, "hello ", false);
        let b = caret_at(&d, "bo", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "**hello bold** world\n");

        // Fully marked -> removes bold
        let mut d = Document::open("hello **bold** world\n");
        let a = caret_at(&d, "bold", false);
        let b = caret_at(&d, "bold", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "hello bold world\n");

        // Marked + surrounding spaces -> removes bold cleanly
        let mut d = Document::open("hello **bold** world\n");
        let a = caret_at(&d, " bold ", false);
        let b = caret_at(&d, " bold ", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "hello bold world\n");

        // Selection with outer spaces -> spaces stay outside delimiters
        let mut d = Document::open("hello world end\n");
        let a = caret_at(&d, " world ", false);
        let b = caret_at(&d, " world ", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "hello **world** end\n");

        // Whitespace-only selection -> no-op
        let mut d = Document::open("a   b\n");
        let a = caret_at(&d, "   ", false);
        let b = caret_at(&d, "   ", true);
        assert!(!toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "a   b\n");
    }

    #[test]
    fn nested_and_crossing_marks_serialize_like_electron() {
        let mut d = Document::open("**hello world**\n");
        let a = caret_at(&d, "hello", false);
        let b = caret_at(&d, "hello", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Em));
        assert_eq!(d.save(), "***hello* world**\n");

        let mut d = Document::open("a **bold** c\n");
        let a = caret_at(&d, "a ", false);
        let b = caret_at(&d, "bo", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Em));
        assert_eq!(d.save(), "*a* ***bo*ld** c\n");

        // Multi-block toggle
        let mut d = Document::open("first\n\nsecond\n");
        let a = caret_at(&d, "first", false);
        let b = caret_at(&d, "second", true);
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strike));
        assert_eq!(d.save(), "~~first~~\n\n~~second~~\n");
    }

    #[test]
    fn a_format_is_on_exactly_when_toggling_takes_it_off() {
        let on = |md: &str, from: &str, to: &str, kind| {
            let mut d = Document::open(md);
            let (a, b) = (caret_at(&d, from, false), caret_at(&d, to, true));
            let on = format_on_selection(&d, &a, &b, kind);
            assert_eq!(format_on_selection(&d, &b, &a, kind), on, "{md:?} selected backwards");
            if kind == FormatMark::Code {
                toggle_code_selection(&mut d, &a, &b);
            } else {
                toggle_format_selection(&mut d, &a, &b, kind);
            }
            if on {
                assert!(!format_on_selection(&d, &a, &b, kind), "{md:?} still on after the toggle");
            }
            on
        };
        use FormatMark::{Code, Em, Strike, Strong};
        assert!(on("a **bold** c\n", "bold", "bold", Strong));
        assert!(!on("a **bold** c\n", "bold", "bold", Em));
        assert!(!on("a **bold** c\n", "a", "bold", Strong));
        // White space around the bold text does not count against it.
        assert!(on("a **bold** c\n", " bold ", " bold ", Strong));
        assert!(!on("a   b\n", "   ", "   ", Strong));
        // Over several blocks all text counts, but not that of a code block.
        assert!(on("~~one~~\n\n```\ncode\n```\n\n- ~~two~~\n", "one", "two", Strike));
        assert!(!on("~~one~~\n\nplain\n\n~~two~~\n", "one", "two", Strike));
        // Inline code goes when any of the selection is code.
        assert!(on("a `code` c\n", "a", "code", Code));
        assert!(!on("a `code` c\n", "a", "a", Code));
        let d = Document::open("**bold**\n");
        let a = caret_at(&d, "bold", false);
        assert!(!format_on_selection(&d, &a, &a, Strong));
    }

    #[test]
    fn a_link_over_several_blocks_goes_on_their_text_and_replaces_none() {
        // The code block between keeps its text unlinked.
        let mut d = Document::open("one **two**\n\n```\ncode\n```\n\n- three\n");
        let a = caret_at(&d, "ne", false);
        let b = caret_at(&d, "three", true);
        assert!(set_link_selection(&mut d, &a, &b, "https://example.com"));
        assert_eq!(
            d.save(),
            "o[ne **two**](https://example.com)\n\n```\ncode\n```\n\n- [three](https://example.com)\n"
        );
    }

    #[test]
    fn a_link_over_several_blocks_leaves_out_addresses_and_reads_back() {
        let mut d = Document::open("see <https://x.org>\n\n- mail <a@b.org> now\n");
        let a = caret_at(&d, "see", false);
        let b = caret_at(&d, "now", true);
        assert!(set_link_selection(&mut d, &a, &b, "c.md"));
        let saved = d.save();
        assert_eq!(saved, "[see ](c.md)<https://x.org>\n\n- [mail ](c.md)<a@b.org>[ now](c.md)\n");
        let again = Document::open(&saved);
        for p in d.text_paths() {
            assert_eq!(again.flat(&p).unwrap().link_ranges(), d.flat(&p).unwrap().link_ranges());
        }
    }

    #[test]
    fn toggle_code_and_stored_marks_match_electron() {
        let mut d = Document::open("hello world\n");
        let a = caret_at(&d, "world", false);
        let b = caret_at(&d, "world", true);
        let (na, nb) = toggle_code_selection(&mut d, &a, &b).unwrap();
        assert_eq!(d.save(), "hello `world`\n");
        assert!(toggle_code_selection(&mut d, &na, &nb).is_some());
        assert_eq!(d.save(), "hello world\n");

        // Bold + code in either order
        let mut d = Document::open("hello **bold** end\n");
        let a = caret_at(&d, "bold", false);
        let b = caret_at(&d, "bold", true);
        assert!(toggle_code_selection(&mut d, &a, &b).is_some());
        assert_eq!(d.save(), "hello **`bold`** end\n");

        let mut d = Document::open("hello `code` end\n");
        let a = Caret { path: TextPath::top(0), at: "hello ".len() };
        let b = Caret { path: TextPath::top(0), at: "hello code".len() };
        assert!(toggle_format_selection(&mut d, &a, &b, FormatMark::Strong));
        assert_eq!(d.save(), "hello **`code`** end\n");

        // Stored marks on an empty caret
        let mut d = Document::open("ab\n");
        let c = Caret { path: TextPath::top(0), at: 1 };
        let stored = toggle_format_mark(Marks::default(), FormatMark::Strong);
        let c = insert_text_with_marks(&mut d, &c, "X", Some(stored));
        let c = insert_text_with_marks(&mut d, &c, "Y", None);
        let stored_off = toggle_format_mark(d.flat(&c.path).unwrap().marks_at(c.at), FormatMark::Strong);
        insert_text_with_marks(&mut d, &c, "Z", Some(stored_off));
        assert_eq!(d.save(), "a**XY**Zb\n");

        // Stored code mark on an empty caret (starts and ends code, and at start of code span)
        let mut d = Document::open("ab\n");
        let c = Caret { path: TextPath::top(0), at: 1 };
        let stored = toggle_format_mark(Marks::default(), FormatMark::Code);
        let c = insert_text_with_marks(&mut d, &c, "x", Some(stored));
        let c = insert_text_with_marks(&mut d, &c, "y", None);
        let stored_off = toggle_format_mark(d.flat(&c.path).unwrap().marks_at(c.at), FormatMark::Code);
        insert_text_with_marks(&mut d, &c, "z", Some(stored_off));
        assert_eq!(d.save(), "a`xy`zb\n");
    }

    #[test]
    fn inline_math_wrap_opens_source_for_editing() {
        let mut d = Document::open("see x+1 end\n");
        let a = caret_at(&d, "x+1", false);
        let b = caret_at(&d, "x+1", true);
        let (s, e) = wrap_inline_math(&mut d, &a, &b).unwrap();
        assert_eq!(&d.flat(&s.path).unwrap().text[s.at..e.at], "x+1");
        assert!(d.flat(&s.path).unwrap().marks_at(s.at + 1).src);
        d.close_formulas(&s.path, None);
        assert_eq!(d.save(), "see $x+1$ end\n");
    }

    #[test]
    fn inline_formula_insert_takes_the_selection_as_its_source() {
        let mut d = Document::open("see x+1 end\n");
        let a = caret_at(&d, "x+1", false);
        let b = caret_at(&d, "x+1", true);
        let c = insert_inline_formula(&mut d, &a, &b).unwrap();
        assert_eq!(d.flat(&c.path).unwrap().atom_at(c.at), Some(&Inline::math("x+1")));
        assert_eq!(d.save(), "see $x+1$ end\n");
        let mut d = Document::open("ab\n");
        let a = caret_at(&d, "b", false);
        let c = insert_inline_formula(&mut d, &a, &a).unwrap();
        assert_eq!(d.flat(&c.path).unwrap().atom_at(c.at), Some(&Inline::math("")));
    }

    #[test]
    fn input_rules_headings_lists_and_tasks() {
        // Headings 1..=6, preserving trailing text, 7 hashes ignored.
        for level in 1..=6u8 {
            let mut d = Document::open("\n");
            let c = Caret { path: TextPath::top(0), at: 0 };
            let (c, res) = type_seq(&mut d, c, &format!("{} ", "#".repeat(level as usize)));
            assert!(res.is_some());
            insert_text_with_marks(&mut d, &c, "Title", None);
            assert_eq!(d.save(), format!("{} Title\n", "#".repeat(level as usize)));
        }
        let mut d = Document::open("\n");
        let (_, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "####### ");
        assert!(res.is_none());

        // Heading preserves existing trailing text when typed at start
        let mut d = Document::open("tail\n");
        let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "## ");
        assert!(res.is_some());
        assert_eq!(c.at, 0);
        assert_eq!(d.save(), "## tail\n");

        // Bullet lists: -, +, *, leading indent, joining
        for marker in ['-', '+', '*'] {
            let mut d = Document::open("\n");
            let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, &format!("  {marker} "));
            assert!(res.is_some());
            insert_text_with_marks(&mut d, &c, "item", None);
            assert_eq!(d.save(), format!("{marker} item\n"));
        }

        // Ordered lists: 1. and 3) and joining vs non-joining
        let mut d = Document::open("\n");
        let (c, _) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "3) ");
        insert_text_with_marks(&mut d, &c, "third", None);
        assert_eq!(d.save(), "3) third\n");

        let mut d = Document::open("1. one\n");
        let c = d.enter(&caret_at(&d, "one", true));
        let c = d.enter(&c);
        let (c, res) = type_seq(&mut d, c, "2. ");
        assert!(res.is_some());
        insert_text_with_marks(&mut d, &c, "two", None);
        assert_eq!(d.save(), "1. one\n2. two\n");

        let mut d = Document::open("1. one\n");
        let c = d.enter(&caret_at(&d, "one", true));
        let c = d.enter(&c);
        let (c, _) = type_seq(&mut d, c, "5. ");
        insert_text_with_marks(&mut d, &c, "five", None);
        assert_eq!(d.save(), "1. one\n\n5. five\n");

        // Task items: only inside list item, both [ ] and [x]
        let mut d = Document::open("\n");
        let (c, _) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "- ");
        let (c, res) = type_seq(&mut d, c, "[x] ");
        assert!(res.is_some());
        insert_text_with_marks(&mut d, &c, "done", None);
        assert_eq!(d.save(), "- [x] done\n");

        let mut d = Document::open("\n");
        let (_, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "[ ] ");
        assert!(res.is_none());
    }

    #[test]
    fn input_rules_formulas_and_raw_blocks() {
        // Inline formula (char-by-char and multi-char commit)
        let mut d = Document::open("\n");
        let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "a $x+1$");
        assert!(res.is_some());
        insert_text_with_marks(&mut d, &c, " b", None);
        assert_eq!(d.save(), "a $x+1$ b\n");

        let mut d = Document::open("\n");
        let c = insert_text_with_marks(&mut d, &Caret { path: TextPath::top(0), at: 0 }, "a $x+1$", None);
        assert!(apply_input_rule(&mut d, &c, "a $x+1$".len()).is_none());
        let res = apply_input_rule(&mut d, &c, "$x+1$".len()).unwrap();
        insert_text_with_marks(&mut d, &res.caret, " b", None);
        assert_eq!(d.save(), "a $x+1$ b\n");

        // Non-firing inline math cases
        for s in ["100$5$", "\\$x$", "$$x$", "$ x $"] {
            let mut d = Document::open("\n");
            let (_, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, s);
            assert!(res.is_none(), "{s:?} should not trigger inline math");
        }

        // Display formula opens with caret inside, keeping following paragraph
        let mut d = Document::open("after\n");
        d.blocks.insert(0, Entry::new(Block::empty_paragraph(), None));
        let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "$$ ");
        assert!(res.is_some());
        assert_eq!(c, Caret { path: TextPath::top(0), at: 0 });
        insert_text_with_marks(&mut d, &c, "x^2", None);
        assert_eq!(d.save(), "$$\nx^2\n$$\n\nafter\n");

        // Blockquote
        let mut d = Document::open("hello\n\nafter\n");
        let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "> ");
        assert!(res.is_some());
        assert_eq!(c, Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }, at: 0 });
        assert_eq!(d.save(), "> hello\n\nafter\n");

        // Code fence (```rs and ~~~) places caret inside the code block
        let mut d = Document::open("after\n");
        d.blocks.insert(0, Entry::new(Block::empty_paragraph(), None));
        let (c, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "```rs ");
        assert!(res.is_some());
        assert_eq!(c, Caret { path: TextPath::top(0), at: 0 });
        insert_text_with_marks(&mut d, &c, "let x = 1;", None);
        assert_eq!(d.save(), "```rs\nlet x = 1;\n```\n\nafter\n");

        let mut d = Document::open("after\n");
        d.blocks.insert(0, Entry::new(Block::empty_paragraph(), None));
        let (_, res) = type_seq(&mut d, Caret { path: TextPath::top(0), at: 0 }, "~~~ ");
        assert!(res.is_some());
        assert_eq!(d.save(), "~~~\n~~~\n\nafter\n");
    }

    #[test]
    fn typed_markdown_in_container_keeps_sibling_block_ids() {
        let cases = [
            (
                "- text\n\n  ```\n  code\n  ```\n\n  | A |\n  | - |\n  | 1 |\n\n  <details>\n  <summary>S</summary>\n\n  body\n\n  </details>\n",
                TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None },
                vec![
                    TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None },
                    TextPath { block: 0, steps: vec![Step::List(0, 2)], cell: None },
                    TextPath { block: 0, steps: vec![Step::List(0, 3)], cell: None },
                ],
            ),
            (
                "> text\n>\n> ```\n> code\n> ```\n>\n> | A |\n> | - |\n> | 1 |\n>\n> <details>\n> <summary>S</summary>\n>\n> body\n>\n> </details>\n",
                TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None },
                vec![
                    TextPath { block: 0, steps: vec![Step::Quote(1)], cell: None },
                    TextPath { block: 0, steps: vec![Step::Quote(2)], cell: None },
                    TextPath { block: 0, steps: vec![Step::Quote(3)], cell: None },
                ],
            ),
        ];
        for (src, para, siblings) in cases {
            let mut doc = Document::open(src);
            let before_ids: Vec<_> = siblings.iter().map(|p| doc.node(p).and_then(Block::id)).collect();
            assert!(before_ids.iter().all(Option::is_some), "{src:?}");
            let start = Caret { path: para, at: 4 };
            let text = " **bold**";
            let (source, before) = typed_markdown_source(&doc, &start, text).unwrap();
            let caret = insert_text_with_marks(&mut doc, &start, text, None);
            assert!(apply_typed_markdown(&mut doc, &caret, &source, &before).is_some(), "{src:?}");
            let after_ids: Vec<_> = siblings.iter().map(|p| doc.node(p).and_then(Block::id)).collect();
            assert_eq!(after_ids, before_ids, "{src:?}");
            assert!(doc.save().contains("**bold**"), "{src:?}: {}", doc.save());
        }
    }
}
