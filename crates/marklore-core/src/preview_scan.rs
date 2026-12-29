//! Fast line-index and raw target-window scanner for large link previews.
//!
//! Lets cold previews >= `PARTIAL_THRESHOLD_BYTES` locate `#L<n>C<c>`, `#heading`,
//! `#^block-id`, and `<a id/name>` targets and slice a local block window around
//! the target without running full-document `pulldown_cmark` parsing on the first frame.

use crate::backlinks::parse_line_col_anchor;
use crate::slug::Slugger;

/// Files smaller than 32 KiB parse quickly in full without slicing.
pub const PARTIAL_THRESHOLD_BYTES: usize = 32 * 1024;
const BEFORE_BLANK_GAPS: usize = 12;
const AFTER_BLANK_GAPS: usize = 40;
const MIN_BEFORE_BYTES: usize = 2 * 1024;
const MIN_AFTER_BYTES: usize = 12 * 1024;
const MAX_WINDOW_BYTES: usize = 48 * 1024;

/// Byte offsets of every 1-based line in the BOM-stripped body of a note.
#[derive(Debug, Clone)]
pub struct LineStarts {
    offsets: Vec<usize>,
    bom_len: usize,
    text_len: usize,
}

impl LineStarts {
    /// Scans `source` once to record every line's starting byte offset in the BOM-stripped body.
    pub fn new(source: &str) -> Self {
        let bom_len = if source.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            0
        };
        let body = &source[bom_len..];
        let mut offsets = Vec::with_capacity((body.len() / 40).max(16));
        offsets.extend(crate::properties::line_ranges(body).map(|(line, _)| line.start));
        Self {
            offsets,
            bom_len,
            text_len: body.len(),
        }
    }

    pub fn line_count(&self) -> usize {
        self.offsets.len()
    }

    pub fn bom_len(&self) -> usize {
        self.bom_len
    }

    /// The raw byte range of a line inside the body, excluding its line break.
    fn line_body_range(&self, body: &str, line_1: usize) -> Option<(usize, usize)> {
        if line_1 == 0 || line_1 > self.offsets.len() {
            return None;
        }
        let start = self.offsets[line_1 - 1];
        let raw_end = if line_1 < self.offsets.len() {
            self.offsets[line_1] - 1
        } else {
            self.text_len
        };
        let end = if raw_end > start && body.as_bytes().get(raw_end - 1) == Some(&b'\r') {
            raw_end - 1
        } else {
            raw_end
        };
        Some((start, end))
    }

    /// Returns the 1-based line text (without trailing `\r` or `\n`).
    pub fn line_slice<'a>(&self, source: &'a str, line_1: usize) -> Option<&'a str> {
        let body = &source[self.bom_len..];
        let (start, end) = self.line_body_range(body, line_1)?;
        Some(&body[start..end])
    }

    /// Returns `true` when 1-based `(line, col)` lies within `source` (`col` in UTF-16 units, up to the end of the line).
    pub fn line_col_in_range(&self, source: &str, line: usize, col: usize) -> bool {
        if line == 0 || col == 0 {
            return false;
        }
        let Some(row) = self.line_slice(source, line) else {
            return false;
        };
        col <= row.encode_utf16().count() + 1
    }

    /// Byte offset inside the BOM-stripped body for 1-based `(line, col)` (UTF-16 units), matching
    /// `backlinks::line_col_byte`.
    pub fn line_col_byte(&self, source: &str, line: usize, col: usize) -> Option<usize> {
        let body = &source[self.bom_len..];
        let line_1 = line.max(1).min(self.offsets.len());
        let (start, end) = self.line_body_range(body, line_1)?;
        let row = &body[start..end];
        let mut units = 0usize;
        let mut off = 0usize;
        for ch in row.chars() {
            if units + 1 >= col.max(1) {
                break;
            }
            units += ch.len_utf16();
            off += ch.len_utf8();
        }
        Some(start + off)
    }

    /// Returns the 1-based line containing `body_byte`.
    pub fn line_of_byte(&self, body_byte: usize) -> usize {
        self.offsets
            .partition_point(|&off| off <= body_byte)
            .clamp(1, self.offsets.len())
    }
}

/// A local slice of a large note ready for fast first-frame `Document::open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewSlice<'a> {
    pub text: &'a str,
    pub start_line: usize,
    pub target_line: Option<usize>,
    /// The scanner found a heading whose slug was numbered as a repeat.
    pub duplicate_heading_hit: bool,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Outcome of `slice_for_preview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanResult<'a> {
    Slice(PreviewSlice<'a>),
    OutOfRange(PreviewSlice<'a>),
    FallbackFull,
}

#[derive(Clone, Copy)]
enum AnchorHit {
    Line(usize),
    DuplicateHeadingLine(usize),
}

/// Slices a local block window around `anchor` (or the top of the document) when
/// `source.len() >= PARTIAL_THRESHOLD_BYTES`. Returns `FallbackFull` for small files
/// or anchors not found by the raw scanner.
pub fn slice_for_preview<'a>(source: &'a str, anchor: Option<&str>) -> ScanResult<'a> {
    if source.len() < PARTIAL_THRESHOLD_BYTES {
        return ScanResult::FallbackFull;
    }
    let starts = LineStarts::new(source);
    let body = &source[starts.bom_len..];
    let anchor = anchor.map(str::trim).filter(|s| !s.is_empty());

    let Some(anchor) = anchor else {
        return ScanResult::Slice(slice_window(body, &starts, 1, None));
    };

    if let Some((line, col)) = parse_line_col_anchor(anchor) {
        if !starts.line_col_in_range(source, line, col) {
            return ScanResult::OutOfRange(slice_window(body, &starts, 1, None));
        }
        let target_byte = starts.line_col_byte(source, line, col).unwrap_or(0);
        let target_line = starts.line_of_byte(target_byte);
        return ScanResult::Slice(slice_window(body, &starts, target_line, Some(line)));
    }

    match find_raw_anchor_line(body, &starts, anchor) {
        Some(hit @ (AnchorHit::Line(line) | AnchorHit::DuplicateHeadingLine(line))) => {
            ScanResult::Slice(PreviewSlice {
                duplicate_heading_hit: matches!(hit, AnchorHit::DuplicateHeadingLine(_)),
                ..slice_window(body, &starts, line, Some(line))
            })
        }
        None => ScanResult::FallbackFull,
    }
}

pub(crate) fn fence_marker(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_start_matches(' ');
    let lead_spaces = line.len() - trimmed.len();
    if lead_spaces > 3 {
        return None;
    }
    let first = *trimmed.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let rest = &trimmed[count..];
    if first == b'`' && rest.as_bytes().contains(&b'`') {
        return None;
    }
    Some((first, count))
}

pub(crate) fn is_closing_fence(line: &str, ch: u8, min_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

/// Checks for explicit `<a id="...">` or `name='...'` attribute matching `anchor`
/// using the shared HTML tag/attribute reader in `rawview.rs`.
fn line_has_explicit_anchor(line: &str, anchor: &str) -> bool {
    crate::rawview::html_has_explicit_anchor(line, anchor)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContainerMarker {
    Quote,
    List,
}

/// Strips one leading blockquote (`>`) or list item (`-`, `*`, `+`, `1.`, `1)`)
/// marker after up to three leading spaces.
fn strip_container_marker(line: &str) -> Option<(ContainerMarker, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    if let Some(r) = trimmed.strip_prefix('>') {
        return Some((ContainerMarker::Quote, r.strip_prefix(' ').unwrap_or(r)));
    }
    if let Some(r) = trimmed.strip_prefix(['-', '*', '+']).filter(|r| r.starts_with([' ', '\t'])) {
        return Some((ContainerMarker::List, &r[1..]));
    }
    trimmed
        .find(|c: char| !c.is_ascii_digit())
        .filter(|&n| (1..=9).contains(&n))
        .and_then(|n| trimmed[n..].strip_prefix(['.', ')']))
        .filter(|r| r.starts_with([' ', '\t']))
        .map(|r| (ContainerMarker::List, &r[1..]))
}

/// A Setext heading nested inside a blockquote (`> A\n> ===`) or list item
/// (`- A\n  ===`).
fn nested_setext_heading(mut row: &str, mut next_row: &str) -> bool {
    let mut quoted = false;
    while let (Some((ContainerMarker::Quote, r)), Some((ContainerMarker::Quote, nr))) =
        (strip_container_marker(row), strip_container_marker(next_row))
    {
        row = r;
        next_row = nr;
        quoted = true;
    }
    if quoted && !row.trim().is_empty() && is_setext_underline(next_row) {
        return true;
    }
    let list_body = matches!(strip_container_marker(row), Some((ContainerMarker::List, r)) if !r.trim().is_empty())
        || (row.starts_with([' ', '\t']) && !row.trim().is_empty() && !row.trim_start().starts_with('>'));
    list_body && next_row.starts_with([' ', '\t']) && is_setext_underline(next_row.trim_start())
}

/// Whether `s` contains an HTML character entity (`&amp;`, `&#38;`, `&#x26;`),
/// which `raw_heading_plain` does not decode.
fn has_html_entity(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while let Some(rel) = s[i..].find('&') {
        let start = i + rel + 1;
        if let Some(end_rel) = s[start..].find(';') {
            let body = &bytes[start..start + end_rel];
            if (1..=32).contains(&body.len())
                && (body[0] == b'#' || body[0].is_ascii_alphabetic())
                && body.iter().skip(1).all(|b| b.is_ascii_alphanumeric())
            {
                return true;
            }
        }
        i = start;
    }
    false
}

/// An ATX heading after quote (`>`) or list item (`-`, `*`, `+`, `1.`, `1)`)
/// markers.
fn nested_atx_heading(line: &str) -> bool {
    let mut rest = line;
    let mut nested = false;
    while let Some((_, next)) = strip_container_marker(rest) {
        rest = next;
        nested = true;
    }
    nested && parse_atx_heading(rest).is_some()
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &trimmed[hashes..];
    if !after.is_empty() && !after.starts_with([' ', '\t']) {
        return None;
    }
    let content = after.trim();
    // Strip optional CommonMark closing `#` sequence preceded by whitespace.
    let no_close = content.trim_end_matches('#');
    let text = if no_close.len() < content.len()
        && (no_close.is_empty() || no_close.ends_with([' ', '\t']))
    {
        no_close.trim()
    } else {
        content
    };
    Some(text)
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let trimmed = trimmed.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    let first = trimmed.as_bytes()[0];
    (first == b'=' || first == b'-') && trimmed.bytes().all(|b| b == first)
}

/// Extracts approximate visible heading text from raw inline Markdown (`links.rs::heading_text`).
fn raw_heading_plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '`' => {
                let mut n = 1usize;
                while chars.peek() == Some(&'`') {
                    chars.next();
                    n += 1;
                }
                let mut found = false;
                let mut buf = String::new();
                while let Some(ch) = chars.next() {
                    if ch == '`' {
                        let mut m = 1usize;
                        while chars.peek() == Some(&'`') {
                            chars.next();
                            m += 1;
                        }
                        if m == n {
                            out.push_str(&buf);
                            found = true;
                            break;
                        }
                        for _ in 0..m {
                            buf.push('`');
                        }
                    } else {
                        buf.push(ch);
                    }
                }
                if !found {
                    for _ in 0..n {
                        out.push('`');
                    }
                    out.push_str(&buf);
                }
            }
            '<' => {
                // Skip raw inline HTML tags (`<a id="...">`, `</a>`, `<span>`) without dropping inner text.
                let mut skipped = String::new();
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == '>' {
                        closed = true;
                        break;
                    }
                    skipped.push(ch);
                }
                if !closed {
                    out.push('<');
                    out.push_str(&skipped);
                }
            }
            '[' => {
                // Link `[label](dest)` -> keep `label`.
                let mut label = String::new();
                let mut closed = false;
                for ch in chars.by_ref() {
                    if ch == ']' {
                        closed = true;
                        break;
                    }
                    label.push(ch);
                }
                if closed && chars.peek() == Some(&'(') {
                    let _ = chars.next();
                    let mut depth = 1usize;
                    for ch in chars.by_ref() {
                        if ch == '(' {
                            depth += 1;
                        } else if ch == ')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    out.push_str(&raw_heading_plain(&label));
                } else {
                    out.push('[');
                    out.push_str(&label);
                    if closed {
                        out.push(']');
                    }
                }
            }
            '*' | '_' | '~' => {
                // Keep literal `_` inside identifiers (`foo_bar`), strip emphasis wrappers only when flanking whitespace/edges.
                if c == '_' {
                    let prev_alnum = out.chars().next_back().is_some_and(char::is_alphanumeric);
                    let next_alnum = chars.peek().copied().is_some_and(char::is_alphanumeric);
                    if prev_alnum && next_alnum {
                        out.push('_');
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn find_raw_anchor_line(body: &str, starts: &LineStarts, anchor: &str) -> Option<AnchorHit> {
    let n_lines = starts.line_count();
    let block_id_target = anchor.strip_prefix('^').filter(|s| !s.is_empty());
    let suffix_pat = block_id_target.map(|id| format!("^{id}"));

    let mut slugger = Slugger::default();
    let mut ci_match: Option<AnchorHit> = None;
    let mut block_id_line: Option<usize> = None;

    let mut line_ix = crate::properties::front_lines(body) + 1;
    let mut fence: Option<(u8, usize)> = None;
    while line_ix <= n_lines {
        let (s, e) = starts.line_body_range(body, line_ix)?;
        let row = &body[s..e];

        if let Some((fch, flen)) = fence {
            if is_closing_fence(row, fch, flen) {
                fence = None;
            }
            line_ix += 1;
            continue;
        }
        if let Some((fch, flen)) = fence_marker(row) {
            fence = Some((fch, flen));
            line_ix += 1;
            continue;
        }

        // Check explicit `<a id=...>` or `<a name=...>`.
        if row.contains('<')
            && (line_has_explicit_anchor(row, anchor)
                || block_id_target.is_some_and(|id| line_has_explicit_anchor(row, id)))
        {
            return Some(AnchorHit::Line(line_ix));
        }

        // A heading in a quote or list item takes its place in the numbering
        // of repeats (`slug::for_each_heading`), which these lines cannot
        // follow: leave the rest to the full parse.
        if nested_atx_heading(row) {
            return None;
        }

        // Check ATX or Setext heading.
        let mut heading_src: Option<&str> = parse_atx_heading(row);
        if heading_src.is_none() && line_ix < n_lines && !row.trim().is_empty() {
            let (ns, ne) = starts.line_body_range(body, line_ix + 1)?;
            let next_row = &body[ns..ne];
            if nested_setext_heading(row, next_row) {
                return None;
            }
            if is_setext_underline(next_row) && !row.trim_start().starts_with('>') {
                heading_src = Some(row.trim());
            }
        }

        if let Some(h_raw) = heading_src {
            if has_html_entity(h_raw) {
                return None;
            }
            let label = raw_heading_plain(h_raw);
            // Lowercasing `Σ` depends on its neighbours, which the markup
            // just stripped may have been (`A*Σ`): leave it to the full parse.
            // `ς` lowercases to itself wherever it stands.
            if label != h_raw && h_raw.contains('Σ') {
                return None;
            }
            let (slug, duplicate) = slugger.next_repeat(&label);

            let hit = if duplicate {
                AnchorHit::DuplicateHeadingLine(line_ix)
            } else {
                AnchorHit::Line(line_ix)
            };
            if slug == anchor {
                return Some(hit);
            }
            if ci_match.is_none() && slug.eq_ignore_ascii_case(anchor) {
                ci_match = Some(hit);
            }
            // Headings can also carry a trailing `^block-id`.
            if block_id_line.is_none()
                && let Some(suf) = &suffix_pat
            {
                let trimmed = row.trim_end();
                if trimmed == suf
                    || trimmed
                        .strip_suffix(suf.as_str())
                        .is_some_and(|p| p.ends_with(char::is_whitespace))
                {
                    block_id_line = Some(line_ix);
                }
            }
        } else if block_id_line.is_none()
            && let Some(suf) = &suffix_pat
        {
            let trimmed = row.trim_end();
            if trimmed == suf
                || trimmed
                    .strip_suffix(suf.as_str())
                    .is_some_and(|p| p.ends_with(char::is_whitespace))
            {
                block_id_line = Some(line_ix);
            }
        }

        line_ix += 1;
    }

    ci_match.or_else(|| block_id_line.map(AnchorHit::Line))
}

fn line_fence_flags(body: &str, starts: &LineStarts, up_to_line: usize) -> Vec<bool> {
    let limit = up_to_line.min(starts.line_count());
    let mut in_fence = vec![false; limit + 1];
    let mut fence: Option<(u8, usize)> = None;
    for line in 1..=limit {
        let Some((s, e)) = starts.line_body_range(body, line) else {
            break;
        };
        let row = &body[s..e];
        if let Some((fch, flen)) = fence {
            in_fence[line] = true;
            if is_closing_fence(row, fch, flen) {
                fence = None;
            }
        } else if let Some((fch, flen)) = fence_marker(row) {
            in_fence[line] = true;
            fence = Some((fch, flen));
        }
    }
    in_fence
}

fn contains_ci_tag(row: &str, tag: &str) -> bool {
    if !row.contains('<') {
        return false;
    }
    row.to_ascii_lowercase().contains(tag)
}

fn find_enclosing_details_range(
    body: &str,
    starts: &LineStarts,
    target_line: usize,
) -> Option<(usize, usize)> {
    let n = starts.line_count();
    let mut stack: Vec<usize> = Vec::new();
    let mut best: Option<(usize, usize)> = None;
    let mut fence: Option<(u8, usize)> = None;
    for line in 1..=n {
        let Some((s, e)) = starts.line_body_range(body, line) else {
            break;
        };
        let row = &body[s..e];
        if let Some((fch, flen)) = fence {
            if is_closing_fence(row, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some((fch, flen)) = fence_marker(row) {
            fence = Some((fch, flen));
            continue;
        }
        if contains_ci_tag(row, "<details") {
            stack.push(line);
        }
        if contains_ci_tag(row, "</details>") {
            if let Some(open_line) = stack.pop()
                && open_line <= target_line
                && target_line <= line
            {
                best = Some((open_line, line));
            }
            if stack.is_empty() && line >= target_line {
                break;
            }
        }
    }
    best
}

fn slice_window<'a>(
    body: &'a str,
    starts: &LineStarts,
    center_line: usize,
    target_line: Option<usize>,
) -> PreviewSlice<'a> {
    let n = starts.line_count();
    let center_line = center_line.clamp(1, n);
    let details_span = find_enclosing_details_range(body, starts, center_line);

    let min_start = details_span.map_or(center_line, |(s, _)| s);
    let min_end = details_span.map_or(center_line, |(_, e)| e);

    // Find top-level boundary backward from `min_start`.
    let center_byte = starts.offsets[center_line - 1];
    let fence_scan_end = (min_end + 256).min(n);
    let in_fence = line_fence_flags(body, starts, fence_scan_end);

    let mut start_line = min_start;
    let mut blank_gaps = 0usize;
    let mut prev_blank = false;
    while start_line > 1 {
        let prev = start_line - 1;
        let row = starts
            .line_body_range(body, prev)
            .map(|(s, e)| &body[s..e])
            .unwrap_or("");
        let blank = row.trim().is_empty() && !in_fence.get(prev).copied().unwrap_or(false);
        let dist = center_byte.saturating_sub(starts.offsets[prev - 1]);
        if blank && !prev_blank {
            blank_gaps += 1;
            if (blank_gaps >= BEFORE_BLANK_GAPS && dist >= MIN_BEFORE_BYTES)
                || dist >= MAX_WINDOW_BYTES / 3
            {
                break;
            }
        }
        prev_blank = blank;
        start_line = prev;
    }
    // Never start inside a fenced block or quote/list continuation; snap back to nearest fence/blank start if needed.
    while start_line > 1 && in_fence.get(start_line - 1).copied().unwrap_or(false) {
        start_line -= 1;
    }
    if min_start > 1 && start_line == min_start {
        // Ensure at least the beginning of a fence/paragraph containing `center_line` is included.
        while start_line > 1 {
            let prev = start_line - 1;
            let row = starts
                .line_body_range(body, prev)
                .map(|(s, e)| &body[s..e])
                .unwrap_or("");
            if row.trim().is_empty() && !in_fence.get(prev).copied().unwrap_or(false) {
                break;
            }
            start_line = prev;
        }
    }

    let start_byte = starts.offsets[start_line - 1];

    // Forward expansion from `min_end` for at least one full preview viewport.
    let mut end_line = min_end;
    let mut fgaps = 0usize;
    let mut cur_blank = false;
    while end_line < n {
        let next = end_line + 1;
        let row = starts
            .line_body_range(body, next)
            .map(|(s, e)| &body[s..e])
            .unwrap_or("");
        let fenced = in_fence.get(next).copied().unwrap_or(false) || fence_marker(row).is_some();
        let blank = row.trim().is_empty() && !fenced;
        let window_bytes = starts.offsets[next - 1].saturating_sub(start_byte);
        if blank && !cur_blank {
            fgaps += 1;
            let after_bytes = starts.offsets[next - 1].saturating_sub(center_byte);
            if (fgaps >= AFTER_BLANK_GAPS && after_bytes >= MIN_AFTER_BYTES)
                || window_bytes >= MAX_WINDOW_BYTES
            {
                end_line = next;
                break;
            }
        }
        cur_blank = blank;
        end_line = next;
        if window_bytes >= MAX_WINDOW_BYTES * 2 && !fenced {
            break;
        }
    }
    // Close any open fence or details block that began inside `[start_line..end_line]`.
    while end_line < n {
        let row = starts
            .line_body_range(body, end_line)
            .map(|(s, e)| &body[s..e])
            .unwrap_or("");
        let next_fenced = in_fence.get(end_line + 1).copied().unwrap_or(false);
        if !next_fenced && row.trim().is_empty() {
            break;
        }
        if !next_fenced && starts.offsets[end_line].saturating_sub(start_byte) >= MAX_WINDOW_BYTES * 2 {
            break;
        }
        end_line += 1;
    }

    let end_byte = if end_line < n {
        starts.offsets[end_line]
    } else {
        body.len()
    };

    PreviewSlice {
        text: &body[start_byte..end_byte],
        start_line,
        target_line,
        duplicate_heading_hit: false,
        start_byte,
        end_byte,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad_doc(prefix_blocks: usize, body: &str, suffix_blocks: usize) -> String {
        let mut out = String::new();
        for i in 0..prefix_blocks {
            out.push_str(&format!(
                "Paragraph {i} filler text to push the document well past the partial scan threshold.\n\n"
            ));
        }
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
        for i in 0..suffix_blocks {
            out.push_str(&format!(
                "\nTail {i} filler text keeping trailing blocks outside the first slice window.\n"
            ));
        }
        assert!(out.len() >= PARTIAL_THRESHOLD_BYTES);
        out
    }

    #[test]
    fn line_starts_handles_bom_crlf_and_utf16_cols() {
        let src = "\u{feff}第一行\r\nsecond 😀 line\nthird";
        let ls = LineStarts::new(src);
        assert_eq!(ls.line_count(), 3);
        assert_eq!(ls.line_slice(src, 1), Some("第一行"));
        assert_eq!(ls.line_slice(src, 2), Some("second 😀 line"));
        assert_eq!(ls.line_slice(src, 3), Some("third"));
        let mixed = "first\rsecond\r\nthird";
        let starts = LineStarts::new(mixed);
        assert_eq!(starts.line_slice(mixed, 2), Some("second"));
        assert_eq!(starts.line_col_byte(mixed, 3, 1), Some(14));
        assert!(ls.line_col_in_range(src, 1, 4));
        assert!(!ls.line_col_in_range(src, 1, 5));
        assert!(!ls.line_col_in_range(src, 4, 1));
        // `😀` takes 2 UTF-16 code units; col 8 starts at `'😀'`, col 10 starts at `' '` after it.
        let b10 = ls.line_col_byte(src, 2, 10).unwrap();
        let body = &src[ls.bom_len()..];
        assert!(body[b10..].starts_with(" line"));
    }

    #[test]
    fn a_column_after_wide_characters_is_in_its_line() {
        let src = "😀😀猫\n";
        let ls = LineStarts::new(src);
        assert_eq!(ls.line_col_byte(src, 1, 5), src.find('猫'));
        assert!(ls.line_col_in_range(src, 1, 5));
        assert!(ls.line_col_in_range(src, 1, 6), "the end of the line");
        assert!(!ls.line_col_in_range(src, 1, 7));
    }

    #[test]
    fn stripped_markup_next_to_sigma_falls_back_to_full() {
        // Full parse: `a*σ` (not final) then `aς`; stripping `*` first would
        // make the first heading `aς` too.
        let md = format!("## A*Σ\n\n{}## Aς\n", "filler\n\n".repeat(4096));
        assert_eq!(slice_for_preview(&md, Some("aς")), ScanResult::FallbackFull);
        let doc = crate::doc::Document::open(&md);
        let ids: Vec<String> = crate::outline::extract_outline(&doc).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["aσ", "aς"]);
        // Without markup the scanner still resolves it.
        let md = format!("## AΣ x\n\n{}## Aς\n", "filler\n\n".repeat(4096));
        match slice_for_preview(&md, Some("aς")) {
            ScanResult::Slice(s) => assert_eq!(s.target_line, Some(8195)),
            other => panic!("unexpected {other:?}"),
        }
        // `ς` lowercases the same wherever it stands: no full parse for it.
        let md = format!("{}## **μέρος**\n", "filler\n\n".repeat(4096));
        match slice_for_preview(&md, Some("μέρος")) {
            ScanResult::Slice(s) => assert_eq!(s.target_line, Some(8193)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn headings_in_quotes_and_lists_fall_back_to_full() {
        for nested in ["> ## A", "- ## A", "1. > # A", "  > ## A"] {
            let md = format!("{nested}\n\n{}## A\n", "filler\n\n".repeat(4096));
            // `a` is the nested heading; the scanner alone would take the
            // last line for it.
            assert_eq!(slice_for_preview(&md, Some("a")), ScanResult::FallbackFull, "{nested}");
        }
        // Not headings: a thematic break, `#tag`, emphasis.
        for line in ["* * *", "- #tag", "*a* ## b"] {
            let md = format!("{line}\n\n{}## A\n", "filler\n\n".repeat(4096));
            assert!(matches!(slice_for_preview(&md, Some("a")), ScanResult::Slice(_)), "{line}");
        }
    }

    #[test]
    fn quoted_setext_heading_falls_back_to_full_and_resolves_target() {
        let md = format!("> A\n> ===\n\n{}## A\n", "filler\n\n".repeat(4096));
        assert_eq!(slice_for_preview(&md, Some("a")), ScanResult::FallbackFull);
        assert_eq!(slice_for_preview(&md, Some("a-1")), ScanResult::FallbackFull);
        let doc = crate::doc::Document::open(&md);
        let outline = crate::outline::extract_outline(&doc);
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].id, "a");
        assert_eq!(outline[0].path.block, 0);
        assert_eq!(outline[1].id, "a-1");
        assert_eq!(outline[1].path.block, doc.blocks.len() - 1);
    }

    #[test]
    fn html_entity_heading_falls_back_to_full() {
        let md = format!(
            "## **Tom &amp; Jerry ς**\n\n{}## Tom amp Jerry ς\n",
            "filler\n\n".repeat(4096),
        );
        assert_eq!(slice_for_preview(&md, Some("tom-amp-jerry-ς")), ScanResult::FallbackFull);
        let doc = crate::doc::Document::open(&md);
        let ids: Vec<String> = crate::outline::extract_outline(&doc).into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["tom-jerry-ς", "tom-amp-jerry-ς"]);
    }

    #[test]
    fn small_notes_fallback_to_full() {
        let small = "# Small\n\nhello\n";
        assert_eq!(slice_for_preview(small, Some("small")), ScanResult::FallbackFull);
    }

    #[test]
    fn skips_headings_inside_fences_and_frontmatter_finds_duplicate_and_cjk() {
        let md = pad_doc(
            260,
            "---\n# Front\n---\n\n```md\n# Target Heading\n```\n\n## Intro\n\n## Intro\n\n## 中文标题 `code`\n\ntarget body\n",
            220,
        );
        match slice_for_preview(&md, Some("中文标题-code")) {
            ScanResult::Slice(s) => {
                assert!(s.text.contains("## 中文标题 `code`"));
                assert!(s.text.contains("target body"));
                assert!(!s.text.contains("Paragraph 0"));
                assert!(!s.text.contains("Tail 200"));
            }
            other => panic!("unexpected {other:?}"),
        }
        // Duplicate heading slug (`intro-1`) resolves to the second `## Intro`.
        match slice_for_preview(&md, Some("intro-1")) {
            ScanResult::Slice(s) => {
                assert!(s.text.contains("## Intro"));
                assert!(s.target_line.is_some());
            }
            other => panic!("unexpected {other:?}"),
        }
        // Fake heading only inside a code fence falls back cleanly.
        assert_eq!(
            slice_for_preview(&md, Some("target-heading")),
            ScanResult::FallbackFull
        );
    }

    #[test]
    fn slices_enclosing_details_and_explicit_anchor_and_block_id() {
        let md = pad_doc(
            250,
            "<details>\n<summary>Folded</summary>\n\n- nested <a id=\"nest-here\"></a> item\n\n</details>\n\nLine with block id ^my-block\n",
            220,
        );
        match slice_for_preview(&md, Some("nest-here")) {
            ScanResult::Slice(s) => {
                assert!(s.text.contains("<details>"));
                assert!(s.text.contains("</details>"));
                assert!(s.text.contains("id=\"nest-here\""));
            }
            other => panic!("unexpected {other:?}"),
        }
        match slice_for_preview(&md, Some("^my-block")) {
            ScanResult::Slice(s) => {
                assert!(s.text.contains("^my-block"));
                assert!(!s.text.contains("Paragraph 0"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn line_col_slice_handles_in_range_and_out_of_range() {
        let md = pad_doc(260, "## Deep Line\n\nSome content here.\n", 200);
        let ls = LineStarts::new(&md);
        let deep_line = (1..=ls.line_count())
            .find(|&l| ls.line_slice(&md, l) == Some("## Deep Line"))
            .unwrap();
        match slice_for_preview(&md, Some(&format!("L{deep_line}C3"))) {
            ScanResult::Slice(s) => {
                assert_eq!(s.target_line, Some(deep_line));
                assert!(s.start_line <= deep_line);
                assert!(s.text.contains("## Deep Line"));
            }
            other => panic!("unexpected {other:?}"),
        }
        match slice_for_preview(&md, Some("L999999C1")) {
            ScanResult::OutOfRange(s) => {
                assert_eq!(s.start_line, 1);
                assert!(s.text.contains("Paragraph 0"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn anchors_are_looked_for_behind_front_matter_and_between_rules() {
        for (note, _, inner) in crate::properties::front_samples() {
            let long = format!("{note}\n\n{}", "Filler line.\n\n".repeat(PARTIAL_THRESHOLD_BYTES / 10));
            let found = matches!(slice_for_preview(&long, Some("in-front")), ScanResult::Slice(_));
            assert_eq!(found, inner, "{note:?}");
        }
    }
}
