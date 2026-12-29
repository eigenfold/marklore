//! Document-wide link reference definitions (`[id]: url "title"`),
//! resolution for reference links/images across blocks, and standalone
//! definition detection so Read hides them and Edit keeps them editable.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};

use crate::model::{Block, Inline, RawKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefDefs {
    /// The address and title of each label. An address may be a whole picture
    /// (a data URI) and a title as long, so the uses share both.
    map: HashMap<String, (Arc<str>, Arc<str>)>,
    hash: u64,
}

impl RefDefs {
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn hash(&self) -> u64 {
        self.hash
    }

    pub fn get(&self, label: &str) -> Option<(&str, &str)> {
        self.entry(label).map(|(d, t)| (&**d, &**t))
    }

    pub(crate) fn entry(&self, label: &str) -> Option<&(Arc<str>, Arc<str>)> {
        self.map.get(&normalize_label(label))
    }
}

/// Normalizes a CommonMark link reference label: trim outer ASCII whitespace,
/// collapse internal whitespace runs to `' '`, and lowercase.
pub fn normalize_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut in_ws = false;
    for ch in label.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Extracts all link reference definitions present in `src`.
pub fn extract(src: &str) -> RefDefs {
    if !src.contains("]:") {
        return RefDefs::default();
    }
    let parser = Parser::new_ext(src, crate::read::options());
    let defs = parser.reference_definitions();
    if defs.iter().next().is_none() {
        return RefDefs::default();
    }
    let mut map: HashMap<String, (Arc<str>, Arc<str>)> = HashMap::new();
    for (label, def) in defs.iter() {
        let key = normalize_label(label);
        let title = def.title.as_deref().unwrap_or("");
        map.entry(key).or_insert_with(|| (Arc::from(&*def.dest), Arc::from(title)));
    }
    let mut entries: Vec<(&str, &str, &str)> = map
        .iter()
        .map(|(k, (d, t))| (k.as_str(), &**d, &**t))
        .collect();
    entries.sort_unstable();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    entries.len().hash(&mut h);
    for e in entries {
        e.hash(&mut h);
    }
    RefDefs {
        map,
        hash: h.finish(),
    }
}

type Target = (String, String, Option<String>);

struct Definition {
    label: String,
    target: Target,
    span: std::ops::Range<usize>,
}

/// The parts of `source` that belong to nothing the parser finds in it, front
/// to back: its definitions, first ones and shadowed ones, and what quotes and
/// lists put before a line. None when it has no definition.
fn gaps(source: &str, opts: Options) -> Vec<std::ops::Range<usize>> {
    let parser = Parser::new_ext(source, opts);
    if parser.reference_definitions().iter().next().is_none() {
        return Vec::new();
    }
    let mut taken: Vec<std::ops::Range<usize>> = parser
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::Item) | Event::End(_) => None,
            // Its label is none of a link; what follows can be a definition.
            Event::Start(Tag::FootnoteDefinition(_)) => Some(range.start..range.start + 1),
            _ => Some(range),
        })
        .collect();
    // The box of a task comes behind the paragraph it stands before.
    taken.sort_by_key(|taken| taken.start);
    let mut gaps = Vec::new();
    let mut from = 0;
    for taken in taken {
        if taken.start > from {
            gaps.push(from..taken.start);
        }
        from = from.max(taken.end);
    }
    gaps.push(from..source.len());
    gaps
}

/// A word `source` does not have, not even written with character references,
/// which the parser reads in addresses and titles. ASCII letters and digits do
/// not count toward the longest label it takes.
fn free_word(source: &str) -> String {
    let taken: std::collections::HashSet<usize> = crate::rawview::decode_entities(source)
        .split('z')
        .filter_map(|word| word.parse().ok())
        .collect();
    let free = (0..).find(|n| !taken.contains(n)).unwrap_or_default();
    format!("z{free}z")
}

/// The resolver only exposes the first definition of each label. Each label
/// gets a mark of its own in a parsing copy, so that one reading gives them
/// all in their list, quote and code context. Spans always refer to the
/// original source.
fn definitions(source: &str) -> Vec<Definition> {
    definitions_with_opts(source, crate::read::options())
}

fn definitions_with_opts(source: &str, opts: Options) -> Vec<Definition> {
    if !source.contains("]:") {
        return Vec::new();
    }
    let gaps = gaps(source, opts);
    if gaps.is_empty() {
        return Vec::new();
    }
    // Each mark is a number between two of these.
    let fence = free_word(source);
    let mut copy = String::new();
    // Where each mark starts in the copy, and how much longer than the source
    // the copy is behind it.
    let mut marks: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    for gap in gaps {
        // Behind the last `[` that no `]` has closed. A mark there leaves every
        // other reading of the bracket, in an address or a title, as it is.
        let mut open = None;
        for (at, bracket) in source[gap.clone()].match_indices(['[', ']']) {
            let at = gap.start + at;
            if crate::backlinks::is_escaped(source.as_bytes(), at) {
                continue;
            }
            if bracket == "[" {
                open = Some(at + 1);
            } else if let Some(label) = open.take()
                && source[at..].starts_with("]:")
            {
                copy.push_str(&source[from..label]);
                let start = copy.len();
                copy.push_str(&format!("{fence}{}{fence}", marks.len()));
                marks.push((start, copy.len() - label));
                from = label;
            }
        }
    }
    copy.push_str(&source[from..]);
    let place = |at: usize| match marks.partition_point(|&(start, _)| start < at) {
        0 => at,
        before => at - marks[before - 1].1,
    };
    let unmarked = |text: &str| -> String { text.split(fence.as_str()).step_by(2).collect() };
    let parser = Parser::new_ext(&copy, opts);
    let mut found: Vec<Definition> = parser
        .reference_definitions()
        .iter()
        .map(|(label, def)| {
            // The parser took the white space off the end, and off the start
            // but for the mark.
            let label = unmarked(label).trim_ascii_start().to_owned();
            Definition {
                target: (normalize_label(&label), unmarked(&def.dest), def.title.as_deref().map(unmarked)),
                span: place(def.span.start)..place(def.span.end),
                label,
            }
        })
        .collect();
    found.sort_by_key(|def| def.span.start);
    found
}

/// Where the reference definitions of `source` stand, shadowed ones too, front
/// to back.
pub(crate) fn definition_spans(source: &str) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
    definitions(source).into_iter().map(|def| def.span)
}

/// [`definition_spans`] parsed with the given parser options.
pub(crate) fn definition_spans_with_opts(source: &str, opts: Options) -> Vec<std::ops::Range<usize>> {
    definitions_with_opts(source, opts).into_iter().map(|def| def.span).collect()
}

fn counts(defs: impl IntoIterator<Item = Definition>) -> HashMap<Target, usize> {
    let mut counts = HashMap::new();
    for def in defs {
        *counts.entry(def.target).or_default() += 1;
    }
    counts
}

fn take(counts: &mut HashMap<Target, usize>, target: &Target) -> bool {
    if let Some(n) = counts.get_mut(target) && *n > 0 {
        *n -= 1;
        return true;
    }
    false
}

fn hidden_defs(source: &str, origin: &Block) -> Vec<Definition> {
    let mut defs = definitions(source);
    if defs.is_empty() {
        return defs;
    }
    // A definition with its own block can be deleted or renamed in the editor.
    let mut editable = Vec::new();
    crate::slug::walk_block::<()>(origin, 0, |_, block, _| {
        if let Block::Raw { source, kind: RawKind::Other | RawKind::Quote } = block {
            editable.extend(definitions(source));
        }
        None
    });
    let mut editable = counts(editable);
    defs.retain(|d| !take(&mut editable, &d.target));
    defs
}

pub(crate) fn has_hidden_defs(source: &str, origin: &Block) -> bool {
    source.contains("]:") && !hidden_defs(source, origin).is_empty()
}

/// Whether `written`, read as `node`, still holds every hidden definition of
/// `source`. A definition with its own block does not stand in for one.
pub(crate) fn keeps_hidden_defs(source: &str, origin: &Block, written: &str, node: &Block) -> bool {
    if !source.contains("]:") {
        return true;
    }
    let mut kept = counts(hidden_defs(written, node));
    hidden_defs(source, origin).iter().all(|d| take(&mut kept, &d.target))
}

pub(crate) fn same_definitions(source: &str, written: &str) -> bool {
    definitions(source).into_iter().map(|d| d.target)
        .eq(definitions(written).into_iter().map(|d| d.target))
}

/// Whether `parts` together hold a definition of `source` more often than it does.
pub(crate) fn repeats_definitions(source: &str, parts: &[String]) -> bool {
    let mut left = counts(definitions(source));
    parts.iter().flat_map(|part| definitions(part))
        .any(|d| left.contains_key(&d.target) && !take(&mut left, &d.target))
}

fn format_missing_defs(
    source: &str, origin: &Block, present: Vec<Definition>, gap: &str, prefer_before: bool,
) -> [String; 2] {
    let mut first = HashMap::new();
    for d in &present {
        first.entry(d.target.0.clone()).or_insert_with(|| d.target.clone());
    }
    let mut available = counts(present);
    let hidden = hidden_defs(source, origin);
    // Where each target first stands in the source.
    let mut known = HashMap::new();
    for d in definitions(source) {
        known.entry(d.target).or_insert(d.span.start);
    }
    let mut result = [String::new(), String::new()];
    for Definition { label, target, span } in hidden {
        if take(&mut available, &target) {
            continue;
        }
        let before = match first.get(&target.0) {
            // A replacement block can supply its own explicitly edited target.
            Some(current) if !known.contains_key(current) => continue,
            // A lifted item's definitions precede its text, even when
            // another item has an identical definition.
            Some(current) => prefer_before || known.get(&target) < known.get(current),
            None => prefer_before,
        };
        let defs = &mut result[usize::from(!before)];
        let (key, dest, title) = target;
        // A span can include quote markers and item indentation on later lines.
        let exact = |text: &str| {
            let mut check = Parser::new_ext(text, crate::read::options());
            if check.next().is_some() {
                return false;
            }
            let mut defs = check.reference_definitions().iter();
            let Some((name, back)) = defs.next() else { return false };
            defs.next().is_none() && normalize_label(name) == key
                && &*back.dest == dest.as_str() && back.title.as_deref() == title.as_deref()
        };
        let raw = source[span].trim_end_matches(['\r', '\n']);
        let mut text = raw.to_owned();
        if !exact(raw) {
            text = format!("[{label}]: ");
            crate::write::write_link_target(&mut text, &dest, title.as_deref().unwrap_or(""));
            if title.as_deref() == Some("") {
                text.push_str(" \"\"");
            }
            text = crate::match_crlf(source, &text);
            if !exact(&text) {
                continue;
            }
        }
        if !defs.is_empty() {
            defs.push_str(gap);
        }
        defs.push_str(&text);
    }
    result
}

/// Standalone text of all link definitions in `source` that have no editable
/// node of their own in `origin`, if any.
pub(crate) fn hidden_defs_block(source: &str, origin: &Block) -> Option<String> {
    if !source.contains("]:") {
        return None;
    }
    let gap = if source.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let [_, defs] = format_missing_defs(source, origin, Vec::new(), gap, false);
    (!defs.is_empty()).then_some(defs)
}

fn collect_used_from_md(defs: &str, md: &str, used: &mut std::collections::HashSet<String>) {
    // `defs` first: `md` can end inside an unclosed fence.
    let text = format!("{defs}\n\n{md}");
    for event in Parser::new_ext(&text, crate::read::options()) {
        if let Event::Start(Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. }) = event
            && matches!(link_type, LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut)
        {
            used.insert(normalize_label(&id));
        }
    }
}

fn collect_used_in_inlines(
    inlines: &[Inline],
    in_html_container: bool,
    defs: &str,
    used: &mut std::collections::HashSet<String>,
) {
    for inline in inlines {
        match inline {
            Inline::Link { ref_label, children, .. } => {
                if let Some(label) = ref_label {
                    used.insert(normalize_label(label.label()));
                }
                collect_used_in_inlines(children, in_html_container, defs, used);
            }
            Inline::Html { children, .. } => {
                collect_used_in_inlines(children, in_html_container, defs, used);
            }
            Inline::Raw { source } if in_html_container && source.contains('[') && !source.trim_start().starts_with('<') => {
                // Prefix keeps inline images or footnotes from starting a block.
                collect_used_from_md(defs, &format!("x {source}"), used);
            }
            _ => {}
        }
    }
}

fn collect_used_in_block(
    block: &Block,
    in_html_container: bool,
    defs: &str,
    used: &mut std::collections::HashSet<String>,
) {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            collect_used_in_inlines(inlines, in_html_container, defs, used);
        }
        Block::List { items, .. } => {
            for item in items {
                for child in &item.blocks {
                    collect_used_in_block(child, in_html_container, defs, used);
                }
            }
        }
        Block::Quote(children) => {
            for child in children {
                collect_used_in_block(child, in_html_container, defs, used);
            }
        }
        Block::Details { children, .. } => {
            for child in children {
                collect_used_in_block(child, true, defs, used);
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for child in &col.blocks {
                    collect_used_in_block(child, true, defs, used);
                }
            }
        }
        Block::Raw { source, kind: RawKind::Table | RawKind::Quote | RawKind::Other | RawKind::IndexRun }
            if in_html_container && source.contains('[') =>
        {
            collect_used_from_md(defs, source, used);
        }
        _ => {}
    }
}

/// The definitions in `defs` that a reference link or image in `rest` (or
/// inside a parsed fold summary or column in `blocks`) still means, going by
/// `meant`, and that `rest` does not define itself.
pub(crate) fn defs_in_use<'a>(
    defs: &str,
    rest: &str,
    blocks: impl IntoIterator<Item = &'a Block>,
    meant: &RefDefs,
) -> Option<String> {
    let own = extract(rest);
    let mut used = std::collections::HashSet::new();
    collect_used_from_md(defs, rest, &mut used);
    for block in blocks {
        collect_used_in_block(block, false, defs, &mut used);
    }
    let mut kept = String::new();
    for Definition { target: (key, dest, title), span, .. } in definitions(defs) {
        let target = Some((dest.as_str(), title.as_deref().unwrap_or("")));
        let shadowed = meant.get(&key).is_some_and(|m| Some(m) != target);
        // `remove`: a second definition of the same label means nothing.
        if shadowed || own.get(&key) == target || !used.remove(&key) {
            continue;
        }
        if !kept.is_empty() {
            kept.push_str(if defs.contains("\r\n") { "\r\n\r\n" } else { "\n\n" });
        }
        kept.push_str(defs[span].trim_end_matches(['\r', '\n']));
    }
    (!kept.is_empty()).then_some(kept)
}

/// A list can hold definitions that have no node in the edited tree. Check
/// the writing on its own: a document-wide resolver can mask their loss.
pub(crate) fn keep_missing(source: &str, origin: &Block, written: &mut String) {
    keep_missing_with(source, origin, written, None, false);
}

/// Same as [`keep_missing`], optionally accounting for definitions already
/// present in sibling blocks split from the same slot (`extra_present`) and
/// preferring to place recovered definitions before `written` (`prefer_before`).
pub(crate) fn keep_missing_with(
    source: &str,
    origin: &Block,
    written: &mut String,
    extra_present: Option<&[String]>,
    prefer_before: bool,
) {
    if !source.contains("]:") {
        return;
    }
    let mut present = definitions(written);
    if let Some(extra) = extra_present {
        present.extend(extra.iter().flat_map(|s| definitions(s)));
    }
    let gap = if source.contains("\r\n") || written.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let [before, after] = format_missing_defs(source, origin, present, gap, prefer_before);
    for (defs, prepend) in [(before, true), (after, false)] {
        if !defs.is_empty() {
            place_defs(written, defs, gap, prepend);
        }
    }
}

/// `texts` are the parts of `source`. A definition they miss goes to the part
/// `target` later. Where that would give a label another target, it goes here
/// before or after the part that has the label first.
pub(crate) fn keep_first_targets(source: &str, origin: &Block, texts: &mut [String], target: usize) {
    let mut held = counts(texts.iter().flat_map(|text| definitions(text)));
    if hidden_defs(source, origin).iter().all(|d| take(&mut held, &d.target)) {
        return;
    }
    let gap = if source.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let mut seen = std::collections::HashSet::new();
    for i in 0..texts.len() {
        let mut present = definitions(&texts[i]);
        let mut first = HashMap::new();
        for d in &present {
            if seen.insert(d.target.0.clone()) {
                first.insert(d.target.0.clone(), d.target.clone());
            }
        }
        if i == target || first.is_empty() {
            continue;
        }
        for (_, other) in texts.iter().enumerate().filter(|&(j, _)| j != i) {
            present.extend(definitions(other));
        }
        // What changes no label of this part counts as present: it is not for here.
        present.extend(hidden_defs(source, origin).into_iter()
            .filter(|d| first.get(&d.target.0).is_none_or(|t| *t == d.target)));
        let [before, after] = format_missing_defs(source, origin, present, gap, false);
        let defs = if i < target { before } else { after };
        if !defs.is_empty() {
            place_defs(&mut texts[i], defs, gap, i < target);
        }
    }
}

fn place_defs(written: &mut String, defs: String, gap: &str, before: bool) {
    let (mut expected, other) = if before {
        (extract(&defs), extract(written))
    } else {
        (extract(written), extract(&defs))
    };
    for (k, v) in other.map {
        expected.map.entry(k).or_insert(v);
    }
    let required = counts(definitions(written).into_iter().chain(definitions(&defs)));
    let defs_preserved = |text: &str| {
        extract(text).map == expected.map && counts(definitions(text)) == required
    };
    if written.is_empty() {
        if defs_preserved(&defs) {
            *written = defs;
        }
        return;
    }
    let try_before = |written: &mut String| -> bool {
        let candidate = format!("{defs}{gap}{written}");
        let offset = defs.len() + gap.len();
        if defs_preserved(&candidate) && keeps_tail_blocks(written, &candidate, offset) {
            *written = candidate;
            true
        } else {
            false
        }
    };
    let try_after = |written: &mut String| -> bool {
        let end = written.len();
        written.push_str(gap);
        written.push_str(&defs);
        if defs_preserved(written) {
            true
        } else {
            written.truncate(end);
            false
        }
    };
    if before {
        if !try_before(written) {
            let _ = try_after(written);
        }
    } else if !try_after(written) {
        let _ = try_before(written);
    }
}

/// Whether prepending definitions before `base` leaves every block of `base`
/// with the same relative span and raw kind, without displacing front matter.
fn keeps_tail_blocks(base: &str, candidate: &str, offset: usize) -> bool {
    let base_spans = crate::read::split(base);
    if base_spans.iter().any(|s| s.raw == Some(RawKind::FrontMatter)) {
        return false;
    }
    let cand_spans = crate::read::split(candidate);
    let tail_start = cand_spans.partition_point(|s| s.from < offset);
    if !cand_spans[..tail_start].iter().all(|s| {
        s.to <= offset
            && s.raw == Some(RawKind::Other)
            && is_link_ref_def_source(&candidate[s.from..s.to])
    }) {
        return false;
    }
    let tail = &cand_spans[tail_start..];
    tail.len() == base_spans.len()
        && tail.iter().zip(&base_spans).all(|(c, b)| {
            c.from.checked_sub(offset) == Some(b.from)
                && c.to.checked_sub(offset) == Some(b.to)
                && c.raw == b.raw
        })
}

/// Returns `true` when a raw block `source` consists solely of one or more
/// link reference definitions (`[id]: url ...`).
pub fn is_link_ref_def_source(source: &str) -> bool {
    if !source.contains("]:") {
        return false;
    }
    let mut parser = Parser::new_ext(source, crate::read::options());
    parser.reference_definitions().iter().next().is_some() && parser.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_definition_is_found_with_its_own_text() {
        let found = |source: &str| -> Vec<(String, String, String, Option<String>)> {
            definitions(source)
                .into_iter()
                .map(|def| {
                    let text = source[def.span].trim_end_matches(['\r', '\n']).to_owned();
                    (text, def.label, def.target.1, def.target.2)
                })
                .collect()
        };
        let def = |text: &str, label: &str, dest: &str, title: Option<&str>| {
            (text.to_owned(), label.to_owned(), dest.to_owned(), title.map(str::to_owned))
        };
        // As long as the parser takes a label.
        let long = "名".repeat(333);
        let long_ones = format!("[{long}]: /a\n[{long}]: /b\n[r]: /c\n");
        let (long_a, long_b) = (format!("[{long}]: /a"), format!("[{long}]: /b"));
        for (source, want) in [
            (long_ones.as_str(), vec![
                def(&long_a, &long, "/a", None),
                def(&long_b, &long, "/b", None),
                def("[r]: /c", "r", "/c", None),
            ]),
            // The label of a link, not of a footnote.
            ("[^]: /a\n[^]: /b\n\n    [r]: /code\n", vec![
                def("[^]: /a", "^", "/a", None),
                def("[^]: /b", "^", "/b", None),
            ]),
            ("[^n]: [r]: /a\n\n[^m]: [r]: /b\n", vec![
                def("[r]: /a", "r", "/a", None),
                def("[r]: /b", "r", "/b", None),
            ]),
            ("[a ]: /a\n[ a\n]: /b\n", vec![
                def("[a ]: /a", "a", "/a", None),
                def("[ a\n]: /b", "a", "/b", None),
            ]),
            ("[\u{3000}]: /a\n[\u{3000}]: /b\n", vec![
                def("[\u{3000}]: /a", "\u{3000}", "/a", None),
                def("[\u{3000}]: /b", "\u{3000}", "/b", None),
            ]),
            // Brackets that are an address and part of a title.
            ("[a]: /a\n[a]:\n[ \"]: b\"\n", vec![
                def("[a]: /a", "a", "/a", None),
                def("[a]:\n[ \"]: b\"", "a", "[", Some("]: b")),
            ]),
            ("[r]: /a\n[R]: /b \"\"\n[r]: /c \"x ]: y\"\n", vec![
                def("[r]: /a", "r", "/a", None),
                def("[R]: /b \"\"", "R", "/b", Some("")),
                def("[r]: /c \"x ]: y\"", "r", "/c", Some("x ]: y")),
            ]),
            ("> [r]: /a\n>\n> - [r]: /b]:c\n\n    [r]: /code\n", vec![
                def("[r]: /a", "r", "/a", None),
                def("[r]: /b]:c", "r", "/b]:c", None),
            ]),
            ("[a\\]: b]: /a\n[a\\]: b]: /b\n", vec![
                def("[a\\]: b]: /a", "a\\]: b", "/a", None),
                def("[a\\]: b]: /b", "a\\]: b", "/b", None),
            ]),
            // Nothing but the marks is taken out of an address and a title.
            ("[r]: /az&#48;zb \"z&#x30;z\"\n[r]: /z0z1z\n", vec![
                def("[r]: /az&#48;zb \"z&#x30;z\"", "r", "/az0zb", Some("z0z")),
                def("[r]: /z0z1z", "r", "/z0z1z", None),
            ]),
            // The boxes of a list with room between its items.
            ("- [x] A\n\n  [r]: /a\n\n- [ ] B\n\n  [r]: /b\n", vec![
                def("[r]: /a", "r", "/a", None),
                def("[r]: /b", "r", "/b", None),
            ]),
            // No label, so a paragraph, which no definition ends.
            ("[]: /a\n[r]: /b\n", vec![]),
            ("[ ]: /a\n[r]: /b\n", vec![]),
            ("> [\n> ]: /a\n> [r]: /b\n", vec![]),
            ("- [r]\n- [r]: \n- `[r]: /a`\n", vec![]),
            ("text\n[r]: /a\n", vec![]),
        ] {
            assert_eq!(found(source), want, "{source}");
        }
    }

    #[test]
    fn many_definitions_of_one_label_are_read_at_once() {
        let words: String = (0..20_000).map(|n| format!("[r]: /z{n}z\n")).collect();
        for source in ["[r]: /a\n".repeat(20_000), words] {
            let start = std::time::Instant::now();
            assert_eq!(definitions(&source).len(), 20_000);
            assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        }
    }

    #[test]
    fn a_free_word_is_none_of_the_source() {
        for (source, want) in [
            ("", "z0z"),
            ("z0z1z", "z2z"),
            ("z&#48;z &#122;1&#X7a;", "z2z"),
            ("z0 1z &#48 z", "z0z"),
            ("&#z0z;&#;&amp;", "z1z"),
        ] {
            assert_eq!(free_word(source), want, "{source}");
        }
    }

    #[test]
    fn an_unchanged_definition_block_does_not_replace_a_hidden_one() {
        for (src, written, want) in [
            ("> - [r]: /one\n>   A\n>\n> [r]: /two", "> A\n>\n> [r]: /two", "[r]: /one\n\n> A\n>\n> [r]: /two"),
            ("> [r]: /one\n>\n> - [r]: /two\n>   A", "> [r]: /one\n>\n> A", "> [r]: /one\n>\n> A\n\n[r]: /two"),
            // The first one deleted: the second one is in force, not the hidden third.
            (
                "> [r]: /one\n>\n> [r]: /two\n>\n> - [r]: /three\n>   A",
                "> [r]: /two\n>\n> A",
                "> [r]: /two\n>\n> A\n\n[r]: /three",
            ),
        ] {
            let origin = crate::read::parse_blocks(src).remove(0);
            let mut written = written.to_owned();
            keep_missing(src, &origin, &mut written);
            assert_eq!(written, want);
        }
    }

    #[test]
    fn an_equal_definition_block_does_not_stand_in_for_a_hidden_one() {
        let src = "> - [r]: /one\n>   A\n>\n> [r]: /one";
        let origin = crate::read::parse_blocks(src).remove(0);
        assert!(keeps_hidden_defs(src, &origin, src, &origin));
        let written = "> - A\n>\n> [r]: /one";
        let node = crate::read::parse_blocks(written).remove(0);
        assert!(!keeps_hidden_defs(src, &origin, written, &node));
    }

    #[test]
    fn extracts_normalizes_and_identifies_link_ref_defs() {
        let src = "See [Area][A  b] and ![Plot][p].\n\n[a b]: area.md \"Area Title\"\n[p]: <my dir/plot.png>\n";
        let defs = extract(src);
        assert_eq!(defs.get("A\n b"), Some(("area.md", "Area Title")));
        assert_eq!(defs.get("P"), Some(("my dir/plot.png", "")));
        assert!(is_link_ref_def_source("[a b]: area.md \"Area Title\"\n[p]: <my dir/plot.png>"));
        assert!(!is_link_ref_def_source("[^a]: footnote body"));
        assert!(!is_link_ref_def_source("[a]: area.md\nTrailing paragraph"));
    }

    #[test]
    fn deleting_a_block_keeps_definitions_used_in_fold_summaries_and_columns() {
        use crate::edit::TextPath;
        for (src, want, kept) in [
            (
                "Above\n\n- [r]: /url\n  A\n\n<details><summary>[go][r]</summary>\n\nBody\n\n</details>",
                "Above\n\n[r]: /url\n\n<details><summary>[go][r]</summary>\n\nBody\n\n</details>",
                Some(("/url", "")),
            ),
            (
                "Above\n\n- [r]: /img.png\n  A\n\n<details><summary>![go][r]</summary>\n\nBody\n\n</details>",
                "Above\n\n[r]: /img.png\n\n<details><summary>![go][r]</summary>\n\nBody\n\n</details>",
                Some(("/img.png", "")),
            ),
            (
                "Above\n\n- [r]: /url\n  A\n\n<div class=\"columns\">\n<div class=\"column\">\n[go][r]\n</div>\n</div>",
                "Above\n\n[r]: /url\n\n<div class=\"columns\">\n<div class=\"column\">\n[go][r]\n</div>\n</div>",
                Some(("/url", "")),
            ),
            (
                "Above\n\n- [r]: /img.png\n  A\n\n<div class=\"columns\">\n<div class=\"column\">\n![go][r]\n</div>\n</div>",
                "Above\n\n[r]: /img.png\n\n<div class=\"columns\">\n<div class=\"column\">\n![go][r]\n</div>\n</div>",
                Some(("/img.png", "")),
            ),
            (
                "Above\n\n- [r]: /url\n  A\n\n<div class=\"columns\">\n<div class=\"column\">\n| H |\n| --- |\n| [go][r] |\n</div>\n</div>",
                "Above\n\n[r]: /url\n\n<div class=\"columns\">\n<div class=\"column\">\n| H |\n| --- |\n| [go][r] |\n</div>\n</div>",
                Some(("/url", "")),
            ),
            (
                "Above\n\n- [r]: /url\n  A\n\n<details><summary>`[r]`</summary>\n\nBody\n\n</details>",
                "Above\n\n<details><summary>`[r]`</summary>\n\nBody\n\n</details>",
                None,
            ),
            (
                "Above\n\n- [r]: /url\n  A\n\n<div class=\"columns\">\n<div class=\"column\">\n```\n[r]\n```\n</div>\n</div>",
                "Above\n\n<div class=\"columns\">\n<div class=\"column\">\n```\n[r]\n```\n</div>\n</div>",
                None,
            ),
        ] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let want = want.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                doc.delete_node(&TextPath::top(1)).unwrap();
                let saved = doc.save();
                assert_eq!(saved, want, "{src:?}");
                let back = crate::Document::open(&saved);
                assert_eq!(back.ref_defs().get("r"), kept, "{saved:?}");
                assert_eq!(back.save(), saved);
            }
        }
    }
}
