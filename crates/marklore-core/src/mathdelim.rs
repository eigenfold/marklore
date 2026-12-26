//! Shared TeX math delimiter scanning for parsing (`read.rs`) and HTML/PDF
//! export (`export.rs`):
//! - Inline `\(...\)` outside fenced code, inline code spans, and `$...$`/`$$...$$`
//! - Display blocks `\[...\]`, `\\[\n...\n\\]`, and `\begin{align*|aligned|equation*|equation|gather*|gathered|gather|multline*|multline|align}...\end{...}`

use std::collections::HashMap;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathTokenKind {
    Display,
    InlineParen,
    InlineFootnote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathToken {
    pub end: usize,
    pub kind: MathTokenKind,
    pub tex: String,
}

#[derive(Debug, Clone)]
pub struct MaskedMath {
    pub src: String,
    pub tokens: HashMap<usize, MathToken>,
    pub display_ranges: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScannedSpan {
    start: usize,
    end: usize,
    kind: MathTokenKind,
    tex: String,
    inline_export: bool,
}

#[derive(Clone, Copy)]
struct LineInfo {
    start: usize,
    end: usize,
}

fn collect_lines(src: &str) -> Vec<LineInfo> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, b) in src.bytes().enumerate() {
        if b == b'\n' {
            let end = if idx > start && src.as_bytes()[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            lines.push(LineInfo { start, end });
            start = idx + 1;
        }
    }
    if start <= src.len() {
        let end = if src.len() > start && src.as_bytes()[src.len() - 1] == b'\r' {
            src.len() - 1
        } else {
            src.len()
        };
        lines.push(LineInfo { start, end });
    }
    lines
}

fn match_display_open_mode(trimmed: &str, export_mode: bool) -> Option<(String, String, bool)> {
    if trimmed == "\\\\[" || (export_mode && trimmed.starts_with("\\\\[")) {
        return Some(("\\\\[".to_string(), "\\\\]".to_string(), true));
    }
    if trimmed.starts_with("\\[") {
        return Some(("\\[".to_string(), "\\]".to_string(), false));
    }
    for env in ["align*", "aligned", "equation*", "equation", "gather*", "gathered", "gather", "multline*", "multline", "align"] {
        let open = format!("\\begin{{{env}}}");
        if trimmed.starts_with(&open) {
            return Some((open, format!("\\end{{{env}}}"), false));
        }
    }
    None
}

fn quote_prefix(raw: &str) -> (usize, usize) {
    let bytes = raw.as_bytes();
    let mut pos = 0;
    let mut depth = 0;
    loop {
        let spaces = bytes[pos..].iter().take(4).take_while(|&&b| b == b' ').count();
        if spaces <= 3 && bytes.get(pos + spaces) == Some(&b'>') {
            pos += spaces + 1;
            if matches!(bytes.get(pos), Some(b' ' | b'\t')) {
                pos += 1;
            }
            depth += 1;
        } else {
            break;
        }
    }
    (pos, depth)
}

fn is_indented_code_line(eff_raw: &str) -> bool {
    let mut cols = 0usize;
    for b in eff_raw.bytes() {
        match b {
            b' ' => {
                cols += 1;
                if cols >= 4 {
                    return true;
                }
            }
            b'\t' => return true,
            _ => return false,
        }
    }
    false
}

fn has_tex_command(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes
        .windows(2)
        .any(|w| w[0] == b'\\' && w[1].is_ascii_alphabetic())
}

pub(crate) fn strip_list_marker_prefix(trimmed: &str) -> Option<usize> {
    let bytes = trimmed.as_bytes();
    let mut pos = if matches!(bytes.first(), Some(b'-' | b'*' | b'+'))
        && bytes.get(1).is_some_and(|b| b.is_ascii_whitespace())
    {
        2
    } else {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && digits <= 9
            && matches!(bytes.get(digits), Some(b'.' | b')'))
            && bytes.get(digits + 1).is_some_and(|b| b.is_ascii_whitespace())
        {
            digits + 2
        } else {
            return None;
        }
    };
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if trimmed[pos..].starts_with("[ ] ")
        || trimmed[pos..].starts_with("[x] ")
        || trimmed[pos..].starts_with("[X] ")
    {
        pos += 4;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }
    (pos > 0).then_some(pos)
}

fn even_preceding_slashes(bytes: &[u8], pos: usize) -> bool {
    let mut slashes = 0usize;
    let mut k = pos;
    while k > 0 && bytes[k - 1] == b'\\' {
        slashes += 1;
        k -= 1;
    }
    slashes % 2 == 0
}

fn unescape_display_math(body: &str) -> String {
    body.replace("\\_", "_").replace("\\*", "*")
}

/// Port of Electron's `escapedDisplayMath` (`src/markdown.js:183-232`).
fn unescape_display_math_export(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut result = String::with_capacity(body.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            let ch = body[i..].chars().next().unwrap();
            result.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let rest = &body[i..];
        let mut cmd_end = None;
        for prefix in ["\\text", "\\operatorname"] {
            if let Some(after) = rest.strip_prefix(prefix) {
                let mut k = prefix.len();
                if prefix == "\\text" {
                    while k < rest.len() && rest.as_bytes()[k].is_ascii_alphabetic() {
                        k += 1;
                    }
                } else if after.starts_with('*') {
                    k += 1;
                }
                while k < rest.len() && rest.as_bytes()[k].is_ascii_whitespace() {
                    k += 1;
                }
                if rest.as_bytes().get(k) == Some(&b'{') {
                    cmd_end = Some(i + k + 1);
                }
                break;
            }
        }
        if let Some(mut end) = cmd_end {
            let mut depth = 1usize;
            while end < bytes.len() && depth > 0 {
                match bytes[end] {
                    b'\\' => end += 1,
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                if end < bytes.len() {
                    end += 1;
                }
            }
            result.push_str(&body[i..end]);
            i = end;
            continue;
        }
        let mut end = i + 1;
        while end < bytes.len() && bytes[end] == b'\\' {
            end += 1;
        }
        if end - i > 1 {
            if end - i == 2 && bytes.get(end).is_some_and(|&b| matches!(b, b',' | b';' | b'!')) {
                result.push('\\');
                result.push(bytes[end] as char);
                i = end + 1;
            } else {
                result.push_str(&body[i..end]);
                i = end;
            }
            continue;
        }
        let next = bytes.get(i + 1).copied();
        if next == Some(b'_') {
            let prev_ok = i > 0
                && body[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '}' | ']'));
            let next_ok = body
                .get(i + 2..)
                .and_then(|s| s.chars().next())
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '{' | '\\'));
            if prev_ok && next_ok {
                result.push('_');
                i += 2;
                continue;
            }
        } else if next == Some(b'*') {
            let before = body[..i].trim_end();
            let caret_ok = before.ends_with('^')
                || before.strip_suffix('{').is_some_and(|b| b.trim_end().ends_with('^'));
            if caret_ok {
                result.push('*');
                i += 2;
                continue;
            }
        }
        result.push('\\');
        i += 1;
    }
    result
}

fn find_unescaped(s: &str, pat: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = s[from..].find(pat) {
        let idx = from + rel;
        if even_preceding_slashes(bytes, idx) {
            return Some(idx);
        }
        from = idx + pat.len();
    }
    None
}

fn has_blank_line(s: &str) -> bool {
    let mut seen_nl = false;
    for b in s.bytes() {
        match b {
            b'\n' if seen_nl => return true,
            b'\n' => seen_nl = true,
            b' ' | b'\t' | b'\r' => {}
            _ => seen_nl = false,
        }
    }
    false
}

fn next_non_blank_equals(src: &str, lines: &[LineInfo], from_line: usize, close: &str) -> bool {
    for line in &lines[from_line..] {
        let s = src[line.start..line.end].trim();
        if !s.is_empty() {
            return s == close;
        }
    }
    false
}

fn skip_ws_no_blank(bytes: &[u8], mut k: usize, end: usize) -> Option<(usize, bool)> {
    let start = k;
    let mut seen_nl = false;
    while k < end {
        match bytes[k] {
            b'\n' => {
                if seen_nl {
                    return None;
                }
                seen_nl = true;
                k += 1;
            }
            b' ' | b'\t' | b'\r' => k += 1,
            _ => break,
        }
    }
    Some((k, k > start))
}

fn scan_link_dest(bytes: &[u8], start: usize, end: usize) -> Option<(usize, bool)> {
    if start >= end {
        return None;
    }
    if bytes[start] == b'<' {
        let mut k = start + 1;
        while k < end {
            match bytes[k] {
                b'\\' => {
                    k = if k + 1 < end && bytes[k + 1].is_ascii_punctuation() {
                        k + 2
                    } else {
                        k + 1
                    };
                }
                b'>' => return Some((k + 1, true)),
                b'<' | b'\n' | b'\r' => return None,
                _ => k += 1,
            }
        }
        return None;
    }
    let mut k = start;
    let mut paren_depth = 0usize;
    while k < end {
        match bytes[k] {
            b'\\' => {
                k = if k + 1 < end && bytes[k + 1].is_ascii_punctuation() {
                    k + 2
                } else {
                    k + 1
                };
            }
            b'(' => {
                paren_depth += 1;
                if paren_depth > 32 {
                    return None;
                }
                k += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
                k += 1;
            }
            b if b.is_ascii_whitespace() || b.is_ascii_control() => break,
            _ => k += 1,
        }
    }
    (paren_depth == 0).then_some((k, k > start))
}

fn scan_link_title(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    if start >= end {
        return None;
    }
    let close_q = match bytes[start] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };
    let mut k = start + 1;
    let mut seen_nl = false;
    while k < end {
        match bytes[k] {
            b'\n' => {
                if seen_nl {
                    return None;
                }
                seen_nl = true;
                k += 1;
            }
            b' ' | b'\t' | b'\r' => k += 1,
            b'\\' => {
                seen_nl = false;
                k = if k + 1 < end && bytes[k + 1].is_ascii_punctuation() {
                    k + 2
                } else {
                    k + 1
                };
            }
            b if b == close_q => return Some(k + 1),
            b'(' if close_q == b')' => return None,
            _ => {
                seen_nl = false;
                k += 1;
            }
        }
    }
    None
}

/// Skips an inline link/image destination and optional title starting at `(`
/// (`open_paren`), returning the byte index right after the closing `)`.
fn skip_inline_link_dest_and_title(src: &str, open_paren: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(open_paren).copied() != Some(b'(') {
        return None;
    }
    let (k, _) = skip_ws_no_blank(bytes, open_paren + 1, end)?;
    if k >= end {
        return None;
    }
    if bytes[k] == b')' {
        return Some(k + 1);
    }
    let (after_dest, has_dest) = scan_link_dest(bytes, k, end)?;
    let (k2, saw_ws) = skip_ws_no_blank(bytes, after_dest, end)?;
    if k2 >= end {
        return None;
    }
    if bytes[k2] == b')' {
        return Some(k2 + 1);
    }
    if !saw_ws && has_dest {
        return None;
    }
    let after_title = scan_link_title(bytes, k2, end)?;
    let (k3, _) = skip_ws_no_blank(bytes, after_title, end)?;
    (k3 < end && bytes[k3] == b')').then_some(k3 + 1)
}

fn skip_uri_autolink(src: &str, lt: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes.get(lt).copied() != Some(b'<') || lt + 4 >= end {
        return None;
    }
    if !bytes[lt + 1].is_ascii_alphabetic() {
        return None;
    }
    let mut k = lt + 2;
    let mut scheme_len = 1usize;
    while k < end && scheme_len <= 32 {
        let b = bytes[k];
        if b == b':' {
            break;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')) {
            return None;
        }
        scheme_len += 1;
        k += 1;
    }
    if scheme_len < 2 || scheme_len > 32 || k >= end || bytes[k] != b':' {
        return None;
    }
    k += 1;
    while k < end {
        let b = bytes[k];
        if b == b'>' {
            return Some(k + 1);
        }
        if b <= 0x20 || b == 0x7f || b == b'<' {
            return None;
        }
        k += 1;
    }
    None
}

fn is_atx_heading(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let lead = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if lead > 3 {
        return false;
    }
    let hashes = bytes[lead..].iter().take(7).take_while(|&&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && bytes.get(lead + hashes).is_none_or(|&b| matches!(b, b' ' | b'\t'))
}

fn is_thematic_break(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let lead = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if lead > 3 {
        return false;
    }
    let Some(&marker) = bytes.get(lead).filter(|&&b| matches!(b, b'-' | b'*' | b'_')) else {
        return false;
    };
    let mut count = 0usize;
    for &b in &bytes[lead..] {
        if b == marker {
            count += 1;
        } else if !matches!(b, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

fn is_setext_underline(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let lead = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if lead > 3 {
        return false;
    }
    let Some(&marker) = bytes.get(lead).filter(|&&b| matches!(b, b'=' | b'-')) else {
        return false;
    };
    let mut k = lead;
    while k < bytes.len() && bytes[k] == marker {
        k += 1;
    }
    k > lead && bytes[k..].iter().all(|&b| matches!(b, b' ' | b'\t'))
}

fn scan_link_title_lines(
    src: &str,
    lines: &[LineInfo],
    start_line: usize,
    start_pos: usize,
    q_depth: usize,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    if start_pos >= lines[start_line].end {
        return None;
    }
    let close_q = match bytes[start_pos] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };
    let mut cur_line = start_line;
    let mut k = start_pos + 1;
    loop {
        let line_end = lines[cur_line].end;
        while k < line_end {
            match bytes[k] {
                b'\\' => {
                    k = if k + 1 < line_end && bytes[k + 1].is_ascii_punctuation() {
                        k + 2
                    } else {
                        k + 1
                    };
                }
                b if b == close_q => return Some((cur_line, k + 1)),
                b'(' if close_q == b')' => return None,
                _ => k += 1,
            }
        }
        cur_line += 1;
        if cur_line >= lines.len() {
            return None;
        }
        let next = lines[cur_line];
        let next_raw = &src[next.start..next.end];
        let (nq_len, nq_depth) = quote_prefix(next_raw);
        if nq_depth != q_depth || next_raw[nq_len..].trim().is_empty() {
            return None;
        }
        k = next.start + nq_len;
    }
}

/// Skips a CommonMark link reference definition (`[id]: dest "title"`) starting
/// at `start_line`, including inside blockquotes (`>` prefixes at any depth),
/// returning the next line index after the definition.
/// Leaves footnote definitions (`[^id]: ...`) untouched so inline math inside
/// footnote bodies still parses.
fn skip_link_ref_def(src: &str, lines: &[LineInfo], start_line: usize) -> Option<usize> {
    let first = lines[start_line];
    let raw = &src[first.start..first.end];
    let (q_len, q_depth) = quote_prefix(raw);
    let eff = &raw[q_len..];
    let lead = eff.bytes().take(4).take_while(|&b| b == b' ').count();
    if lead > 3 || !eff[lead..].starts_with('[') || eff[lead..].starts_with("[^") {
        return None;
    }
    let bytes = src.as_bytes();
    let mut cur_line = start_line;
    let mut k = first.start + q_len + lead + 1;
    let mut non_ws = false;
    let mut label_chars = 0usize;
    let mut colon: Option<(usize, usize)> = None;
    'label: while label_chars <= 999 {
        let line_end = lines[cur_line].end;
        while k < line_end && label_chars <= 999 {
            match bytes[k] {
                b' ' | b'\t' => {
                    label_chars += 1;
                    k += 1;
                }
                b'\\' => {
                    non_ws = true;
                    if k + 1 < line_end && bytes[k + 1].is_ascii_punctuation() {
                        k += 2;
                        label_chars += 2;
                    } else {
                        k += 1;
                        label_chars += 1;
                    }
                }
                b'[' => return None,
                b']' => {
                    if non_ws && k + 1 < line_end && bytes[k + 1] == b':' {
                        colon = Some((cur_line, k + 2));
                    }
                    break 'label;
                }
                _ => {
                    non_ws = true;
                    let ch = src[k..line_end].chars().next()?;
                    label_chars += 1;
                    k += ch.len_utf8();
                }
            }
        }
        if label_chars > 999 {
            break;
        }
        cur_line += 1;
        if cur_line >= lines.len() {
            return None;
        }
        let next = lines[cur_line];
        let next_raw = &src[next.start..next.end];
        let (nq_len, nq_depth) = quote_prefix(next_raw);
        if nq_depth != q_depth || next_raw[nq_len..].trim().is_empty() {
            return None;
        }
        label_chars += 1;
        k = next.start + nq_len;
    }
    let (mut dest_line, mut p) = colon?;
    while p < lines[dest_line].end && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p == lines[dest_line].end {
        dest_line += 1;
        if dest_line >= lines.len() {
            return None;
        }
        let next = lines[dest_line];
        let next_raw = &src[next.start..next.end];
        let (nq_len, nq_depth) = quote_prefix(next_raw);
        if nq_depth != q_depth {
            return None;
        }
        p = next.start + nq_len;
        while p < next.end && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p == next.end {
            return None;
        }
    }
    let dest_line_end = lines[dest_line].end;
    let (after_dest, has_dest) = scan_link_dest(bytes, p, dest_line_end)?;
    if !has_dest {
        return None;
    }
    let mut q = after_dest;
    while q < dest_line_end && matches!(bytes[q], b' ' | b'\t') {
        q += 1;
    }
    if q < dest_line_end {
        if q == after_dest {
            return None;
        }
        let (title_end_line, after_title) = scan_link_title_lines(src, lines, dest_line, q, q_depth)?;
        if !src[after_title..lines[title_end_line].end].trim().is_empty() {
            return None;
        }
        return Some(title_end_line + 1);
    }
    if dest_line + 1 < lines.len() {
        let next = lines[dest_line + 1];
        let next_raw = &src[next.start..next.end];
        let (nq_len, nq_depth) = quote_prefix(next_raw);
        if nq_depth == q_depth {
            let eff_next = &next_raw[nq_len..];
            let ws = eff_next.len() - eff_next.trim_start_matches([' ', '\t']).len();
            if let Some((title_end_line, after_title)) =
                scan_link_title_lines(src, lines, dest_line + 1, next.start + nq_len + ws, q_depth)
            {
                if src[after_title..lines[title_end_line].end].trim().is_empty() {
                    return Some(title_end_line + 1);
                }
            }
        }
    }
    Some(dest_line + 1)
}

/// Finds the matching `]` for an inline footnote `^[` whose body starts at
/// `body_start`, respecting balanced `[...]`, `\` escapes, code spans, and
/// math spans, and rejecting blank lines.
pub(crate) fn scan_inline_footnote_end(src: &str, body_start: usize, end: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut j = body_start;
    let mut depth = 1usize;
    let mut seen_nl = false;
    while j < end {
        match bytes[j] {
            b'\n' => {
                if seen_nl {
                    return None;
                }
                seen_nl = true;
                j += 1;
            }
            b' ' | b'\t' | b'\r' => {
                j += 1;
            }
            b'`' => {
                seen_nl = false;
                let run = bytes[j..end].iter().take_while(|&&b| b == b'`').count();
                let mut k = j + run;
                let mut closed = None;
                let mut code_nl = false;
                while k < end {
                    match bytes[k] {
                        b'\n' => {
                            if code_nl {
                                break;
                            }
                            code_nl = true;
                            k += 1;
                        }
                        b' ' | b'\t' | b'\r' => k += 1,
                        b'`' => {
                            code_nl = false;
                            let close_run = bytes[k..end].iter().take_while(|&&b| b == b'`').count();
                            if close_run == run {
                                closed = Some(k + close_run);
                                break;
                            }
                            k += close_run;
                        }
                        _ => {
                            code_nl = false;
                            k += 1;
                        }
                    }
                }
                j = closed.unwrap_or(j + run);
            }
            b'\\' => {
                seen_nl = false;
                if src[j..end].starts_with("\\(") {
                    if let Some(rel) = find_unescaped(&src[j + 2..end], "\\)") {
                        let close = j + 2 + rel;
                        if close > j + 2 && !has_blank_line(&src[j + 2..close]) {
                            j = close + 2;
                            continue;
                        }
                    }
                }
                let next = j + 1;
                if next < end {
                    let ch = src[next..end].chars().next().unwrap();
                    j = next + ch.len_utf8();
                } else {
                    j = next;
                }
            }
            b'$' => {
                seen_nl = false;
                if j + 1 < end && bytes[j + 1] == b'$' {
                    if let Some(rel) = find_unescaped(&src[j + 2..end], "$$") {
                        let close = j + 2 + rel;
                        if !has_blank_line(&src[j + 2..close]) {
                            j = close + 2;
                            continue;
                        }
                    }
                    j += 2;
                } else {
                    let prev_digit = j > body_start && bytes[j - 1].is_ascii_digit();
                    let next_ws = j + 1 >= end || bytes[j + 1].is_ascii_whitespace();
                    if !prev_digit && !next_ws {
                        let line_end = src[j + 1..end].find('\n').map_or(end, |k| j + 1 + k);
                        if let Some(rel) = find_unescaped(&src[j + 1..line_end], "$") {
                            let close = j + 1 + rel;
                            let inner = &src[j + 1..close];
                            if !inner.is_empty()
                                && !bytes[close - 1].is_ascii_whitespace()
                                && !(close + 1 < end && bytes[close + 1].is_ascii_digit())
                            {
                                j = close + 1;
                                continue;
                            }
                        }
                    }
                    j += 1;
                }
            }
            b'[' => {
                seen_nl = false;
                depth += 1;
                j += 1;
            }
            b']' => {
                seen_nl = false;
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
                if j + 1 < end && bytes[j + 1] == b'(' {
                    if let Some(after_link) = skip_inline_link_dest_and_title(src, j + 1, end) {
                        j = after_link;
                        continue;
                    }
                }
                j += 1;
            }
            _ => {
                seen_nl = false;
                let ch = src[j..end].chars().next().unwrap();
                j += ch.len_utf8();
            }
        }
    }
    None
}

fn scan_inline_region(src: &str, start: usize, end: usize, out: &mut Vec<ScannedSpan>) {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut no_paren_close_after = usize::MAX;
    let mut no_ddollar_close_after = usize::MAX;
    let mut no_dollar_close_before = 0usize;
    while i < end {
        if bytes[i] == b'`' {
            let run = bytes[i..end].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + run;
            let mut closed = None;
            let mut seen_nl = false;
            while j < end {
                match bytes[j] {
                    b'\n' => {
                        if seen_nl {
                            break;
                        }
                        seen_nl = true;
                        j += 1;
                    }
                    b' ' | b'\t' | b'\r' => j += 1,
                    b'`' => {
                        seen_nl = false;
                        let close_run = bytes[j..end].iter().take_while(|&&b| b == b'`').count();
                        if close_run == run {
                            closed = Some(j + close_run);
                            break;
                        }
                        j += close_run;
                    }
                    _ => {
                        seen_nl = false;
                        j += 1;
                    }
                }
            }
            if let Some(c_end) = closed {
                i = c_end;
                continue;
            }
            i += run;
            continue;
        }

        if bytes[i] == b'\\' {
            if i < no_paren_close_after && src[i..end].starts_with("\\(") {
                match find_unescaped(&src[i + 2..end], "\\)") {
                    Some(rel) => {
                        let close = i + 2 + rel;
                        let inner = &src[i + 2..close];
                        if !inner.is_empty() && !has_blank_line(inner) {
                            out.push(ScannedSpan {
                                start: i,
                                end: close + 2,
                                kind: MathTokenKind::InlineParen,
                                tex: inner.to_string(),
                                inline_export: false,
                            });
                            i = close + 2;
                            continue;
                        }
                    }
                    None => {
                        no_paren_close_after = i;
                    }
                }
            }
            let next = i + 1;
            if next < end {
                let ch = src[next..end].chars().next().unwrap();
                i = next + ch.len_utf8();
            } else {
                i = next;
            }
            continue;
        }

        if bytes[i] == b'^' && i + 1 < end && bytes[i + 1] == b'[' {
            if let Some(close) = scan_inline_footnote_end(src, i + 2, end) {
                if close > i + 2 {
                    out.push(ScannedSpan {
                        start: i,
                        end: close + 1,
                        kind: MathTokenKind::InlineFootnote,
                        tex: String::new(),
                        inline_export: false,
                    });
                    i = close + 1;
                    continue;
                }
            }
        }

        if bytes[i] == b'$' {
            if i + 1 < end && bytes[i + 1] == b'$' {
                if i < no_ddollar_close_after {
                    match find_unescaped(&src[i + 2..end], "$$") {
                        Some(rel) => {
                            let close = i + 2 + rel;
                            if !has_blank_line(&src[i + 2..close]) {
                                i = close + 2;
                                continue;
                            }
                        }
                        None => {
                            no_ddollar_close_after = i;
                        }
                    }
                }
                i += 2;
                continue;
            }
            let prev_digit = i > start && bytes[i - 1].is_ascii_digit();
            let next_ws = i + 1 >= end || bytes[i + 1].is_ascii_whitespace();
            if !prev_digit && !next_ws && i >= no_dollar_close_before {
                let line_end = src[i + 1..end].find('\n').map_or(end, |k| i + 1 + k);
                match find_unescaped(&src[i + 1..line_end], "$") {
                    Some(rel) => {
                        let close = i + 1 + rel;
                        let inner = &src[i + 1..close];
                        if !inner.is_empty()
                            && !bytes[close - 1].is_ascii_whitespace()
                            && !(close + 1 < end && bytes[close + 1].is_ascii_digit())
                        {
                            i = close + 1;
                            continue;
                        }
                    }
                    None => {
                        no_dollar_close_before = line_end;
                    }
                }
            }
            i += 1;
            continue;
        }

        if bytes[i] == b']' && i + 1 < end && bytes[i + 1] == b'(' {
            if let Some(after_link) = skip_inline_link_dest_and_title(src, i + 1, end) {
                i = after_link;
                continue;
            }
        }

        if bytes[i] == b'<' {
            if src[i..end].starts_with("<!--") {
                if let Some(rel) = src[i + 4..end].find("-->") {
                    i = i + 4 + rel + 3;
                    continue;
                }
            } else if let Some(after_auto) = skip_uri_autolink(src, i, end) {
                i = after_auto;
                continue;
            }
        }

        let ch = src[i..end].chars().next().unwrap();
        i += ch.len_utf8();
    }
}

fn scan_math(src: &str) -> Vec<ScannedSpan> {
    scan_math_inner(src, false)
}

fn line_after_quote<'a>(src: &'a str, line: LineInfo, export_mode: bool) -> (usize, &'a str) {
    let raw = &src[line.start..line.end];
    if export_mode {
        let (q, _) = quote_prefix(raw);
        (line.start + q, &raw[q..])
    } else {
        (line.start, raw)
    }
}

fn strip_indent_cols(s: &str, max_cols: usize) -> &str {
    let bytes = s.as_bytes();
    let mut pos = 0;
    let mut cols = 0;
    while pos < bytes.len() && cols < max_cols {
        match bytes[pos] {
            b' ' => {
                cols += 1;
                pos += 1;
            }
            b'\t' => {
                cols += 4 - (cols % 4);
                pos += 1;
            }
            _ => break,
        }
    }
    &s[pos..]
}

fn build_display_tex(opening: &str, close: &str, body: &str, is_escaped: bool, multiline: bool, export_mode: bool) -> String {
    if opening.starts_with("\\begin") {
        if !multiline {
            format!("{opening}{body}{close}")
        } else if body.is_empty() {
            format!("{opening}\n{close}")
        } else {
            format!("{opening}\n{body}\n{close}")
        }
    } else if is_escaped {
        if export_mode {
            unescape_display_math_export(body)
        } else {
            unescape_display_math(body)
        }
    } else {
        body.to_string()
    }
}

fn scan_math_inner(src: &str, export_mode: bool) -> Vec<ScannedSpan> {
    if !src.contains('\\') && !src.contains("^[") {
        return Vec::new();
    }
    let lines = collect_lines(src);
    let mut out = Vec::new();
    let mut fence: Option<(char, usize, bool)> = None;
    let mut in_html_comment: Option<usize> = None;
    let mut in_paragraph = false;
    let mut para_quote_depth = 0usize;
    let mut inline_region_start: Option<usize> = None;
    let mut i = 0usize;

    let flush_inline = |region_start: &mut Option<usize>, region_end: usize, out: &mut Vec<ScannedSpan>| {
        if let Some(s) = region_start.take() {
            if s < region_end {
                scan_inline_region(src, s, region_end, out);
            }
        }
    };

    while i < lines.len() {
        let line = lines[i];
        let raw = &src[line.start..line.end];
        let (q_len, q_depth) = quote_prefix(raw);
        let q_raw = &raw[q_len..];
        let q_lead_ws = q_raw.len() - q_raw.trim_start_matches([' ', '\t']).len();
        let q_trimmed = &q_raw[q_lead_ws..];
        let (eff_start, eff_raw) = if export_mode { (line.start + q_len, q_raw) } else { (line.start, raw) };
        let in_quote = eff_start > line.start;
        let lead_ws = eff_raw.len() - eff_raw.trim_start_matches([' ', '\t']).len();
        let trimmed = &eff_raw[lead_ws..];

        if let Some((fc, flen, fence_in_quote)) = fence {
            if fence_in_quote && raw.trim().is_empty() {
                fence = None;
                in_paragraph = false;
                i += 1;
                continue;
            }
            let run = trimmed.bytes().take_while(|&b| b as char == fc).count();
            if run >= flen && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            i += 1;
            continue;
        }

        if let Some(comment_depth) = in_html_comment {
            if comment_depth > 0 && q_depth < comment_depth {
                in_html_comment = None;
                in_paragraph = false;
            } else {
                if raw.contains("-->") {
                    in_html_comment = None;
                }
                i += 1;
                continue;
            }
        }

        if q_trimmed.is_empty() {
            flush_inline(&mut inline_region_start, line.start, &mut out);
            in_paragraph = false;
            i += 1;
            continue;
        }

        if export_mode && !in_paragraph && is_indented_code_line(eff_raw) {
            flush_inline(&mut inline_region_start, line.start, &mut out);
            in_paragraph = false;
            i += 1;
            continue;
        }

        if q_trimmed.starts_with("<!--") {
            let closed = q_trimmed.contains("-->");
            let lead_spaces = q_raw.bytes().take(4).take_while(|&b| b == b' ').count();
            if !closed || (lead_spaces <= 3 && q_raw[lead_spaces..].starts_with("<!--")) {
                flush_inline(&mut inline_region_start, line.start, &mut out);
                in_html_comment = (!closed).then_some(q_depth);
                in_paragraph = false;
                i += 1;
                continue;
            }
        }

        if let Some(fc) = trimmed.chars().next().filter(|&c| c == '`' || c == '~') {
            let run = trimmed.bytes().take_while(|&b| b as char == fc).count();
            if run >= 3 && (fc == '~' || !trimmed[run..].contains('`')) {
                flush_inline(&mut inline_region_start, line.start, &mut out);
                fence = Some((fc, run, in_quote));
                in_paragraph = false;
                i += 1;
                continue;
            }
        }

        let at_block_start = !in_paragraph || q_depth > para_quote_depth;
        if at_block_start && q_trimmed.starts_with('[') && !q_trimmed.starts_with("[^") {
            if let Some(next_line) = skip_link_ref_def(src, &lines, i) {
                flush_inline(&mut inline_region_start, line.start, &mut out);
                in_paragraph = false;
                i = next_line;
                continue;
            }
        }

        if trimmed.starts_with("$$") {
            let rest_first = &trimmed[2..];
            if let Some(close_pos) = find_unescaped(rest_first, "$$") {
                if rest_first[close_pos + 2..].trim().is_empty() {
                    flush_inline(&mut inline_region_start, line.start, &mut out);
                    in_paragraph = false;
                    i += 1;
                    continue;
                }
            } else {
                let mut k = i + 1;
                let mut found = None;
                while k < lines.len() {
                    let (_, l) = line_after_quote(src, lines[k], export_mode);
                    if let Some(pos) = find_unescaped(l, "$$") {
                        if l[pos + 2..].trim().is_empty() {
                            found = Some(k);
                            break;
                        }
                    }
                    if l.trim().is_empty()
                        && !(trimmed.trim_end() == "$$" && next_non_blank_equals(src, &lines, k + 1, "$$"))
                    {
                        break;
                    }
                    k += 1;
                }
                if let Some(end_line) = found {
                    flush_inline(&mut inline_region_start, line.start, &mut out);
                    in_paragraph = false;
                    i = end_line + 1;
                    continue;
                }
            }
        }

        if let Some((opening, close, is_escaped)) = match_display_open_mode(trimmed, export_mode) {
            let open_start = eff_start + lead_ws;
            let rest_first = &trimmed[opening.len()..];
            if let Some(close_pos) = find_unescaped(rest_first, &close) {
                if rest_first[close_pos + close.len()..].trim().is_empty()
                    && (!is_escaped || has_tex_command(&rest_first[..close_pos]))
                {
                    flush_inline(&mut inline_region_start, open_start, &mut out);
                    let body = &rest_first[..close_pos];
                    let tex = build_display_tex(&opening, &close, body, is_escaped, false, export_mode);
                    let close_end = open_start + opening.len() + close_pos + close.len();
                    out.push(ScannedSpan {
                        start: open_start,
                        end: close_end,
                        kind: MathTokenKind::Display,
                        tex,
                        inline_export: false,
                    });
                    in_paragraph = false;
                    i += 1;
                    continue;
                }
            } else if !is_escaped || rest_first.trim().is_empty() {
                let mut body = rest_first.to_string();
                let mut k = i + 1;
                let mut found_end: Option<(usize, usize)> = None;
                while k < lines.len() {
                    let l_info = lines[k];
                    let (l_start, l) = line_after_quote(src, l_info, export_mode);
                    if let Some(pos) = find_unescaped(l, &close) {
                        if l[pos + close.len()..].trim().is_empty() {
                            if !l[..pos].is_empty() {
                                if !body.is_empty() {
                                    body.push('\n');
                                }
                                body.push_str(&l[..pos]);
                            }
                            found_end = Some((k, l_start + pos + close.len()));
                            break;
                        }
                    }
                    if l.trim().is_empty()
                        && !(trimmed.trim_end() == opening && next_non_blank_equals(src, &lines, k + 1, &close))
                    {
                        break;
                    }
                    if !body.is_empty() {
                        body.push('\n');
                    }
                    body.push_str(l);
                    k += 1;
                }
                if let Some((end_line, close_end)) = found_end {
                    flush_inline(&mut inline_region_start, open_start, &mut out);
                    let tex = build_display_tex(&opening, &close, &body, is_escaped, true, export_mode);
                    out.push(ScannedSpan {
                        start: open_start,
                        end: close_end,
                        kind: MathTokenKind::Display,
                        tex,
                        inline_export: false,
                    });
                    in_paragraph = false;
                    i = end_line + 1;
                    continue;
                }
            }
        }

        if is_atx_heading(q_raw) {
            flush_inline(&mut inline_region_start, line.start, &mut out);
            scan_inline_region(src, line.start + q_len, line.end, &mut out);
            in_paragraph = false;
            i += 1;
            continue;
        }

        if is_thematic_break(q_raw) || (in_paragraph && q_depth == para_quote_depth && is_setext_underline(q_raw)) {
            flush_inline(&mut inline_region_start, line.start, &mut out);
            in_paragraph = false;
            i += 1;
            continue;
        }

        if let Some(after_list) = strip_list_marker_prefix(trimmed) {
            let list_rest = &trimmed[after_list..];
            if let Some((opening, close, is_escaped)) = match_display_open_mode(list_rest, export_mode) {
                let open_start = eff_start + lead_ws + after_list;
                let rest_first = &list_rest[opening.len()..];
                if let Some(close_pos) = find_unescaped(rest_first, &close) {
                    if rest_first[close_pos + close.len()..].trim().is_empty()
                        && (!is_escaped || has_tex_command(&rest_first[..close_pos]))
                    {
                        flush_inline(&mut inline_region_start, open_start, &mut out);
                        let body = &rest_first[..close_pos];
                        let tex = build_display_tex(&opening, &close, body, is_escaped, false, export_mode);
                        let close_end = open_start + opening.len() + close_pos + close.len();
                        out.push(ScannedSpan {
                            start: open_start,
                            end: close_end,
                            kind: MathTokenKind::Display,
                            tex,
                            inline_export: true,
                        });
                        in_paragraph = true;
                        para_quote_depth = q_depth;
                        i += 1;
                        continue;
                    }
                } else if export_mode && (!is_escaped || rest_first.trim().is_empty()) {
                    let list_indent = lead_ws + after_list;
                    let mut body = rest_first.to_string();
                    let mut k = i + 1;
                    let mut found_end: Option<(usize, usize)> = None;
                    while k < lines.len() {
                        let l_info = lines[k];
                        let (l_start, l_raw) = line_after_quote(src, l_info, export_mode);
                        if l_raw.trim().is_empty() {
                            break;
                        }
                        let l = strip_indent_cols(l_raw, list_indent);
                        if let Some(pos) = find_unescaped(l, &close) {
                            if l[pos + close.len()..].trim().is_empty() {
                                if !l[..pos].trim().is_empty() {
                                    if !body.is_empty() {
                                        body.push('\n');
                                    }
                                    body.push_str(&l[..pos]);
                                }
                                let l_offset = l.as_ptr() as usize - l_raw.as_ptr() as usize;
                                found_end = Some((k, l_start + l_offset + pos + close.len()));
                                break;
                            }
                        }
                        if !body.is_empty() {
                            body.push('\n');
                        }
                        body.push_str(l);
                        k += 1;
                    }
                    if let Some((end_line, close_end)) = found_end {
                        flush_inline(&mut inline_region_start, open_start, &mut out);
                        let tex = build_display_tex(&opening, &close, &body, is_escaped, true, export_mode);
                        out.push(ScannedSpan {
                            start: open_start,
                            end: close_end,
                            kind: MathTokenKind::Display,
                            tex,
                            inline_export: false,
                        });
                        in_paragraph = false;
                        i = end_line + 1;
                        continue;
                    }
                }
            }
        }

        if inline_region_start.is_none() {
            inline_region_start = Some(eff_start);
        } else if export_mode && in_quote {
            // In export mode inside a blockquote, avoid scanning `> ` prefixes as inline text.
        }
        in_paragraph = true;
        para_quote_depth = q_depth;
        i += 1;
    }

    flush_inline(&mut inline_region_start, src.len(), &mut out);
    out
}

fn mask_with_spans(src: &str, spans: Vec<ScannedSpan>) -> Option<MaskedMath> {
    if spans.is_empty() {
        return None;
    }
    let mut bytes = src.as_bytes().to_vec();
    let mut tokens = HashMap::with_capacity(spans.len());
    let mut display_ranges = Vec::new();
    for s in spans {
        let len = s.end - s.start;
        if len < 4 {
            continue;
        }
        bytes[s.start] = b'$';
        bytes[s.start + 1] = b'$';
        for b in &mut bytes[s.start + 2..s.end - 2] {
            *b = b'm';
        }
        bytes[s.end - 2] = b'$';
        bytes[s.end - 1] = b'$';
        if s.kind == MathTokenKind::Display {
            display_ranges.push(s.start..s.end);
        }
        tokens.insert(
            s.start,
            MathToken {
                end: s.end,
                kind: s.kind,
                tex: s.tex,
            },
        );
    }
    if tokens.is_empty() {
        return None;
    }
    let src = String::from_utf8(bytes).ok()?;
    Some(MaskedMath {
        src,
        tokens,
        display_ranges,
    })
}

/// Masks `\(...\)`, `\[...\]`, `\\[...\\]`, and `\begin{...}...\end{...}`
/// into exact same-byte-length `$$...$$` placeholders so `pulldown-cmark`
/// preserves byte offsets while `read.rs` recovers the authored delimiters.
pub fn mask_for_parse(src: &str) -> Option<MaskedMath> {
    mask_with_spans(src, scan_math(src))
}

/// Same-byte-length masking for HTML/PDF export: extends `mask_for_parse`
/// with blockquote-quoted display math/fences, 4-space indented code checks,
/// multi-line list display math, and Electron's `escapedDisplayMath` rules.
pub fn mask_for_export(src: &str) -> Option<MaskedMath> {
    mask_with_spans(src, scan_math_inner(src, true))
}

/// Rewrites `\(..\)` and display math delimiters (`\[..\]`, `\\[..\\]`,
/// `\begin{align*|...}`) into `$..$` / `$$\n..\n$$` for HTML/PDF export.
pub fn preprocess_for_export(src: &str) -> String {
    let normalized;
    let work = if src.contains('\r') {
        normalized = src.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        src
    };
    let spans = scan_math(work);
    if spans.is_empty() {
        return work.to_string();
    }
    let mut out = String::with_capacity(work.len() + spans.len() * 4);
    let mut pos = 0usize;
    for s in spans {
        out.push_str(&work[pos..s.start]);
        match s.kind {
            MathTokenKind::Display => {
                if s.inline_export {
                    out.push_str("$$");
                    out.push_str(&s.tex);
                    out.push_str("$$");
                } else {
                    out.push_str("$$\n");
                    out.push_str(&s.tex);
                    out.push_str("\n$$");
                }
            }
            MathTokenKind::InlineParen => {
                let inner = s.tex.trim();
                if inner.is_empty() {
                    out.push_str(&work[s.start..s.end]);
                } else {
                    out.push('$');
                    out.push_str(inner);
                    out.push('$');
                }
            }
            MathTokenKind::InlineFootnote => {
                out.push_str(&work[s.start..s.end]);
            }
        }
        pos = s.end;
    }
    out.push_str(&work[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_paren_bracket_escaped_and_envs_preserving_bytes() {
        let src = "Area \\(x^2\\), `\\(code\\)`, \\\\(esc\\\\), \\\\\\(ok\\).\n\n\\[a+b\\]\n\n\\\\[\nx\\_1\n\\\\]\n\n\\begin{align*}a&=b\\end{align*}\n";
        let masked = mask_for_parse(src).unwrap();
        assert_eq!(masked.src.len(), src.len());
        assert_eq!(masked.tokens.len(), 5);
        assert_eq!(masked.display_ranges.len(), 3);
        assert!(masked.src.contains("`\\(code\\)`"));
        assert!(masked.src.contains("\\\\(esc\\\\)"));
        let mut sorted: Vec<_> = masked.tokens.values().collect();
        sorted.sort_by_key(|t| t.end);
        assert_eq!(sorted[0].tex, "x^2");
        assert_eq!(sorted[1].tex, "ok");
        assert_eq!(sorted[2].tex, "a+b");
        assert_eq!(sorted[3].tex, "x_1");
        assert_eq!(sorted[4].tex, "\\begin{align*}a&=b\\end{align*}");
    }

    #[test]
    fn every_environment_starts_a_formula_of_its_own() {
        for env in ["align", "align*", "aligned", "equation", "equation*", "gather", "gather*", "gathered", "multline", "multline*"] {
            for tex in [
                format!("\\begin{{{env}}}a + b \\\\ c\\end{{{env}}}"),
                format!("\\begin{{{env}}}\na + b \\\\\nc\n\\end{{{env}}}"),
            ] {
                let masked = mask_for_parse(&format!("Before.\n\n{tex}\n\nAfter.\n")).expect(env);
                assert_eq!(masked.display_ranges.len(), 1, "{env}");
                assert_eq!(masked.tokens.values().map(|token| token.tex.as_str()).collect::<Vec<_>>(), [tex.as_str()]);
            }
        }
    }

    #[test]
    fn skips_fenced_code_empty_and_unclosed_delimiters() {
        let src = "```tex\n\\(a\\)\n\\[\nb\n\\]\n```\n\nEmpty \\(\\) and unclosed \\(x\n\nNext.\n";
        assert!(mask_for_parse(src).is_none());
    }

    #[test]
    fn preprocess_for_export_matches_expected_delimiters() {
        let src = "A \\(x^2\\) and `\\(keep\\)`.\n\n\\[\ny^2\n\\]\n";
        let pre = preprocess_for_export(src);
        assert_eq!(pre, "A $x^2$ and `\\(keep\\)`.\n\n$$\ny^2\n$$\n");
    }

    #[test]
    fn skips_link_destinations_titles_autolinks_and_ref_defs() {
        let link_only = "[Draft](folder\\(draft\\).md) and [B](<dir/\\(x\\).md> 'Title \\(t\\)') and <https://ex.com/\\(a\\)>.\n\n[d]: folder\\(ref\\).md \"Ref \\(r\\)\"\n";
        assert!(mask_for_parse(link_only).is_none());
        assert_eq!(preprocess_for_export(link_only), link_only);

        let mixed = "[Area \\(x^2\\)](folder\\(draft\\).md \"Title \\(t\\)\")\n\n[^fn]: Body \\(y^2\\)\n";
        let masked = mask_for_parse(mixed).unwrap();
        assert_eq!(masked.tokens.len(), 2);
        let mut texes: Vec<_> = masked.tokens.values().map(|t| t.tex.as_str()).collect();
        texes.sort();
        assert_eq!(texes, vec!["x^2", "y^2"]);
    }

    #[test]
    fn unmatched_openers_across_2000_paragraphs_stay_linear() {
        let mut src = String::with_capacity(2000 * 32);
        for k in 0..2000 {
            src.push_str(&format!("Paragraph {k} has \\(unmatched opener.\n\n"));
        }
        src.push_str("Final \\(ok\\).\n");
        let t0 = std::time::Instant::now();
        let masked = mask_for_parse(&src).unwrap();
        assert!(t0.elapsed().as_millis() < 250);
        assert_eq!(masked.tokens.len(), 1);
        assert_eq!(masked.tokens.values().next().unwrap().tex, "ok");

        let single_para = "\\(unmatched ".repeat(2000);
        let t1 = std::time::Instant::now();
        assert!(mask_for_parse(&single_para).is_none());
        assert!(t1.elapsed().as_millis() < 250);
    }

    #[test]
    fn backslash_before_cjk_does_not_panic() {
        for sample in [
            "[\\中]: guide.md\n",
            "\\中文 and \\(x+1\\) and [\\中文]: x.md\n",
            "[\\]]: guide.md\n",
            "[\\",
            "[\\\n\n]: x.md\n",
        ] {
            let _ = mask_for_parse(sample);
            let _ = preprocess_for_export(sample);
            let doc = crate::Document::open(sample);
            assert_eq!(doc.save(), sample);
        }
        let protected = "[\\中]: folder\\(draft\\).md\n\n[\\中]\n";
        assert!(mask_for_parse(protected).is_none());
        assert_eq!(preprocess_for_export(protected), protected);
    }

    #[test]
    fn ref_def_shaped_line_inside_paragraph_allows_inline_math() {
        let para_src = "Legend\n[Note]: \\(x+1\\)\n";
        let masked = mask_for_parse(para_src).unwrap();
        assert_eq!(masked.tokens.len(), 1);
        assert_eq!(masked.tokens.values().next().unwrap().tex, "x+1");
        let doc = crate::Document::open(para_src);
        let crate::model::Block::Paragraph(inlines) = &doc.blocks[0].block else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|i| matches!(
            i,
            crate::model::Inline::Math { tex, delim: crate::model::MathDelim::Paren } if tex == "x+1"
        )));

        let after_heading = "# Title \\(a\\)\n[id]: folder\\(draft\\).md\n";
        let mh = mask_for_parse(after_heading).unwrap();
        assert_eq!(mh.tokens.len(), 1);
        assert_eq!(mh.tokens.values().next().unwrap().tex, "a");

        let after_rule = "---\n[id]: folder\\(draft\\).md\n";
        assert!(mask_for_parse(after_rule).is_none());

        let stacked_defs = "[a]: folder\\(1\\).md\n[b]: folder\\(2\\).md\nLegend \\(x+1\\)\n";
        let ms = mask_for_parse(stacked_defs).unwrap();
        assert_eq!(ms.tokens.len(), 1);
        assert_eq!(ms.tokens.values().next().unwrap().tex, "x+1");
    }

    #[test]
    fn inline_footnotes_in_single_paragraph_stay_linear() {
        let mut src = "x^[n] ".repeat(3000);
        src.push('\n');
        let t0 = std::time::Instant::now();
        let masked = mask_for_parse(&src).unwrap();
        assert!(t0.elapsed().as_millis() < 250);
        assert_eq!(masked.tokens.len(), 3000);
        assert!(masked.tokens.values().all(|t| t.kind == MathTokenKind::InlineFootnote));

        assert!(crate::footnotes::parse_inline_footnote("^[a\n\nb]").is_none());
        assert!(crate::footnotes::parse_inline_footnote("^[`a\n\nb`]").is_none());
    }

    #[test]
    fn standalone_html_comment_before_ref_def_is_block_boundary() {
        let src = "<!-- note -->\n[id]: folder\\(draft\\).md\n\n[Draft][id]\n";
        assert!(mask_for_parse(src).is_none());
        assert_eq!(preprocess_for_export(src), src);

        let interrupted = "Para \\(x+1\\)\n<!-- note -->\n[id]: folder\\(draft\\).md\n\n[Draft][id]\n";
        let m = mask_for_parse(interrupted).unwrap();
        assert_eq!(m.tokens.len(), 1);
        assert_eq!(m.tokens.values().next().unwrap().tex, "x+1");

        let short_comment = "<!-->\n[id]: folder\\(draft\\).md\n\n[Draft][id]\n";
        assert!(mask_for_parse(short_comment).is_none());
    }

    #[test]
    fn quoted_link_ref_defs_skip_math_rewrite_while_quoted_paragraphs_convert() {
        // Depth 1 and depth 2, with and without preceding quoted HTML comment, and optional spaces.
        for src in [
            "> [id]: folder\\(draft\\).md\n\n[Draft][id]\n",
            "> <!-- note -->\n> [id]: folder\\(draft\\).md\n\n[Draft][id]\n",
            "> > [id]: folder\\(draft\\).md\n\n[Draft][id]\n",
            "> > <!-- note -->\n> > [id]: folder\\(draft\\).md\n\n[Draft][id]\n",
            "  >  >  <!-- note -->\n  >  >  [id]: folder\\(draft\\).md \"Title \\(t\\)\"\n",
            ">>[id]:\n>>folder\\(draft\\).md\n>>\"Title \\(t\\)\"\n",
        ] {
            assert!(mask_for_parse(src).is_none(), "mask_for_parse rewrote {src:?}");
            assert!(mask_for_export(src).is_none(), "mask_for_export rewrote {src:?}");
            assert_eq!(preprocess_for_export(src), src, "preprocess_for_export rewrote {src:?}");
        }

        // Quoted paragraph interrupted by quoted HTML comment protects the following ref def while converting paragraph math.
        let interrupted = "> Para \\(a\\)\n> <!-- note -->\n> [id]: folder\\(draft\\).md\n\n[Draft][id]\n";
        assert_eq!(
            preprocess_for_export(interrupted),
            "> Para $a$\n> <!-- note -->\n> [id]: folder\\(draft\\).md\n\n[Draft][id]\n"
        );
        let me = mask_for_export(interrupted).unwrap();
        assert_eq!(me.tokens.len(), 1);
        assert_eq!(me.tokens.values().next().unwrap().tex, "a");

        // Real inline math in a quoted paragraph (depth 1 and 2) is still converted.
        let quoted_math = "> Real math \\(x\\) in quote.\n>\n> > Nested \\(y^2\\).\n";
        assert_eq!(
            preprocess_for_export(quoted_math),
            "> Real math $x$ in quote.\n>\n> > Nested $y^2$.\n"
        );
        let mp = mask_for_parse(quoted_math).unwrap();
        let mut p_texes: Vec<_> = mp.tokens.values().map(|t| t.tex.as_str()).collect();
        p_texes.sort();
        assert_eq!(p_texes, vec!["x", "y^2"]);
        let me2 = mask_for_export(quoted_math).unwrap();
        let mut e_texes: Vec<_> = me2.tokens.values().map(|t| t.tex.as_str()).collect();
        e_texes.sort();
        assert_eq!(e_texes, vec!["x", "y^2"]);

        // Ref-def-shaped line inside an ongoing quoted paragraph still allows inline math.
        let mid_para = "> Legend\n> [Note]: \\(x+1\\)\n";
        assert_eq!(preprocess_for_export(mid_para), "> Legend\n> [Note]: $x+1$\n");
        assert_eq!(mask_for_export(mid_para).unwrap().tokens.len(), 1);
    }
}
