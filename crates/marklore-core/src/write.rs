//! Writing a block of the tree as Markdown. Used only for blocks that were
//! edited or are new (ARCHITECTURE.md L2); untouched blocks keep their own bytes.

use crate::model::{Block, HtmlMark, Inline, LinkRef, ListItem, Marks};
use crate::read::parse_blocks;
use crate::refdefs::normalize_label;

/// Characters that would read as markup inside running text.
const SPECIAL: &[char] = &['\\', '*', '_', '`', '$', '[', ']', '<', '~'];

fn escape(text: &str, escaping: bool) -> String {
    if !escaping {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if SPECIAL.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// True when `rest` (starting with `&`) would be decoded by CommonMark as
/// an HTML named or numeric character reference on re-read.
fn starts_with_md_entity(rest: &str) -> bool {
    let Some(semi) = rest.as_bytes().iter().take(34).position(|&b| b == b';') else {
        return false;
    };
    let body = &rest[1..semi];
    let syntax_ok = if let Some(num) = body.strip_prefix('#') {
        if let Some(hex) = num.strip_prefix(['x', 'X']) {
            !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
        } else {
            !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
        }
    } else {
        !body.is_empty() && body.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    if !syntax_ok {
        return false;
    }
    let candidate = &rest[..=semi];
    let mut text = String::new();
    for event in pulldown_cmark::Parser::new(candidate) {
        if let pulldown_cmark::Event::Text(t) = event {
            text.push_str(&t);
        }
    }
    text != candidate
}

pub(crate) fn write_link_target(out: &mut String, dest: &str, title: &str) {
    if dest.is_empty() || dest.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '(' | ')')) {
        out.push('<');
        for (i, c) in dest.char_indices() {
            match c {
                '\n' | '\r' => out.push(' '),
                '<' | '>' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                '&' if starts_with_md_entity(&dest[i..]) => out.push_str("&amp;"),
                _ => out.push(c),
            }
        }
        out.push('>');
    } else {
        for (i, c) in dest.char_indices() {
            match c {
                '\\' => out.push_str("\\\\"),
                '&' if starts_with_md_entity(&dest[i..]) => out.push_str("&amp;"),
                _ => out.push(c),
            }
        }
    }
    if !title.is_empty() {
        out.push_str(" \"");
        for (i, c) in title.char_indices() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '&' if starts_with_md_entity(&title[i..]) => out.push_str("&amp;"),
                _ => out.push(c),
            }
        }
        out.push('"');
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WriteMark {
    Link { dest: String, title: String, ref_close: Option<String> },
    Strong,
    Em,
    Strike,
    Html(HtmlMark),
}

impl WriteMark {
    fn rank(&self) -> u8 {
        match self {
            WriteMark::Link { .. } => 0,
            WriteMark::Strong => 1,
            WriteMark::Em => 2,
            WriteMark::Strike => 3,
            WriteMark::Html(_) => 4,
        }
    }

    fn is_html(&self) -> bool {
        matches!(self, WriteMark::Html(_))
    }

    fn expels(&self) -> bool {
        matches!(self, WriteMark::Strong | WriteMark::Em | WriteMark::Strike)
    }

    fn open_str(&self) -> &str {
        match self {
            WriteMark::Link { .. } => "[",
            WriteMark::Strong => "**",
            WriteMark::Em => "*",
            WriteMark::Strike => "~~",
            WriteMark::Html(h) => &h.open,
        }
    }

    fn close_str(&self) -> String {
        match self {
            WriteMark::Link { dest, title, ref_close } => {
                if let Some(close) = ref_close {
                    return close.clone();
                }
                let mut out = String::from("](");
                write_link_target(&mut out, dest, title);
                out.push(')');
                out
            }
            WriteMark::Strong => "**".to_string(),
            WriteMark::Em => "*".to_string(),
            WriteMark::Strike => "~~".to_string(),
            WriteMark::Html(h) => h.close.clone(),
        }
    }
}

#[derive(Debug, Clone)]
enum LeafKind<'a> {
    Text { text: &'a str, src: bool },
    Code(&'a str),
    Math(&'a str, crate::model::MathDelim),
    Raw(&'a str),
    SoftBreak,
    HardBreak,
}

struct FlatLeaf<'a> {
    kind: LeafKind<'a>,
    marks: Vec<WriteMark>,
}

fn flatten_inlines<'a>(
    inlines: &'a [Inline],
    enclosing: &[WriteMark],
    out: &mut Vec<FlatLeaf<'a>>,
) {
    let push_fmt = |marks: Marks, base: &[WriteMark]| -> Vec<WriteMark> {
        let mut m = base.to_vec();
        if !marks.src {
            let mut fmt_pos = m
                .iter()
                .position(|x| x.is_html())
                .unwrap_or(m.len());
            for (has, kind) in [
                (marks.strong, WriteMark::Strong),
                (marks.em, WriteMark::Em),
                (marks.strike, WriteMark::Strike),
            ] {
                if has && !m.contains(&kind) {
                    m.insert(fmt_pos, kind);
                    fmt_pos += 1;
                }
            }
        }
        m
    };
    for item in inlines {
        match item {
            Inline::Text { text, marks } => {
                out.push(FlatLeaf {
                    kind: LeafKind::Text { text, src: marks.src },
                    marks: push_fmt(*marks, enclosing),
                });
            }
            Inline::Code { text, marks } => {
                out.push(FlatLeaf {
                    kind: LeafKind::Code(text),
                    marks: push_fmt(*marks, enclosing),
                });
            }
            Inline::Math { tex, delim } => {
                out.push(FlatLeaf { kind: LeafKind::Math(tex, *delim), marks: enclosing.to_vec() });
            }
            Inline::Raw { source } => {
                out.push(FlatLeaf { kind: LeafKind::Raw(source), marks: enclosing.to_vec() });
            }
            Inline::SoftBreak => {
                out.push(FlatLeaf { kind: LeafKind::SoftBreak, marks: enclosing.to_vec() });
            }
            Inline::HardBreak => {
                out.push(FlatLeaf { kind: LeafKind::HardBreak, marks: enclosing.to_vec() });
            }
            Inline::Link { dest, title, ref_label, children } => {
                let ref_close = ref_label.as_ref().map(|lr| match lr {
                    LinkRef::Full(label) => format!("][{label}]"),
                    LinkRef::Collapsed(label) => {
                        let inner = write_inlines(children, false);
                        if normalize_label(&inner) == normalize_label(label) {
                            "][]".to_string()
                        } else {
                            format!("][{label}]")
                        }
                    }
                    LinkRef::Shortcut(label) => {
                        let inner = write_inlines(children, false);
                        if normalize_label(&inner) == normalize_label(label) {
                            "]".to_string()
                        } else {
                            format!("][{label}]")
                        }
                    }
                });
                let mut next = enclosing.to_vec();
                let link_mark = WriteMark::Link {
                    dest: dest.clone(),
                    title: title.clone(),
                    ref_close,
                };
                let insert_at = next.iter().position(|x| x.is_html()).unwrap_or(next.len());
                next.insert(insert_at, link_mark);
                flatten_inlines(children, &next, out);
            }
            Inline::Html { mark, children } => {
                let mut next = enclosing.to_vec();
                let html_mark = WriteMark::Html(mark.clone());
                if !next.contains(&html_mark) {
                    next.push(html_mark);
                }
                flatten_inlines(children, &next, out);
            }
        }
    }
}

/// Computes outermost-first mark order for each inline leaf, matching
/// Electron's `src/rich/inline-writer.js::markOrders`.
fn mark_orders(leaves: &[FlatLeaf<'_>]) -> Vec<Vec<WriteMark>> {
    let mut lists: Vec<Vec<WriteMark>> = Vec::with_capacity(leaves.len());
    for (index, leaf) in leaves.iter().enumerate() {
        let mut marks = leaf.marks.clone();
        if matches!(leaf.kind, LeafKind::HardBreak) {
            marks.retain(|m| {
                let Some(next) = leaves.get(index + 1) else { return false };
                next.marks.contains(m)
                    && match next.kind {
                        LeafKind::Text { text, .. } => text.chars().any(|c| !c.is_whitespace()),
                        _ => true,
                    }
            });
        }
        lists.push(marks);
    }

    let run_of = |index: usize, mark: &WriteMark| -> (usize, usize) {
        let mut from = index;
        let mut to = index;
        while from > 0 && lists[from - 1].contains(mark) {
            from -= 1;
        }
        while to + 1 < lists.len() && lists[to + 1].contains(mark) {
            to += 1;
        }
        (from, to)
    };

    let mut orders = Vec::with_capacity(lists.len());
    let mut before: Vec<WriteMark> = Vec::new();
    for (index, marks) in lists.iter().enumerate() {
        let mut info: Vec<(&WriteMark, usize, (usize, usize), Option<usize>)> = marks
            .iter()
            .enumerate()
            .map(|(orig_rank, m)| (m, orig_rank, run_of(index, m), before.iter().position(|b| b == m)))
            .collect();
        info.sort_by(|a, b| {
            let ((af, at), (bf, bt)) = (a.2, b.2);
            if (af, at) != (bf, bt) {
                if af <= bf && at >= bt {
                    return std::cmp::Ordering::Less;
                }
                if bf <= af && bt >= at {
                    return std::cmp::Ordering::Greater;
                }
                if a.0.is_html() != b.0.is_html() {
                    return if a.0.is_html() {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Less
                    };
                }
                return a.0.rank().cmp(&b.0.rank()).then_with(|| bt.cmp(&at));
            }
            match (a.3, b.3) {
                (Some(wa), Some(wb)) => wa.cmp(&wb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.1.cmp(&b.1),
            }
        });
        before = info.into_iter().map(|(m, _, _, _)| m.clone()).collect();
        orders.push(before.clone());
    }
    orders
}

fn shared_prefix_len(a: &[WriteMark], b: &[WriteMark]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

fn code_span(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// Escapes Markdown block markers at the start of a paragraph line (already
/// passed through `escape()`).
fn escape_line_start(s: &str) -> String {
    let spaces = s.bytes().take_while(|&b| b == b' ').count();
    if s.starts_with('\t') {
        return format!("&#9;{}", &s[1..]);
    }
    if spaces >= 4 {
        return format!("&#32;{}", &s[1..]);
    }
    if s.as_bytes().get(spaces) == Some(&b'\t') {
        return format!("{}&#9;{}", &s[..spaces], &s[spaces + 1..]);
    }
    let rest = &s[spaces..];
    if rest.starts_with(['-', '>', '=']) {
        return format!("{}\\{rest}", &s[..spaces]);
    }
    if rest.starts_with('+') && rest.as_bytes().get(1).is_none_or(|b| matches!(b, b' ' | b'\t')) {
        return format!("{}\\{rest}", &s[..spaces]);
    }
    let hashes = rest.bytes().take(7).take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && rest.as_bytes().get(hashes).is_none_or(|b| matches!(b, b' ' | b'\t')) {
        return format!("{}\\{rest}", &s[..spaces]);
    }
    let digits = rest.bytes().take(10).take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && matches!(rest.as_bytes().get(digits), Some(b'.' | b')'))
        && rest.as_bytes().get(digits + 1).is_none_or(|b| matches!(b, b' ' | b'\t'))
    {
        return format!("{}{}\\{}", &s[..spaces], &rest[..digits], &rest[digits..]);
    }
    s.to_string()
}

pub fn write_inlines(inlines: &[Inline], escaping: bool) -> String {
    write_inlines_in(inlines, escaping, false, false)
}

pub(crate) fn write_paragraph_inlines(inlines: &[Inline], escaping: bool) -> String {
    write_inlines_in(inlines, escaping, false, true)
}

/// A table cell's inline content as Electron's `cellText` writes it: a pipe
/// in its text or code escaped (`escapePipes`), line breaks as spaces.
pub fn write_cell(inlines: &[Inline], escaping: bool) -> String {
    write_inlines_in(inlines, escaping, true, false).replace('\n', " ")
}

/// Electron's `escapePipes`: a pipe gets a backslash unless an odd number
/// of them is already before it.
pub fn escape_pipes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut slashes = 0usize;
    for c in text.chars() {
        if c == '|' && slashes % 2 == 0 {
            out.push('\\');
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        out.push(c);
    }
    out
}

fn write_inlines_in(inlines: &[Inline], escaping: bool, cell: bool, line_start: bool) -> String {
    let pipes = |s: String| if cell { escape_pipes(&s) } else { s };
    let push_pipes = |out: &mut String, s: &str| {
        if cell && s.contains('|') {
            out.push_str(&escape_pipes(s));
        } else {
            out.push_str(s);
        }
    };
    let mut leaves = Vec::new();
    flatten_inlines(inlines, &[], &mut leaves);
    let orders = mark_orders(&leaves);
    let mut active: Vec<WriteMark> = Vec::new();
    let mut trailing = String::new();
    let mut out = String::new();
    let mut at_line_start = line_start;

    for index in 0..=leaves.len() {
        let marks: &[WriteMark] = if index < leaves.len() { &orders[index] } else { &[] };
        let keep = shared_prefix_len(marks, &active);
        let mut leading = std::mem::take(&mut trailing);
        let mut gone = false;
        let mut text_slice = "";
        let mut text_src = false;

        if let Some(FlatLeaf { kind: LeafKind::Text { text, src }, .. }) = leaves.get(index) {
            text_slice = text;
            text_src = *src;
            if !text_src && marks[keep..].iter().any(WriteMark::expels) {
                let rest = text_slice.trim_start();
                let lead_len = text_slice.len() - rest.len();
                if lead_len > 0 {
                    leading.push_str(&text_slice[..lead_len]);
                    text_slice = rest;
                    if text_slice.is_empty() {
                        gone = true;
                    }
                }
            }
            if !gone && !text_src {
                let next_marks: &[WriteMark] = if index + 1 < leaves.len() { &orders[index + 1] } else { &[] };
                let stays = shared_prefix_len(marks, next_marks);
                if marks[stays..].iter().any(WriteMark::expels) {
                    let rest = text_slice.trim_end();
                    let trail_len = text_slice.len() - rest.len();
                    if trail_len > 0 {
                        trailing = text_slice[rest.len()..].to_string();
                        text_slice = rest;
                        if text_slice.is_empty() {
                            gone = true;
                        }
                    }
                }
            }
        }

        while active.len() > keep {
            let close = active.pop().unwrap().close_str();
            if !close.is_empty() {
                at_line_start = false;
            }
            push_pipes(&mut out, &close);
        }
        if !leading.is_empty() {
            let mut s = escape(&leading, escaping);
            if escaping && at_line_start && (s.starts_with("    ") || s.starts_with('\t')) {
                s = escape_line_start(&s);
            }
            out.push_str(&pipes(s));
            at_line_start = false;
        }
        if gone || index == leaves.len() {
            continue;
        }
        while active.len() < marks.len() {
            let add = marks[active.len()].clone();
            if !add.open_str().is_empty() {
                at_line_start = false;
            }
            push_pipes(&mut out, add.open_str());
            active.push(add);
        }
        match leaves[index].kind {
            // An open formula's source is written as it is, its pipes in a
            // cell too (`math_src` is written raw, past `cellText`'s escaping).
            LeafKind::Text { .. } if text_src => {
                out.push_str(text_slice);
                at_line_start = false;
            }
            LeafKind::Text { .. } => {
                let mut s = escape(text_slice, escaping);
                if escaping && at_line_start {
                    s = escape_line_start(&s);
                }
                out.push_str(&pipes(s));
                at_line_start = false;
            }
            LeafKind::Code(text) => {
                out.push_str(&code_span(&pipes(text.to_string())));
                at_line_start = false;
            }
            LeafKind::Math(tex, delim) => {
                out.push_str(&delim.wrap(tex));
                at_line_start = false;
            }
            LeafKind::Raw(source) => {
                push_pipes(&mut out, source);
                at_line_start = false;
            }
            LeafKind::SoftBreak => {
                out.push('\n');
                at_line_start = line_start;
            }
            // Breaks with nothing but breaks after them write nothing
            // (ProseMirror `hard_break`): `a\` at a block's end reads back
            // as a literal backslash.
            LeafKind::HardBreak if leaves[index + 1..].iter().all(|l| matches!(l.kind, LeafKind::HardBreak)) => {}
            LeafKind::HardBreak => {
                out.push_str("\\\n");
                at_line_start = line_start;
            }
        }
    }
    out
}

/// Every line after the first indented (blank lines stay blank).
fn indent_rest(text: &str, indent: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (k, line) in text.split('\n').enumerate() {
        if k > 0 {
            out.push('\n');
            if !line.strip_suffix('\r').unwrap_or(line).is_empty() {
                out.push_str(indent);
            }
        }
        out.push_str(line);
    }
    out
}

/// Whether the item is a task whose first block starts on the line below its box: beside the
/// box `> `, `## `, a fence, a sublist, a table, or an HTML block would read as the task's text.
fn starts_below_box(item: &ListItem) -> bool {
    item.task.is_some()
        && item.blocks.first().is_some_and(|b| {
            !matches!(b, Block::Paragraph(_) | Block::MathDisplay { .. })
        })
}

/// Whether `{marker}{first_line}` reads as a CommonMark §4.1 thematic break
/// (three or more matching `-`, `*`, or `_` characters with only spaces or tabs).
fn is_thematic_break_line(marker: &str, first_line: &str) -> bool {
    let mut kind = None;
    let mut count = 0usize;
    for b in marker.bytes().chain(first_line.bytes()) {
        match b {
            b' ' | b'\t' | b'\r' => {}
            b'-' | b'*' | b'_' if kind.is_none_or(|k| k == b) => {
                kind = Some(b);
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

#[cfg(test)]
thread_local! {
    static WRITTEN_NODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether the list needs a blank line under text. Its first line is a bare marker, spaces after
/// it or not (`-` makes the text a heading, any other joins it), or its number is not 1 (joins it).
pub(crate) fn joins_text_above(list: &Block, written: &str) -> bool {
    let Block::List { start, marker, .. } = list else { return false };
    if start.is_some_and(|n| n != 1) {
        return true;
    }
    let first_line = written.split('\n').next().unwrap_or("");
    let trimmed = first_line.trim_start_matches([' ', '\t']);
    let rest = if start.is_some() {
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then(|| &trimmed[digits..]).and_then(|s| s.strip_prefix(*marker))
    } else {
        trimmed.strip_prefix(*marker)
    };
    rest.is_some_and(|r| r.trim_matches([' ', '\t', '\r']).is_empty())
}

fn write_item(item: &ListItem, marker: &str, tight: bool, escaping: bool) -> String {
    let mut body = String::new();
    if let Some(done) = item.task {
        body.push_str(if done { "[x]" } else { "[ ]" });
        if !item.task_gap_removed {
            body.push(' ');
        }
    }
    let head = body.len();
    for (k, b) in item.blocks.iter().enumerate() {
        let written = write_with(b, escaping);
        // Blocks of one item: a list right under the text in a tight list,
        // anything else after a blank line (a second paragraph on the next
        // line would read as the same paragraph), as the Electron editor.
        // An item with nothing on its first line ends at a blank line, so
        // there the next block follows on the next line.
        let break_first = k == 0
            && item.task.is_none()
            && !matches!(b, Block::Paragraph(_))
            && is_thematic_break_line(marker, written.split('\n').next().unwrap_or(""));
        if k > 0 || starts_below_box(item) || break_first {
            let under_text = k > 0 && matches!(item.blocks[k - 1], Block::Paragraph(_));
            let close = body.len() == head
                || (tight && matches!(b, Block::List { .. }) && !(under_text && joins_text_above(b, &written)));
            body.push_str(if close { "\n" } else { "\n\n" });
        }
        body.push_str(&written);
    }
    format!("{marker}{}", indent_rest(&body, &" ".repeat(marker.len())))
}

/// One block as Markdown, unindented.
pub fn write_with(block: &Block, escaping: bool) -> String {
    #[cfg(test)]
    WRITTEN_NODES.set(WRITTEN_NODES.get() + 1);
    match block {
        Block::Paragraph(inlines) => write_paragraph_inlines(inlines, escaping),
        Block::Heading { level, content } => {
            format!("{} {}", "#".repeat(*level as usize), write_inlines(content, escaping))
        }
        Block::List { start, marker, tight, items } => {
            let sep = if *tight { "\n" } else { "\n\n" };
            let mut out = String::new();
            // Numbers right-aligned to the widest, as the Electron editor.
            let width = start.map(|n| (n + items.len().max(1) as u64 - 1).to_string().len()).unwrap_or(0);
            for (k, item) in items.iter().enumerate() {
                let marker = match start {
                    Some(n) => format!("{:>width$}{marker} ", n + k as u64),
                    None => format!("{marker} "),
                };
                if k > 0 {
                    out.push_str(sep);
                }
                out.push_str(&write_item(item, &marker, *tight, escaping));
            }
            out
        }
        Block::MathDisplay { tex } => format!("$$\n{tex}\n$$"),
        Block::Quote(children) => crate::quote::serialize_quote(children, escaping),
        Block::Details { fold, children } => crate::details::serialize(fold, children, escaping),
        Block::Columns(cols) => crate::columns::serialize_columns(cols, escaping),
        Block::Raw { source, kind: crate::model::RawKind::Code } => {
            crate::strip_eol(source).to_string()
        }
        Block::Raw { source, kind: crate::model::RawKind::Quote } => {
            source.split('\0').next().unwrap_or(source).to_string()
        }
        Block::Raw { source, .. } => source.clone(),
    }
}

/// Whether the writing reads back as the same blocks apart from list tightness.
pub(crate) fn same_blocks(expected: &[Block], parsed: &[Block]) -> bool {
    expected.len() == parsed.len()
        && expected.iter().zip(parsed).all(|(a, b)| crate::merge::same_writing(a, b, None))
}

pub fn reads_as(text: &str, block: &Block) -> bool {
    same_blocks(std::slice::from_ref(block), &parse_blocks(text))
}

/// A block written unescaped when that reads back as it, else escaped
/// (Electron's `checked`). `None` when neither reads back.
pub fn checked(block: &Block) -> Option<String> {
    let plain = write_with(block, false);
    if reads_as(&plain, block) {
        return Some(plain);
    }
    let escaped = write_with(block, true);
    reads_as(&escaped, block).then_some(escaped)
}

/// A new or rewritten block as Markdown.
pub fn write_block(block: &Block) -> String {
    if let Block::Quote(children) = block {
        return crate::quote::write_quote(children);
    }
    checked(block).unwrap_or_else(|| write_with(block, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Document;
    use crate::block_edit::Structure;
    use crate::edit::{Caret, Step, TextPath};

    #[test]
    fn nested_list_writes_each_node_once() {
        fn count_blocks(block: &Block) -> usize {
            match block {
                Block::List { items, .. } => {
                    1 + items.iter().flat_map(|it| &it.blocks).map(count_blocks).sum::<usize>()
                }
                _ => 1,
            }
        }
        let sample = "- a\n  - - b\n      - - c\n          - - d";
        let list = parse_blocks(sample).remove(0);
        let expected_nodes = count_blocks(&list);
        for escaping in [false, true] {
            WRITTEN_NODES.set(0);
            let out = write_with(&list, escaping);
            assert_eq!(out, sample);
            assert_eq!(WRITTEN_NODES.get(), expected_nodes, "escaping={escaping}");
        }

        // Deeply nested `- -` pairs stay strictly linear in node count.
        let mut deep = Block::Paragraph(vec![Inline::Text {
            text: "leaf".into(),
            marks: Default::default(),
        }]);
        for _ in 0..25 {
            let inner = Block::List {
                start: None,
                marker: '-',
                tight: true,
                items: vec![ListItem::new(None, vec![deep])],
            };
            deep = Block::List {
                start: None,
                marker: '-',
                tight: true,
                items: vec![ListItem::new(None, vec![Block::Paragraph(vec![Inline::Text {
                    text: "x".into(),
                    marks: Default::default(),
                }]), inner])],
            };
        }
        let expected_deep = count_blocks(&deep);
        for escaping in [false, true] {
            WRITTEN_NODES.set(0);
            let _ = write_with(&deep, escaping);
            assert_eq!(WRITTEN_NODES.get(), expected_deep, "escaping={escaping}");
        }

        // A sublist whose own first line becomes a bare marker still gets a blank line under text.
        let thematic_sub = Block::List {
            start: None,
            marker: '-',
            tight: true,
            items: vec![ListItem::new(
                None,
                vec![
                    Block::Paragraph(vec![Inline::Text { text: "a".into(), marks: Default::default() }]),
                    Block::List {
                        start: None,
                        marker: '-',
                        tight: true,
                        items: vec![ListItem::new(
                            None,
                            vec![Block::Raw {
                                kind: crate::model::RawKind::Rule,
                                source: "---".into(),
                            }],
                        )],
                    },
                ],
            )],
        };
        assert_eq!(write_with(&thematic_sub, false), "- a\n\n  - \n    ---");
        assert!(reads_as(&write_with(&thematic_sub, false), &thematic_sub));
    }

    #[test]
    fn paste_plain_block_marker_lines_escape_and_reopen_as_paragraphs() {
        for line in ["- 2", "+ x", "# h", "## h2", "> q", "1. x", "1) x", "---", "    indented", "\ttabbed", "==="] {
            let mut doc = Document::open("a\n\nb\n");
            doc.paste_plain(&Caret { path: TextPath::top(0), at: 1 }, &format!("1\n\n{line}"));
            let saved = doc.save();
            let reopened = Document::open(&saved);
            assert!(
                matches!(reopened.blocks.get(1).map(|e| &e.block), Some(Block::Paragraph(_))),
                "line={line:?} saved={saved:?} reopened={:?}",
                reopened.blocks
            );
            assert_eq!(reopened.flat(&TextPath::top(1)).unwrap().text, line, "saved={saved:?}");
        }
        // Soft-break line starting with `===` or `---` does not become a setext heading.
        for underline in ["===", "---"] {
            let p = Block::Paragraph(vec![
                Inline::Text { text: "foo".into(), marks: Default::default() },
                Inline::SoftBreak,
                Inline::Text { text: underline.into(), marks: Default::default() },
            ]);
            let saved = write_block(&p);
            assert!(reads_as(&saved, &p), "underline={underline:?} saved={saved:?}");
        }
        // Headings do not escape `- ` after `# `.
        let h = Block::Heading {
            level: 2,
            content: vec![Inline::Text { text: "- item".into(), marks: Default::default() }],
        };
        assert_eq!(write_block(&h), "## - item");
    }

    #[test]
    fn link_dest_and_title_escape_entity_ampersands_and_keep_plain_ampersands() {
        let mk_link = |label: &str, dest: &str, title: &str| {
            Inline::Link {
                dest: dest.into(),
                title: title.into(),
                ref_label: None,
                children: vec![Inline::Text { text: label.into(), marks: Default::default() }],
            }
        };

        // Plain `&` and non-entity `&foo;` stay byte-for-byte unchanged.
        let plain = Block::Paragraph(vec![
            mk_link("Plain", "docs/a&b.md", "a&b"),
            Inline::Text { text: " ".into(), marks: Default::default() },
            mk_link("Query", "https://example.com/?a=1&b=2&notanentity;=3", "R&D"),
        ]);
        assert_eq!(
            write_block(&plain),
            "[Plain](docs/a&b.md \"a&b\") [Query](https://example.com/?a=1&b=2&notanentity;=3 \"R&D\")"
        );

        // Inline links with entity-like `&` in bare dest, angle-bracket dest, and title round-trip.
        for (dest, title, expected) in [
            (
                "docs/x&copy;.md",
                "T &copy;",
                "[Draft](docs/x&amp;copy;.md \"T &amp;copy;\")",
            ),
            (
                "docs/x&amp;copy;.md",
                "T &amp;copy;",
                "[Draft](docs/x&amp;amp;copy;.md \"T &amp;amp;copy;\")",
            ),
            (
                "docs/x&#169;.md",
                "T &#169;",
                "[Draft](docs/x&amp;#169;.md \"T &amp;#169;\")",
            ),
            (
                "docs/x&#xA9;.md",
                "T &#xA9; a&b",
                "[Draft](docs/x&amp;#xA9;.md \"T &amp;#xA9; a&b\")",
            ),
            (
                "my dir/x&copy; (1)&#169;.md",
                "Title &copy; & a&b",
                "[Draft](<my dir/x&amp;copy; (1)&amp;#169;.md> \"Title &amp;copy; & a&b\")",
            ),
        ] {
            let para = Block::Paragraph(vec![mk_link("Draft", dest, title)]);
            let saved = write_block(&para);
            assert_eq!(saved, expected);
            let reopened = Document::open(&format!("{saved}\n"));
            let Block::Paragraph(inls) = &reopened.blocks[0].block else {
                panic!("expected paragraph for {saved:?}");
            };
            assert!(
                matches!(
                    inls.first(),
                    Some(Inline::Link { dest: d, title: t, ref_label: None, .. })
                        if d == dest && t == title
                ),
                "saved={saved:?} reopened={inls:?}"
            );
        }

        // Reference-style links: copy/paste resolves to inline and round-trips without double-decoding.
        for (def_dest, def_title, want_dest, want_title, want_plain_amp) in [
            ("<docs/x&amp;copy;.md>", "\"T &amp;copy;\"", "docs/x&copy;.md", "T &copy;", false),
            ("<docs/x&amp;amp;copy;.md>", "\"T &amp;amp;copy;\"", "docs/x&amp;copy;.md", "T &amp;copy;", false),
            ("<docs/x&amp;#169;.md>", "\"T &amp;#169;\"", "docs/x&#169;.md", "T &#169;", false),
            ("docs/a&b.md", "\"a&b\"", "docs/a&b.md", "a&b", true),
        ] {
            let src_md = format!("See [Draft][d].\n\n[d]: {def_dest} {def_title}\n");
            let src_doc = Document::open(&src_md);
            let start = src_doc.flat(&TextPath::top(0)).unwrap().text.find("Draft").unwrap();
            let clip = src_doc.copy_markdown(
                &Caret { path: TextPath::top(0), at: start },
                &Caret { path: TextPath::top(0), at: start + "Draft".len() },
            );
            if want_plain_amp {
                assert_eq!(clip, "[Draft](docs/a&b.md \"a&b\")");
            }
            let mut dst = Document::open("Here .\n");
            dst.paste(&Caret { path: TextPath::top(0), at: 5 }, &clip);
            let saved = dst.save();
            let reopened = Document::open(&saved);
            let Block::Paragraph(inls) = &reopened.blocks[0].block else {
                panic!("expected paragraph");
            };
            assert!(
                inls.iter().any(|i| matches!(
                    i,
                    Inline::Link { dest, title, ref_label: None, .. }
                        if dest == want_dest && title == want_title
                )),
                "saved={saved:?} inls={inls:?}"
            );
        }

        // Reference-style link edited in place keeps its reference syntax and definition untouched.
        let mut inplace = Document::open("See [Draft][d].\n\n[d]: <docs/x&amp;copy;.md> \"T &amp;copy;\"\n");
        inplace.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "Now ");
        assert_eq!(
            inplace.save(),
            "Now See [Draft][d].\n\n[d]: <docs/x&amp;copy;.md> \"T &amp;copy;\"\n"
        );
    }

    #[test]
    fn list_item_rewrite_keeps_code_block_indent_stable() {
        for sample in [
            "- item\n\n  ```rust\n  let a = 1;\n  ```",
            "- outer\n  - inner\n\n    ```rust\n    let a = 1;\n    ```",
            "- item\n\n  ```rust\n  let a = 1;\n\n  let b = 2;\n  ```",
            "-     let a = 1;\n      let b = 2;",
        ] {
            let mut rewritten = sample.to_string();
            for round in 0..3 {
                let parsed = parse_blocks(&rewritten);
                assert_eq!(parsed.len(), 1, "round {round}: {rewritten:?}");
                rewritten = write_block(&parsed[0]);
                assert_eq!(rewritten, sample, "round {round}");
            }
        }

        // Inserting a sibling paragraph inside a tight list item forces a full
        // write_item rewrite without growing code-block indentation.
        let mut doc = Document::open("- item\n  ```rust\n  let a = 1;\n  ```\n");
        let code_path = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: None };
        let inserted = Block::Paragraph(vec![Inline::Text { text: "more".into(), marks: Default::default() }]);
        doc.insert_blocks_at(&code_path, true, vec![inserted]);
        assert_eq!(doc.save(), "- item\n\n  more\n\n  ```rust\n  let a = 1;\n  ```\n");

        // Editing the item text and toggling Ordered <-> Bullet three full cycles
        // forces write_item on every save without hitting the untouched slot.
        let mut toggled = Document::open("- item\n\n  ```rust\n  let a = 1;\n  ```\n");
        let item_p = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
        toggled.insert_text(&Caret { path: item_p.clone(), at: 4 }, "!");
        let p = Caret { path: item_p, at: 0 };
        for _ in 0..3 {
            assert!(toggled.toggle_structure(&p, &p, Structure::Ordered).is_some());
            assert_eq!(toggled.save(), "1. item!\n\n   ```rust\n   let a = 1;\n   ```\n");
            assert!(toggled.toggle_structure(&p, &p, Structure::Bullet).is_some());
            assert_eq!(toggled.save(), "- item!\n\n  ```rust\n  let a = 1;\n  ```\n");
        }
    }

    #[test]
    fn a_sublist_numbered_from_another_number_stays_a_list_under_text() {
        let text = |s: &str| Block::Paragraph(vec![Inline::Text { text: s.into(), marks: Default::default() }]);
        let list = |start, blocks| Block::List {
            start,
            marker: if start.is_some() { '.' } else { '-' },
            tight: true,
            items: vec![ListItem::new(None, blocks)],
        };
        for (n, want) in [(1, "- a\n  1. b"), (3, "- a\n\n  3. b"), (0, "- a\n\n  0. b")] {
            let written = write_block(&list(None, vec![text("a"), list(Some(n), vec![text("b")])]));
            assert_eq!(written, want);
            let back = parse_blocks(&written);
            let [Block::List { items, .. }] = back.as_slice() else { panic!("{back:?}") };
            let [Block::Paragraph(_), Block::List { start, .. }] = items[0].blocks.as_slice() else { panic!("{back:?}") };
            assert_eq!(*start, Some(n));
            let with_underscore = list(None, vec![text("foo_bar"), list(Some(n), vec![text("b")])]);
            assert_eq!(write_block(&with_underscore), want.replace("- a", "- foo_bar"));
        }
    }

    #[test]
    fn an_emptied_first_item_leaves_the_paragraph_right_above_the_list_text() {
        let top = |block| TextPath { block, steps: vec![Step::List(0, 0)], cell: None };
        let quoted = TextPath { block: 0, steps: vec![Step::Quote(1), Step::List(0, 0)], cell: None };
        for (src, path, want) in [
            ("text\n- a\n", top(1), "text\n\n- \n"),
            ("text\n- a\n- b\n", top(1), "text\n\n- \n- b\n"),
            ("text\n1. a\n", top(1), "text\n\n1. \n"),
            // Nothing joins a heading, or a list that starts with text.
            ("# text\n- a\n", top(1), "# text\n- \n"),
            ("text\n- a\n- b\n", TextPath { block: 1, steps: vec![Step::List(1, 0)], cell: None }, "text\n- a\n- \n"),
            ("> text\n> - a\n", quoted, "> text\n>\n> - \n"),
        ] {
            for (src, want) in [
                (src.to_string(), want.to_string()),
                (src.replace('\n', "\r\n"), want.replace('\n', "\r\n")),
            ] {
                let mut doc = Document::open(&src);
                doc.delete_range(&path, 0, 1);
                let saved = doc.save();
                assert_eq!(saved, want, "from {src:?}");
                assert!(doc.saves_as(&want), "from {src:?}");
                assert_eq!(doc.save_prefix(want.len()), want, "from {src:?}");
                assert_eq!(Document::open(&saved).blocks.len(), doc.blocks.len(), "{saved:?}");
            }
        }
    }

    #[test]
    fn an_empty_item_can_be_typed_in_and_emptied_beside_items_spelled_differently() {
        let first = [Step::List(0, 0)];
        let quoted = [Step::Quote(0), Step::List(0, 0)];
        for (empty, typed, steps) in [
            ("- \n- _b_\n", "- x\n- _b_\n", &first[..]),
            ("1. \n2. _b_\n", "1. x\n2. _b_\n", &first[..]),
            ("- [ ] \n- [x] _b_\n", "- [ ] x\n- [x] _b_\n", &first[..]),
            ("> - \n> - _b_\n", "> - x\n> - _b_\n", &quoted[..]),
        ] {
            for (empty, typed) in [
                (empty.to_string(), typed.to_string()),
                (empty.replace('\n', "\r\n"), typed.replace('\n', "\r\n")),
            ] {
                let path = TextPath { block: 0, steps: steps.to_vec(), cell: None };
                let mut doc = Document::open(&empty);
                assert!(doc.text_paths().contains(&path), "no place for the caret in {empty:?}");
                assert_eq!(doc.save(), empty);
                doc.insert_text(&Caret { path: path.clone(), at: 0 }, "x");
                assert_eq!(doc.save(), typed);
                let mut doc = Document::open(&typed);
                doc.delete_range(&path, 0, 1);
                assert_eq!(doc.save(), empty);
            }
        }
        // What stands beside the marker is the item's first block.
        for src in ["- - a\n", "- > a\n"] {
            let doc = Document::open(src);
            let Block::List { items, .. } = &doc.blocks[0].block else { panic!("{src:?}") };
            assert_eq!(items[0].blocks.len(), 1, "{src:?}");
        }
    }

    #[test]
    fn a_blank_before_a_sublist_keeps_sibling_spelling_and_link_definitions() {
        for eol in ["\n", "\r\n"] {
            for (first, indent) in [("- foo_bar\n  - b", false), ("- foo_bar\n- ", true)] {
                let siblings = "- [r]: /u\n  see [x][r]\n-   _c_\n";
                let src = format!("{first}\n{siblings}").replace('\n', eol);
                let mut doc = Document::open(&src);
                if indent {
                    let path = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
                    doc.indent(&Caret { path, at: 0 }).unwrap();
                } else {
                    let path = TextPath { block: 0, steps: vec![Step::List(0, 1), Step::List(0, 0)], cell: None };
                    doc.delete_range(&path, 0, 1);
                }
                let saved = doc.save();
                assert_eq!(saved, format!("- foo_bar\n\n  - \n{siblings}").replace('\n', eol));
                let back = Document::open(&saved);
                let link = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
                assert_eq!(back.flat(&link).unwrap().link_ranges()[0].1.dest, "/u");
            }
        }
    }

    #[test]
    fn an_emptied_sublist_item_leaves_the_text_above_it_text() {
        for (src, want) in [
            ("- a\n  - b\n", "- a\n\n  - \n"),
            ("- a\n  1. b\n", "- a\n\n  1. \n"),
            ("- a\n  - b\n  - c\n", "- a\n\n  - \n  - c\n"),
        ] {
            let mut doc = Document::open(src);
            let path = TextPath { block: 0, steps: vec![Step::List(0, 1), Step::List(0, 0)], cell: None };
            doc.delete_range(&path, 0, 1);
            let saved = doc.save();
            assert_eq!(saved, want, "from {src:?}");
            // A space typed there does not count as text.
            doc.insert_text(&crate::edit::Caret { path, at: 0 }, " ");
            for saved in [saved, doc.save()] {
                let back = Document::open(&saved);
                let Block::List { items, .. } = &back.blocks[0].block else { panic!("{saved:?}") };
                assert!(matches!(items[0].blocks.as_slice(), [Block::Paragraph(_), Block::List { .. }]), "{saved:?}");
            }
        }
    }

    #[test]
    fn emptying_list_item_text_keeps_following_quote_code_or_heading() {
        use crate::edit::block_at;
        use crate::model::RawKind;

        let first = [Step::List(0, 0)];
        let nested = [Step::List(0, 1), Step::List(0, 0)];
        let quoted = [Step::Quote(0), Step::List(0, 0)];

        for (prefix, indent, steps) in [
            ("- [ ] ", "  ", &first[..]),
            ("- ", "  ", &first[..]),
            ("1. ", "   ", &first[..]),
            ("- a\n  - [ ] ", "    ", &nested[..]),
            ("- a\n  - ", "    ", &nested[..]),
            ("> - [ ] ", ">   ", &quoted[..]),
            ("> - ", ">   ", &quoted[..]),
        ] {
            let is_task = prefix.contains("[ ]");
            // A bare `-` right under the text would make it a heading.
            let emptied = if prefix == "- a\n  - " { "- a\n\n  - " } else { prefix };
            let check_write_block = is_task && steps.len() == 1;
            for (body, kind) in [
                ("> Quote", "quote"),
                ("```rs\nfn f() {\n    g();\n}\n```", "code"),
                ("## Sub", "heading"),
            ] {
                let body_lines: String = body.lines().map(|line| format!("{indent}{line}\n")).collect();
                for gap in [format!("{}\n", indent.trim_end()), String::new()] {
                    let lf_src = format!("{prefix}text\n{gap}{body_lines}");
                    let lf_want = format!("{emptied}\n{body_lines}");
                    for (src, want) in [
                        (lf_src.clone(), lf_want.clone()),
                        (lf_src.replace('\n', "\r\n"), lf_want.replace('\n', "\r\n")),
                    ] {
                        let mut doc = Document::open(&src);
                        let path = TextPath { block: 0, steps: steps.to_vec(), cell: None };
                        doc.delete_range(&path, 0, 4);
                        let saved = doc.save();
                        assert_eq!(saved, want, "{kind} from {src:?}");
                        let reopened = Document::open(&saved);
                        assert_eq!(reopened.blocks.len(), 1, "{kind} in {saved:?}");
                        let list_steps = &steps[..steps.len() - 1];
                        let Some(Block::List { items, .. }) = block_at(&reopened.blocks[0].block, list_steps) else {
                            panic!("expected list for {kind}: {:?}", reopened.blocks[0].block);
                        };
                        if is_task {
                            assert_eq!(items[0].task, Some(false), "{kind} in {saved:?}");
                        } else {
                            assert_eq!(items[0].task, None, "{kind} in {saved:?}");
                        }
                        let [block] = items[0].blocks.as_slice() else {
                            panic!("expected only the {kind} in {:?}", items[0].blocks);
                        };
                        let kept = match kind {
                            "quote" => matches!(block, Block::Quote(_)),
                            "code" => matches!(block, Block::Raw { kind: RawKind::Code, source } if source.contains("    g();")),
                            "heading" => matches!(block, Block::Heading { level: 2, .. }),
                            _ => unreachable!(),
                        };
                        assert!(kept, "missing/corrupted {kind} block in {block:?} from {saved:?}");
                        assert_eq!(reopened.save(), saved, "second save changed {saved:?}");
                        if check_write_block {
                            let norm = saved.replace("\r\n", "\n");
                            let expected_block = norm.strip_suffix('\n').unwrap_or(&norm);
                            let written = write_block(&reopened.blocks[0].block).replace("\r\n", "\n");
                            assert_eq!(written, expected_block, "{kind} write_block");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nested_empty_bullet_items_do_not_write_as_a_thematic_break() {
        let nested = |marker: char, depth: usize| {
            let mut node = Block::empty_paragraph();
            for _ in 0..depth {
                node = Block::List {
                    start: None,
                    marker,
                    tight: true,
                    items: vec![ListItem::new(None, vec![node])],
                };
            }
            node
        };
        for (marker, depth, want) in [
            ('-', 3, "- \n  - - "),
            ('-', 4, "- - \n    - - "),
            ('*', 3, "* \n  * * "),
        ] {
            let block = nested(marker, depth);
            let written = write_block(&block);
            assert_eq!(written, want);
            assert!(reads_as(&written, &block), "written={written:?}");
        }
        for eol in ["\n", "\r\n"] {
            for (src, steps, want) in [
                ("- - - a\n", vec![Step::List(0, 0), Step::List(0, 0), Step::List(0, 0)], "- \n  - - \n"),
                ("* * * a\n", vec![Step::List(0, 0), Step::List(0, 0), Step::List(0, 0)], "* \n  * * \n"),
                (
                    "text\n- - - a\n",
                    vec![Step::List(0, 0), Step::List(0, 0), Step::List(0, 0)],
                    "text\n\n- \n  - - \n",
                ),
                (
                    "- text\n  - - - a\n",
                    vec![Step::List(0, 1), Step::List(0, 0), Step::List(0, 0), Step::List(0, 0)],
                    "- text\n\n  - \n    - - \n",
                ),
            ] {
                let block = usize::from(src.starts_with("text"));
                let src = src.replace('\n', eol);
                let want = want.replace('\n', eol);
                let mut doc = Document::open(&src);
                let path = TextPath { block, steps, cell: None };
                doc.delete_range(&path, 0, 1);
                let saved = doc.save();
                assert_eq!(saved, want, "from {src:?}");
                let back = Document::open(&saved);
                assert_eq!(back.blocks.len(), doc.blocks.len(), "{saved:?}");
                for (a, b) in doc.blocks.iter().zip(&back.blocks) {
                    assert!(crate::merge::same_writing(&a.block, &b.block, None), "{saved:?}");
                }
            }
        }
    }
}
