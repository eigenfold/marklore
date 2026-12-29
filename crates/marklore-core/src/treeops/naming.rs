use std::path::Path;

use super::link_rewrite::change_lines;
use crate::properties::front_lines;
use crate::slug::heading_anchor_of_markdown;
use crate::i18n::t;

pub const MIN_NAME: usize = 20;
/// The extensions of a note, in any letter case: the only such list.
pub const NOTE_EXTENSIONS: [&str; 5] = ["md", "markdown", "mdown", "mkd", "txt"];

// ---- Extensions, validation, and note naming (`files.mjs` & `note-names.mjs`) ----

fn is_note_extension(ext: &str) -> bool {
    NOTE_EXTENSIONS.iter().any(|k| ext.eq_ignore_ascii_case(k))
}

fn listed_extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|e| e.to_str()).filter(|ext| is_note_extension(ext))
}

/// Whether a file of this name (or at this path) is a note. A file named only
/// `.md` has no extension, so it is none.
pub fn is_markdown_path(path: impl AsRef<Path>) -> bool {
    listed_extension(path.as_ref()).is_some()
}

/// Notes that a walk of a library reads (`desktop/scan-rules.mjs::NOTE`):
/// every note but plain text, which opens but is not searched.
pub fn is_note_file(path: impl AsRef<Path>) -> bool {
    listed_extension(path.as_ref()).is_some_and(|ext| !ext.eq_ignore_ascii_case("txt"))
}

/// The note extension a typed or existing name ends in, dot included. Of a
/// name that is only an extension it leaves nothing: an empty title.
pub fn note_extension(name: &str) -> Option<&str> {
    openable_extension(name).filter(|ext| is_note_extension(&ext[1..]))
}

pub fn openable_extension(name: &str) -> Option<&str> {
    let ext = &name[name.rfind('.')?..];
    let bare = &ext[1..];
    let opens = is_note_extension(bare) || bare.eq_ignore_ascii_case("diff") || bare.eq_ignore_ascii_case("patch");
    opens.then_some(ext)
}

/// `name` as its title and the note extension it ends in (empty: none).
fn title_and_extension(name: &str) -> (&str, &str) {
    name.split_at(name.len() - note_extension(name).map_or(0, str::len))
}

/// A typed note name as its title and the extension of the new file: the note
/// extension it ends in, else `.md`.
pub fn new_note_name(typed: &str) -> (&str, &str) {
    let (title, ext) = title_and_extension(typed);
    (title, if ext.is_empty() { ".md" } else { ext })
}

/// A note's name without its extension.
pub fn base_name(name: &str) -> &str {
    match title_and_extension(name).0 {
        "" => name,
        title => title,
    }
}

pub fn numbered_name(name: &str, n: usize) -> String {
    let (title, ext) = title_and_extension(name);
    format!("{title} ({n}){ext}")
}

pub(super) fn is_reserved_windows_stem(stem: &str) -> bool {
    let b = stem.as_bytes();
    if b.len() == 3 {
        let lower: [u8; 3] = [b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase(), b[2].to_ascii_lowercase()];
        matches!(&lower, b"con" | b"prn" | b"aux" | b"nul")
    } else if b.len() == 4 && b[3].is_ascii_digit() {
        let lower: [u8; 3] = [b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase(), b[2].to_ascii_lowercase()];
        matches!(&lower, b"com" | b"lpt")
    } else {
        false
    }
}

/// Validates a single path segment for creation/rename (`FileStore.checkName`).
pub fn check_name(name: &str) -> Result<&str, &'static str> {
    const ERR: &str = "名称无效：不能为空，不能以点开头，也不能含有 \\ / : * ? \" < > |"; // i18n-key
    if name.is_empty()
        || name.encode_utf16().count() > 200
        || name != name.trim()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| {
            matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                || (c as u32) < 0x20
        })
    {
        return Err(t(ERR));
    }
    let first_seg = name.split('.').next().unwrap_or("");
    if is_reserved_windows_stem(first_seg) {
        return Err(t(ERR));
    }
    Ok(name)
}

/// Validates that `name` is a single normal Windows-safe file or folder name.
pub fn validate_single_child_name(name: &str) -> Result<&str, &'static str> {
    check_name(name)?;
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(seg)), None) if seg == std::ffi::OsStr::new(name) => {
            Ok(name)
        }
        _ => Err(t("名称无效：只能包含单个文件或文件夹名")),
    }
}

pub(super) fn wide_replacement(c: char) -> Option<char> {
    match c {
        '\\' => Some('＼'),
        '/' => Some('／'),
        ':' => Some('：'),
        '*' => Some('＊'),
        '?' => Some('？'),
        '"' => Some('＂'),
        '<' => Some('＜'),
        '>' => Some('＞'),
        '|' => Some('｜'),
        _ => None,
    }
}

/// Turns a note or folder display name into a Windows-safe file base (`safeBase`).
pub fn safe_base(name: &str, max_utf16: usize) -> String {
    let mut mapped = String::with_capacity(name.len());
    for c in name.chars() {
        if let Some(w) = wide_replacement(c) {
            mapped.push(w);
        } else if (c as u32) < 0x20 || (c as u32) == 0x7f {
            continue;
        } else {
            mapped.push(c);
        }
    }
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut leading_dots = 0usize;
    let mut rest_start = 0usize;
    for (idx, c) in collapsed.char_indices() {
        if c == '.' {
            leading_dots += 1;
            rest_start = idx + c.len_utf8();
        } else {
            break;
        }
    }
    let mut out = String::new();
    for _ in 0..leading_dots {
        out.push('．');
    }
    out.push_str(&collapsed[rest_start..]);

    if out.encode_utf16().count() > max_utf16 {
        let mut cut = String::new();
        let mut units = 0usize;
        for ch in out.chars() {
            let need = ch.len_utf16();
            if units + need > max_utf16 {
                break;
            }
            cut.push(ch);
            units += need;
        }
        out = cut;
    }

    while out.ends_with(['.', ' ']) {
        out.pop();
    }

    if let Some(dot_pos) = out.find('.') {
        if is_reserved_windows_stem(&out[..dot_pos]) {
            out.insert(dot_pos, '_');
        }
    } else if is_reserved_windows_stem(&out) {
        out.push('_');
    }
    out
}

pub fn safe_file_name(name: &str, ext: &str, max_utf16: usize) -> String {
    let base = safe_base(name, max_utf16);
    if base.is_empty() {
        String::new()
    } else {
        format!("{base}{ext}")
    }
}

pub fn file_matches(title: &str, file_name: &str) -> bool {
    let base = base_name(file_name).to_lowercase();
    let full = safe_base(title, 1000).to_lowercase();
    if base == title.to_lowercase() || base == full {
        return true;
    }
    let base_units = base.encode_utf16().count();
    let full_units = full.encode_utf16().count();
    base_units >= MIN_NAME
        && full_units > base_units
        && safe_base(title, base_units).to_lowercase() == base
}

pub(crate) fn is_md_punct(c: char) -> bool {
    matches!(
        c,
        '!'..='/' | ':'..='@' | '['..='`' | '{'..='~'
    )
}

pub(super) fn is_not_setext_start(line: &str) -> bool {
    if line.starts_with("    ") || line.starts_with('\t') {
        return true;
    }
    let rest = line.trim_start_matches(' ');
    let spaces = line.len() - rest.len();
    if spaces > 3 {
        return true;
    }
    if rest.starts_with(['-', '*', '+', '>', '|', '#'])
        || rest.starts_with("```")
        || rest.starts_with("~~~")
    {
        return true;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && rest.as_bytes().get(digits).is_some_and(|&b| b == b'.' || b == b')')
}

pub(super) fn parse_atx1(line: &str) -> Option<(&str, String)> {
    let (level, text) = crate::slug::parse_atx_line(line)?;
    if level != 1 {
        return None;
    }
    let i = line.bytes().take(4).take_while(|&b| b == b' ').count();
    Some((&line[..i + 1], text.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadingHeading {
    pub raw: String,
    pub title: String,
    pub line: usize,
    pub setext: bool,
}

/// Plain text of a heading's Markdown (Electron `plainTitle`): read as the
/// editor reads a heading, then `model::label_text`.
pub fn plain_title(raw: &str) -> String {
    match crate::read::parse_blocks(&format!("# {raw}")).first() {
        Some(crate::model::Block::Heading { content, .. }) => crate::model::label_text(content),
        _ => String::new(),
    }
}

pub fn leading_heading(text: &str) -> Option<LeadingHeading> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = crate::properties::split_lines(body);
    let mut i = front_lines(text);
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    if i >= lines.len() {
        return None;
    }
    let line = lines[i];
    if let Some((_, raw)) = parse_atx1(line) {
        let title = plain_title(&raw);
        return (!title.is_empty()).then_some(LeadingHeading {
            raw,
            title,
            line: i,
            setext: false,
        });
    }
    if i + 1 < lines.len() && !is_not_setext_start(line) {
        let next = lines[i + 1].trim_end_matches([' ', '\t']);
        let rest = next.trim_start_matches(' ');
        if next.len() - rest.len() <= 3 && !rest.is_empty() && rest.bytes().all(|b| b == b'=') {
            let raw = line.trim().to_string();
            let title = plain_title(&raw);
            return (!title.is_empty()).then_some(LeadingHeading {
                raw,
                title,
                line: i,
                setext: true,
            });
        }
    }
    None
}

pub fn heading_text(name: &str) -> String {
    let collapsed = crate::index_list::collapse_whitespace(name);
    let trimmed = collapsed.trim();
    let hash_count = trimmed.bytes().rev().take_while(|&b| b == b'#').count();
    if hash_count > 0 {
        let prefix = &trimmed[..trimmed.len() - hash_count];
        if prefix.is_empty() || prefix.ends_with(char::is_whitespace) {
            let mut out = String::from(prefix);
            for _ in 0..hash_count {
                out.push_str("\\#");
            }
            return out;
        }
    }
    trimmed.to_string()
}

pub fn heading_anchor(raw: &str) -> String {
    heading_anchor_of_markdown(raw)
}

/// Replaces `text`'s leading heading line with `raw_heading` verbatim, keeping
/// BOM, front matter, reference definitions, and all other lines intact.
pub(crate) fn replace_leading_heading_raw(text: &str, raw_heading: &str) -> String {
    let Some(found) = leading_heading(text) else {
        return text.to_string();
    };
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let body = &text[bom.len()..];
    let Some((range, _)) = crate::properties::line_ranges(body).nth(found.line) else {
        return text.to_string();
    };
    let line = &body[range.clone()];
    let replacement = if found.setext {
        let lead_spaces: String = line.chars().take_while(|&c| c == ' ').collect();
        format!("{lead_spaces}{raw_heading}")
    } else if let Some((lead, _)) = parse_atx1(line) {
        format!("{lead} {raw_heading}")
    } else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len() + replacement.len());
    out.push_str(bom);
    out.push_str(&body[..range.start]);
    out.push_str(&replacement);
    out.push_str(&body[range.end..]);
    out
}

/// Computes `AnchorMove`s for every name that uniquely resolved to the leading
/// heading in `before_text` (canonical and legacy) pointing to the new
/// canonical anchor of the leading heading in `after_text`.
pub(crate) fn leading_heading_anchor_moves(
    before_text: &str,
    after_text: &str,
    target_file: &str,
) -> Vec<super::AnchorMove> {
    let (Some(before_h), Some(after_h)) = (leading_heading(before_text), leading_heading(after_text)) else {
        return Vec::new();
    };
    if before_h.raw == after_h.raw {
        return Vec::new();
    }
    let before_table = crate::slug::HeadingTable::from_markdown(before_text);
    let after_table = crate::slug::HeadingTable::from_markdown(after_text);
    let before_line = before_h.line as u32 + 1;
    let after_line = after_h.line as u32 + 1;
    let Some(before_ix) = before_table.headings().iter().position(|h| h.line == before_line) else {
        return Vec::new();
    };
    let Some(to) = after_table.by_line(after_line).map(|h| h.id.clone()) else {
        return Vec::new();
    };
    before_table
        .unique_names_for(before_ix)
        .into_iter()
        .filter(|from| *from != to)
        .map(|from| super::AnchorMove {
            file: target_file.to_string(),
            from,
            to: to.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontTitle {
    pub line: usize,
    pub end: usize,
    pub value: String,
}

pub(super) fn unquote_yaml(value: &str) -> String {
    let v = value.trim();
    if v.starts_with('"') && v.len() >= 2 {
        // Find closing unescaped `"`
        let bytes = v.as_bytes();
        let mut i = 1;
        let mut out = String::new();
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                let next = bytes[i + 1];
                if next == b'"' || next == b'\\' {
                    out.push(next as char);
                    i += 2;
                    continue;
                }
            }
            if bytes[i] == b'"' {
                let rest = v[i + 1..].trim_start();
                if rest.is_empty() || rest.starts_with('#') {
                    return out;
                }
                break;
            }
            let ch = v[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if v.starts_with('\'') && v.len() >= 2 {
        let mut i = 1;
        let bytes = v.as_bytes();
        let mut out = String::new();
        while i < bytes.len() {
            if bytes[i] == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                let rest = v[i + 1..].trim_start();
                if rest.is_empty() || rest.starts_with('#') {
                    return out;
                }
                break;
            }
            let ch = v[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    if let Some(pos) = v.find(" #") {
        // Check whitespace before #
        return v[..pos].trim().to_string();
    }
    for (idx, _) in v.match_indices('#') {
        if idx > 0 && v[..idx].ends_with(char::is_whitespace) {
            return v[..idx].trim().to_string();
        }
    }
    v.trim().to_string()
}

pub(super) fn yaml_value(value: &str) -> String {
    let first_bad = value.is_empty()
        || value.starts_with(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '-' | '?' | ':' | ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|'
                        | '>' | '\'' | '"' | '%' | '@' | '`'
                )
        });
    let inner_bad = value.contains(": ")
        || value.chars().any(char::is_whitespace)
            && value
                .match_indices('#')
                .any(|(i, _)| i > 0 && value[..i].ends_with(char::is_whitespace))
        || value.ends_with(char::is_whitespace);
    let lower = value.to_ascii_lowercase();
    let keyword = matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
    ) || (!value.is_empty()
        && value.trim_start_matches(['-', '+']).chars().all(|c| c.is_ascii_digit() || c == '.'));
    if !first_bad && !inner_bad && !keyword {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

pub fn front_title(text: &str) -> Option<FrontTitle> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = crate::properties::split_lines(body);
    let close = front_lines(text);
    if close == 0 {
        return None;
    }
    for i in 1..close.saturating_sub(1) {
        let line = lines[i];
        let rest = if let Some(r) = line.strip_prefix("title:") {
            r
        } else if let Some(r) = line.strip_prefix("\"title\":") {
            r
        } else if let Some(r) = line.strip_prefix("'title':") {
            r
        } else {
            continue;
        };
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            continue;
        }
        let value = rest.trim();
        let mut end = i;
        while end + 1 < close - 1 {
            let nl = lines[end + 1];
            let indented = nl.starts_with([' ', '\t']) && !nl.trim().is_empty();
            let blank = nl.trim().is_empty();
            if indented || blank {
                end += 1;
            } else {
                break;
            }
        }
        while end > i && lines[end].trim().is_empty() {
            end -= 1;
        }
        let is_block_scalar = matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+");
        if end > i || is_block_scalar || value.is_empty() {
            let parts: Vec<&str> = lines[i + 1..=end]
                .iter()
                .map(|l| l.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let folded = !value.starts_with('|');
            let val = if value.starts_with(['|', '>']) {
                parts.join(if folded { " " } else { "\n" })
            } else {
                let mut all = Vec::new();
                if !value.is_empty() {
                    all.push(value);
                }
                all.extend(parts);
                unquote_yaml(&all.join(" "))
            };
            return Some(FrontTitle { line: i, end, value: val });
        }
        return Some(FrontTitle {
            line: i,
            end: i,
            value: unquote_yaml(value),
        });
    }
    None
}

pub fn set_note_name(
    text: &str,
    heading: Option<&str>,
    title: Option<&str>,
    insert: bool,
) -> Option<String> {
    change_lines(text, |text| set_name_in_lines(text, heading, title, insert))
}

fn set_name_in_lines(text: &str, heading: Option<&str>, title: Option<&str>, insert: bool) -> Option<String> {
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let mut lines: Vec<String> = text[bom.len()..].split('\n').map(str::to_string).collect();

    if let Some(h) = heading {
        let written = heading_text(h);
        let body_lf = lines.join("\n");
        if let Some(found) = leading_heading(&body_lf) {
            if found.raw != written {
                if found.setext && !is_not_setext_start(&written) {
                    let lead_spaces: String =
                        lines[found.line].chars().take_while(|&c| c == ' ').collect();
                    lines[found.line] = format!("{lead_spaces}{written}");
                } else if found.setext {
                    lines.splice(found.line..found.line + 2, [format!("# {written}")]);
                } else if let Some((lead, _)) = parse_atx1(&lines[found.line]) {
                    lines[found.line] = format!("{lead} {written}");
                }
            }
        } else if insert && !written.is_empty() {
            let at = front_lines(&body_lf);
            let mut add = vec![format!("# {written}")];
            if at < lines.len() && lines[at..].iter().any(|l| !l.trim().is_empty()) {
                add.push(String::new());
            }
            while at < lines.len() && lines[at].is_empty() && lines.len() > at + 1 {
                lines.remove(at);
            }
            lines.splice(at..at, add);
        }
    }

    if let Some(t) = title {
        let joined = lines.join("\n");
        if let Some(front) = front_title(&joined) {
            if front.value != t {
                lines.splice(front.line..=front.end, [format!("title: {}", yaml_value(t))]);
            }
        }
    }

    Some(format!("{bom}{}", lines.join("\n")))
}
