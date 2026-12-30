//! Pure operations on a folder index file's Markdown link list
//! (`_目录.md`, `SUMMARY.md`), ported 1:1 from Electron's `src/index-list.js`
//! and `folderEntry` from `desktop/folder-index.mjs`.
//!
//! Each edit changes only the lines it must (one line for a title/link update,
//! the moved lines for a move) and preserves front matter, headings, prose,
//! comments, code, BOM, each line's own line ending, bullet characters, and
//! tabs or spaces.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::is_separator;

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Parser, Tag};

use crate::codeblock::column_after;
use crate::linktarget::{InlineAddress, LinkTarget, Place as LinkPlace, destination_span};
use crate::properties::{behind_front, line_ranges, split_front};
use crate::treeops::{self, DestKind, DestMatch, InlineSpan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexLine {
    pub text: String,
    pub eol: String,
    pub start: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexListEntry {
    pub index: usize,
    pub line: usize,
    pub run: usize,
    pub lead: String,
    pub indent: usize,
    pub content: usize,
    pub marker: String,
    pub gap: String,
    pub label: String,
    pub title: String,
    /// What stands between the link's parentheses, a title behind the address
    /// included.
    pub href: String,
    /// The address in it, by its place in the line.
    pub address: InlineAddress,
    pub name: Option<String>,
    pub label_from: usize,
    pub label_to: usize,
    pub rest: String,
    pub parent: Option<usize>,
    pub depth: usize,
    pub children: Vec<usize>,
    /// Last non-blank line belonging to this item (continuation lines, comments, nested lists).
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRun {
    pub index: usize,
    pub entries: Vec<usize>,
    pub roots: Vec<usize>,
    pub first: usize,
    pub last: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexScan {
    pub source: String,
    pub bom: &'static str,
    pub lines: Vec<IndexLine>,
    pub eol: &'static str,
    pub skip: Vec<bool>,
    pub entries: Vec<IndexListEntry>,
    pub runs: Vec<IndexRun>,
    pub(crate) headings: Vec<(usize, u8, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Before,
    After,
    Into,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChange {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

/// Mapping of entry indices across one index structure edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMap {
    pub forward: Vec<Option<usize>>,
    pub after_len: usize,
}

impl EntryMap {
    pub fn identity(len: usize) -> Self {
        Self {
            forward: (0..len).map(Some).collect(),
            after_len: len,
        }
    }

    pub fn map(&self, index: usize) -> Option<usize> {
        self.forward.get(index).copied().flatten()
    }

    pub fn invert(&self) -> Self {
        let mut back = vec![None; self.after_len];
        for (old, &new_opt) in self.forward.iter().enumerate() {
            if let Some(new_idx) = new_opt
                && let Some(slot) = back.get_mut(new_idx)
            {
                *slot = Some(old);
            }
        }
        Self {
            forward: back,
            after_len: self.forward.len(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEdit {
    pub text: String,
    pub change: TextChange,
    pub line: Option<usize>,
    pub entry_map: EntryMap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBlock {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

/// Collapses every run of Unicode whitespace to a single ASCII space and trims
/// outer whitespace.
pub(crate) fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The form in which an index entry title can be written: words separated by
/// one ASCII space. `None` when no non-whitespace character remains.
pub fn writable_title(title: &str) -> Option<String> {
    let clean = collapse_whitespace(title);
    (!clean.is_empty()).then_some(clean)
}

/// A parsed index entry whose first item content is a single-line inline link.
#[derive(Debug, Clone)]
pub(crate) struct ParsedEntryItem {
    pub(crate) item_start: usize,
    pub(crate) item_end: usize,
    pub(crate) link_from: usize,
    pub(crate) link_end: usize,
    pub(crate) label_from: usize,
    pub(crate) label_to: usize,
    pub(crate) dest_from: usize,
    pub(crate) dest_to: usize,
    pub(crate) angle: bool,
    pub(crate) target: LinkTarget,
    pub(crate) name: Option<String>,
    pub(crate) ast_parent: Option<usize>,
}

/// Result of a single `pulldown-cmark` pass over the body behind front matter.
#[derive(Debug, Default)]
pub(crate) struct PageParse {
    pub(crate) body_start: usize,
    pub(crate) skipped: Vec<Range<usize>>,
    pub(crate) comments: Vec<Range<usize>>,
    pub(crate) items: Vec<ParsedEntryItem>,
    pub(crate) destinations: Vec<DestMatch>,
    pub(crate) headings: Vec<(usize, u8, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemState {
    Fresh,
    InLeadLink,
    Done,
}

enum OpenNode {
    Item {
        item_start: usize,
        state: ItemState,
        entry_idx: Option<usize>,
        unsafe_structure: bool,
    },
    ItemFirstPara,
    InlineLink {
        start: usize,
        end: usize,
        label_from: usize,
        max_child_end: usize,
        image: bool,
        for_entry: bool,
        dest_url: String,
    },
    HtmlBlock {
        start: usize,
        top_level: bool,
        slices: Vec<Range<usize>>,
    },
    CodeBlock {
        start: usize,
        fenced: bool,
    },
    Heading {
        start: usize,
        level: u8,
        text: String,
    },
    NonListContainer,
    Other,
}

fn line_start_of(text: &str, body_start: usize, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let mut p = pos.min(text.len());
    while p > body_start && !matches!(bytes[p - 1], b'\n' | b'\r') {
        p -= 1;
    }
    p
}

fn mark_open_items_unsafe(stack: &mut [OpenNode]) {
    for node in stack.iter_mut() {
        if let OpenNode::Item { unsafe_structure, .. } = node {
            *unsafe_structure = true;
        }
    }
}

fn fenced_code_block_is_closed(slice: &str) -> bool {
    let mut lines = crate::properties::split_lines(slice);
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.len() < 2 {
        return false;
    }
    let first = lines[0].trim_start_matches([' ', '\t']);
    let Some(&fence_byte) = first.as_bytes().first().filter(|&&b| b == b'`' || b == b'~') else {
        return false;
    };
    let open_len = first.bytes().take_while(|&b| b == fence_byte).count();
    if open_len < 3 {
        return false;
    }
    let last = lines[lines.len() - 1].trim_matches([' ', '\t']);
    let close_len = last.bytes().take_while(|&b| b == fence_byte).count();
    close_len >= open_len && close_len == last.len()
}

fn html_block_is_closed(text: &str, start: usize, end: usize) -> bool {
    let slice = &text[start..end];
    let trimmed = slice.trim_start_matches([' ', '\t']);
    if trimmed.starts_with("<!--") {
        return trimmed[4..].contains("-->");
    }
    if trimmed.starts_with("<![CDATA[") {
        return trimmed[9..].contains("]]>");
    }
    if trimmed.starts_with("<?") {
        return trimmed[2..].contains("?>");
    }
    if trimmed.starts_with("<!") && trimmed.as_bytes().get(2).is_some_and(u8::is_ascii_alphabetic) {
        return trimmed[2..].contains('>');
    }
    let lower = trimmed.to_ascii_lowercase();
    for tag in ["pre", "script", "style", "textarea"] {
        if let Some(after) = lower.strip_prefix(&format!("<{tag}"))
            && after
                .as_bytes()
                .first()
                .is_none_or(|&b| b.is_ascii_whitespace() || b == b'>')
        {
            return lower.contains(&format!("</{tag}>"));
        }
    }
    let rest = &text[end..];
    if rest.is_empty() {
        return true;
    }
    let line_end = rest
        .bytes()
        .position(|b| b == b'\n' || b == b'\r')
        .unwrap_or(rest.len());
    rest[..line_end].trim().is_empty()
}

fn bump_inline_link(stack: &mut [OpenNode], end: usize) {
    for node in stack.iter_mut().rev() {
        if let OpenNode::InlineLink { max_child_end, .. } = node {
            if end > *max_child_end {
                *max_child_end = end;
            }
            break;
        }
    }
}

fn mark_fresh_item_done(stack: &mut [OpenNode]) {
    match stack.last_mut() {
        Some(OpenNode::Item { state, .. }) if *state == ItemState::Fresh => *state = ItemState::Done,
        Some(OpenNode::ItemFirstPara) => {
            let len = stack.len();
            if len >= 2
                && let OpenNode::Item { state, .. } = &mut stack[len - 2]
                && *state == ItemState::Fresh
            {
                *state = ItemState::Done;
            }
        }
        _ => {}
    }
}

fn is_non_list_container(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::BlockQuote(_)
            | Tag::FootnoteDefinition(_)
            | Tag::Table(_)
            | Tag::DefinitionList
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
    )
}

fn is_comment_only_open(slice: &str) -> bool {
    slice.trim_start_matches(' ').starts_with("<!--")
}

/// True when `range` inside `text` opens an HTML comment whose closing `-->`
/// leaves no visible element before it; specifically we match `HtmlBlock` type 2
/// (`<!-- ... -->`) so code/entries inside are skipped without hiding plain HTML
/// link blocks like `<a href="...">x</a>`.
fn html_block_is_comment(slice: &str) -> bool {
    let trimmed = slice.trim_start_matches(' ');
    if !trimmed.starts_with("<!--") {
        return false;
    }
    match trimmed[4..].find("-->") {
        Some(rel) => trimmed[4 + rel + 3..].trim().is_empty(),
        None => true,
    }
}

fn scan_html_slice_destinations(
    src: &str,
    offset_map: Option<&[usize]>,
    seen: &mut HashSet<usize>,
    out: &mut Vec<DestMatch>,
) {
    const HTML_TAGS: [&str; 7] = ["a", "img", "source", "video", "audio", "iframe", "embed"];
    let buf = src.as_bytes();
    let mut i = 0usize;
    while i < buf.len() {
        if buf[i] != b'<' {
            i += 1;
            continue;
        }
        if buf[i..].starts_with(b"<!--") {
            if let Some(close_rel) = buf[i + 4..].windows(3).position(|w| w == b"-->") {
                i = i + 4 + close_rel + 3;
                continue;
            }
            break;
        }
        let mut name_end = i + 1;
        while name_end < buf.len() && buf[name_end].is_ascii_alphabetic() {
            name_end += 1;
        }
        let tag_name = std::str::from_utf8(&buf[i + 1..name_end]).unwrap_or("");
        let next_is_ws_or_close = buf
            .get(name_end)
            .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>');
        if !next_is_ws_or_close || !HTML_TAGS.iter().any(|t| t.eq_ignore_ascii_case(tag_name)) {
            i += 1;
            continue;
        }
        let Some(j) = crate::rawview::find_tag_end(src, name_end) else {
            i += 1;
            continue;
        };
        let mut k = name_end;
        while k < j {
            while k < j && buf[k].is_ascii_whitespace() {
                k += 1;
            }
            if k >= j {
                break;
            }
            if buf[k] == b'/' {
                k += 1;
                continue;
            }
            let attr_start = k;
            while k < j && !buf[k].is_ascii_whitespace() && buf[k] != b'=' && buf[k] != b'/' {
                k += 1;
            }
            if k == attr_start {
                k += 1;
                continue;
            }
            let attr_name = std::str::from_utf8(&buf[attr_start..k]).unwrap_or("");
            let is_link_attr =
                attr_name.eq_ignore_ascii_case("href") || attr_name.eq_ignore_ascii_case("src");
            while k < j && buf[k].is_ascii_whitespace() {
                k += 1;
            }
            if buf.get(k) != Some(&b'=') {
                continue;
            }
            k += 1;
            while k < j && buf[k].is_ascii_whitespace() {
                k += 1;
            }
            if k >= j {
                break;
            }
            if let Some(&q @ (b'"' | b'\'')) = buf.get(k) {
                let val_start = k + 1;
                let Some(rel_end) = buf[val_start..j].iter().position(|&b| b == q) else {
                    break;
                };
                let val_end = val_start + rel_end;
                if is_link_attr && val_end > val_start {
                    let range = match offset_map {
                        Some(map) => {
                            let rf = map[val_start];
                            let rt = map[val_end - 1] + 1;
                            (rt - rf == val_end - val_start).then_some((rf, rt))
                        }
                        None => Some((val_start, val_end)),
                    };
                    if let Some((real_from, real_to)) = range && seen.insert(real_from) {
                        out.push(DestMatch {
                            from: real_from,
                            to: real_to,
                            kind: DestKind::Html,
                            inline: None,
                        });
                    }
                }
                k = val_end + 1;
            } else {
                while k < j && !buf[k].is_ascii_whitespace() {
                    k += 1;
                }
            }
        }
        i = j + 1;
    }
}

fn scan_html_destinations(
    text: &str,
    slices: &[Range<usize>],
    seen: &mut HashSet<usize>,
    out: &mut Vec<DestMatch>,
) {
    if slices.is_empty() {
        return;
    }
    let contiguous = slices.windows(2).all(|w| w[0].end == w[1].start);
    if contiguous {
        let base = slices[0].start;
        let end = slices[slices.len() - 1].end;
        let mut local_seen = HashSet::new();
        let mut local = Vec::new();
        scan_html_slice_destinations(&text[base..end], None, &mut local_seen, &mut local);
        for mut d in local {
            d.from += base;
            d.to += base;
            if seen.insert(d.from) {
                out.push(d);
            }
        }
        return;
    }
    let mut joined = String::new();
    let mut map = Vec::new();
    for r in slices {
        let chunk = &text[r.clone()];
        joined.push_str(chunk);
        for idx in r.start..r.end {
            map.push(idx);
        }
    }
    scan_html_slice_destinations(&joined, Some(&map), seen, out);
}

fn scan_refdef_destinations(
    text: &str,
    body_start: usize,
    body: &str,
    opts: pulldown_cmark::Options,
    seen: &mut HashSet<usize>,
    out: &mut Vec<DestMatch>,
) {
    let bytes = body.as_bytes();
    for span in crate::refdefs::definition_spans_with_opts(body, opts) {
        if span.start + 1 >= span.end {
            continue;
        }
        let mut k = span.start + 1;
        let mut found_colon = false;
        while k < span.end {
            if bytes[k] == b'\\' && k + 1 < span.end {
                k += 2;
                continue;
            }
            if bytes[k] == b']' && bytes.get(k + 1) == Some(&b':') {
                k += 2;
                found_colon = true;
                break;
            }
            k += 1;
        }
        if !found_colon {
            continue;
        }
        while k < span.end && matches!(bytes[k], b' ' | b'\t') {
            k += 1;
        }
        if bytes.get(k) == Some(&b'\r') {
            k += if bytes.get(k + 1) == Some(&b'\n') { 2 } else { 1 };
        } else if bytes.get(k) == Some(&b'\n') {
            k += 1;
        }
        while k < span.end && matches!(bytes[k], b' ' | b'\t' | b'>') {
            k += 1;
        }
        let (from, to, _) = destination_span(body, k, span.end);
        let abs_from = body_start + from;
        let abs_to = body_start + to;
        if abs_from < abs_to && abs_to <= text.len() && seen.insert(abs_from) {
            out.push(DestMatch {
                from: abs_from,
                to: abs_to,
                kind: DestKind::Reference,
                inline: None,
            });
        }
    }
}

fn first_eol_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\r' {
            return Some(if bytes.get(i + 1) == Some(&b'\n') { i + 2 } else { i + 1 });
        }
        if b == b'\n' {
            return Some(i + 1);
        }
    }
    None
}

/// Parses `text` once behind its byte order mark and YAML front matter using
/// the same `pulldown-cmark` options as note reading (`crate::read`).
pub(crate) fn parse_page(text: &str, want_items: bool, want_destinations: bool) -> PageParse {
    let bom_len = if text.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let body_start = split_front(text).map_or(bom_len, |f| f.body);
    parse_body(text, body_start, want_items, want_destinations)
}

fn parse_body(text: &str, body_start: usize, want_items: bool, want_destinations: bool) -> PageParse {
    let body = &text[body_start..];
    let mut parsed = PageParse {
        body_start,
        ..PageParse::default()
    };
    if !want_items && want_destinations && !body.contains(['[', '<']) {
        return parsed;
    }

    let opts = crate::read::options_without_frontmatter();
    let parser = Parser::new_ext(body, opts);
    let has_refdefs = want_destinations && parser.reference_definitions().iter().next().is_some();

    let mut stack: Vec<OpenNode> = Vec::new();
    let mut non_list_depth = 0usize;
    let mut seen_dests: HashSet<usize> = HashSet::new();

    for (event, raw_range) in parser.into_offset_iter() {
        let range = (body_start + raw_range.start)..(body_start + raw_range.end);
        match event {
            Event::Start(tag) => {
                bump_inline_link(&mut stack, range.end);
                let top_html = stack.is_empty();
                let node = match tag {
                    Tag::Item => {
                        let ls = line_start_of(text, body_start, range.start);
                        let own_line = text[ls..range.start]
                            .bytes()
                            .all(|b| b == b' ' || b == b'\t');
                        let mut saw_item = false;
                        let mut immediate_is_none = false;
                        let mut has_entry_ancestor = false;
                        for n in stack.iter().rev() {
                            if let OpenNode::Item { entry_idx, .. } = n {
                                if !saw_item {
                                    saw_item = true;
                                    immediate_is_none = entry_idx.is_none();
                                } else if entry_idx.is_some() {
                                    has_entry_ancestor = true;
                                    break;
                                }
                            }
                        }
                        let trapped_under_non_entry = immediate_is_none && has_entry_ancestor;
                        let state = if want_items && non_list_depth == 0 && own_line && !trapped_under_non_entry {
                            ItemState::Fresh
                        } else {
                            ItemState::Done
                        };
                        OpenNode::Item {
                            item_start: range.start,
                            state,
                            entry_idx: None,
                            unsafe_structure: false,
                        }
                    }
                    Tag::Paragraph => match stack.last() {
                        Some(OpenNode::Item { state: ItemState::Fresh, .. }) => {
                            OpenNode::ItemFirstPara
                        }
                        _ => {
                            mark_fresh_item_done(&mut stack);
                            OpenNode::Other
                        }
                    },
                    Tag::Link { link_type: LinkType::Inline, dest_url, .. } => {
                        let owner_item_start = match stack.last() {
                            Some(OpenNode::Item { item_start, state: ItemState::Fresh, .. }) => {
                                Some(*item_start)
                            }
                            Some(OpenNode::ItemFirstPara) => {
                                let len = stack.len();
                                if len >= 2
                                    && let OpenNode::Item {
                                        item_start,
                                        state: ItemState::Fresh,
                                        ..
                                    } = &stack[len - 2]
                                {
                                    Some(*item_start)
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        };
                        let for_entry = owner_item_start.is_some_and(|item_start| {
                            range.start >= item_start
                                && !text[item_start..range.end].contains(['\r', '\n'])
                        });
                        if for_entry {
                            match stack.last_mut() {
                                Some(OpenNode::Item { state, .. }) => *state = ItemState::InLeadLink,
                                Some(OpenNode::ItemFirstPara) => {
                                    let len = stack.len();
                                    if len >= 2
                                        && let OpenNode::Item { state, .. } = &mut stack[len - 2]
                                    {
                                        *state = ItemState::InLeadLink;
                                    }
                                }
                                _ => {}
                            }
                        } else {
                            mark_fresh_item_done(&mut stack);
                        }
                        if want_destinations || for_entry {
                            OpenNode::InlineLink {
                                start: range.start,
                                end: range.end,
                                label_from: (range.start + 1).min(range.end),
                                max_child_end: (range.start + 1).min(range.end),
                                image: false,
                                for_entry,
                                dest_url: dest_url.into_string(),
                            }
                        } else {
                            OpenNode::Other
                        }
                    }
                    Tag::Image { link_type: LinkType::Inline, .. } => {
                        mark_fresh_item_done(&mut stack);
                        if want_destinations {
                            OpenNode::InlineLink {
                                start: range.start,
                                end: range.end,
                                label_from: (range.start + 2).min(range.end),
                                max_child_end: (range.start + 2).min(range.end),
                                image: true,
                                for_entry: false,
                                dest_url: String::new(),
                            }
                        } else {
                            OpenNode::Other
                        }
                    }
                    Tag::CodeBlock(kind) => {
                        mark_fresh_item_done(&mut stack);
                        non_list_depth += 1;
                        OpenNode::CodeBlock {
                            start: range.start,
                            fenced: matches!(kind, CodeBlockKind::Fenced(_)),
                        }
                    }
                    Tag::HtmlBlock => {
                        mark_fresh_item_done(&mut stack);
                        non_list_depth += 1;
                        OpenNode::HtmlBlock {
                            start: range.start,
                            top_level: top_html,
                            slices: Vec::new(),
                        }
                    }
                    Tag::Heading { level, .. } if want_items && stack.is_empty() => {
                        OpenNode::Heading {
                            start: range.start,
                            level: level as u8,
                            text: String::new(),
                        }
                    }
                    other => {
                        mark_fresh_item_done(&mut stack);
                        if is_non_list_container(&other) {
                            non_list_depth += 1;
                            OpenNode::NonListContainer
                        } else {
                            OpenNode::Other
                        }
                    }
                };
                stack.push(node);
            }
            Event::End(_) => {
                let Some(node) = stack.pop() else { continue };
                match node {
                    OpenNode::InlineLink {
                        start,
                        end,
                        label_from,
                        max_child_end,
                        image,
                        for_entry,
                        dest_url,
                    } => {
                        bump_inline_link(&mut stack, end);
                        let search_from = max_child_end.max(label_from).min(end);
                        let Some(label_rel) = text[search_from..end].find("](") else {
                            continue;
                        };
                        let label_to = search_from + label_rel;
                        if end <= label_to + 2 || text.as_bytes()[end - 1] != b')' {
                            continue;
                        }
                        let (dest_from, dest_to, angle) = destination_span(text, label_to + 2, end - 1);
                        if want_destinations && dest_from < dest_to && seen_dests.insert(dest_from) {
                            parsed.destinations.push(DestMatch {
                                from: dest_from,
                                to: dest_to,
                                kind: DestKind::Inline,
                                inline: Some(InlineSpan {
                                    from: start,
                                    to: end,
                                    label_from,
                                    label_to,
                                    image,
                                }),
                            });
                        }
                        if for_entry {
                            let owner_pos = match stack.last() {
                                Some(OpenNode::Item { .. }) => Some(stack.len() - 1),
                                Some(OpenNode::ItemFirstPara) if stack.len() >= 2 => {
                                    matches!(stack[stack.len() - 2], OpenNode::Item { .. })
                                        .then_some(stack.len() - 2)
                                }
                                _ => None,
                            };
                            if let Some(owner_pos) = owner_pos {
                                let item_start = match &stack[owner_pos] {
                                    OpenNode::Item { item_start, .. } => *item_start,
                                    _ => start,
                                };
                                let ast_parent = stack[..owner_pos]
                                    .iter()
                                    .rev()
                                    .find_map(|n| match n {
                                        OpenNode::Item { entry_idx, .. } => Some(*entry_idx),
                                        _ => None,
                                    })
                                    .flatten();
                                let target = LinkTarget::of(&dest_url);
                                let name = treeops::child_of(&target);
                                let idx = parsed.items.len();
                                parsed.items.push(ParsedEntryItem {
                                    item_start,
                                    item_end: end,
                                    link_from: start,
                                    link_end: end,
                                    label_from,
                                    label_to,
                                    dest_from,
                                    dest_to,
                                    angle,
                                    target,
                                    name,
                                    ast_parent,
                                });
                                if let OpenNode::Item { state, entry_idx, .. } = &mut stack[owner_pos] {
                                    *entry_idx = Some(idx);
                                    *state = ItemState::Done;
                                }
                            }
                        }
                    }
                    OpenNode::CodeBlock { start, fenced } => {
                        non_list_depth = non_list_depth.saturating_sub(1);
                        let end = range.end.max(start);
                        if fenced && !fenced_code_block_is_closed(&text[start..end]) {
                            mark_open_items_unsafe(&mut stack);
                        }
                        parsed.skipped.push(start..end);
                        bump_inline_link(&mut stack, end);
                    }
                    OpenNode::HtmlBlock { start, top_level, slices } => {
                        non_list_depth = non_list_depth.saturating_sub(1);
                        let end = range.end.max(start);
                        if !html_block_is_closed(text, start, end) {
                            mark_open_items_unsafe(&mut stack);
                        }
                        if is_comment_only_open(&text[start..end]) {
                            parsed.skipped.push(start..end);
                            if top_level && html_block_is_comment(&text[start..end]) {
                                parsed.comments.push(start..end);
                            }
                        }
                        if want_destinations {
                            scan_html_destinations(text, &slices, &mut seen_dests, &mut parsed.destinations);
                        }
                        bump_inline_link(&mut stack, end);
                    }
                    OpenNode::Heading { start, level, text } => {
                        parsed.headings.push((start, level, collapse_whitespace(&text)));
                    }
                    OpenNode::NonListContainer => {
                        non_list_depth = non_list_depth.saturating_sub(1);
                        bump_inline_link(&mut stack, range.end);
                    }
                    OpenNode::Item { item_start, entry_idx, unsafe_structure, .. } => {
                        let end = range.end.max(item_start);
                        if let Some(idx) = entry_idx {
                            let trimmed = trim_trailing_eol(text, item_start, end);
                            let ends_cleanly = trimmed == text.len()
                                || matches!(text.as_bytes()[trimmed], b'\n' | b'\r');
                            if unsafe_structure || !ends_cleanly {
                                parsed.items.truncate(idx);
                            } else if let Some(item) = parsed.items.get_mut(idx) {
                                item.item_end = end;
                            }
                        }
                        bump_inline_link(&mut stack, end);
                    }
                    OpenNode::ItemFirstPara | OpenNode::Other => {
                        bump_inline_link(&mut stack, range.end);
                    }
                }
            }
            Event::Html(_) => {
                mark_fresh_item_done(&mut stack);
                if let Some(OpenNode::HtmlBlock { slices, .. }) = stack.last_mut() {
                    slices.push(range.clone());
                }
                bump_inline_link(&mut stack, range.end);
            }
            Event::InlineHtml(s) => {
                mark_fresh_item_done(&mut stack);
                let slice = &text[range.clone()];
                if slice.starts_with("<!--") {
                    if let Some(after_eol) = first_eol_len(slice) {
                        parsed.skipped.push((range.start + after_eol)..range.end);
                    }
                } else if want_destinations {
                    if s.len() == range.end - range.start {
                        scan_html_destinations(text, &[range.clone()], &mut seen_dests, &mut parsed.destinations);
                    } else {
                        let mut slices = Vec::new();
                        for (idx, (lr, next)) in line_ranges(slice).enumerate() {
                            let mut start = range.start + lr.start;
                            let end = range.start + next;
                            if idx > 0 {
                                let b = text.as_bytes();
                                let mut p = start;
                                while p < end && matches!(b[p], b' ' | b'\t') {
                                    p += 1;
                                }
                                if b.get(p) == Some(&b'>') {
                                    p += 1;
                                    if p < end && matches!(b[p], b' ' | b'\t') {
                                        p += 1;
                                    }
                                    start = p;
                                }
                            }
                            if start < end {
                                slices.push(start..end);
                            }
                        }
                        if !slices.is_empty() {
                            scan_html_destinations(text, &slices, &mut seen_dests, &mut parsed.destinations);
                        }
                    }
                }
                bump_inline_link(&mut stack, range.end);
            }
            Event::Text(s) | Event::Code(s) => {
                mark_fresh_item_done(&mut stack);
                if let Some(OpenNode::Heading { text, .. }) = stack.first_mut() {
                    text.push_str(&s);
                }
                bump_inline_link(&mut stack, range.end);
            }
            Event::SoftBreak | Event::HardBreak => {
                mark_fresh_item_done(&mut stack);
                if let Some(OpenNode::Heading { text, .. }) = stack.first_mut() {
                    text.push(' ');
                }
                bump_inline_link(&mut stack, range.end);
            }
            _ => {
                mark_fresh_item_done(&mut stack);
                bump_inline_link(&mut stack, range.end);
            }
        }
    }

    if has_refdefs {
        scan_refdef_destinations(text, body_start, body, opts, &mut seen_dests, &mut parsed.destinations);
    }
    parsed.destinations.sort_by_key(|d| d.from);
    parsed
}

pub fn unescape_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                if matches!(n, '\\' | '[' | ']')
                    || (n == '!' && out.ends_with('<') && chars.as_str().starts_with("--"))
                {
                    out.push(n);
                } else {
                    out.push('\\');
                    out.push(n);
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub fn escape_label(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for (i, c) in title.char_indices() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
        if c == '<' && title[i..].starts_with("<!--") {
            out.push('\\');
        }
    }
    out
}

pub fn href_for(name: &str, folder: bool) -> String {
    treeops::href_for(name, folder)
}

pub fn has_short_extension(name: &str) -> bool {
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    let ext = &name[dot + 1..];
    !ext.is_empty()
        && ext.len() <= 8
        && ext.as_bytes()[0].is_ascii_alphabetic()
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn is_attachment(name: &str) -> bool {
    has_short_extension(name) && !treeops::is_markdown_path(name)
}

/// Whether the entry `[…](href)` points to a path from the index's folder.
pub fn is_local_href(href: &str) -> bool {
    LinkTarget::written(href).place == LinkPlace::Relative
}

/// The index page an entry names with its folder or without (`sub/_目录.md`,
/// `../b/SUMMARY.md`, `_目录.md`): its file name.
pub fn explicit_folder_index_name(href: &str) -> Option<String> {
    let target = LinkTarget::written(href);
    let name = target.path.rsplit(is_separator).find(|p| !p.is_empty())?;
    (target.place == LinkPlace::Relative && treeops::is_index_name(name)).then(|| name.to_string())
}

/// Whether an entry stands for a folder: it says so (`sub/`), names the index
/// page of one at any depth (`a/b/_目录.md`), or is a child `is_folder` knows.
pub fn folder_entry(href: &str, mut is_folder: impl FnMut(&str) -> bool) -> bool {
    let LinkTarget { place, path, .. } = LinkTarget::written(href);
    if place != LinkPlace::Relative {
        return false;
    }
    path.ends_with(is_separator)
        || explicit_folder_index_name(href).is_some()
            && path.split(is_separator).filter(|p| !p.is_empty() && *p != ".").count() > 1
        || treeops::child_name(href).is_some_and(|name| is_folder(&name))
}

/// The folder a local link on an index page points to, at any depth, as
/// path parts under the page's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkFolder {
    pub parts: Vec<String>,
    /// The link says it is a folder (`a/b/`, `a/b/_目录.md`); otherwise
    /// (`a/b`) only the disk can tell.
    pub explicit: bool,
}

impl LinkFolder {
    /// The folder's name on disk (its last part).
    pub fn name(&self) -> &str {
        self.parts.last().map_or("", String::as_str)
    }

    pub fn rel_path(&self) -> std::path::PathBuf {
        self.parts.iter().collect()
    }
}

/// The folder an index page's local link points to: `sub/`, `a/b/`,
/// `a/b/_目录.md`, `a/b/SUMMARY.md`, or a bare `a/b`. None for a site, an
/// anchor, an absolute path, a way out (`..`), the page's own index, or a
/// note or attachment.
pub fn link_folder(href: &str) -> Option<LinkFolder> {
    let target = LinkTarget::written(href);
    let mut explicit = target.path.ends_with(is_separator);
    let mut parts: Vec<String> = target.parts()?.into_iter().map(str::to_string).collect();
    if parts.last().is_some_and(|p| treeops::is_index_name(p)) {
        parts.pop();
        explicit = true;
    } else if !explicit && parts.last().is_some_and(|p| treeops::is_markdown_path(p) || is_attachment(p)) {
        return None;
    }
    (!parts.is_empty()).then_some(LinkFolder { parts, explicit })
}

fn mark_skipped_lines(text: &str, lines: &[IndexLine], skipped: &[Range<usize>], skip: &mut [bool]) {
    for r in skipped {
        let end = trim_trailing_eol(text, r.start, r.end);
        if end <= r.start {
            continue;
        }
        let first = lines.partition_point(|l| l.start + l.text.len() <= r.start);
        for (k, line) in lines.iter().enumerate().skip(first) {
            if line.start >= end {
                break;
            }
            skip[k] = true;
        }
    }
}

fn trim_trailing_eol(text: &str, start: usize, mut end: usize) -> usize {
    let bytes = text.as_bytes();
    while end > start && matches!(bytes[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    end
}

fn split_item_prefix(before_link: &str) -> (&str, &str, &str) {
    let bytes = before_link.as_bytes();
    let lead_end = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
    let marker_end = lead_end
        + bytes[lead_end..]
            .iter()
            .take_while(|&&b| b != b' ' && b != b'\t')
            .count();
    (&before_link[..lead_end], &before_link[lead_end..marker_end], &before_link[marker_end..])
}

pub fn scan_index(text: &str) -> IndexScan {
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let body = &text[bom.len()..];
    let lines: Vec<IndexLine> = line_ranges(body)
        .map(|(range, next)| IndexLine {
            start: bom.len() + range.start,
            eol: body[range.end..next].to_string(),
            text: body[range].to_string(),
        })
        .collect();
    let parsed = parse_page(text, true, false);
    let mut skip = vec![false; lines.len()];
    for (k, line) in lines.iter().enumerate() {
        if line.start < parsed.body_start {
            skip[k] = true;
        } else {
            break;
        }
    }
    mark_skipped_lines(text, &lines, &parsed.skipped, &mut skip);

    let mut by_line: Vec<Option<(usize, ParsedEntryItem, usize)>> = vec![None; lines.len()];
    for (ast_idx, item) in parsed.items.into_iter().enumerate() {
        let k = lines.partition_point(|l| l.start + l.text.len() <= item.link_from);
        if k < lines.len()
            && item.link_from >= lines[k].start
            && item.link_end <= lines[k].start + lines[k].text.len()
        {
            let trimmed_end = trim_trailing_eol(text, item.item_start, item.item_end);
            let mut end_line = if trimmed_end > item.link_from {
                lines.partition_point(|l| l.start < trimmed_end).saturating_sub(1)
            } else {
                k
            }
            .max(k)
            .min(lines.len().saturating_sub(1));
            while end_line > k && lines[end_line].text.trim().is_empty() {
                end_line -= 1;
            }
            skip[k] = false;
            if by_line[k].is_none() {
                by_line[k] = Some((ast_idx, item, end_line));
            }
        }
    }

    let mut entries: Vec<IndexListEntry> = Vec::new();
    let mut runs: Vec<IndexRun> = Vec::new();
    let mut current_run: Option<usize> = None;
    let mut active_end: Option<usize> = None;
    let mut in_run: HashMap<usize, usize> = HashMap::new();

    for (k, (line, slot)) in lines.iter().zip(by_line).enumerate() {
        let Some((ast_idx, item, end_line)) = slot else {
            if active_end.is_some_and(|e| k <= e) {
                continue;
            }
            if current_run.is_some() && !skip[k] && line.text.trim().is_empty() {
                continue;
            }
            current_run = None;
            active_end = None;
            in_run.clear();
            continue;
        };
        active_end = Some(active_end.map_or(end_line, |e| e.max(end_line)));
        let run_ix = match current_run {
            Some(r) => r,
            None => {
                let r = runs.len();
                runs.push(IndexRun {
                    index: r,
                    entries: Vec::new(),
                    roots: Vec::new(),
                    first: k,
                    last: k,
                });
                current_run = Some(r);
                r
            }
        };
        let base = line.start;
        let link_rel = item.link_from - base;
        let label_from = item.label_from - base;
        let label_to = item.label_to - base;
        let address = InlineAddress {
            from: item.dest_from - base,
            to: item.dest_to - base,
            angle: item.angle,
            end: item.link_end - base,
            target: item.target,
        };
        let (lead, marker, gap) = split_item_prefix(&line.text[..link_rel]);
        let label = &line.text[label_from..label_to];
        let indent = column_after(0, lead);
        let content = column_after(indent, &line.text[..link_rel][lead.len()..]);
        let parent = item.ast_parent.and_then(|p| in_run.get(&p).copied());
        let depth = parent.map_or(0, |p| entries[p].depth + 1);
        let idx = entries.len();
        let entry = IndexListEntry {
            index: idx,
            line: k,
            run: run_ix,
            lead: lead.to_string(),
            indent,
            content,
            marker: marker.to_string(),
            gap: gap.to_string(),
            label: label.to_string(),
            title: unescape_label(label),
            // Between `](` and `)`.
            href: line.text[label_to + 2..address.end - 1].to_string(),
            name: item.name,
            label_from,
            label_to,
            rest: line.text[address.end..].to_string(),
            address,
            parent,
            depth,
            children: Vec::new(),
            end_line,
        };
        if let Some(par) = parent {
            entries[par].children.push(idx);
        } else {
            runs[run_ix].roots.push(idx);
        }
        entries.push(entry);
        runs[run_ix].entries.push(idx);
        runs[run_ix].last = runs[run_ix].last.max(end_line);
        in_run.insert(ast_idx, idx);
    }

    IndexScan {
        source: text.to_string(),
        bom,
        lines,
        eol: treeops::note_eol(text),
        skip,
        entries,
        runs,
        headings: parsed.headings,
    }
}

/// The three-way result of resolving a name against the entries in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderMatch<T = usize> {
    One(T),
    None,
    Ambiguous,
}

impl<T> FolderMatch<T> {
    pub fn one(self) -> Option<T> {
        match self {
            Self::One(v) => Some(v),
            Self::None | Self::Ambiguous => None,
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> FolderMatch<U> {
        match self {
            Self::One(v) => FolderMatch::One(f(v)),
            Self::None => FolderMatch::None,
            Self::Ambiguous => FolderMatch::Ambiguous,
        }
    }
}

/// The names in one folder, to find which of them the name in an entry
/// means: the only place that compares the two.
#[derive(Clone, Debug, Default)]
pub struct FolderNames {
    exact: HashMap<String, usize>,
    /// By lowercase; None where several differ in letter case alone.
    other_case: HashMap<String, Option<usize>>,
}

impl FolderNames {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let (mut exact, mut other_case) = (HashMap::new(), HashMap::new());
        for (i, name) in names.into_iter().enumerate() {
            exact.insert(name.to_string(), i);
            other_case.entry(name.to_lowercase()).and_modify(|one| *one = None).or_insert(Some(i));
        }
        Self { exact, other_case }
    }

    /// Which of the names `name` means: exact match, the unique one differing
    /// only in letter case, `Ambiguous` when several differ only in case, or
    /// `None`.
    pub fn resolve(&self, name: &str) -> FolderMatch<usize> {
        if let Some(&i) = self.exact.get(name) {
            return FolderMatch::One(i);
        }
        match self.other_case.get(&name.to_lowercase()) {
            Some(Some(i)) => FolderMatch::One(*i),
            Some(None) => FolderMatch::Ambiguous,
            None => FolderMatch::None,
        }
    }

    /// Which of the names `name` means: the one spelled so, else the only one
    /// that differs from it in letter case alone.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.resolve(name).one()
    }

    /// [`entry_of`] in the index of this folder, never the entry of another of
    /// its files.
    pub fn entry_of(&self, entries: &[IndexListEntry], name: &str) -> Option<usize> {
        let meant = self.find(name);
        entry_of(entries, name).filter(|&i| entries[i].name.as_deref().and_then(|n| self.find(n)) == meant)
    }
}

/// The entry that stands for the file or folder `name`: the first spelled so,
/// else the first in other letter case.
pub fn entry_of(entries: &[IndexListEntry], name: &str) -> Option<usize> {
    let first = |fits: &dyn Fn(&str) -> bool| entries.iter().position(|e| e.name.as_deref().is_some_and(fits));
    let lower = name.to_lowercase();
    first(&|n| n == name).or_else(|| first(&|n| n.to_lowercase() == lower))
}

fn heading_path(scan: &IndexScan, entry_idx: usize) -> Vec<(u8, &str)> {
    let pos = scan.lines[scan.entries[entry_idx].line].start;
    let mut path: Vec<(u8, &str)> = Vec::new();
    for (at, level, text) in &scan.headings {
        if *at >= pos {
            break;
        }
        while path.last().is_some_and(|(l, _)| *l >= *level) {
            path.pop();
        }
        path.push((*level, text.as_str()));
    }
    path
}

/// Where the entry `i` of `before` stands in `now`: the same entry in an
/// identical source, else the only one with its address, title, parent, and
/// heading above. None when that does not identify it for certain.
pub fn same_entry(before: &IndexScan, i: usize, now: &IndexScan) -> Option<usize> {
    let entry = before.entries.get(i)?;
    if before.source == now.source {
        return Some(i);
    }
    let parent = match entry.parent {
        Some(p) => Some(same_entry(before, p, now)?),
        None => None,
    };
    let orig_heading = heading_path(before, i);
    let only = |scan: &IndexScan, under: Option<usize>| -> Option<usize> {
        let mut fitting = scan.entries.iter().filter(|e| {
            e.href == entry.href
                && e.title == entry.title
                && e.parent == under
                && heading_path(scan, e.index) == orig_heading
        });
        let found = fitting.next()?.index;
        fitting.next().is_none().then_some(found)
    };
    only(before, entry.parent)?;
    only(now, parent)
}

/// Where entry `i` of `before` stands in `now` after a rename of `old_name`
/// to `new_name` (and optional `new_title`) in the same folder.
pub fn same_entry_after_rename(
    before: &IndexScan,
    i: usize,
    now: &IndexScan,
    old_name: &str,
    new_name: &str,
    new_title: Option<&str>,
) -> Option<usize> {
    let entry = before.entries.get(i)?;
    if entry.name.as_deref()?.to_lowercase() != old_name.to_lowercase() {
        return None;
    }
    let parent = match entry.parent {
        Some(p) => Some(same_entry(before, p, now)?),
        None => None,
    };
    let orig_heading = heading_path(before, i);
    let want_title = new_title.and_then(writable_title);
    let want_lower = new_name.to_lowercase();
    let matches_renamed = |e: &IndexListEntry| {
        e.parent == parent
            && heading_path(now, e.index) == orig_heading
            && e.name.as_deref().is_some_and(|n| {
                n == new_name || (old_name == new_name && n.to_lowercase() == want_lower)
            })
            && (want_title.as_deref().is_none_or(|t| e.title == t) || e.title == entry.title)
    };
    let mut fitting = now.entries.iter().filter(|e| matches_renamed(e));
    if let Some(first) = fitting.next()
        && fitting.next().is_none()
    {
        return Some(first.index);
    }
    if before.lines.len() == now.lines.len()
        && before.entries.len() == now.entries.len()
        && now.entries.get(i).is_some_and(|e| e.line == entry.line && matches_renamed(e))
    {
        return Some(i);
    }
    None
}

pub fn last_under(scan: &IndexScan, i: usize) -> usize {
    let entry = &scan.entries[i];
    if let Some(&last) = entry.children.last() {
        last_under(scan, last)
    } else {
        entry.index
    }
}

pub fn pages_under(scan: &IndexScan, i: usize) -> usize {
    scan.entries[i]
        .children
        .iter()
        .map(|&k| 1 + pages_under(scan, k))
        .sum()
}

pub fn line_end(scan: &IndexScan, k: usize) -> usize {
    scan.lines[k].start + scan.lines[k].text.len()
}

fn within(scan: &IndexScan, inner: usize, outer: usize) -> bool {
    let mut at = Some(inner);
    while let Some(cur) = at {
        if cur == outer {
            return true;
        }
        at = scan.entries[cur].parent;
    }
    false
}

pub fn siblings(scan: &IndexScan, i: usize) -> &[usize] {
    let entry = &scan.entries[i];
    match entry.parent {
        Some(p) => &scan.entries[p].children,
        None => &scan.runs[entry.run].roots,
    }
}

fn make_indent(cols: usize, use_tabs: bool) -> String {
    if use_tabs {
        format!("{}{}", "\t".repeat(cols / 4), " ".repeat(cols % 4))
    } else {
        " ".repeat(cols)
    }
}

fn child_lead(goal: &IndexListEntry) -> String {
    make_indent(goal.content, goal.lead.contains('\t'))
}

fn safe_gap(lead: &str, marker: &str, gap: &str, orig_lead: &str, orig_marker: &str) -> String {
    let marker_end = column_after(0, &format!("{lead}{marker}"));
    let gap_cols = column_after(marker_end, gap) - marker_end;
    if gap_cols <= 4 {
        return gap.to_string();
    }
    let orig_end = column_after(0, &format!("{orig_lead}{orig_marker}"));
    let orig_cols = (column_after(orig_end, gap) - orig_end).clamp(1, 4);
    " ".repeat(orig_cols)
}

fn reindent_entry_line(
    out: &mut String,
    orig: &str,
    entry: &IndexListEntry,
    new_lead: &str,
    new_marker: &str,
) -> (usize, usize) {
    let new_gap = safe_gap(new_lead, new_marker, &entry.gap, &entry.lead, &entry.marker);
    let prefix = format!("{new_lead}{new_marker}{new_gap}");
    let rest_from = entry.lead.len() + entry.marker.len() + entry.gap.len();
    *out = format!("{prefix}{}", &orig[rest_from..]);
    (column_after(0, new_lead), column_after(0, &prefix))
}

fn reindent_continuation_lines(
    scan: &IndexScan,
    entry_range: std::ops::RangeInclusive<usize>,
    new_pos: &HashMap<usize, (usize, usize)>,
    buf: &mut [LineBuf],
    buf_start_line: usize,
) {
    let entry_lines: HashSet<usize> = entry_range
        .clone()
        .map(|idx| scan.entries[idx].line)
        .collect();
    let max_end = entry_range
        .clone()
        .map(|idx| scan.entries[idx].end_line)
        .max()
        .unwrap_or(buf_start_line);
    let min_start = scan.entries[*entry_range.start()].line;
    for row in min_start..=max_end {
        if entry_lines.contains(&row) {
            continue;
        }
        let Some(buf_ix) = row.checked_sub(buf_start_line) else { continue };
        let Some(line_buf) = buf.get_mut(buf_ix) else { continue };
        if line_buf.text.trim().is_empty() {
            continue;
        }
        let Some(owner_idx) = entry_range
            .clone()
            .rev()
            .find(|&idx| row >= scan.entries[idx].line && row <= scan.entries[idx].end_line)
        else {
            continue;
        };
        let Some(&(new_indent, new_content)) = new_pos.get(&owner_idx) else { continue };
        let owner = &scan.entries[owner_idx];
        if (new_indent, new_content) == (owner.indent, owner.content) {
            continue;
        }
        let orig = &scan.lines[row].text;
        let lead_len = orig.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        let old_lead = &orig[..lead_len];
        let old_col = column_after(0, old_lead);
        let new_col = if old_col >= owner.content {
            new_content + (old_col - owner.content)
        } else if old_col >= owner.indent {
            new_indent + (old_col - owner.indent)
        } else {
            old_col
        };
        let new_lead = make_indent(new_col, old_lead.contains('\t'));
        line_buf.text = format!("{new_lead}{}", &orig[lead_len..]);
    }
}

fn is_ordered(marker: &str) -> bool {
    marker.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

fn marker_like(like: &str, n: usize) -> String {
    if is_ordered(like) {
        let delim = like.chars().last().unwrap_or('.');
        format!("{n}{delim}")
    } else {
        like.to_string()
    }
}

fn number_of(marker: &str) -> usize {
    if is_ordered(marker) {
        let digits: String = marker.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<usize>().unwrap_or(1)
    } else {
        1
    }
}

struct Spot {
    at: usize,
    lead: String,
    marker: String,
    gap: String,
}

fn placement(scan: &IndexScan, goal: &IndexListEntry, place: Place) -> Spot {
    match place {
        Place::Before => Spot {
            at: goal.line,
            lead: goal.lead.clone(),
            marker: marker_like(&goal.marker, number_of(&goal.marker)),
            gap: goal.gap.clone(),
        },
        Place::After => {
            let marker = marker_like(&goal.marker, number_of(&goal.marker) + 1);
            let gap = safe_gap(&goal.lead, &marker, &goal.gap, &goal.lead, &goal.marker);
            Spot {
                at: goal.end_line + 1,
                lead: goal.lead.clone(),
                marker,
                gap,
            }
        }
        Place::Into => {
            if let Some(&last_child) = goal.children.last() {
                placement(scan, &scan.entries[last_child], Place::After)
            } else {
                let lead = child_lead(goal);
                let marker = if is_ordered(&goal.marker) {
                    marker_like(&goal.marker, 1)
                } else {
                    goal.marker.clone()
                };
                let gap = safe_gap(&lead, &marker, &goal.gap, &goal.lead, &goal.marker);
                Spot {
                    at: goal.end_line + 1,
                    lead,
                    marker,
                    gap,
                }
            }
        }
    }
}

#[derive(Clone)]
struct LineBuf {
    text: String,
    eol: String,
    /// The line an entry begins on.
    entry: bool,
}

fn copy_lines(scan: &IndexScan) -> Vec<LineBuf> {
    let mut lines: Vec<LineBuf> = scan
        .lines
        .iter()
        .map(|l| LineBuf {
            text: l.text.clone(),
            eol: l.eol.clone(),
            entry: false,
        })
        .collect();
    for e in &scan.entries {
        lines[e.line].entry = true;
    }
    lines
}

/// The columns an entry line's marker and its text begin at.
fn entry_columns(text: &str) -> (usize, usize) {
    let blank = |c: char| c == ' ' || c == '\t';
    let rest = text.trim_start_matches(blank);
    let lead = text.len() - rest.len();
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = rest.get(1..).unwrap_or("").trim_start_matches(blank);
    (column_after(0, &text[..lead]), column_after(0, &text[..text.len() - rest.len()]))
}

/// A numbered list right under the text of the item it stands in has to begin
/// with 1; with another number its first line is more of that text and no
/// entry. The entry that comes first there gets that number, as wide as its old one.
fn begin_lists_with_one(lines: &mut [LineBuf]) {
    for k in 1..lines.len() {
        let text = &lines[k].text;
        let from = text.len() - text.trim_start().len();
        let digits = text[from..].bytes().take_while(u8::is_ascii_digit).count();
        if !lines[k].entry || digits == 0 || number_of(&text[from..]) == 1 {
            continue;
        }
        let above = lines[..k].iter().rev().take_while(|l| !l.text.trim().is_empty()).find(|l| l.entry);
        if above.is_some_and(|above| entry_columns(text).0 >= entry_columns(&above.text).1) {
            lines[k].text.replace_range(from..from + digits, &format!("{:0digits$}", 1));
        }
    }
}

pub fn difference(a: &str, b: &str) -> Option<TextChange> {
    if a == b {
        return None;
    }
    let mut from = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        from += ca.len_utf8();
    }
    let a_rest = &a[from..];
    let b_rest = &b[from..];
    let mut end = 0usize;
    for (ca, cb) in a_rest.chars().rev().zip(b_rest.chars().rev()) {
        if ca != cb {
            break;
        }
        end += ca.len_utf8();
    }
    let to = a.len() - end;
    let b_to = b.len() - end;
    Some(TextChange {
        from,
        to,
        insert: b[from..b_to].to_string(),
    })
}

fn finish(
    scan: &IndexScan,
    mut lines: Vec<LineBuf>,
    line: Option<usize>,
    entry_map: EntryMap,
) -> Option<IndexEdit> {
    begin_lists_with_one(&mut lines);
    let len = lines.len();
    for line_item in lines.iter_mut().take(len.saturating_sub(1)) {
        if line_item.eol.is_empty() {
            line_item.eol = scan.eol.to_string();
        }
    }
    if let Some(last) = lines.last_mut() {
        last.eol.clear();
    }
    let mut text = String::from(scan.bom);
    for l in &lines {
        treeops::append_fragment(&mut text, &l.text);
        treeops::append_fragment(&mut text, &l.eol);
    }
    let change = difference(&scan.source, &text)?;
    Some(IndexEdit { text, change, line, entry_map })
}

pub fn move_entry(text: &str, i: usize, target: usize, place: Place) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let from = scan.entries.get(i)?;
    let goal = scan.entries.get(target)?;
    if within(&scan, target, i) {
        return None;
    }
    let spot = placement(&scan, goal, place);
    let start = from.line;
    let last = last_under(&scan, i);
    let end = from.end_line;
    let mut lines = copy_lines(&scan);
    let mut block: Vec<LineBuf> = lines[start..=end].to_vec();
    let mut new_pos: HashMap<usize, (usize, usize)> = HashMap::new();

    let new_marker = if is_ordered(&from.marker) != is_ordered(&spot.marker) {
        marker_like(&spot.marker, number_of(&spot.marker))
    } else if !is_ordered(&from.marker) && from.marker != spot.marker {
        spot.marker.clone()
    } else {
        from.marker.clone()
    };
    let head_pos = reindent_entry_line(&mut block[0].text, &lines[start].text, from, &spot.lead, &new_marker);
    new_pos.insert(from.index, head_pos);

    for d in &scan.entries[i + 1..=last] {
        let Some(parent) = d.parent else { continue };
        let Some(&(_, parent_content)) = new_pos.get(&parent) else { continue };
        let need = parent_content + d.indent.saturating_sub(scan.entries[parent].content);
        let new_lead = make_indent(need, d.lead.contains('\t'));
        let pos = reindent_entry_line(&mut block[d.line - start].text, &lines[d.line].text, d, &new_lead, &d.marker);
        new_pos.insert(d.index, pos);
    }
    reindent_continuation_lines(&scan, i..=last, &new_pos, &mut block, start);

    let mut at = spot.at;
    let block_len = block.len();
    lines.drain(start..start + block_len);
    if at > start {
        at -= block_len;
    }
    lines.splice(at..at, block);

    let new_line_of = |old_line: usize| -> usize {
        if old_line >= start && old_line <= end {
            at + (old_line - start)
        } else if old_line < start {
            if old_line >= spot.at { old_line + block_len } else { old_line }
        } else if old_line < spot.at {
            old_line - block_len
        } else {
            old_line
        }
    };
    let mut order: Vec<(usize, usize)> = scan
        .entries
        .iter()
        .map(|e| (new_line_of(e.line), e.index))
        .collect();
    order.sort_unstable();
    let mut forward = vec![None; scan.entries.len()];
    for (new_idx, &(_, old_idx)) in order.iter().enumerate() {
        forward[old_idx] = Some(new_idx);
    }
    let entry_map = EntryMap { forward, after_len: scan.entries.len() };
    finish(&scan, lines, Some(at), entry_map)
}

/// The entry before `i` in `level`, or the one behind it.
fn beside(level: &[usize], i: usize, before: bool) -> Option<usize> {
    let at = level.iter().position(|&x| x == i)?;
    level.get(if before { at.checked_sub(1)? } else { at + 1 }).copied()
}

/// The entry beside `i` as the tree shows them: it has no headings, so the
/// list behind one goes on with the list before it.
pub fn beside_across_headings(scan: &IndexScan, i: usize, before: bool) -> Option<usize> {
    if scan.entries.get(i)?.parent.is_some() {
        return beside(siblings(scan, i), i, before);
    }
    let roots: Vec<usize> = scan.runs.iter().flat_map(|run| run.roots.iter().copied()).collect();
    beside(&roots, i, before)
}

pub fn indent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    scan.entries.get(i)?;
    move_entry(text, i, beside(siblings(&scan, i), i, true)?, Place::Into)
}

pub fn outdent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let parent = entry.parent?;
    move_entry(text, i, parent, Place::After)
}

pub fn shift_entry(text: &str, i: usize, step: isize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    scan.entries.get(i)?;
    let other = beside(siblings(&scan, i), i, step < 0)?;
    move_entry(
        text,
        i,
        other,
        if step < 0 { Place::Before } else { Place::After },
    )
}

pub fn insert_entry(
    text: &str,
    title: &str,
    href: &str,
    target: Option<usize>,
    place: Place,
) -> Option<IndexEdit> {
    insert_entry_impl(text, title, href, target, place, None)
}

pub fn insert_entry_in_run(
    text: &str,
    title: &str,
    href: &str,
    run_idx: usize,
) -> Option<IndexEdit> {
    insert_entry_impl(text, title, href, None, Place::After, Some(run_idx))
}

fn insert_entry_impl(
    text: &str,
    title: &str,
    href: &str,
    target: Option<usize>,
    mut place: Place,
    run_idx: Option<usize>,
) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let link = format!("[{}]({})", escape_label(title), href);
    let mut lines = copy_lines(&scan);
    let mut goal = target.and_then(|t| scan.entries.get(t));
    if goal.is_none() {
        let chosen_run = match run_idx {
            Some(ri) => {
                if scan.runs.is_empty() && ri == 0 {
                    None
                } else {
                    Some(scan.runs.get(ri)?)
                }
            }
            None => scan.runs.last(),
        };
        if let Some(run) = chosen_run {
            if let Some(&last_root) = run.roots.last() {
                goal = scan.entries.get(last_root);
                place = Place::After;
            }
        }
    }
    let Some(goal) = goal else {
        if let Some(last) = lines.last() {
            if !last.text.trim().is_empty() {
                lines.push(LineBuf {
                    text: String::new(),
                    eol: String::new(),
                    entry: false,
                });
                lines.push(LineBuf {
                    text: String::new(),
                    eol: String::new(),
                    entry: false,
                });
            } else if lines.len() > 1 && !lines[lines.len() - 2].text.trim().is_empty() {
                let pos = lines.len() - 1;
                lines.insert(
                    pos,
                    LineBuf {
                        text: String::new(),
                        eol: String::new(),
                        entry: false,
                    },
                );
            }
        }
        let at = lines.len().saturating_sub(1);
        lines.insert(
            at,
            LineBuf {
                text: format!("- {link}"),
                eol: String::new(),
                entry: true,
            },
        );
        let inserted_at = scan.entries.iter().filter(|e| e.line < at).count();
        let entry_map = EntryMap {
            forward: (0..scan.entries.len())
                .map(|k| Some(if k < inserted_at { k } else { k + 1 }))
                .collect(),
            after_len: scan.entries.len() + 1,
        };
        return finish(&scan, lines, Some(at), entry_map);
    };
    let spot = placement(&scan, goal, place);
    lines.insert(
        spot.at,
        LineBuf {
            text: format!("{}{}{}{}", spot.lead, spot.marker, spot.gap, link),
            eol: String::new(),
            entry: true,
        },
    );
    let inserted_at = scan.entries.iter().filter(|e| e.line < spot.at).count();
    let entry_map = EntryMap {
        forward: (0..scan.entries.len())
            .map(|k| Some(if k < inserted_at { k } else { k + 1 }))
            .collect(),
        after_len: scan.entries.len() + 1,
    };
    finish(&scan, lines, Some(spot.at), entry_map)
}

pub fn remove_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let mut lines = copy_lines(&scan);
    let last = last_under(&scan, i);
    let mut remove_line = vec![false; lines.len()];
    if let Some(&first_child) = entry.children.first() {
        let last_child = *entry.children.last().unwrap();
        let first_child_line = scan.entries[first_child].line;
        let last_child_end = scan.entries[last_child].end_line;
        let mut keep_line = vec![false; lines.len()];
        for d in &scan.entries[i + 1..=last] {
            for slot in &mut keep_line[d.line..=d.end_line] {
                *slot = true;
            }
        }
        for row in entry.line..=entry.end_line {
            let between_children = row > first_child_line
                && row < last_child_end
                && lines[row].text.trim().is_empty();
            if !keep_line[row] && !between_children {
                remove_line[row] = true;
            }
        }
        let next_sib_indent = scan
            .entries
            .get(last + 1)
            .filter(|ns| ns.parent == entry.parent && ns.run == entry.run)
            .map(|ns| ns.indent);
        let last_direct_child = *entry.children.last().unwrap();
        let mut new_pos: HashMap<usize, (usize, usize)> = HashMap::new();
        for d in &scan.entries[first_child..=last] {
            let new_lead = if d.parent == Some(i) {
                entry.lead.clone()
            } else if let Some(parent) = d.parent
                && let Some(&(_, parent_content)) = new_pos.get(&parent)
            {
                let need = parent_content + d.indent.saturating_sub(scan.entries[parent].content);
                make_indent(need, d.lead.contains('\t'))
            } else {
                d.lead.clone()
            };
            let mut pos = reindent_entry_line(&mut lines[d.line].text, &scan.lines[d.line].text, d, &new_lead, &d.marker);
            // Keep a following sibling outside the promoted last child if the
            // removed parent had a wider content column than the child's marker.
            if d.index == last_direct_child
                && let Some(ns_indent) = next_sib_indent
                && ns_indent >= pos.1
                && ns_indent < entry.content
            {
                let marker_end = column_after(0, &format!("{new_lead}{}", d.marker));
                let need_gap = (ns_indent + 1).saturating_sub(marker_end);
                if (1..=4).contains(&need_gap) {
                    let rest_from = d.lead.len() + d.marker.len() + d.gap.len();
                    let prefix = format!("{new_lead}{}{}", d.marker, " ".repeat(need_gap));
                    lines[d.line].text = format!("{prefix}{}", &scan.lines[d.line].text[rest_from..]);
                    pos = (column_after(0, &new_lead), column_after(0, &prefix));
                }
            }
            new_pos.insert(d.index, pos);
        }
        reindent_continuation_lines(&scan, first_child..=last, &new_pos, &mut lines, 0);
    } else {
        for slot in &mut remove_line[entry.line..=entry.end_line] {
            *slot = true;
        }
    }
    let orig_next = if let Some(&first_child) = entry.children.first() {
        Some(scan.entries[first_child].line)
    } else if i > 0 {
        Some(scan.entries[i - 1].line)
    } else {
        None
    };
    let next = orig_next.map(|ln| ln - remove_line[..ln].iter().filter(|&&r| r).count());
    let mut keep_iter = remove_line.iter();
    lines.retain(|_| !*keep_iter.next().unwrap_or(&false));
    let n = scan.entries.len();
    let entry_map = EntryMap {
        forward: (0..n)
            .map(|k| {
                if k == i {
                    None
                } else if k < i {
                    Some(k)
                } else {
                    Some(k - 1)
                }
            })
            .collect(),
        after_len: n - 1,
    };
    finish(&scan, lines, next, entry_map)
}

/// The index with the title `title` for its entry `i`: words with one blank
/// between them, as a heading shows them. None where that changes nothing.
pub fn retitle_entry(text: &str, i: usize, title: &str) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let clean = writable_title(title)?;
    if clean == entry.title {
        return None;
    }
    let mut lines = copy_lines(&scan);
    let own = &lines[entry.line].text;
    lines[entry.line].text = format!(
        "{}{}{}",
        &own[..entry.label_from],
        escape_label(&clean),
        &own[entry.label_to..]
    );
    finish(&scan, lines, Some(entry.line), EntryMap::identity(scan.entries.len()))
}

pub fn relink_entry(text: &str, i: usize, href: &str) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    // In angle brackets a space may stand as it is; the rest keeps the form
    // the writer of addresses gave it.
    let replacement = if entry.address.angle {
        format!("<{}>", href.replace("%20", " "))
    } else {
        href.to_string()
    };
    let mut lines = copy_lines(&scan);
    let own = &lines[entry.line].text;
    lines[entry.line].text = format!("{}{replacement}{}", &own[..entry.address.from], &own[entry.address.to..]);
    finish(&scan, lines, Some(entry.line), EntryMap::identity(scan.entries.len()))
}

pub fn comment_blocks(scan: &IndexScan) -> Vec<CommentBlock> {
    let parsed = parse_page(&scan.source, false, false);
    parsed
        .comments
        .into_iter()
        .filter_map(|r| {
            let from = r.start;
            let to = trim_trailing_eol(&scan.source, from, r.end);
            (to > from).then(|| CommentBlock {
                from,
                to,
                text: scan.source[from..to].to_string(),
            })
        })
        .collect()
}

pub fn note_excerpt(text: &str, title: &str) -> String {
    let body = behind_front(text);
    let skipped = if body.contains(['`', '~', '\t']) || body.contains("<!--") || body.contains("    ") {
        parse_body(body, 0, false, false).skipped
    } else {
        Vec::new()
    };
    let mut heading: Option<String> = None;

    for (range, _) in line_ranges(body) {
        if skipped.iter().any(|r| range.start < r.end && range.end > r.start) {
            continue;
        }
        let line = body[range].trim();
        if line.is_empty() || line.starts_with("<!--") {
            continue;
        }
        if let Some(h) = parse_atx_heading(line) {
            if heading.is_none() {
                heading = Some(h.to_string());
            }
            continue;
        }
        if is_skipped_excerpt_line(line) {
            continue;
        }
        let stripped = strip_quote_and_list_prefix(line);
        let plain = plain_text(stripped);
        if !plain.is_empty() {
            return sentence(&plain);
        }
    }

    if let Some(h) = heading {
        let fallback = plain_text(&h);
        if !fallback.is_empty() && fallback != title.trim() {
            return sentence(&fallback);
        }
    }
    String::new()
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &line[hashes..];
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    Some(after.trim_matches([' ', '\t', '#']))
}

fn is_skipped_excerpt_line(line: &str) -> bool {
    if line.starts_with('|')
        || line.starts_with("![")
        || line.starts_with("$$")
        || line.starts_with("[^")
    {
        return true;
    }
    if line.len() >= 3 && line.bytes().all(|b| matches!(b, b'-' | b'*' | b'_' | b'=')) {
        return true;
    }
    if line.starts_with('<') && line.ends_with('>') {
        let rest = line.strip_prefix("</").unwrap_or(&line[1..]);
        if rest.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()) {
            return true;
        }
    }
    false
}

fn strip_quote_and_list_prefix(mut line: &str) -> &str {
    while let Some(rest) = line.strip_prefix('>') {
        line = rest.strip_prefix([' ', '\t']).unwrap_or(rest);
    }
    let b = line.as_bytes();
    let mut i = 0usize;
    if b.first().is_some_and(|&c| matches!(c, b'-' | b'*' | b'+')) {
        i = 1;
    } else if b.first().is_some_and(u8::is_ascii_digit) {
        while i < b.len() && b[i].is_ascii_digit() && i < 9 {
            i += 1;
        }
        if i > 0 && matches!(b.get(i), Some(b'.' | b')')) {
            i += 1;
        } else {
            return line;
        }
    } else {
        return line;
    }
    let ws = b[i..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
    if ws == 0 {
        return line;
    }
    let mut after = &line[i + ws..];
    if let Some(rest) = after
        .strip_prefix("[ ]")
        .or_else(|| after.strip_prefix("[x]"))
        .or_else(|| after.strip_prefix("[X]"))
    {
        let tws = rest.bytes().take_while(|&c| c == b' ' || c == b'\t').count();
        if tws > 0 {
            after = &rest[tws..];
        }
    }
    after
}

pub fn plain_excerpt_text(text: &str) -> String {
    plain_text(text)
}

const MAX_EXCERPT_INPUT_BYTES: usize = 4096;
const MAX_TEX_INPUT_BYTES: usize = 2048;
const MAX_TEX_DEPTH: usize = 32;

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn plain_text(text: &str) -> String {
    let text = truncate_utf8(text, MAX_EXCERPT_INPUT_BYTES);
    // 1. Protect code spans (`...`) and math spans ($...$ / $$...$$) before
    // stripping Markdown/HTML so math like `$x<y>z$` or `$a*b$` is never mangled.
    let (masked, protected) = extract_protected_spans(text);

    // 2. Strip `![alt](url)`, `[^footnote]`, and unwrap `[label](url)`, `[label][ref]`, and `[[page|label]]` / `[[page]]`
    let mut s = String::with_capacity(masked.len());
    let b = masked.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'!' && b.get(i + 1) == Some(&b'[') {
            if let Some(close_br) = find_byte(b, i + 2, b']') {
                if b.get(close_br + 1) == Some(&b'(') {
                    if let Some(close_pa) = find_byte(b, close_br + 2, b')') {
                        i = close_pa + 1;
                        continue;
                    }
                }
            }
        }
        if b[i] == b'[' && b.get(i + 1) == Some(&b'^') {
            if let Some(close_br) = find_byte_excluding(b, i + 2, b']', b'[') {
                i = close_br + 1;
                continue;
            }
        }
        if b[i] == b'[' && b.get(i + 1) == Some(&b'[') {
            if let Some(end) = masked[i + 2..].find("]]") {
                let inner = &masked[i + 2..i + 2 + end];
                if !inner.contains(['[', ']']) {
                    let shown = inner.split_once('|').map(|(_, lbl)| lbl).unwrap_or(inner);
                    s.push_str(shown);
                    i = i + 2 + end + 2;
                    continue;
                }
            }
        }
        if b[i] == b'[' {
            if let Some(close_br) = find_byte_excluding(b, i + 1, b']', b'[') {
                if b.get(close_br + 1) == Some(&b'(') {
                    if let Some(close_pa) = find_byte(b, close_br + 2, b')') {
                        s.push_str(&masked[i + 1..close_br]);
                        i = close_pa + 1;
                        continue;
                    }
                } else if b.get(close_br + 1) == Some(&b'[') {
                    if let Some(close_ref) = find_byte_excluding(b, close_br + 2, b']', b'[') {
                        s.push_str(&masked[i + 1..close_br]);
                        i = close_ref + 1;
                        continue;
                    }
                }
            }
        }
        let ch = masked[i..].chars().next().unwrap();
        s.push(ch);
        i += ch.len_utf8();
    }

    // 3. Strip real HTML tags/comments and decode common entities
    let s = decode_html_entities(&strip_html_tags(&s));
    // 4. Unwrap paired `***` / `**`, `__`, `~~`, `==` and single `*` / `_` (two passes for nested emphasis)
    let mut s = unwrap_triple_star(&s);
    for _ in 0..2 {
        s = unwrap_double_delims(&s);
        s = unwrap_single_star(&s);
        s = unwrap_single_underscore(&s);
    }
    // 5. Unescape markdown backslash punctuation
    let s = unescape_md(&s);
    // 6. Restore protected code/math spans
    let s = restore_protected_spans(&s, &protected);
    // 7. Collapse whitespace
    collapse_whitespace(&s)
}

const SENTINEL_START: char = '\u{FDD0}';
const SENTINEL_END: char = '\u{FDD1}';

fn extract_protected_spans(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut protected = Vec::new();
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            if let Some(next_ch) = text[i + 1..].chars().next() {
                if next_ch == '\\' || next_ch == '`' || next_ch == '$' {
                    out.push('\\');
                    out.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                    continue;
                }
            }
        }
        if b[i] == b'`' {
            let ticks = b[i..].iter().take_while(|&&x| x == b'`').count();
            if let Some(close) = find_matching_backticks(text, i + ticks, ticks) {
                let mut inner = &text[i + ticks..close];
                if inner.len() >= 2
                    && inner.starts_with(' ')
                    && inner.ends_with(' ')
                    && inner.bytes().any(|c| c != b' ')
                {
                    inner = &inner[1..inner.len() - 1];
                }
                let idx = protected.len();
                protected.push(inner.to_string());
                out.push(SENTINEL_START);
                out.push_str(&idx.to_string());
                out.push(SENTINEL_END);
                i = close + ticks;
                continue;
            }
            out.push_str(&text[i..i + ticks]);
            i += ticks;
            continue;
        }
        if b[i] == b'$' {
            let dollars = if b.get(i + 1) == Some(&b'$') { 2 } else { 1 };
            if let Some(close) = find_closing_math(text, i + dollars, dollars) {
                let inner = text[i + dollars..close].trim();
                if !inner.is_empty() {
                    let idx = protected.len();
                    protected.push(render_tex_plain(inner));
                    out.push(SENTINEL_START);
                    out.push_str(&idx.to_string());
                    out.push(SENTINEL_END);
                    i = close + dollars;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        if ch == SENTINEL_START || ch == SENTINEL_END {
            let idx = protected.len();
            protected.push(ch.to_string());
            out.push(SENTINEL_START);
            out.push_str(&idx.to_string());
            out.push(SENTINEL_END);
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    (out, protected)
}

fn find_matching_backticks(text: &str, mut pos: usize, ticks: usize) -> Option<usize> {
    let b = text.as_bytes();
    while pos < b.len() {
        if b[pos] == b'`' {
            let count = b[pos..].iter().take_while(|&&x| x == b'`').count();
            if count == ticks {
                return Some(pos);
            }
            pos += count;
        } else {
            pos += 1;
        }
    }
    None
}

fn find_closing_math(text: &str, start: usize, dollars: usize) -> Option<usize> {
    let b = text.as_bytes();
    if dollars == 1 {
        let first = text[start..].chars().next()?;
        if first.is_whitespace() || first == '$' {
            return None;
        }
    }
    let mut i = start;
    while i < b.len() {
        if b[i] == b'\\' {
            if let Some(next_ch) = text[i + 1..].chars().next() {
                i += 1 + next_ch.len_utf8();
                continue;
            }
        }
        if b[i] == b'$' {
            if dollars == 2 {
                if b.get(i + 1) == Some(&b'$') {
                    return Some(i);
                }
            } else {
                let prev_ws = text[start..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
                if !prev_ws && b.get(i + 1) != Some(&b'$') {
                    return Some(i);
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

fn restore_protected_spans(text: &str, protected: &[String]) -> String {
    if protected.is_empty() || !text.contains(SENTINEL_START) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(SENTINEL_START) {
        out.push_str(&rest[..start]);
        let after = &rest[start + SENTINEL_START.len_utf8()..];
        if let Some(end) = after.find(SENTINEL_END) {
            if let Ok(idx) = after[..end].parse::<usize>() {
                if let Some(val) = protected.get(idx) {
                    out.push_str(val);
                    rest = &after[end + SENTINEL_END.len_utf8()..];
                    continue;
                }
            }
        }
        out.push(SENTINEL_START);
        rest = after;
    }
    out.push_str(rest);
    out
}

fn find_byte(b: &[u8], start: usize, target: u8) -> Option<usize> {
    (start..b.len()).find(|&idx| b[idx] == target)
}

fn find_byte_excluding(b: &[u8], start: usize, target: u8, forbid: u8) -> Option<usize> {
    for idx in start..b.len() {
        if b[idx] == forbid {
            return None;
        }
        if b[idx] == target {
            return Some(idx);
        }
    }
    None
}

fn strip_html_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        if let Some(after_comment) = after.strip_prefix("!--") {
            if let Some(end) = after_comment.find("-->") {
                rest = &after_comment[end + 3..];
                continue;
            }
        }
        if let Some(gt) = after.find('>') {
            let tag_body = &after[..gt];
            let name_part = tag_body.strip_prefix('/').unwrap_or(tag_body);
            let is_real_tag = name_part
                .bytes()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && name_part
                    .split_whitespace()
                    .next()
                    .map(|n| n.trim_end_matches('/'))
                    .is_some_and(|n| {
                        !n.is_empty()
                            && n.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':'))
                    })
                && (name_part.len() == name_part.split_whitespace().next().unwrap_or("").len()
                    || name_part
                        .as_bytes()
                        .get(name_part.split_whitespace().next().unwrap_or("").len())
                        .is_some_and(|c| c.is_ascii_whitespace()));
            if is_real_tag {
                rest = &after[gt + 1..];
                continue;
            }
        }
        out.push('<');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&i| i > 0 && i <= 10) {
            let ent = &after[..semi];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ if ent.starts_with('#') => {
                    let num = &ent[1..];
                    let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn unwrap_triple_star(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text[i..].starts_with("***")
            && text[i + 3..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '*')
        {
            if let Some(close) = text[i + 3..].find("***") {
                let inner = &text[i + 3..i + 3 + close];
                if !inner.is_empty() && inner.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                    out.push_str(inner);
                    i += 3 + close + 3;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_double_delims(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if i + 2 <= b.len() && matches!(&b[i..i + 2], b"**" | b"__" | b"~~" | b"==") {
            let delim = &text[i..i + 2];
            if text[i + 2..].chars().next().is_some_and(|c| !c.is_whitespace()) {
                if let Some(close) = text[i + 2..].find(delim) {
                    if close > 0 && text[i + 2..i + 2 + close].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                        out.push_str(&text[i + 2..i + 2 + close]);
                        i += 2 + close + 2;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_single_star(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'*' {
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap();
                !(prev.is_ascii_alphanumeric() || prev == '_' || prev == '*')
            };
            if prev_ok && text[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '*') {
                if let Some(close) = text[i + 1..].find('*') {
                    let inner = &text[i + 1..i + 1 + close];
                    if !inner.is_empty() && inner.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                        out.push_str(inner);
                        i += 1 + close + 1;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_single_underscore(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'_' {
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap();
                !(prev.is_ascii_alphanumeric() || prev == '_')
            };
            if prev_ok && text[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '_') {
                if let Some(close) = text[i + 1..].find('_') {
                    let after_close = i + 1 + close + 1;
                    let next_ok = after_close >= text.len() || {
                        let next = text[after_close..].chars().next().unwrap();
                        !(next.is_ascii_alphanumeric() || next == '_')
                    };
                    let inner = &text[i + 1..i + 1 + close];
                    if next_ok
                        && !inner.is_empty()
                        && inner.chars().next_back().is_some_and(|c| !c.is_whitespace())
                    {
                        out.push_str(inner);
                        i = after_close;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn tex_superscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰', '1' => '¹', '2' => '²', '3' => '³', '4' => '⁴',
        '5' => '⁵', '6' => '⁶', '7' => '⁷', '8' => '⁸', '9' => '⁹',
        '+' => '⁺', '-' => '⁻', '=' => '⁼', '(' => '⁽', ')' => '⁾',
        'a' => 'ᵃ', 'b' => 'ᵇ', 'c' => 'ᶜ', 'd' => 'ᵈ', 'e' => 'ᵉ',
        'f' => 'ᶠ', 'g' => 'ᵍ', 'h' => 'ʰ', 'i' => 'ⁱ', 'j' => 'ʲ',
        'k' => 'ᵏ', 'l' => 'ˡ', 'm' => 'ᵐ', 'n' => 'ⁿ', 'o' => 'ᵒ',
        'p' => 'ᵖ', 'r' => 'ʳ', 's' => 'ˢ', 't' => 'ᵗ', 'u' => 'ᵘ',
        'v' => 'ᵛ', 'w' => 'ʷ', 'x' => 'ˣ', 'y' => 'ʸ', 'z' => 'ᶻ',
        _ => return None,
    })
}

fn tex_subscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀', '1' => '₁', '2' => '₂', '3' => '₃', '4' => '₄',
        '5' => '₅', '6' => '₆', '7' => '₇', '8' => '₈', '9' => '₉',
        '+' => '₊', '-' => '₋', '=' => '₌', '(' => '₍', ')' => '₎',
        'a' => 'ₐ', 'e' => 'ₑ', 'h' => 'ₕ', 'i' => 'ᵢ', 'j' => 'ⱼ',
        'k' => 'ₖ', 'l' => 'ₗ', 'm' => 'ₘ', 'n' => 'ₙ', 'o' => 'ₒ',
        'p' => 'ₚ', 'r' => 'ᵣ', 's' => 'ₛ', 't' => 'ₜ', 'u' => 'ᵤ',
        'v' => 'ᵥ', 'x' => 'ₓ',
        _ => return None,
    })
}

fn tex_symbol(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ",
        "epsilon" | "varepsilon" => "ε", "zeta" => "ζ", "eta" => "η",
        "theta" | "vartheta" => "θ", "iota" => "ι", "kappa" => "κ",
        "lambda" => "λ", "mu" => "μ", "nu" => "ν", "xi" => "ξ",
        "pi" | "varpi" => "π", "rho" | "varrho" => "ρ",
        "sigma" | "varsigma" => "σ", "tau" => "τ", "upsilon" => "υ",
        "phi" | "varphi" => "φ", "chi" => "χ", "psi" => "ψ", "omega" => "ω",
        "Gamma" => "Γ", "Delta" => "Δ", "Theta" => "Θ", "Lambda" => "Λ",
        "Xi" => "Ξ", "Pi" => "Π", "Sigma" => "Σ", "Upsilon" => "Υ",
        "Phi" => "Φ", "Psi" => "Ψ", "Omega" => "Ω",
        "times" => "×", "cdot" => "·", "pm" => "±", "mp" => "∓", "div" => "÷",
        "le" | "leq" => "≤", "ge" | "geq" => "≥", "ne" | "neq" => "≠",
        "approx" => "≈", "equiv" => "≡", "sim" => "∼", "propto" => "∝",
        "infty" => "∞", "to" | "rightarrow" => "→", "leftarrow" => "←",
        "leftrightarrow" => "↔", "Rightarrow" => "⇒", "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔", "mapsto" => "↦",
        "sum" => "∑", "prod" => "∏", "int" => "∫", "partial" => "∂", "nabla" => "∇",
        "in" => "∈", "notin" => "∉", "subset" => "⊂", "subseteq" => "⊆",
        "supset" => "⊃", "supseteq" => "⊇", "cup" => "∪", "cap" => "∩",
        "emptyset" | "varnothing" => "∅", "forall" => "∀", "exists" => "∃",
        "neg" | "lnot" => "¬", "land" => "∧", "lor" => "∨",
        "dots" | "ldots" | "cdots" => "…", "ell" => "ℓ", "Re" => "ℜ", "Im" => "ℑ",
        "quad" | "qquad" => " ",
        "left" | "right" | "big" | "Big" | "bigg" | "Bigg"
        | "bigl" | "bigr" | "Bigl" | "Bigr" | "displaystyle" => "",
        _ => return None,
    })
}

fn take_tex_group(s: &str) -> (&str, &str) {
    let trimmed = s.trim_start();
    if let Some(after) = trimmed.strip_prefix('{') {
        let mut depth = 1usize;
        let mut i = 0usize;
        let mut escaped = false;
        for (idx, ch) in after.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if depth == 0 {
                    return (&after[..idx], &after[idx + 1..]);
                }
            }
            i = idx + ch.len_utf8();
        }
        let _ = i;
        return (after, "");
    }
    if let Some(ch) = trimmed.chars().next() {
        if ch == '\\' {
            let cmd_len = trimmed[1..]
                .bytes()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            if cmd_len > 0 {
                return (&trimmed[..1 + cmd_len], &trimmed[1 + cmd_len..]);
            }
        }
        return (&trimmed[..ch.len_utf8()], &trimmed[ch.len_utf8()..]);
    }
    ("", "")
}

fn render_tex_plain(src: &str) -> String {
    render_tex_plain_depth(truncate_utf8(src, MAX_TEX_INPUT_BYTES), 0)
}

fn render_tex_plain_fallback(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for ch in src.chars() {
        if ch != '{' && ch != '}' {
            out.push(ch);
        }
    }
    out
}

fn render_tex_plain_depth(src: &str, depth: usize) -> String {
    if depth >= MAX_TEX_DEPTH {
        return render_tex_plain_fallback(src);
    }
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while !rest.is_empty() {
        let b = rest.as_bytes();
        if b[0] == b'\\' {
            if let Some(next_ch) = rest[1..].chars().next() {
                if !next_ch.is_ascii_alphabetic() {
                    match next_ch {
                        '{' | '}' | '%' | '$' | '_' | '&' | '#' => out.push(next_ch),
                        '\\' | ',' | ';' | ':' | '!' | ' ' => out.push(' '),
                        _ => out.push(next_ch),
                    }
                    rest = &rest[1 + next_ch.len_utf8()..];
                    continue;
                }
            }
            let cmd_len = rest[1..]
                .bytes()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            let cmd = &rest[1..1 + cmd_len];
            rest = &rest[1 + cmd_len..];
            match cmd {
                "frac" | "dfrac" | "tfrac" => {
                    let (num, r1) = take_tex_group(rest);
                    let (den, r2) = take_tex_group(r1);
                    rest = r2;
                    let n = render_tex_plain_depth(num, depth + 1);
                    let d = render_tex_plain_depth(den, depth + 1);
                    out.push_str(&n);
                    out.push('/');
                    out.push_str(&d);
                }
                "sqrt" => {
                    if rest.trim_start().starts_with('[') {
                        if let Some(end) = rest.find(']') {
                            rest = &rest[end + 1..];
                        }
                    }
                    let (arg, r1) = take_tex_group(rest);
                    rest = r1;
                    let inner = render_tex_plain_depth(arg, depth + 1);
                    out.push('√');
                    if inner.chars().count() > 1 {
                        out.push('(');
                        out.push_str(&inner);
                        out.push(')');
                    } else {
                        out.push_str(&inner);
                    }
                }
                "text" | "mathrm" | "mathbf" | "mathit" | "mathcal" | "mathbb" | "mathsf"
                | "mathtt" | "operatorname" | "hat" | "bar" | "vec" | "tilde" | "dot"
                | "overline" | "underline" => {
                    let (arg, r1) = take_tex_group(rest);
                    rest = r1;
                    out.push_str(&render_tex_plain_depth(arg, depth + 1));
                }
                _ => {
                    if let Some(sym) = tex_symbol(cmd) {
                        out.push_str(sym);
                    } else {
                        out.push_str(cmd);
                    }
                }
            }
            continue;
        }
        if b[0] == b'^' || b[0] == b'_' {
            let is_sup = b[0] == b'^';
            let (arg, r1) = take_tex_group(&rest[1..]);
            rest = r1;
            let inner = render_tex_plain_depth(arg, depth + 1);
            for ch in inner.chars() {
                if let Some(mapped) = if is_sup { tex_superscript(ch) } else { tex_subscript(ch) } {
                    out.push(mapped);
                } else {
                    out.push(ch);
                }
            }
            continue;
        }
        if b[0] == b'{' || b[0] == b'}' {
            rest = &rest[1..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn unescape_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&n) = chars.peek() {
                if matches!(
                    n,
                    '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.' | '!' | '|' | '~' | '$'
                ) {
                    out.push(n);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

fn sentence(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    for (i, &c) in chars.iter().enumerate() {
        let is_cjk_end = matches!(c, '。' | '！' | '？' | '!' | '?');
        let is_period_end = c == '.'
            && i > 2
            && (i + 1 == chars.len() || chars[i + 1] == ' ');
        if is_cjk_end || is_period_end {
            end = i + 1;
            break;
        }
    }
    let limit = 60usize;
    if end > limit {
        let truncated: String = chars[..limit].iter().collect();
        format!("{}…", truncated.trim_end())
    } else {
        chars[..end].iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_folder_resolves_index_links_at_any_depth() {
        let f = |href: &str| link_folder(href).map(|l| (l.parts.join("/"), l.explicit));
        assert_eq!(f("sub/"), Some(("sub".into(), true)));
        assert_eq!(f("a/b/_目录.md"), Some(("a/b".into(), true)));
        assert_eq!(f("<a/My Part/SUMMARY.md>"), Some(("a/My Part".into(), true)));
        assert_eq!(f("a/My%20Part/_%E7%9B%AE%E5%BD%95.md#top"), Some(("a/My Part".into(), true)));
        assert_eq!(f("./a/b"), Some(("a/b".into(), false)));
        assert_eq!(link_folder("a/b/_目录.md").unwrap().name(), "b");
        for none in ["a/b.md", "a/pic.png", "_目录.md", "../x/", "a/../b/", "/abs/", "https://x.org/a/", "#h", ""] {
            assert_eq!(f(none), None, "{none}");
        }
        // Any depth of explicit index link is a folder entry; a bare child asks the disk.
        assert!(folder_entry("a/b/_目录.md", |_| false));
        assert!(folder_entry("sub/SUMMARY.md", |_| false));
        assert!(!folder_entry("a/b.md", |_| true));
        assert!(folder_entry("sub", |n| n == "sub"));
        for site in ["https://x.org/a/", "https://x.org/SUMMARY.md", "#h", ""] {
            assert!(!folder_entry(site, |_| true), "{site}");
        }
        // A backslash separates folders on Windows only.
        assert_eq!(folder_entry(r"a%5C", |_| false), cfg!(windows));
        assert_eq!(folder_entry(r"a%5CSUMMARY.md", |_| false), cfg!(windows));
        assert_eq!(f(r"a%5Cb%5C"), cfg!(windows).then(|| ("a/b".into(), true)));
    }

    #[test]
    fn the_address_of_an_entry_is_decoded_once() {
        let address_of = |written: &str| {
            let entry = scan_index(&format!("- [x]({written})\n")).entries.pop()?;
            assert_eq!((entry.href.as_str(), &entry.address.target), (written, &LinkTarget::written(written)));
            Some(entry.address.target.address)
        };
        for (written, address) in [
            ("a&amp;b.md", "a&b.md"),
            ("a&amp;amp;b.md", "a&amp;b.md"),
            (r"a\&amp;b.md", "a&amp;b.md"),
            ("<a b.md> \"t\"", "a b.md"),
            ("a%20b.md#top 'x'", "a%20b.md#top"),
            ("https://x.org/?a=1&amp;b=2", "https://x.org/?a=1&b=2"),
            ("< a.pdf>", " a.pdf"),
        ] {
            assert_eq!(address_of(written).as_deref(), Some(address), "{written}");
        }
        // Markdown takes this for text, so it is no entry.
        assert_eq!(address_of("My notes.md"), None);
        assert!(is_local_href("<a b.md>"));
        assert!(is_local_href("a&amp;b.md"));
        assert!(!is_local_href("https&#58;//x.org"));
    }

    #[test]
    fn a_new_address_in_angle_brackets_reads_as_the_file_it_was_written_for() {
        for name in ["a&amp;b.md", "100%.md", "a%20b.md", "a#b.md", "a <b> (1).md", "a b.md"] {
            let href = href_for(name, false);
            for text in ["- [A](<Old name.md> \"tip\")\n", "- [A](old.md)\n"] {
                let edited = relink_entry(text, 0, &href).unwrap().text;
                assert_eq!(scan_index(&edited).entries[0].name.as_deref(), Some(name), "{edited}");
            }
        }
        let angled = "- [A](<Old name.md>)\n";
        assert_eq!(relink_entry(angled, 0, &href_for("a&amp;b.md", false)).unwrap().text, "- [A](<a%26amp;b.md>)\n");
    }

    fn sample_index() -> String {
        [
            "---",
            "title: 课程笔记",
            "- [Not](an-entry.md)",
            "---",
            "# 课程笔记",
            "",
            "Intro text with a [link](Elsewhere.md).",
            "",
            "<!-- - [Commented](Out.md) -->",
            "",
            "- [第一章](第一章.md)",
            "  - [1.1 概念](1.1%20概念.md)",
            "    - [细节](细节.md)",
            "  - [1.2 练习](练习.md)",
            "- [第二章](第二章.md)",
            "",
            "```",
            "- [Code](code.md)",
            "```",
            "",
            "## 附录",
            "",
            "* [附录 A](A.md)",
            "* [附录 B](B.md)",
            "",
        ]
        .join("\n")
    }

    fn applied(text: &str, result: &IndexEdit) -> String {
        let c = &result.change;
        format!("{}{}{}", &text[..c.from], c.insert, &text[c.to..])
    }

    fn line_title(result: &IndexEdit) -> String {
        let line = result.line.unwrap();
        scan_index(&result.text)
            .entries
            .into_iter()
            .find(|e| e.line == line)
            .unwrap()
            .title
    }

    fn at(text: &str, title: &str) -> usize {
        scan_index(text)
            .entries
            .into_iter()
            .find(|e| e.title == title)
            .unwrap()
            .index
    }

    fn nesting(text: &str) -> Vec<(String, usize)> {
        scan_index(text)
            .entries
            .into_iter()
            .map(|e| (e.title, e.depth))
            .collect()
    }

    #[test]
    fn only_list_items_starting_with_a_link_outside_frontmatter_comments_and_code_are_entries() {
        let index = sample_index();
        let scan = scan_index(&index);
        let got: Vec<(&str, usize, Option<&str>)> = scan
            .entries
            .iter()
            .map(|e| (e.title.as_str(), e.depth, e.name.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("第一章", 0, Some("第一章.md")),
                ("1.1 概念", 1, Some("1.1 概念.md")),
                ("细节", 2, Some("细节.md")),
                ("1.2 练习", 1, Some("练习.md")),
                ("第二章", 0, Some("第二章.md")),
                ("附录 A", 0, Some("A.md")),
                ("附录 B", 0, Some("B.md")),
            ]
        );
        assert_eq!(scan.runs.len(), 2);
        assert_eq!(scan.runs[0].roots, vec![0, 4]);
    }

    #[test]
    fn move_takes_sublist_with_it_and_changes_nothing_else() {
        let index = sample_index();
        let result = move_entry(&index, at(&index, "第一章"), at(&index, "第二章"), Place::After).unwrap();
        assert_eq!(applied(&index, &result), result.text);
        assert_eq!(
            result.text,
            index.replace(
                "- [第一章](第一章.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节](细节.md)\n  - [1.2 练习](练习.md)\n- [第二章](第二章.md)\n",
                "- [第二章](第二章.md)\n- [第一章](第一章.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节](细节.md)\n  - [1.2 练习](练习.md)\n",
            )
        );
        assert_eq!(line_title(&result), "第一章");
        assert!(move_entry(&index, at(&index, "第一章"), at(&index, "细节"), Place::Into).is_none());
    }

    #[test]
    fn indent_and_outdent_nest_under_previous_and_come_back() {
        let index = sample_index();
        let indented = indent_entry(&index, at(&index, "第二章")).unwrap();
        assert!(indented.text.contains("\n  - [1.2 练习](练习.md)\n  - [第二章]"));
        let back = outdent_entry(&indented.text, at(&indented.text, "第二章")).unwrap();
        assert_eq!(back.text, index);
        assert!(indent_entry(&index, at(&index, "第一章")).is_none());
        assert!(outdent_entry(&index, at(&index, "第一章")).is_none());
    }

    #[test]
    fn first_sub_item_is_indented_as_index_nests_spaces_or_tabs() {
        let index = sample_index();
        let spaces = indent_entry(&index, at(&index, "附录 B")).unwrap();
        assert!(spaces.text.contains("* [附录 A](A.md)\n  * [附录 B]"));
        let tabbed = "- [A](A.md)\n\t- [A1](A1.md)\n- [B](B.md)\n- [C](C.md)\n";
        let result = indent_entry(tabbed, at(tabbed, "C")).unwrap();
        assert_eq!(result.text, "- [A](A.md)\n\t- [A1](A1.md)\n- [B](B.md)\n  - [C](C.md)\n");
        let four = "- [A](A.md)\n    - [A1](A1.md)\n- [B](B.md)\n- [C](C.md)\n";
        assert_eq!(
            indent_entry(four, at(four, "C")).unwrap().text,
            "- [A](A.md)\n    - [A1](A1.md)\n- [B](B.md)\n  - [C](C.md)\n"
        );
        let tab_parent = "- [A](A.md)\n\t- [B](B.md)\n\t- [C](C.md)\n";
        assert_eq!(
            indent_entry(tab_parent, at(tab_parent, "C")).unwrap().text,
            "- [A](A.md)\n\t- [B](B.md)\n\t  - [C](C.md)\n"
        );
        let tab_marker_parent = "- [A](A.md)\n\t-\t[B](B.md)\n\t- [C](C.md)\n";
        assert_eq!(
            indent_entry(tab_marker_parent, at(tab_marker_parent, "C")).unwrap().text,
            "- [A](A.md)\n\t-\t[B](B.md)\n\t\t- [C](C.md)\n"
        );
    }

    #[test]
    fn alt_arrows_swap_with_same_level_neighbour_only() {
        let index = sample_index();
        let up = shift_entry(&index, at(&index, "1.2 练习"), -1).unwrap();
        assert!(up.text.contains("- [第一章](第一章.md)\n  - [1.2 练习](练习.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节]"));
        assert!(shift_entry(&index, at(&index, "1.1 概念"), -1).is_none());
        assert!(shift_entry(&index, at(&index, "第二章"), 1).is_none());
    }

    #[test]
    fn crlf_line_endings_and_bom_stay_byte_for_byte() {
        let index = sample_index();
        let crlf = format!("\u{feff}{}", index.replace('\n', "\r\n"));
        let result = move_entry(&crlf, at(&crlf, "附录 B"), at(&crlf, "附录 A"), Place::Before).unwrap();
        assert!(!result.text.starts_with("\u{feff}# "));
        assert!(result.text.starts_with("\u{feff}---\r\n"));
        assert_eq!(
            result.text,
            crlf.replace("* [附录 A](A.md)\r\n* [附录 B](B.md)\r\n", "* [附录 B](B.md)\r\n* [附录 A](A.md)\r\n")
        );
        assert_eq!(applied(&crlf, &result), result.text);
        let back = move_entry(&result.text, at(&result.text, "附录 B"), at(&result.text, "附录 A"), Place::After).unwrap();
        assert_eq!(back.text, crlf);
        let mixed = "- [A](A.md)\r\n- [B](B.md)\n- [C](C.md)\r\n";
        let swapped = shift_entry(mixed, at(mixed, "A"), 1).unwrap();
        assert_eq!(swapped.text, "- [B](B.md)\n- [A](A.md)\r\n- [C](C.md)\r\n");
    }

    #[test]
    fn last_line_without_eol_stays_without_one() {
        let text = "- [A](A.md)\n- [B](B.md)";
        let result = shift_entry(text, at(text, "B"), -1).unwrap();
        assert_eq!(result.text, "- [B](B.md)\n- [A](A.md)");
        assert_eq!(shift_entry(&result.text, 1, -1).unwrap().text, text);
    }

    #[test]
    fn numbered_lists_keep_numbers_and_moved_entry_takes_neighbours_kind() {
        let numbered = "1. [A](A.md)\n2. [B](B.md)\n3. [C](C.md)\n";
        assert_eq!(
            shift_entry(numbered, at(numbered, "C"), -1).unwrap().text,
            "1. [A](A.md)\n3. [C](C.md)\n2. [B](B.md)\n"
        );
        let added = insert_entry(numbered, "D", "D.md", None, Place::After).unwrap();
        assert_eq!(added.text, format!("{numbered}4. [D](D.md)\n"));
        let mixed = "- [A](A.md)\n\n1. [X](X.md)\n";
        let into = move_entry(mixed, at(mixed, "X"), at(mixed, "A"), Place::After).unwrap();
        assert_eq!(into.text, "- [A](A.md)\n- [X](X.md)\n\n");
        let star = "* [A](A.md)\n\n- [X](X.md)\n";
        assert_eq!(
            move_entry(star, at(star, "X"), at(star, "A"), Place::Before).unwrap().text,
            "* [X](X.md)\n* [A](A.md)\n\n"
        );
    }

    #[test]
    fn insert_child_sibling_at_end_or_into_text_without_list() {
        let index = sample_index();
        let child = insert_entry(&index, "细节 [2]", "细节%202.md", Some(at(&index, "细节")), Place::Into).unwrap();
        assert!(child.text.contains("\n    - [细节](细节.md)\n      - [细节 \\[2\\]](细节%202.md)\n"));
        assert_eq!(line_title(&child), "细节 [2]");
        let end = insert_entry(&index, "附录 C", "C.md", None, Place::After).unwrap();
        assert!(end.text.ends_with("* [附录 B](B.md)\n* [附录 C](C.md)\n"));
        assert_eq!(
            insert_entry("# Title\n\nIntro", "A", "A.md", None, Place::After).unwrap().text,
            "# Title\n\nIntro\n\n- [A](A.md)\n"
        );
        assert_eq!(
            insert_entry("# Title\n", "A", "A.md", None, Place::After).unwrap().text,
            "# Title\n\n- [A](A.md)\n"
        );
        assert_eq!(
            insert_entry("", "A", "A.md", None, Place::After).unwrap().text,
            "- [A](A.md)\n"
        );
    }

    #[test]
    fn remove_takes_one_line_and_promotes_children() {
        let index = sample_index();
        let result = remove_entry(&index, at(&index, "第一章")).unwrap();
        assert!(result.text.contains("\n- [1.1 概念](1.1%20概念.md)\n  - [细节](细节.md)\n- [1.2 练习](练习.md)\n- [第二章]"));
        let tabs = "- [A](A.md)\n\t- [A1](A1.md)\n\t\t- [A2](A2.md)\n";
        assert_eq!(remove_entry(tabs, 0).unwrap().text, "- [A1](A1.md)\n\t- [A2](A2.md)\n");
        let leaf = remove_entry(&index, at(&index, "附录 B")).unwrap();
        assert_eq!(leaf.text, index.replace("* [附录 B](B.md)\n", ""));
    }

    #[test]
    fn retitle_changes_link_text_only_and_relink_changes_target_only() {
        let index = sample_index();
        let titled = retitle_entry(&index, at(&index, "第二章"), "第二章 ] 新").unwrap();
        assert_eq!(titled.text, index.replace("- [第二章](第二章.md)", "- [第二章 \\] 新](第二章.md)"));
        assert_eq!(titled.change.insert, " \\] 新");
        assert!(retitle_entry(&index, at(&index, "第二章"), "第二章").is_none());
        assert!(retitle_entry(&index, at(&index, "第二章"), "  ").is_none());
        assert_eq!(retitle_entry("- [A](a.md)\n", 0, " B \r\n\tC  D ").unwrap().text, "- [B C D](a.md)\n");
        let angled = "- [A](<Old name.md> \"tip\") and more\n";
        assert_eq!(relink_entry(angled, 0, "New%20name.md").unwrap().text, "- [A](<New name.md> \"tip\") and more\n");
        assert_eq!(relink_entry(&index, at(&index, "附录 A"), "A2.md").unwrap().text, index.replace("(A.md)", "(A2.md)"));
        // An escaped `>` ends no address, and the blanks around one stay.
        let escaped = "- [A]( <a\\>b.md>  \"tip\" ) and more\n";
        assert_eq!(relink_entry(escaped, 0, "New.md").unwrap().text, "- [A]( <New.md>  \"tip\" ) and more\n");
    }

    #[test]
    fn writable_title_and_folder_match_three_states() {
        assert_eq!(writable_title("  A \r\n\t B  "), Some("A B".to_string()));
        assert_eq!(writable_title(" \t\r\n "), None);
        assert_eq!(writable_title(" A "), Some("A".to_string()));

        let single = FolderNames::new(["A.md", "b.md"]);
        assert_eq!(single.resolve("A.md"), FolderMatch::One(0));
        assert_eq!(single.resolve("a.md"), FolderMatch::One(0));
        assert_eq!(single.resolve("c.md"), FolderMatch::None);

        let both = FolderNames::new(["A.md", "a.md"]);
        assert_eq!(both.resolve("A.md"), FolderMatch::One(0));
        assert_eq!(both.resolve("a.md"), FolderMatch::One(1));
        assert_eq!(both.resolve("A.MD"), FolderMatch::Ambiguous);
        assert_eq!(both.find("A.MD"), None);

        let cr = "- [A](a.md)\r- [B](b.md)\r";
        assert_eq!(crate::properties::line_byte_range(cr, 0).map(|r| &cr[r]), Some("- [A](a.md)"));
        assert_eq!(crate::properties::line_byte_range(cr, 1).map(|r| &cr[r]), Some("- [B](b.md)"));
        assert_eq!(crate::properties::line_byte_range(cr, 2).map(|r| &cr[r]), Some(""));
        assert_eq!(crate::properties::line_byte_range(cr, 3), None);
        let bom_cr = "\u{feff}- [A](a.md)\r- [B](b.md)";
        assert_eq!(crate::properties::line_byte_range(bom_cr, 0).map(|r| &bom_cr[r]), Some("- [A](a.md)"));
        assert_eq!(crate::properties::line_byte_range(bom_cr, 1).map(|r| &bom_cr[r]), Some("- [B](b.md)"));
    }

    #[test]
    fn same_entry_follows_sections_by_heading_and_refuses_ambiguity() {
        let sec_a = "## 甲\n- [X](https://x) 甲的说明\n\n";
        let sec_b = "## 乙\n- [X](https://x) 乙的说明\n\n";
        let before = scan_index(&format!("{sec_a}{sec_b}"));
        let swapped = scan_index(&format!("{sec_b}{sec_a}"));
        assert_eq!(same_entry(&before, 0, &swapped), Some(1));
        assert_eq!(same_entry(&before, 1, &swapped), Some(0));

        // Same headings above equal entries cannot be told apart.
        let same_h_a = "## 节\n- [X](https://x) 甲\n\n";
        let same_h_b = "## 节\n- [X](https://x) 乙\n\n";
        let sh_before = scan_index(&format!("{same_h_a}{same_h_b}"));
        let sh_swapped = scan_index(&format!("{same_h_b}{same_h_a}"));
        assert_eq!(same_entry(&sh_before, 0, &sh_swapped), None);

        // No headings above equal entries cannot be told apart.
        let no_h_a = "- [X](https://x) 甲\n\n";
        let no_h_b = "- [X](https://x) 乙\n\n";
        let nh_before = scan_index(&format!("{no_h_a}{no_h_b}"));
        let nh_swapped = scan_index(&format!("{no_h_b}{no_h_a}"));
        assert_eq!(same_entry(&nh_before, 0, &nh_swapped), None);

        // Nested headings distinguish sections sharing the same inner heading.
        let nested_a = "# 一\n## 节\n- [X](https://x)\n\n";
        let nested_b = "# 二\n## 节\n- [X](https://x)\n\n";
        let n_before = scan_index(&format!("{nested_a}{nested_b}"));
        let n_swapped = scan_index(&format!("{nested_b}{nested_a}"));
        assert_eq!(same_entry(&n_before, 0, &n_swapped), Some(1));
        assert_eq!(same_entry(&n_before, 1, &n_swapped), Some(0));

        // Renaming the heading above makes the match uncertain.
        let renamed_h = scan_index(&format!("## 丙\n- [X](https://x) 甲的说明\n\n{sec_b}"));
        assert_eq!(same_entry(&before, 0, &renamed_h), None);
    }

    #[test]
    fn same_entry_after_rename_follows_renamed_entry_and_rejects_vanished() {
        let before = scan_index("- [Alpha](Alpha.md)\n- [Other](Other.md)\n");
        let moved = scan_index("- [Beta](Beta.md)\n- [Other](Other.md)\n");
        assert_eq!(
            same_entry_after_rename(&before, 0, &moved, "Alpha.md", "Beta.md", Some("Beta")),
            Some(0)
        );
        // Shifted lines above still follow the renamed entry.
        let shifted = scan_index("- [Top](Top.md)\n- [Beta](Beta.md)\n- [Other](Other.md)\n");
        assert_eq!(
            same_entry_after_rename(&before, 0, &shifted, "Alpha.md", "Beta.md", Some("Beta")),
            Some(1)
        );
        // Same-file retitled (e.g. note without heading or folder).
        let retitled_before = scan_index("- [Old](New.md)\n");
        let retitled_now = scan_index("- [New](New.md)\n");
        assert_eq!(
            same_entry_after_rename(&retitled_before, 0, &retitled_now, "New.md", "New.md", Some("New")),
            Some(0)
        );
        // Vanished entry returns None.
        let gone = scan_index("- [Other](Other.md)\n");
        assert_eq!(
            same_entry_after_rename(&before, 0, &gone, "Alpha.md", "Beta.md", Some("Beta")),
            None
        );
    }

    #[test]
    fn one_change_from_first_to_last_differing_character() {
        assert_eq!(
            difference("abcXdef", "abcYYdef"),
            Some(TextChange { from: 3, to: 4, insert: "YY".to_string() })
        );
        assert!(difference("same", "same").is_none());
    }

    #[test]
    fn excerpt_is_notes_first_sentence_in_plain_text() {
        assert_eq!(
            note_excerpt(
                "---\nonenote_id: 1\n---\n# 第一章\n\n![图](a.png)\n\n本章介绍**基本概念**和[术语](t.md)。后面还有。\n",
                "第一章"
            ),
            "本章介绍基本概念和术语。"
        );
        assert_eq!(note_excerpt("# Only a heading\n", "Other"), "Only a heading");
        assert_eq!(note_excerpt("# Same\n", "Same"), "");
        assert_eq!(note_excerpt("```\ncode\n```\n> Quoted `text` here. And more.\n", ""), "Quoted text here.");
        let long = note_excerpt(&"x".repeat(100), "");
        assert_eq!(long.chars().count(), 61);
        assert!(long.ends_with('…'));
        assert_eq!(note_excerpt("<!--\nhidden\n-->\n- [ ] task item", ""), "task item");
        assert_eq!(note_excerpt("求集合 $\\{1-1/n\\}$ 的上确界。", ""), "求集合 {1-1/n} 的上确界。");
    }

    #[test]
    fn excerpt_strips_raw_markdown_and_renders_inline_math_plainly() {
        assert_eq!(
            note_excerpt("# Section 1.1\n\n**Bold** and $x^2$ math excerpt! Extra.", "Section 1.1"),
            "Bold and x² math excerpt!"
        );
        assert_eq!(
            note_excerpt("计算 $x^{n+1} + a_i$ 与 $\\alpha + \\beta \\le \\frac{1}{2}$。", ""),
            "计算 xⁿ⁺¹ + aᵢ 与 α + β ≤ 1/2。"
        );
        assert_eq!(
            note_excerpt("***重点***与 _斜体_ 以及 `snake_case_name` [^1]。", ""),
            "重点与 斜体 以及 snake_case_name 。"
        );
        assert_eq!(
            note_excerpt("<span>A &amp; B</span> and [ref link][1]!", ""),
            "A & B and ref link!"
        );
        assert_eq!(plain_excerpt_text(" (**draft** $y^3$)"), "(draft y³)");
        assert_eq!(note_excerpt("Compare $x<y>z$.", ""), "Compare x<y>z.");
        assert_eq!(
            note_excerpt("Use `Vec<T>` and $a*b + c*d$.", ""),
            "Use Vec<T> and a*b + c*d."
        );
        assert_eq!(
            plain_excerpt_text("**bold $x<y>z$** and <span>A &amp; B</span>"),
            "bold x<y>z and A & B"
        );
        assert_eq!(
            note_excerpt("Price is \\$5 and \\$10.", ""),
            "Price is $5 and $10."
        );
    }

    #[test]
    fn sub_pages_stay_under_entry_whose_marker_gets_wider() {
        let text = "1. [B](b.md)\n- [A](a.md)\n  - [A1](a1.md)\n";
        assert_eq!(
            nesting(&indent_entry(text, 1).unwrap().text),
            vec![("B".into(), 0), ("A".into(), 1), ("A1".into(), 2)]
        );
        let after = move_entry(text, 1, 0, Place::After).unwrap();
        assert_eq!(
            nesting(&after.text),
            vec![("B".into(), 0), ("A".into(), 0), ("A1".into(), 1)]
        );
        assert_eq!(after.text, "1. [B](b.md)\n2. [A](a.md)\n   - [A1](a1.md)\n");
    }

    #[test]
    fn tab_stepping_past_removed_width_keeps_rest_as_spaces() {
        let text = "- [P](p.md)\n  - [C](c.md)\n\t- [G](g.md)\n";
        assert_eq!(nesting(&remove_entry(text, 0).unwrap().text), vec![("C".into(), 0), ("G".into(), 1)]);
        assert_eq!(
            nesting(&outdent_entry(text, 1).unwrap().text),
            vec![("P".into(), 0), ("C".into(), 0), ("G".into(), 1)]
        );
    }

    #[test]
    fn first_sub_item_in_tab_nested_index_reaches_entry_text() {
        let text = "- [A](a.md)\n\t- [A1](a1.md)\n100. [X](x.md)\n";
        let result = insert_entry(text, "Y", "y.md", Some(2), Place::Into).unwrap();
        assert_eq!(nesting(&result.text).last().unwrap(), &("Y".into(), 1));
    }

    #[test]
    fn link_destinations_in_angle_brackets_with_parens_or_title() {
        let text = [
            "- [Lecture](<Lecture (1).md>)",
            "- [Notes](notes.md \"see (v2)\")",
            "- [Paren](a(b).md)",
            "",
        ]
        .join("\n");
        let got: Vec<(String, Option<String>)> = scan_index(&text)
            .entries
            .into_iter()
            .map(|e| (e.href, e.name))
            .collect();
        assert_eq!(
            got,
            vec![
                ("<Lecture (1).md>".into(), Some("Lecture (1).md".into())),
                ("notes.md \"see (v2)\"".into(), Some("notes.md".into())),
                ("a(b).md".into(), Some("a(b).md".into())),
            ]
        );
        assert_eq!(scan_index("- [A](a.md) (draft)\n").entries[0].rest, " (draft)");
        assert_eq!(
            relink_entry(&text, 0, "Other.md").unwrap().text.lines().next().unwrap(),
            "- [Lecture](<Other.md>)"
        );
        assert_eq!(
            relink_entry(&text, 1, "Other.md").unwrap().text.lines().nth(1).unwrap(),
            "- [Notes](Other.md \"see (v2)\")"
        );
    }

    #[test]
    fn deeply_nested_tex_and_huge_annotations_are_bounded() {
        let deep_sqrt = format!("{}x{}", "\\sqrt{".repeat(5000), "}".repeat(5000));
        let rendered_sqrt = render_tex_plain(&deep_sqrt);
        assert!(rendered_sqrt.starts_with('√'));
        assert!(rendered_sqrt.len() <= MAX_TEX_INPUT_BYTES * 4);

        let deep_frac = format!("{}1{}", "\\frac{1}{".repeat(5000), "}".repeat(5000));
        let rendered_frac = render_tex_plain(&deep_frac);
        assert!(rendered_frac.contains('/'));

        let deep_sup = format!("a{}2{}", "^{".repeat(5000), "}".repeat(5000));
        let rendered_sup = render_tex_plain(&deep_sup);
        assert!(rendered_sup.starts_with('a'));

        let nested_in_math = format!("${}x{}$", "\\sqrt{".repeat(120), "}".repeat(120));
        let ex_nested = plain_excerpt_text(&nested_in_math);
        assert!(ex_nested.starts_with('√'));

        let huge_ann = format!("${deep_sqrt}$ {}", "word ".repeat(40_000));
        let ex_huge = plain_excerpt_text(&huge_ann);
        assert!(!ex_huge.is_empty());
        assert!(ex_huge.len() <= MAX_EXCERPT_INPUT_BYTES);
    }

    #[test]
    fn insert_entry_in_run_preserves_bom_eol_and_targets_exact_run() {
        // 0-run empty note
        let empty = insert_entry_in_run("", "First", "First.md", 0).unwrap();
        assert_eq!(empty.text, "- [First](First.md)\n");

        // 0-run note with BOM + CRLF + prose
        let zero = "\u{feff}# Home\r\n\r\nIntro prose.\r\n";
        let zero_ed = insert_entry_in_run(zero, "Alpha", "Alpha.md", 0).unwrap();
        assert_eq!(
            zero_ed.text,
            "\u{feff}# Home\r\n\r\nIntro prose.\r\n\r\n- [Alpha](Alpha.md)\r\n"
        );
        assert!(insert_entry_in_run(zero, "Alpha", "Alpha.md", 1).is_none());

        // 1-run note with trailing prose, BOM, and CRLF
        let one = "\u{feff}# Guide\r\n\r\n- [A](A.md)\r\n  - [A1](A1.md)\r\n\r\n## Notes\r\n\r\nTail.\r\n";
        let one_ed = insert_entry_in_run(one, "B", "B.md", 0).unwrap();
        assert_eq!(
            one_ed.text,
            "\u{feff}# Guide\r\n\r\n- [A](A.md)\r\n  - [A1](A1.md)\r\n- [B](B.md)\r\n\r\n## Notes\r\n\r\nTail.\r\n"
        );
        assert_eq!(one_ed.line, Some(4));

        // 2-run note with BOM and mixed CRLF/LF
        let two = "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n\n## End\r\n";
        let r0 = insert_entry_in_run(two, "OneB", "oneb.md", 0).unwrap();
        assert_eq!(
            r0.text,
            "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n- [OneB](oneb.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n\n## End\r\n"
        );
        let r1 = insert_entry_in_run(two, "TwoB", "twob.md", 1).unwrap();
        assert_eq!(
            r1.text,
            "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n* [TwoB](twob.md)\r\n\n## End\r\n"
        );
        // Pure LF 2-run note stays pure LF byte-for-byte
        let two_lf = "# Summary\n\n## Part 1\n\n- [One](one.md)\n\n## Part 2\n\n- [Two](two.md)\n";
        let r0_lf = insert_entry_in_run(two_lf, "OneB", "oneb.md", 0).unwrap();
        assert_eq!(
            r0_lf.text,
            "# Summary\n\n## Part 1\n\n- [One](one.md)\n- [OneB](oneb.md)\n\n## Part 2\n\n- [Two](two.md)\n"
        );
        // Out-of-bounds run index returns None instead of appending to last run
        assert!(insert_entry_in_run(two, "Nope", "nope.md", 2).is_none());
    }

    #[test]
    fn comment_open_in_label_roundtrips_and_does_not_swallow_following_entries() {
        for raw in ["Notes <!--", r"Notes <\!--", r"Notes \<!--", "a <!--- b", r"a \! b"] {
            let escaped = escape_label(raw);
            assert!(!escaped.contains("<!--"), "{raw} -> {escaped}");
            assert_eq!(unescape_label(&escaped), raw);
        }
        assert_eq!(unescape_label(r"a \! b"), r"a \! b");
        assert_eq!(escape_label("Notes <!--"), r"Notes <\!--");

        let index = [
            "# Notes `<!--`",
            "",
            "Prose with `<!--` inline code and \\<!-- escaped.",
            "",
            "- [Escaped <\\!--](escaped/_目录.md)",
            "- [Literal <!--](literal/_目录.md)",
            "<!-- - [Commented](Out.md) -->",
            "<!--",
            "- [Hidden](Hidden.md)",
            "-->",
            "- [After](After.md)",
            "",
        ]
        .join("\n");
        let scan = scan_index(&index);
        let got: Vec<(&str, Option<&str>)> = scan
            .entries
            .iter()
            .map(|e| (e.title.as_str(), e.href.as_str().into()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Escaped <!--", Some("escaped/_目录.md")),
                ("Literal <!--", Some("literal/_目录.md")),
                ("After", Some("After.md")),
            ]
        );
    }

    #[test]
    fn contents_and_excerpt_leave_front_matter_out_and_rules_in() {
        for (note, _, inner) in crate::properties::front_samples() {
            let scan = scan_index(&note);
            assert_eq!(scan.entries.iter().any(|e| e.title == "In"), inner, "{note:?}");
            assert_eq!(comment_blocks(&scan).len(), usize::from(inner), "{note:?}");
            assert_eq!(note_excerpt(&note, "").contains("Front"), inner, "{note:?}");
        }
    }

    #[test]
    fn entry_map_tracks_duplicate_remove_move_and_insert_in_reverse() {
        let dup = "- [X](https://x)\n- [X](https://x)\n  - [C](c.md)\n";
        let removed = remove_entry(dup, 0).unwrap();
        assert_eq!(removed.text, "- [X](https://x)\n  - [C](c.md)\n");
        assert_eq!(removed.entry_map.forward, vec![None, Some(0), Some(1)]);
        assert_eq!(removed.entry_map.after_len, 2);
        let inv = removed.entry_map.invert();
        // Editing remaining X (index 0) after deleting the first X maps back to index 1 (the one with child C).
        assert_eq!(inv.map(0), Some(1));
        assert_eq!(inv.map(1), Some(2));
        assert_eq!(inv.after_len, 3);

        let moved = move_entry("- [A](a.md)\n  - [B](b.md)\n- [C](c.md)\n", 0, 2, Place::After).unwrap();
        assert_eq!(moved.entry_map.forward, vec![Some(1), Some(2), Some(0)]);
        assert_eq!(moved.entry_map.invert().forward, vec![Some(2), Some(0), Some(1)]);

        let inserted = insert_entry("- [A](a.md)\n- [B](b.md)\n", "N", "n.md", Some(0), Place::After).unwrap();
        assert_eq!(inserted.entry_map.forward, vec![Some(0), Some(2)]);
        assert_eq!(inserted.entry_map.after_len, 3);
        let ins_inv = inserted.entry_map.invert();
        assert_eq!(ins_inv.forward, vec![Some(0), None, Some(1)]);
    }

    #[test]
    fn html_destination_scan_skips_quoted_attr_values_and_blockquote_prefixes() {
        let attr_tricky = "文字 <a title='示例 href=\"a.md\"' href=\"keep.md\">链接</a>";
        let dests = parse_page(attr_tricky, false, true).destinations;
        let found: Vec<&str> = dests.iter().map(|d| &attr_tricky[d.from..d.to]).collect();
        assert_eq!(found, vec!["keep.md"]);

        let quoted = "> <a title=\"x\"\n> href=\"a.md\">x</a>\n";
        let qdests = parse_page(quoted, false, true).destinations;
        let qfound: Vec<&str> = qdests.iter().map(|d| &quoted[d.from..d.to]).collect();
        assert_eq!(qfound, vec!["a.md"]);
    }
}
