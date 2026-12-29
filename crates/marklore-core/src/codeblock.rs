//! Editing fenced and indented code blocks (`Block::Raw { kind: RawKind::Code }`)
//! as the Electron editor does: plain text with newlines (`\n`), no inline marks,
//! keeping fence style/length and info string, lengthening fences when needed,
//! and carrying edits onto indented code when valid (`merge_code`).

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

use crate::doc::{Document, Entry};
use crate::edit::{Caret, Flat, Step, TextPath, block_at_mut};
use crate::merge::splices;
use crate::model::{Block, RawKind};
use crate::rawview::HtmlSlotKind;
use crate::read::parse_blocks;

/// Parsed code block attributes and body text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlock {
    pub markup: String,
    pub params: String,
    pub text: String,
}

/// A code block as shown on screen: either an editable block of the note or a
/// lent code box from a raw block's cached reading (without copying its text).
pub enum CodeShown {
    Block(CodeBlock),
    Raw { texts: std::rc::Rc<crate::rawview::RawTexts>, number: usize },
}

impl CodeShown {
    pub fn from_block(block: CodeBlock) -> Self {
        Self::Block(block)
    }

    pub fn from_raw(texts: std::rc::Rc<crate::rawview::RawTexts>, number: usize) -> Option<Self> {
        let slot = texts.get(number)?;
        (slot.kind == HtmlSlotKind::Code).then_some(Self::Raw { texts, number })
    }

    pub fn params(&self) -> &str {
        match self {
            Self::Block(cb) => &cb.params,
            Self::Raw { texts, number } => texts
                .get(*number)
                .and_then(|t| t.lang.as_deref())
                .unwrap_or(""),
        }
    }

    pub fn lang(&self) -> Option<&str> {
        params_lang(self.params())
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Block(cb) => &cb.text,
            Self::Raw { texts, number } => texts
                .get(*number)
                .map_or("", |t| t.flat.text.as_str()),
        }
    }
}

/// First token of an info string (`CodeBlock::params`), if non-empty.
pub fn params_lang(params: &str) -> Option<&str> {
    params
        .trim()
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .next()
        .filter(|s| !s.is_empty())
}

impl CodeBlock {
    pub fn lang(&self) -> Option<&str> {
        params_lang(&self.params)
    }

    /// Fence string lengthened past any run of its character starting a line of `self.text`.
    pub(crate) fn fence(&self) -> String {
        let mut fence = if self.markup.is_empty() {
            "```".to_string()
        } else {
            self.markup.clone()
        };
        let ch = fence.chars().next().unwrap_or('`');
        for line in self.text.split('\n') {
            let indent = line.bytes().take_while(|&b| b == b' ').count();
            if indent <= 3 {
                let run = line[indent..].bytes().take_while(|&b| b as char == ch).count();
                if run >= 3 && run >= fence.len() {
                    fence = ch.to_string().repeat(run + 1);
                }
            }
        }
        fence
    }

    /// Serializes as Electron's `code_block` node serializer (`src/rich/markdown.js`).
    pub fn to_markdown(&self) -> String {
        let fence = self.fence();
        let mut out = format!("{fence}{}\n{}", self.params, self.text);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&fence);
        out
    }
}

/// The spaces and tabs the line of `pos` begins with, up to `pos`: what a
/// plain line break in code carries to the new line.
pub fn leading_blanks(text: &str, pos: usize) -> &str {
    let pos = pos.min(text.len());
    let start = text.as_bytes()[..pos].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let n = text.as_bytes()[start..pos].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
    &text[start..start + n]
}

fn strip_up_to_spaces(s: &str, max_spaces: usize) -> &str {
    let spaces = s.bytes().take(max_spaces).take_while(|&b| b == b' ').count();
    &s[spaces..]
}

fn strip_indent_4(s: &str) -> &str {
    let mut cols = 0usize;
    for (i, ch) in s.char_indices() {
        if ch == ' ' {
            cols += 1;
            if cols == 4 {
                return &s[i + 1..];
            }
        } else if ch == '\t' {
            return &s[i + 1..];
        } else {
            return &s[i..];
        }
    }
    ""
}

/// Parses a `Block::Raw { kind: RawKind::Code, source }` into its fence, info
/// string, and editable body text.
///
/// A trailing `\n` on `source` is an in-memory sentinel representing a trailing
/// newline in `text` (disk-loaded raw blocks never end with `\n`); `write_with`
/// strips that sentinel when saving.
pub fn parse(source: &str) -> Option<CodeBlock> {
    if source.is_empty() {
        return None;
    }
    let (raw, extra_nl) = match source.strip_suffix('\n') {
        Some(rest) => (rest, true),
        None => (source, false),
    };
    let norm = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = norm.split('\n').collect();
    let first = lines.first().copied().unwrap_or("");
    let indent = first.len() - first.trim_start_matches(' ').len();
    let after_indent = &first[indent..];

    if indent <= 3 {
        let fence_ch = after_indent.as_bytes().first().copied();
        if matches!(fence_ch, Some(b'`') | Some(b'~')) {
            let ch = fence_ch.unwrap() as char;
            let fence_len = after_indent.bytes().take_while(|&b| b as char == ch).count();
            let info = &after_indent[fence_len..];
            if fence_len >= 3 && (ch == '~' || !info.contains('`')) {
                let mut end = lines.len();
                if end > 1 {
                    let last = lines[end - 1];
                    let li = last.len() - last.trim_start_matches(' ').len();
                    let lt = &last[li..];
                    if li <= 3 {
                        let close_len = lt.bytes().take_while(|&b| b as char == ch).count();
                        if close_len >= fence_len && lt[close_len..].trim().is_empty() {
                            end -= 1;
                        }
                    }
                }
                let mut text = lines[1..end]
                    .iter()
                    .map(|l| strip_up_to_spaces(l, indent))
                    .collect::<Vec<_>>()
                    .join("\n");
                if extra_nl {
                    text.push('\n');
                }
                return Some(CodeBlock {
                    markup: ch.to_string().repeat(fence_len),
                    params: info.trim().to_string(),
                    text,
                });
            }
        }
    }

    let mut text = lines
        .iter()
        .map(|l| strip_indent_4(l))
        .collect::<Vec<_>>()
        .join("\n");
    if extra_nl {
        text.push('\n');
    }
    Some(CodeBlock {
        markup: "```".to_string(),
        params: String::new(),
        text,
    })
}

pub(crate) fn fence_markup(source: &str) -> Option<&str> {
    let line = source.split(['\r', '\n']).next()?;
    let opener = line.trim_start_matches(' ');
    let ch = *opener.as_bytes().first()?;
    let len = opener.bytes().take_while(|&b| b == ch).count();
    (line.len() - opener.len() <= 3
        && matches!(ch, b'`' | b'~')
        && len >= 3
        && (ch != b'`' || !opener[len..].contains('`')))
        .then(|| &opener[..len])
}

pub(crate) struct FenceSource<'a> {
    pub(crate) start: usize,
    /// Exact bytes from the opener through the body, including its final line breaks.
    pub(crate) before_closer: &'a str,
    /// The parser's body, with CommonMark indentation and tab stops applied.
    pub(crate) text: String,
    pub(crate) markup: &'a str,
    pub(crate) opener_eol: &'a str,
    pub(crate) closer: Option<(&'a str, &'a str)>,
}

pub(crate) fn line_ending(after_line: &str) -> &str {
    if after_line.starts_with("\r\n") {
        "\r\n"
    } else if after_line.starts_with('\n') {
        "\n"
    } else if after_line.starts_with('\r') {
        "\r"
    } else {
        ""
    }
}

/// Finds a fence in the actual Markdown, with its enclosing list/quote still
/// present. A fence-like line that the parser emitted as text is part of the
/// body. Require a unique match to the model's raw source in this root block.
/// `quote_depth` is the number of enclosing blockquotes.
pub(crate) fn fence_source<'a>(
    markdown: &'a str,
    root: &Range<usize>,
    source: &str,
    quote_depth: usize,
) -> Option<FenceSource<'a>> {
    let source = source.trim_end_matches(['\r', '\n']);
    let mut events = Parser::new_ext(markdown, crate::read::options()).into_offset_iter();
    let mut found = None;
    while let Some((event, range)) = events.next() {
        if range.start >= root.end {
            break;
        }
        if !root.contains(&range.start)
            || !matches!(event, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))))
        {
            continue;
        }
        let raw = &markdown[range.clone()];
        let trimmed = raw.trim_end_matches(['\r', '\n']);
        if trimmed != source
            && !matches_container_source(markdown, range.start, trimmed, source, quote_depth)
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let markup = fence_markup(raw)?;
        let mut text = String::new();
        let mut text_end = range.start;
        for (event, span) in events.by_ref() {
            match event {
                Event::Text(part) => {
                    text.push_str(&part);
                    text_end = text_end.max(span.end);
                }
                Event::End(TagEnd::CodeBlock) => break,
                _ => return None,
            }
        }
        let opener_end = raw.find(['\r', '\n']).unwrap_or(raw.len());
        let opener_eol = line_ending(&markdown[range.start + opener_end..]);
        let closer = trimmed.rfind('\n').and_then(|i| {
            let line_start = i + 1;
            let line = &trimmed[line_start..];
            let marker = line.trim_start_matches([' ', '\t', '>']);
            let ch = markup.as_bytes()[0];
            let len = marker.bytes().take_while(|&b| b == ch).count();
            let marker_start = range.start + line_start + line.len() - marker.len();
            (marker_start >= text_end && len >= markup.len()
                && marker[len..].trim_matches([' ', '\t']).is_empty())
                .then_some(line_start)
        });
        let before_closer = match closer {
            Some(start) => &raw[..start],
            None => {
                // The model trims trailing line breaks from its slots. At
                // EOF any remaining breaks can still belong to the fence.
                let end = range.end.max(text_end);
                let tail = &markdown[end..];
                let end = if tail.trim_matches(['\r', '\n']).is_empty() {
                    markdown.len()
                } else {
                    end
                };
                &markdown[range.start..end]
            }
        };
        found = Some(FenceSource {
            start: range.start,
            before_closer,
            text,
            markup,
            opener_eol,
            closer: closer.map(|start| {
                (&trimmed[start..], line_ending(&markdown[range.start + trimmed.len()..]))
            }),
        });
    }
    found
}

/// The column behind `text` that starts in column `from`: a tab goes on to the
/// next multiple of four.
pub(crate) fn column_after(from: usize, text: &str) -> usize {
    text.chars().fold(from, |col, ch| col + if ch == '\t' { 4 - (col % 4) } else { 1 })
}

fn strip_quote_prefixes(mut line: &str, depth: usize) -> Option<&str> {
    for _ in 0..depth {
        let rest = line.trim_start_matches([' ', '\t']).strip_prefix('>')?;
        line = rest.strip_prefix([' ', '\t']).unwrap_or(rest);
    }
    Some(line)
}

fn matches_container_source(
    markdown: &str,
    range_start: usize,
    raw: &str,
    source: &str,
    quote_depth: usize,
) -> bool {
    let line_start = markdown[..range_start].rfind('\n').map_or(0, |k| k + 1);
    let first_prefix = &markdown[line_start..range_start];
    let Some(after_quotes) = strip_quote_prefixes(first_prefix, quote_depth) else {
        return false;
    };
    let list_cols = column_after(0, after_quotes);
    let mut raw_lines = raw.lines();
    let mut source_lines = source.lines();
    let Some(raw_first) = raw_lines.next() else {
        return false;
    };
    let Some(source_first) = source_lines.next() else {
        return false;
    };
    let strip_cols = if raw_first == source_first {
        list_cols
    } else if let Some(lead) = source_first.strip_suffix(raw_first)
        && lead.len() <= 3
        && lead.bytes().all(|b| b == b' ')
        && list_cols >= lead.len()
    {
        list_cols - lead.len()
    } else {
        return false;
    };
    if quote_depth == 0 && strip_cols == 0 {
        return false;
    }
    if raw_lines.clone().count() != source_lines.clone().count() {
        return false;
    }
    let mut buf = String::new();
    raw_lines.zip(source_lines).all(|(line, expected)| {
        let Some(rest) = strip_quote_prefixes(line, quote_depth) else {
            return false;
        };
        if strip_cols > 0 {
            buf.clear();
            crate::read::push_stripped_cols(&mut buf, rest, strip_cols, false);
            buf == expected
        } else {
            rest == expected
        }
    })
}

/// Extracts the editable body text of a code block together with per-character
/// `(body_range, source_range)` byte pairs relative to `source`, preserving
/// exact offsets across stripped indentation and `\r\n` / `\n` line endings.
pub fn body_char_spans(
    source: &str,
) -> Option<(String, Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>)> {
    if source.is_empty() {
        return None;
    }
    let (raw, extra_nl) = match source.strip_suffix('\n') {
        Some(rest) => (rest, true),
        None => (source, false),
    };
    let mut lines: Vec<(usize, usize, usize)> = Vec::new();
    let mut pos = 0usize;
    for part in raw.split('\n') {
        let start = pos;
        let content_end = if part.ends_with('\r') {
            start + part.len() - 1
        } else {
            start + part.len()
        };
        let line_end = (start + part.len() + 1).min(raw.len());
        lines.push((start, content_end, line_end));
        pos = start + part.len() + 1;
    }

    let first = lines.first().map(|&(s, ce, _)| &raw[s..ce]).unwrap_or("");
    let indent = first.len() - first.trim_start_matches(' ').len();
    let after_indent = &first[indent..];

    let mut body_range = 0..lines.len();
    let mut fenced_indent: Option<usize> = None;
    if indent <= 3 {
        let fence_ch = after_indent.as_bytes().first().copied();
        if matches!(fence_ch, Some(b'`') | Some(b'~')) {
            let ch = fence_ch.unwrap() as char;
            let fence_len = after_indent.bytes().take_while(|&b| b as char == ch).count();
            let info = &after_indent[fence_len..];
            if fence_len >= 3 && (ch == '~' || !info.contains('`')) {
                let mut end = lines.len();
                if end > 1 {
                    let (ls, ce, _) = lines[end - 1];
                    let last = &raw[ls..ce];
                    let li = last.len() - last.trim_start_matches(' ').len();
                    let lt = &last[li..];
                    if li <= 3 {
                        let close_len = lt.bytes().take_while(|&b| b as char == ch).count();
                        if close_len >= fence_len && lt[close_len..].trim().is_empty() {
                            end -= 1;
                        }
                    }
                }
                body_range = 1..end;
                fenced_indent = Some(indent);
            }
        }
    }

    let mut text = String::new();
    let mut spans = Vec::new();
    let mut prev_eol: Option<std::ops::Range<usize>> = None;
    for &(ls, ce, le) in &lines[body_range] {
        if let Some(eol_r) = prev_eol.take() {
            let t0 = text.len();
            text.push('\n');
            spans.push((t0..text.len(), eol_r));
        }
        let line_str = &raw[ls..ce];
        let stripped_bytes = match fenced_indent {
            Some(ind) => line_str.bytes().take(ind).take_while(|&b| b == b' ').count(),
            None => line_str.len() - strip_indent_4(line_str).len(),
        };
        let body_start = ls + stripped_bytes;
        for (rel_i, ch) in raw[body_start..ce].char_indices() {
            let t0 = text.len();
            text.push(ch);
            let s0 = body_start + rel_i;
            spans.push((t0..text.len(), s0..s0 + ch.len_utf8()));
        }
        prev_eol = Some(ce..le);
    }
    if extra_nl {
        let t0 = text.len();
        text.push('\n');
        spans.push((t0..text.len(), raw.len()..source.len()));
    }
    Some((text, spans))
}

fn reads_as_code(text: &str, node: &CodeBlock) -> Option<String> {
    let blocks = parse_blocks(text);
    let [Block::Raw { source, kind: RawKind::Code }] = blocks.as_slice() else {
        return None;
    };
    (parse(source).as_ref() == Some(node)).then(|| source.clone())
}

fn is_four_col_indent(s: &str) -> bool {
    let mut cols = 0usize;
    for ch in s.chars() {
        match ch {
            ' ' => {
                cols += 1;
                if cols >= 4 {
                    return true;
                }
            }
            '\t' => return true,
            _ => return false,
        }
    }
    false
}

/// Line-level splice for indented code blocks that keeps untouched lines'
/// exact original tab/space prefixes and CRLF/LF line endings.
fn splice_indented(origin_source: &str, origin_text: &str, node_text: &str) -> Option<String> {
    if origin_source.ends_with('\n') {
        return None;
    }
    let mut src_lines: Vec<(&str, &str, &str)> = Vec::new();
    let mut at = 0usize;
    for raw in origin_source.split('\n') {
        let has_lf = at + raw.len() < origin_source.len();
        let (content, eol) = if let Some(no_cr) = raw.strip_suffix('\r') {
            (no_cr, if has_lf { "\r\n" } else { "\r" })
        } else {
            (raw, if has_lf { "\n" } else { "" })
        };
        let stripped = strip_indent_4(content);
        let prefix = &content[..content.len() - stripped.len()];
        src_lines.push((prefix, stripped, eol));
        at += raw.len() + usize::from(has_lf);
    }
    let orig_lines: Vec<&str> = origin_text.split('\n').collect();
    let node_lines: Vec<&str> = node_text.split('\n').collect();
    if src_lines.len() != orig_lines.len() {
        return None;
    }

    let min_len = orig_lines.len().min(node_lines.len());
    let mut pref = 0usize;
    while pref < min_len && orig_lines[pref] == node_lines[pref] {
        pref += 1;
    }
    let mut suff = 0usize;
    while pref + suff < min_len
        && orig_lines[orig_lines.len() - 1 - suff] == node_lines[node_lines.len() - 1 - suff]
    {
        suff += 1;
    }

    let default_eol = if origin_source.contains("\r\n") { "\r\n" } else { "\n" };
    let default_prefix = src_lines
        .get(pref..)
        .into_iter()
        .flatten()
        .chain(src_lines.iter())
        .find_map(|&(p, _, _)| is_four_col_indent(p).then_some(p))
        .unwrap_or("    ");

    let mut out_parts: Vec<(String, &str)> = Vec::with_capacity(node_lines.len());
    for &(p, body, eol) in &src_lines[..pref] {
        out_parts.push((format!("{p}{body}"), eol));
    }
    let orig_mid_end = src_lines.len() - suff;
    let node_mid_end = node_lines.len() - suff;
    for (rel, &body) in node_lines[pref..node_mid_end].iter().enumerate() {
        let orig_ix = pref + rel;
        let in_mid = orig_ix < orig_mid_end;
        let prefix = if body.is_empty() && orig_ix + 1 < node_lines.len() {
            ""
        } else if in_mid && is_four_col_indent(src_lines[orig_ix].0) {
            src_lines[orig_ix].0
        } else {
            default_prefix
        };
        let eol = if in_mid && !src_lines[orig_ix].2.is_empty() {
            src_lines[orig_ix].2
        } else {
            default_eol
        };
        out_parts.push((format!("{prefix}{body}"), eol));
    }
    for &(p, body, eol) in &src_lines[orig_mid_end..] {
        out_parts.push((format!("{p}{body}"), eol));
    }

    let mut out = String::with_capacity(origin_source.len() + node_text.len());
    for (i, (line, eol)) in out_parts.iter().enumerate() {
        out.push_str(line);
        if i + 1 < out_parts.len() {
            out.push_str(if eol.is_empty() { default_eol } else { eol });
        }
    }
    Some(out)
}

/// Electron's `merge` for a touched `code_block`: carries edits onto the
/// original source (preserving indented code when possible) when the spliced
/// text reads back as the exact edited block; else writes it whole.
pub fn merge_code(origin_source: &str, origin: &CodeBlock, node: &CodeBlock) -> String {
    if origin == node {
        return origin_source.to_string();
    }
    if origin.markup.is_empty()
        && node.markup.is_empty()
        && node.params.is_empty()
        && let Some(cand) = splice_indented(origin_source, &origin.text, &node.text)
        && let Some(parsed_source) = reads_as_code(&cand, node)
    {
        return parsed_source;
    }
    let before = origin.to_markdown();
    let after = node.to_markdown();
    // Indented code: lined up as indented text, so a new line gets its indent.
    let indent = |t: &str| t.split('\n').map(|l| if l.is_empty() { String::new() } else { format!("    {l}") }).collect::<Vec<_>>().join("\n");
    let indented = (origin_source.starts_with("    ") || origin_source.starts_with('\t')).then(|| (indent(&origin.text), indent(&node.text)));
    for (b, a) in indented.iter().chain([&(before, after.clone())]) {
        for cand in splices(origin_source, b, a) {
            if let Some(parsed_source) = reads_as_code(&cand, node) {
                return parsed_source;
            }
        }
    }
    after
}

fn code_origin(doc: &Document, path: &TextPath, now: &CodeBlock) -> Option<(String, CodeBlock)> {
    if path.steps.is_empty() {
        let k = doc.blocks.get(path.block)?.origin?;
        let slot = doc.slots().get(k)?;
        if let (Block::Raw { kind: RawKind::Code, .. }, Some(text)) = (&slot.node, &slot.text) {
            return parse(text).map(|orig| (text.clone(), orig));
        }
        None
    } else {
        let Some(Block::Raw { source, kind: RawKind::Code }) = doc.node(path) else {
            return None;
        };
        let raw = source.strip_suffix('\n').unwrap_or(source);
        Some((raw.to_string(), now.clone()))
    }
}

impl Document {
    /// Whether `p` addresses an editable code block.
    pub fn is_code(&self, p: &TextPath) -> bool {
        p.cell.is_none()
            && matches!(
                self.node(p),
                Some(Block::Raw { source, kind: RawKind::Code }) if parse(source).is_some()
            )
    }

    /// The parsed code block at `p`, if `p` addresses one.
    pub fn code_at(&self, p: &TextPath) -> Option<CodeBlock> {
        if p.cell.is_some() {
            return None;
        }
        match self.node(p) {
            Some(Block::Raw { source, kind: RawKind::Code }) => parse(source),
            _ => None,
        }
    }

    /// A code block of the note, or a code box lent from a raw block's reading.
    pub fn code_shown_at_with(
        &self,
        p: &TextPath,
        read: impl FnMut(&TextPath, RawKind, &str) -> std::rc::Rc<crate::rawview::RawTexts>,
    ) -> Option<CodeShown> {
        if let Some(cb) = self.code_at(p) {
            return Some(CodeShown::from_block(cb));
        }
        let (_, number, texts) = self.raw_text_at_with(p, read)?;
        CodeShown::from_raw(texts, number)
    }

    /// A code block of the note, or a code box lent from a raw block's reading.
    pub fn code_shown_at(&self, p: &TextPath) -> Option<CodeShown> {
        self.code_shown_at_with(p, |_, kind, source| {
            crate::read::with_ref_defs_arc(self.ref_defs_arc(), || crate::rawview::raw_texts_cached(kind, source))
        })
    }

    pub(crate) fn code_flat(&self, p: &TextPath) -> Option<Flat> {
        Some(Flat::from_code(&self.code_at(p)?.text))
    }

    /// Replaces the text inside the code block at `p`, updating its Markdown
    /// source as Electron writes it; returns `false` if unchanged.
    pub fn set_code_text(&mut self, p: &TextPath, text: &str) -> bool {
        let Some(now) = self.code_at(p) else {
            return false;
        };
        if now.text == text {
            return false;
        }
        let origin = code_origin(self, p, &now);
        let keep_orig_fence = origin.as_ref().is_some_and(|(_, o)| {
            o.markup.chars().next() == now.markup.chars().next()
        });
        let next = CodeBlock {
            markup: if keep_orig_fence {
                origin.as_ref().unwrap().1.markup.clone()
            } else {
                now.markup
            },
            params: now.params,
            text: text.to_string(),
        };
        let mut written = match origin {
            Some((orig_src, orig)) => merge_code(&orig_src, &orig, &next),
            None => next.to_markdown(),
        };
        if next.text.ends_with('\n') {
            written.push('\n');
        }
        if let Some(Block::Raw { source, .. }) = self.node_mut(p) {
            *source = written;
            true
        } else {
            false
        }
    }

    /// Updates the info string (`params`, e.g., language) of the code block at `p`,
    /// preserving the body and fence style byte-for-byte when possible.
    /// Returns `false` if unchanged or `p` is not a code block.
    pub fn set_code_params(&mut self, p: &TextPath, params: &str) -> bool {
        let params = params.trim();
        let Some(now) = self.code_at(p) else {
            return false;
        };
        if now.params == params {
            return false;
        }
        let Some(Block::Raw { source, kind: RawKind::Code }) = self.node(p) else {
            return false;
        };
        let (raw, extra_nl) = match source.strip_suffix('\n') {
            Some(rest) => (rest, true),
            None => (source.as_str(), false),
        };
        let line0_end = raw.find(['\r', '\n']).unwrap_or(raw.len());
        let first = &raw[..line0_end];
        let indent = first.len() - first.trim_start_matches(' ').len();
        let after_indent = &first[indent..];
        let is_fenced = indent <= 3
            && matches!(after_indent.as_bytes().first(), Some(b'`' | b'~'))
            && {
                let ch = after_indent.as_bytes()[0];
                let flen = after_indent.bytes().take_while(|&b| b == ch).count();
                let info = &after_indent[flen..];
                flen >= 3 && (ch == b'~' || !info.contains('`'))
            };

        let mut written = if is_fenced {
            let ch = after_indent.as_bytes()[0] as char;
            let flen = after_indent.bytes().take_while(|&b| b as char == ch).count();
            if ch == '`' && params.contains('`') {
                CodeBlock {
                    markup: "~".repeat(flen.max(3)),
                    params: params.to_string(),
                    text: now.text.clone(),
                }
                .to_markdown()
            } else {
                let mut out = String::with_capacity(raw.len() + params.len());
                out.push_str(&raw[..indent + flen]);
                out.push_str(params);
                out.push_str(&raw[line0_end..]);
                out
            }
        } else {
            if params.is_empty() {
                return false;
            }
            CodeBlock {
                markup: "```".to_string(),
                params: params.to_string(),
                text: now.text.clone(),
            }
            .to_markdown()
        };
        if extra_nl && !written.ends_with('\n') {
            written.push('\n');
        }
        if let Some(Block::Raw { source, .. }) = self.node_mut(p) {
            *source = written;
            true
        } else {
            false
        }
    }

    /// Enter at the end of a paragraph reading ```` ```lang ```` or `~~~lang`
    /// turns it into an empty code block (`src/rich/editor.js::blockOnEnter`).
    pub fn enter_code_block(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        let text = crate::rules::paragraph_enter_text(self, caret)?;
        let fence = if text.starts_with("```") {
            "```"
        } else if text.starts_with("~~~") {
            "~~~"
        } else {
            return None;
        };
        let params = &text[3..];
        if !params.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '#' | '.' | '-')) {
            return None;
        }
        let source = format!("{fence}{params}\n{fence}");
        if let Some(node) = self.node_mut(p) {
            *node = Block::Raw { source, kind: RawKind::Code };
        }
        if p.steps.is_empty() {
            if let Some(entry) = self.blocks.get_mut(p.block) {
                entry.origin = None;
            }
        }
        Some(Caret { path: p.clone(), at: 0 })
    }

    /// Leaves the code block at `caret.path` by creating an empty paragraph
    /// right after it (Electron's `exitCode`, bound to Shift+Enter / Mod-Enter).
    pub fn exit_code(&mut self, caret: &Caret) -> Option<Caret> {
        let p = &caret.path;
        if !self.is_code(p) {
            return None;
        }
        match p.steps.last() {
            None => {
                let next_block = p.block + 1;
                self.blocks.insert(
                    next_block,
                    Entry {
                        block: Block::empty_paragraph(),
                        origin: None,
                    },
                );
                Some(Caret {
                    path: TextPath::top(next_block),
                    at: 0,
                })
            }
            Some(&Step::List(item_ix, child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Block::List { items, .. } = block_at_mut(&mut self.blocks[p.block].block, parent)? else {
                    return None;
                };
                items.get_mut(item_ix)?.blocks.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::List(_, c)) = next.steps.last_mut() {
                    *c += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
            Some(&Step::Quote(child_ix) | &Step::Details(child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Some(children) = crate::edit::seq_mut(block_at_mut(&mut self.blocks[p.block].block, parent)?) else {
                    return None;
                };
                children.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::Quote(i) | Step::Details(i)) = next.steps.last_mut() {
                    *i += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
            Some(&Step::Column(col_ix, child_ix)) => {
                let parent = &p.steps[..p.steps.len() - 1];
                let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[p.block].block, parent) else {
                    return None;
                };
                cols.get_mut(col_ix)?.blocks.insert(child_ix + 1, Block::empty_paragraph());
                let mut next = p.clone();
                if let Some(Step::Column(_, i)) = next.steps.last_mut() {
                    *i += 1;
                }
                Some(Caret { path: next, at: 0 })
            }
        }
    }

    /// Pastes plain text verbatim into a code block, normalizing CRLF/CR to `\n`.
    pub(crate) fn paste_in_code(&mut self, caret: &Caret, text: &str) -> Caret {
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        let Some(mut f) = self.flat(&caret.path) else {
            return caret.clone();
        };
        let at = caret.at.min(f.text.len());
        f.insert(at, &clean);
        self.set_flat(&caret.path, &f);
        if self.flat(&caret.path).is_none() {
            return Caret { path: caret.path.clone(), at: 0 };
        }
        Caret {
            path: caret.path.clone(),
            at: at + clean.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_in_raw_html_is_shown_as_code_and_a_cell_there_knows_its_table() {
        let doc = Document::open(
            "<div>\n<p>Text</p>\n<pre><code class=\"language-rust\">let x = 1;</code></pre>\n<table><tr><th>A</th></tr><tr><td>cell</td></tr></table>\n</div>\n",
        );
        let raw = TextPath::top(0);
        let texts = doc.raw_texts(&raw).expect("its texts");
        let path_of = |text: &str| {
            let (number, _) = texts.in_order().find(|(_, t)| t.flat.text == text).expect("a text of it");
            Document::raw_html_path(&raw, number)
        };
        let code = path_of("let x = 1;");
        let shown = doc.code_shown_at(&code).expect("code");
        assert_eq!((shown.text(), shown.lang()), ("let x = 1;", Some("rust")));
        // It is not code of the note: nothing edits it.
        assert!(doc.code_at(&code).is_none() && !doc.is_code(&code));
        assert!(doc.code_shown_at(&path_of("Text")).is_none());
        assert_eq!(doc.cell_path(&path_of("Text")), None);
        let cell = doc.cell_path(&path_of("cell")).expect("a cell");
        assert_eq!(cell.cell, Some((1, 0)));
        assert!(cell.steps.starts_with(&raw.steps) && cell.steps.len() > raw.steps.len());
    }

    #[test]
    fn parses_fenced_and_indented_code_blocks() {
        let cb = parse("```rust\nfn main() {}\n```").unwrap();
        assert_eq!(cb.markup, "```");
        assert_eq!(cb.params, "rust");
        assert_eq!(cb.lang(), Some("rust"));
        assert_eq!(cb.text, "fn main() {}");

        let tilde = parse("~~~\nhello\n~~~").unwrap();
        assert_eq!(tilde.markup, "~~~");
        assert_eq!(tilde.params, "");
        assert_eq!(tilde.lang(), None);
        assert_eq!(tilde.text, "hello");

        let ind = parse("    let x = 1;\n    let y = 2;").unwrap();
        assert_eq!(ind.markup, "```");
        assert_eq!(ind.text, "let x = 1;\nlet y = 2;");
    }

    #[test]
    fn typing_enter_delete_and_paste_match_electron() {
        // Empty block + Enter
        let mut doc = Document::open("```rust\n```\n");
        let p = TextPath::top(0);
        let c = doc.enter(&Caret { path: p.clone(), at: 0 });
        assert_eq!(c, Caret { path: p.clone(), at: 1 });
        assert_eq!(doc.flat(&p).unwrap().text, "\n");
        assert_eq!(doc.save(), "```rust\n\n```\n");

        // abc + Enter + Enter + d
        let mut doc = Document::open("```rust\nabc\n```\n");
        let c = doc.enter(&Caret { path: p.clone(), at: 3 });
        assert_eq!(doc.save(), "```rust\nabc\n```\n");
        let c = doc.enter(&c);
        assert_eq!(doc.save(), "```rust\nabc\n\n```\n");
        let c = doc.insert_text(&c, "d");
        assert_eq!(c.at, 6);
        assert_eq!(doc.save(), "```rust\nabc\n\nd\n```\n");

        // Delete across lines
        doc.delete_range(&p, 3, 5);
        assert_eq!(doc.save(), "```rust\nabcd\n```\n");

        // Paste keeps newlines & verbatim Markdown syntax
        let mut doc = Document::open("```rust\nab\n```\n");
        let c = doc.paste(&Caret { path: p.clone(), at: 1 }, "\n**not bold**\n");
        assert_eq!(c.at, 1 + "\n**not bold**\n".len());
        assert_eq!(doc.save(), "```rust\na\n**not bold**\nb\n```\n");
    }

    #[test]
    fn fence_lengthens_when_code_contains_backtick_line() {
        let mut doc = Document::open("```\nfoo\n```\n");
        let p = TextPath::top(0);
        let c = doc.paste(&Caret { path: p.clone(), at: 3 }, "\n```\nbar");
        assert_eq!(c.at, "foo\n```\nbar".len());
        assert_eq!(doc.save(), "````\nfoo\n```\nbar\n````\n");

        // Removing the inner fence shortens back to original ```
        doc.delete_range(&p, 3, 7);
        assert_eq!(doc.save(), "```\nfoo\nbar\n```\n");
    }

    #[test]
    fn tilde_fence_and_info_string_preserved() {
        let mut doc = Document::open("~~~\nhello\n~~~\n");
        let p = TextPath::top(0);
        let c = doc.enter(&Caret { path: p.clone(), at: 5 });
        doc.insert_text(&c, "world");
        assert_eq!(doc.save(), "~~~\nhello\nworld\n~~~\n");

        let mut doc = Document::open("```rust title=\"a\"\nfn f() {}\n```\n");
        doc.delete_range(&p, 3, 4);
        doc.insert_text(&Caret { path: p.clone(), at: 3 }, "g");
        assert_eq!(doc.save(), "```rust title=\"a\"\nfn g() {}\n```\n");
    }

    #[test]
    fn indented_code_edits_in_place_and_keeps_its_form_on_newline() {
        let mut doc = Document::open("    let x = 1;\n    let y = 2;\n");
        let p = TextPath::top(0);
        doc.insert_text(&Caret { path: p.clone(), at: 9 }, "0");
        assert_eq!(doc.save(), "    let x = 10;\n    let y = 2;\n");

        let mut doc = Document::open("    let x = 1;\n    let y = 2;\n");
        let c = doc.enter(&Caret { path: p.clone(), at: 10 });
        doc.insert_text(&c, "let z = 3;");
        // Review item 28: the new line is indented, the others untouched.
        assert_eq!(doc.save(), "    let x = 1;\n    let z = 3;\n    let y = 2;\n");
    }

    #[test]
    fn enter_in_code_keeps_the_blanks_the_line_begins_with() {
        let p = TextPath::top(0);
        for (source, at, caret, saved) in [
            ("```\n    foo\n```\n", 7, 12, "```\n    foo\n    x\n```\n"),
            ("```\n\tfoo bar\n```\n", 5, 7, "```\n\tfoo \n\txbar\n```\n"),
            // Only the blanks before the caret.
            ("```\n    foo\n```\n", 2, 5, "```\n  \n  x  foo\n```\n"),
            ("```\nfoo\n```\n", 3, 4, "```\nfoo\nx\n```\n"),
        ] {
            let mut doc = Document::open(source);
            let c = doc.enter(&Caret { path: p.clone(), at });
            assert_eq!(c.at, caret, "{source:?} at {at}");
            doc.insert_text(&c, "x");
            assert_eq!(doc.save(), saved, "{source:?} at {at}");
        }
        // The properties' source has no such rule.
        let mut doc = Document::open("---\na:\n  - b\n---\n");
        let at = doc.flat(&p).unwrap().text.find("- b").unwrap() + 3;
        assert_eq!(doc.enter(&Caret { path: p, at }).at, at + 1);
    }

    #[test]
    fn exit_code_creates_paragraph_after_block() {
        let mut doc = Document::open("```rust\nlet a = 1;\n```\n\nafter\n");
        let c = doc.exit_code(&Caret { path: TextPath::top(0), at: 4 }).unwrap();
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        doc.insert_text(&c, "mid");
        assert_eq!(doc.save(), "```rust\nlet a = 1;\n```\n\nmid\n\nafter\n");
    }

    #[test]
    fn body_char_spans_never_match_fence_label_and_handle_crlf_and_indent() {
        let fence_same = "```js\njs\n```";
        let (text, spans) = body_char_spans(fence_same).unwrap();
        assert_eq!(text, "js");
        assert_eq!(spans[0].1, 6..7);
        assert_eq!(spans[1].1, 7..8);

        let crlf = "  ```js\r\n  foo\r\n  bar\r\n  ```";
        let (text2, spans2) = body_char_spans(crlf).unwrap();
        assert_eq!(text2, "foo\nbar");
        assert_eq!(&crlf[spans2[0].1.clone()], "f");
        assert_eq!(&crlf[spans2[3].1.clone()], "\r\n");
        assert_eq!(&crlf[spans2[4].1.clone()], "b");

        let indented = "    alpha\r\n\tbeta";
        let (text3, spans3) = body_char_spans(indented).unwrap();
        assert_eq!(text3, "alpha\nbeta");
        assert_eq!(&indented[spans3[0].1.clone()], "a");
        assert_eq!(&indented[spans3[6].1.clone()], "b");
    }

    #[test]
    fn indented_code_splice_preserves_tab_space_prefixes_and_crlf() {
        // Tab-indented block preserves \t on untouched and edited lines.
        let mut doc = Document::open("\tlet a = 1;\n\tlet b = 2;\n\tlet c = 3;\n");
        let p = TextPath::top(0);
        doc.insert_text(&Caret { path: p.clone(), at: 20 }, "0");
        assert_eq!(doc.save(), "\tlet a = 1;\n\tlet b = 20;\n\tlet c = 3;\n");

        // Mixed \t and 4-space prefixes stay intact on untouched sibling lines.
        let mut doc = Document::open("\tfirst\n    second\n\tthird\n");
        doc.insert_text(&Caret { path: p.clone(), at: 12 }, "!");
        assert_eq!(doc.save(), "\tfirst\n    second!\n\tthird\n");

        // CRLF indented code preserves \r\n line endings.
        let mut doc = Document::open("\talpha\r\n\tbeta\r\n    gamma\r\n");
        doc.insert_text(&Caret { path: p, at: 10 }, "!");
        assert_eq!(doc.save(), "\talpha\r\n\tbeta!\r\n    gamma\r\n");
    }

    #[test]
    fn set_code_params_preserves_body_fence_and_crlf_and_survives_edits() {
        let p = TextPath::top(0);

        // Backtick fence keeps fence length, indent, body, and trailing blank line.
        let mut doc = Document::open("Before.\n\n  ````js title=\"x\"\n  const a = 1;\n  ````\n\nAfter.\n");
        let p1 = TextPath::top(1);
        assert!(doc.set_code_params(&p1, "python"));
        assert_eq!(doc.save(), "Before.\n\n  ````python\n  const a = 1;\n  ````\n\nAfter.\n");
        // No-op when unchanged.
        assert!(!doc.set_code_params(&p1, "  python  "));
        // Editing code text afterwards must keep the new language, not revert to origin `js`.
        doc.insert_text(&Caret { path: p1.clone(), at: 12 }, "\nlet b = 2;");
        assert!(doc.save().starts_with("Before.\n\n  ````python\n"), "saved={}", doc.save());

        // Tilde fence + CRLF preserved.
        let mut doc = Document::open("~~~\r\nhello\r\n~~~\r\n");
        assert!(doc.set_code_params(&p, "rust"));
        assert_eq!(doc.save(), "~~~rust\r\nhello\r\n~~~\r\n");

        // Clearing params on fenced block removes info string cleanly.
        assert!(doc.set_code_params(&p, ""));
        assert_eq!(doc.save(), "~~~\r\nhello\r\n~~~\r\n");

        // Backtick in new info string switches backtick fence to tilde fence.
        let mut doc = Document::open("```js\ncode\n```\n");
        assert!(doc.set_code_params(&p, "md `tag`"));
        assert_eq!(doc.save(), "~~~md `tag`\ncode\n~~~\n");

        // Indented block converts to fenced when given a language; ignores empty.
        let mut doc = Document::open("    let x = 1;\n");
        assert!(!doc.set_code_params(&p, ""));
        assert!(doc.set_code_params(&p, "rust"));
        assert_eq!(doc.save(), "```rust\nlet x = 1;\n```\n");
    }

    #[test]
    fn fence_source_matches_stripped_code_inside_lists_and_quotes() {
        let simple = "- item\n  ```rust\n  let a = 1;\n  ```\n";
        let simple_fence = fence_source(simple, &(0..simple.len()), "```rust\nlet a = 1;\n```", 0).unwrap();
        assert!(simple_fence.closer.is_some());
        assert_eq!(simple_fence.text, "let a = 1;\n");

        let nested = "- outer\n  - inner\n    ```rust\n    let a = 1;\n    ```\n";
        let nested_fence = fence_source(nested, &(0..nested.len()), "```rust\nlet a = 1;\n```", 0).unwrap();
        assert!(nested_fence.closer.is_some());
        assert_eq!(nested_fence.text, "let a = 1;\n");

        let quoted_crlf = "> - item\r\n>   ```rust\r\n>   let a = 1;\r\n>   ```\r\n";
        let quoted_fence = fence_source(quoted_crlf, &(0..quoted_crlf.len()), "```rust\nlet a = 1;\n```", 1).unwrap();
        assert!(quoted_fence.closer.is_some());
        assert_eq!(quoted_fence.text, "let a = 1;\n");

        let tabbed = "- Item\n\n  ```text\n  sample\n\tmore\n";
        let tabbed_fence = fence_source(tabbed, &(0..tabbed.len()), "```text\nsample\n  more", 0).unwrap();
        assert!(tabbed_fence.closer.is_none());
    }
}
