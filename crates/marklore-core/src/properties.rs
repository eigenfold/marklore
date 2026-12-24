//! Note properties (YAML front matter, `Block::Raw { kind: RawKind::FrontMatter }`):
//! parsing, date formatting, quoting, and line-by-line YAML updates ported
//! from Electron (`src/properties.js` and `src/rich/properties.js`).

use std::collections::HashMap;

use crate::doc::Document;
use crate::edit::TextPath;
use crate::i18n::{Lang, is_en, lang, t};
use crate::model::{Block, RawKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropKind {
    Text,
    List,
    Bool,
    Date,
    Url,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropIcon {
    Text,
    Calendar,
    Clock,
    Tag,
    Notebook,
    Folder,
    ListBullet,
    Link,
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyField {
    pub key: String,
    pub raw: String,
    /// Line range `[start, end)` in the YAML body.
    pub start: usize,
    pub end: usize,
    pub kind: PropKind,
    /// True when a list uses `- item` lines rather than `[a, b]`.
    pub block: bool,
    pub items: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontMatterParts<'a> {
    pub lead: &'a str,
    pub yaml: &'a str,
    pub tail: &'a str,
}

/// Splits a front-matter block source (`---\n...\n---`) into opening line,
/// YAML body, and closing delimiter, matching Electron `src/rich/properties.js::SPLIT`.
pub fn split_frontmatter_block(source: &str) -> FrontMatterParts<'_> {
    if let Some(rest) = source.strip_prefix("---") {
        if let Some(nl) = rest.find('\n') {
            let lead_end = 3 + nl + 1;
            let lead = &source[..lead_end];
            let body_and_tail = &source[lead_end..];
            if let Some(last_nl) = body_and_tail.rfind('\n') {
                let tail = &body_and_tail[last_nl + 1..];
                if is_closing_fence(tail) {
                    let yaml_end = if last_nl > 0 && body_and_tail.as_bytes()[last_nl - 1] == b'\r' {
                        last_nl - 1
                    } else {
                        last_nl
                    };
                    return FrontMatterParts {
                        lead,
                        yaml: &body_and_tail[..yaml_end],
                        tail,
                    };
                }
            } else if is_closing_fence(body_and_tail) {
                return FrontMatterParts {
                    lead,
                    yaml: "",
                    tail: body_and_tail,
                };
            }
        }
    }
    FrontMatterParts {
        lead: "---\n",
        yaml: "",
        tail: "---",
    }
}

fn is_closing_fence(s: &str) -> bool {
    let s = s.strip_suffix('\r').unwrap_or(s);
    let rest = if let Some(r) = s.strip_prefix("---") {
        r
    } else if let Some(r) = s.strip_prefix("...") {
        r
    } else {
        return false;
    };
    rest.bytes().all(|b| b == b' ' || b == b'\t')
}

/// Whether a front-matter source holds nothing but blank lines and fences, one
/// or both of them gone too.
pub fn frontmatter_is_blank(source: &str) -> bool {
    source.lines().all(|l| l.trim().is_empty() || is_closing_fence(l))
}

/// Joins front-matter parts back into a raw block source (`PropertiesView.write`).
pub fn join_frontmatter_block(lead: &str, yaml: &str, tail: &str) -> String {
    let eol = if lead.ends_with("\r\n") { "\r\n" } else { "\n" };
    let body = yaml.trim_end_matches(['\r', '\n']);
    if body.is_empty() {
        format!("{lead}{tail}")
    } else {
        format!("{lead}{}{eol}{tail}", crate::match_crlf(eol, body))
    }
}

pub(crate) fn split_lines(yaml: &str) -> Vec<&str> {
    yaml.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn is_ws(c: char) -> bool {
    c.is_whitespace()
}

/// Matches JS `KEY`:
/// `/^(?:"([^"]+)"|'([^']+)'|([^\s#:'"-][^:]*?|-[^\s:][^:]*?))\s*:(?:[ \t]+(.*?))?\s*$/`
fn parse_key_line(line: &str) -> Option<(String, String)> {
    let first = line.chars().next()?;
    if is_ws(first) {
        return None;
    }
    let (key, after_key) = if first == '"' || first == '\'' {
        let rest = &line[1..];
        let end = rest.find(first)?;
        if end == 0 {
            return None;
        }
        (&rest[..end], &rest[end + 1..])
    } else {
        if matches!(first, '#' | ':') {
            return None;
        }
        if first == '-' && line[1..].chars().next().is_none_or(|c1| is_ws(c1) || c1 == ':') {
            return None;
        }
        let colon = line.find(':')?;
        let raw_key = line[..colon].trim_end_matches(is_ws);
        if raw_key.is_empty() {
            return None;
        }
        (raw_key, &line[colon..])
    };

    let after_ws = after_key.trim_start_matches(is_ws);
    let after_colon = after_ws.strip_prefix(':')?;
    let raw = if after_colon.trim_end_matches(is_ws).is_empty() {
        String::new()
    } else {
        let c0 = after_colon.chars().next()?;
        if c0 != ' ' && c0 != '\t' {
            return None;
        }
        let val = after_colon
            .trim_start_matches([' ', '\t'])
            .trim_end_matches(is_ws);
        strip_inline_comment(val).to_string()
    };
    Some((key.to_string(), raw))
}

/// Strips a comment after a value: whitespace, then `#` to the end. A `#` in a
/// quoted value, or in a quoted item of a `[…]` list, belongs to the text.
fn strip_inline_comment(s: &str) -> &str {
    let list = s.starts_with('[');
    let mut run_start: Option<usize> = None;
    let mut quote_may_open = true;
    // Where the quoted text being passed over ends.
    let mut quoted_to = 0;
    for (idx, ch) in s.char_indices() {
        if idx < quoted_to {
            continue;
        }
        if quote_may_open
            && matches!(ch, '"' | '\'')
            && let Some(len) = quoted_len(&s[idx..], ch)
        {
            quoted_to = idx + len;
            quote_may_open = false;
            run_start = None;
            continue;
        }
        if !is_ws(ch) {
            quote_may_open = list && matches!(ch, '[' | ',');
        }
        if is_ws(ch) {
            if run_start.is_none() {
                run_start = Some(idx);
            }
        } else if ch == '#' {
            if let Some(start) = run_start {
                return &s[..start];
            }
            run_start = None;
        } else {
            run_start = None;
        }
    }
    s
}

/// The byte length of the text in `quote` marks that `s` begins with, both marks
/// included; `None` when it is not closed.
fn quoted_len(s: &str, quote: char) -> Option<usize> {
    let mut chars = s.char_indices().skip(1).peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' && quote == '"' {
            chars.next();
        } else if ch == quote {
            if quote == '\'' && chars.next_if(|&(_, next)| next == '\'').is_some() {
                continue;
            }
            return Some(idx + ch.len_utf8());
        }
    }
    None
}

fn unquote(v: &str) -> String {
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        if let Some(decoded) = decode_json_string_inner(inner) {
            return decoded;
        }
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        let inner = &v[1..v.len() - 1];
        if is_valid_single_quoted_inner(inner) {
            return inner.replace("''", "'");
        }
    }
    v.to_string()
}

fn is_valid_single_quoted_inner(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            return false;
        }
        i += 1;
    }
    true
}

fn decode_json_string_inner(inner: &str) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            return None;
        }
        if c != '\\' {
            if (c as u32) < 0x20 {
                return Some(inner.to_string());
            }
            out.push(c);
            continue;
        }
        let esc = chars.next()?;
        match esc {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    hex.push(chars.next()?);
                }
                let code = u32::from_str_radix(&hex, 16).ok()?;
                if (0xD800..=0xDBFF).contains(&code) {
                    // Surrogate pair if followed by \uDC00..=DFFF
                    if chars.next() == Some('\\') && chars.next() == Some('u') {
                        let mut hex2 = String::with_capacity(4);
                        for _ in 0..4 {
                            hex2.push(chars.next()?);
                        }
                        if let Ok(low) = u32::from_str_radix(&hex2, 16) {
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    continue;
                                }
                            }
                        }
                    }
                    return Some(inner.to_string());
                }
                out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
            }
            _ => return Some(inner.to_string()),
        }
    }
    Some(out)
}

fn flow_items(v: &str) -> Vec<String> {
    v[1..v.len() - 1]
        .split(',')
        .map(|x| unquote(x.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

fn strip_block_list_marker(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(is_ws);
    let after_dash = rest.strip_prefix('-')?;
    let c0 = after_dash.chars().next()?;
    if !is_ws(c0) {
        return None;
    }
    Some(after_dash.trim_start_matches(is_ws))
}

struct ScannedDateTime<'a> {
    year: i32,
    month: u32,
    day: u32,
    sep: Option<char>,
    time: Option<&'a str>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    frac: Option<&'a str>,
    gap: &'a str,
    zone: StampZone,
}

/// Scans `YYYY-MM-DD`, optional `[T ]HH:MM[:SS[.frac]]`, and optional `[ \s]*(Z|[+-]HH[:]MM)`.
fn scan_iso_datetime(s: &str) -> Option<ScannedDateTime<'_>> {
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    if !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i32 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let mut pos = 10;
    let mut sep = None;
    let mut time = None;
    let mut hour = None;
    let mut minute = None;
    let mut second = None;
    let mut frac = None;

    if pos < b.len()
        && (b[pos] == b'T' || b[pos] == b' ')
        && pos + 6 <= b.len()
        && b[pos + 1].is_ascii_digit()
        && b[pos + 2].is_ascii_digit()
        && b[pos + 3] == b':'
        && b[pos + 4].is_ascii_digit()
        && b[pos + 5].is_ascii_digit()
    {
        sep = Some(b[pos] as char);
        time = Some(&s[pos + 1..pos + 6]);
        hour = s[pos + 1..pos + 3].parse().ok();
        minute = s[pos + 4..pos + 6].parse().ok();
        pos += 6;
        if pos + 3 <= b.len()
            && b[pos] == b':'
            && b[pos + 1].is_ascii_digit()
            && b[pos + 2].is_ascii_digit()
        {
            second = s[pos + 1..pos + 3].parse().ok();
            pos += 3;
            if pos < b.len() && b[pos] == b'.' {
                let frac_start = pos + 1;
                let mut k = frac_start;
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                if k == frac_start {
                    return None;
                }
                frac = Some(&s[frac_start..k]);
                pos = k;
            }
        }
    }

    let tail = &s[pos..];
    let z = tail.trim_start_matches(is_ws);
    let gap = &tail[..tail.len() - z.len()];
    let zone = if z.is_empty() {
        StampZone::None
    } else if z == "Z" {
        StampZone::Utc
    } else {
        let zb = z.as_bytes();
        let sign = match zb.first() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return None,
        };
        if zb.len() == 5 && zb[1..5].iter().all(u8::is_ascii_digit) {
            let hh: i32 = z[1..3].parse().ok()?;
            let mm: i32 = z[3..5].parse().ok()?;
            StampZone::Offset {
                minutes: sign * (hh * 60 + mm),
                has_colon: false,
            }
        } else if zb.len() == 6
            && zb[1..3].iter().all(u8::is_ascii_digit)
            && zb[3] == b':'
            && zb[4..6].iter().all(u8::is_ascii_digit)
        {
            let hh: i32 = z[1..3].parse().ok()?;
            let mm: i32 = z[4..6].parse().ok()?;
            StampZone::Offset {
                minutes: sign * (hh * 60 + mm),
                has_colon: true,
            }
        } else {
            return None;
        }
    };

    Some(ScannedDateTime {
        year,
        month,
        day,
        sep,
        time,
        hour,
        minute,
        second,
        frac,
        gap,
        zone,
    })
}

fn is_url(v: &str) -> bool {
    let rest = v
        .strip_prefix("http://")
        .or_else(|| v.strip_prefix("https://"));
    let Some(rest) = rest else {
        return false;
    };
    !rest.is_empty() && !v.chars().any(is_ws)
}

/// Parses YAML front-matter lines into structured fields (`src/properties.js::readProperties`).
pub fn read_properties(yaml: &str) -> Vec<PropertyField> {
    let lines = split_lines(yaml);
    let mut fields: Vec<PropertyField> = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, raw)) = parse_key_line(line) else {
            if let Some(last) = fields.last_mut() {
                last.end = i + 1;
            }
            continue;
        };
        fields.push(PropertyField {
            key,
            raw,
            start: i,
            end: i + 1,
            kind: PropKind::Text,
            block: false,
            items: Vec::new(),
            text: String::new(),
        });
    }

    for f in &mut fields {
        let more: Vec<&str> = lines[f.start + 1..f.end]
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if !more.is_empty() {
            if f.raw.is_empty() && more.iter().all(|l| strip_block_list_marker(l).is_some()) {
                f.kind = PropKind::List;
                f.block = true;
                f.items = more
                    .iter()
                    .map(|l| unquote(strip_block_list_marker(l).unwrap_or("").trim()))
                    .collect();
            } else {
                f.kind = PropKind::Complex;
                let mut parts = Vec::new();
                if !f.raw.is_empty() {
                    parts.push(f.raw.as_str());
                }
                parts.extend(more.into_iter().map(str::trim));
                f.text = parts.join("\n");
            }
        } else if f.raw.len() >= 2 && f.raw.starts_with('[') && f.raw.ends_with(']') {
            f.kind = PropKind::List;
            f.items = flow_items(&f.raw);
        } else if f.raw.starts_with(['|', '>', '{']) {
            f.kind = PropKind::Complex;
            f.text = f.raw.clone();
        } else {
            let value = unquote(&f.raw);
            f.text = value;
            if f.raw.eq_ignore_ascii_case("true") || f.raw.eq_ignore_ascii_case("false") {
                f.kind = PropKind::Bool;
            } else if scan_iso_datetime(&f.text).is_some() {
                f.kind = PropKind::Date;
            } else if is_url(&f.text) {
                f.kind = PropKind::Url;
            } else {
                f.kind = PropKind::Text;
            }
        }
    }

    fields
}

/// Known property labels and icons (`KNOWN` + `LABELS` in `src/properties.js`).
pub fn known_property(key: &str) -> Option<(&'static str, PropIcon)> {
    let k = key.to_ascii_lowercase();
    match k.as_str() {
        "title" => Some((if is_en() { "Title" } else { "标题" }, PropIcon::Text)), // i18n-ignore: disambiguates property "Title" from heading "Heading"
        "created" | "date_created" | "creation" | "created_at" => {
            Some((t("创建时间"), PropIcon::Calendar))
        }
        "modified" | "updated" | "lastmod" | "date_modified" | "updated_at" => {
            Some((t("修改时间"), PropIcon::Clock))
        }
        "date" => Some((t("日期"), PropIcon::Calendar)),
        "tags" | "tag" | "keywords" => Some((t("标签"), PropIcon::Tag)),
        "notebook" => Some((t("笔记本"), PropIcon::Notebook)),
        "section" => Some((t("分区"), PropIcon::Folder)),
        "author" | "authors" => Some((t("作者"), PropIcon::Text)),
        "aliases" | "alias" => Some((t("别名"), PropIcon::ListBullet)),
        "description" | "summary" => Some((t("描述"), PropIcon::Text)),
        "category" | "categories" => Some((t("分类"), PropIcon::Tag)),
        "source" | "url" | "link" => Some((t("来源"), PropIcon::Link)),
        "draft" => Some((t("草稿"), PropIcon::Check)),
        _ => None,
    }
}

pub fn kind_icon(kind: PropKind) -> PropIcon {
    match kind {
        PropKind::Date => PropIcon::Calendar,
        PropKind::List => PropIcon::ListBullet,
        PropKind::Url => PropIcon::Link,
        PropKind::Bool => PropIcon::Check,
        PropKind::Text | PropKind::Complex => PropIcon::Text,
    }
}

/// Keys kept for tools (folded under "另 N 项").
pub fn is_technical(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "onenote_id" | "level" | "id" | "uuid" | "notebook" | "section"
    ) || k.starts_with('_')
        || k.ends_with("_id")
}

/// Gregorian weekday (`0 = Sunday .. 6 = Saturday`) via Howard Hinnant's civil algorithm.
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Formats a date value in the active interface language, matching Electron's
/// `Intl.DateTimeFormat("zh-CN" | "en-US", ...)`.
pub fn format_date(value: &str, weekday: bool) -> String {
    format_date_for(value, weekday, lang())
}

fn format_date_for(value: &str, weekday: bool, locale: Lang) -> String {
    let Some(p) = scan_iso_datetime(value) else {
        return value.to_string();
    };
    let wd = if weekday {
        let days = days_from_civil(p.year, p.month, p.day);
        Some((days + 4).rem_euclid(7))
    } else {
        None
    };
    match locale {
        Lang::Zh => {
            let wd_str = match wd {
                Some(0) => "星期日", // i18n-ignore: Lang::Zh date format
                Some(1) => "星期一", // i18n-ignore: Lang::Zh date format
                Some(2) => "星期二", // i18n-ignore: Lang::Zh date format
                Some(3) => "星期三", // i18n-ignore: Lang::Zh date format
                Some(4) => "星期四", // i18n-ignore: Lang::Zh date format
                Some(5) => "星期五", // i18n-ignore: Lang::Zh date format
                Some(_) => "星期六", // i18n-ignore: Lang::Zh date format
                None => "",
            };
            match p.time {
                Some(t) => format!("{}年{}月{}日{wd_str} {t}", p.year, p.month, p.day), // i18n-ignore: Lang::Zh date format
                None => format!("{}年{}月{}日{wd_str}", p.year, p.month, p.day), // i18n-ignore: Lang::Zh date format
            }
        }
        Lang::En => {
            const MONTHS: [&str; 12] = [
                "January", "February", "March", "April", "May", "June",
                "July", "August", "September", "October", "November", "December",
            ];
            let month = MONTHS.get(p.month.saturating_sub(1) as usize).copied().unwrap_or("");
            let wd_prefix = match wd {
                Some(0) => "Sunday, ",
                Some(1) => "Monday, ",
                Some(2) => "Tuesday, ",
                Some(3) => "Wednesday, ",
                Some(4) => "Thursday, ",
                Some(5) => "Friday, ",
                Some(_) => "Saturday, ",
                None => "",
            };
            match p.time {
                Some(t) => format!("{wd_prefix}{month} {}, {} {t}", p.day, p.year),
                None => format!("{wd_prefix}{month} {}, {}", p.day, p.year),
            }
        }
    }
}

/// The `title` property when it holds a single non-empty line of text.
pub fn title_field(fields: &[PropertyField]) -> Option<&PropertyField> {
    fields.iter().find(|f| {
        f.key.eq_ignore_ascii_case("title")
            && !matches!(f.kind, PropKind::List | PropKind::Bool | PropKind::Complex)
            && !f.text.trim().is_empty()
    })
}

/// The date/time property shown in the folded summary line (`when` in `propertiesCard`).
pub fn summary_when_field<'a>(fields: &[&'a PropertyField]) -> Option<&'a PropertyField> {
    for target in ["created", "date", "modified", "updated"] {
        if let Some(f) = fields
            .iter()
            .copied()
            .find(|f| f.key.eq_ignore_ascii_case(target) && !f.text.is_empty())
        {
            return Some(f);
        }
    }
    None
}

// ---- Changing the YAML, line by line (matching `src/properties.js`) ----

/// Matches JS `NUMBER = /^[-+]?(\d[\d_]*)?\.?\d+(e[-+]?\d+)?$/i`.
pub fn is_yaml_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = usize::from(b.first().is_some_and(|&c| c == b'-' || c == b'+'));
    let int_start = i;
    if i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
    }
    let int_end = i;
    let has_int = int_end > int_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    } else if !has_int || !b[int_end - 1].is_ascii_digit() {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

fn plain(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let first = s.chars().next().unwrap();
    if is_ws(first)
        || matches!(
            first,
            '-' | '?'
                | ':'
                | ','
                | '['
                | ']'
                | '{'
                | '}'
                | '#'
                | '&'
                | '*'
                | '!'
                | '|'
                | '>'
                | '\''
                | '"'
                | '%'
                | '@'
                | '`'
        )
    {
        return false;
    }
    if s.chars().next_back().is_some_and(is_ws) {
        return false;
    }
    if s.contains(": ") || s.contains(" #") {
        return false;
    }
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
    ) {
        return false;
    }
    if is_yaml_number(s) {
        return false;
    }
    true
}

pub fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn yaml_scalar(s: &str) -> String {
    if plain(s) {
        s.to_string()
    } else {
        json_quote(s)
    }
}

pub(crate) fn flow_item(s: &str) -> String {
    if plain(s) && !s.contains([',', '[', ']']) {
        s.to_string()
    } else {
        json_quote(s)
    }
}

pub(crate) fn key_text(k: &str) -> String {
    let valid_plain = !k.is_empty()
        && k.chars()
            .next()
            .is_some_and(|c| !is_ws(c) && !matches!(c, '#' | ':' | '\'' | '"' | '-'))
        && !k.contains(':')
        && !k.chars().next_back().is_some_and(is_ws);
    if valid_plain {
        k.to_string()
    } else {
        json_quote(k)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WriteKind {
    Text,
    List,
    Bool,
    Number,
}

pub(crate) fn field_lines(key: &str, kind: WriteKind, text: &str, block: bool) -> Vec<String> {
    let k = key_text(key);
    match kind {
        WriteKind::List => {
            let items: Vec<&str> = text
                .split([',', '，'])
                .map(|x| x.trim())
                .filter(|x| !x.is_empty())
                .collect();
            if block && !items.is_empty() {
                let mut out = Vec::with_capacity(items.len() + 1);
                out.push(format!("{k}:"));
                for x in items {
                    out.push(format!("  - {}", yaml_scalar(x)));
                }
                out
            } else {
                let rendered: Vec<String> = items.into_iter().map(flow_item).collect();
                vec![format!("{k}: [{}]", rendered.join(", "))]
            }
        }
        WriteKind::Bool => {
            vec![format!("{k}: {}", if text == "true" { "true" } else { "false" })]
        }
        WriteKind::Number if is_yaml_number(text) => vec![format!("{k}: {text}")],
        WriteKind::Text | WriteKind::Number => {
            if text.is_empty() {
                vec![format!("{k}:")]
            } else {
                vec![format!("{k}: {}", yaml_scalar(text))]
            }
        }
    }
}

pub fn edit_text(f: &PropertyField) -> String {
    if f.kind == PropKind::List {
        f.items.join(", ")
    } else {
        f.text.clone()
    }
}

fn splice_lines(
    yaml: &str,
    range: std::ops::Range<usize>,
    replacement: impl IntoIterator<Item = String>,
) -> String {
    let mut lines: Vec<String> = split_lines(yaml).into_iter().map(String::from).collect();
    lines.splice(range, replacement);
    lines.join("\n")
}

/// How a property without a value yet is written: several tags or other names are
/// a list, everything else is text.
fn new_kind(key: &str) -> WriteKind {
    match key.to_ascii_lowercase().as_str() {
        "tags" | "tag" | "keywords" | "aliases" | "alias" | "categories" | "authors" => WriteKind::List,
        _ => WriteKind::Text,
    }
}

fn upsert_property(yaml: &str, key: &str, text: &str, trim_key_first: bool) -> String {
    let trimmed = key.trim();
    let lookup = if trim_key_first {
        if trimmed.is_empty() {
            return yaml.to_string();
        }
        trimmed
    } else {
        key
    };
    let fields = read_properties(yaml);
    let found = fields.into_iter().find(|x| x.key == lookup).or_else(|| {
        (!trim_key_first && !trimmed.is_empty() && trimmed != key)
            .then(|| read_properties(yaml).into_iter().find(|x| x.key == trimmed))
            .flatten()
    });
    if let Some(f) = found {
        let kind = match f.kind {
            PropKind::List => WriteKind::List,
            PropKind::Bool => WriteKind::Bool,
            _ if f.raw.is_empty() && f.text.is_empty() && !text.is_empty() => new_kind(&f.key),
            _ if is_yaml_number(&f.raw) => WriteKind::Number,
            _ => WriteKind::Text,
        };
        return splice_lines(yaml, f.start..f.end, field_lines(&f.key, kind, text, f.block));
    }
    if trimmed.is_empty() {
        return yaml.to_string();
    }
    let mut lines: Vec<String> = if yaml.is_empty() {
        Vec::new()
    } else {
        split_lines(yaml).into_iter().map(String::from).collect()
    };
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.extend(field_lines(trimmed, new_kind(trimmed), text.trim(), false));
    lines.join("\n")
}

pub fn set_property(yaml: &str, key: &str, text: &str) -> String {
    upsert_property(yaml, key, text, false)
}

pub fn add_property(yaml: &str, key: &str, text: &str) -> String {
    upsert_property(yaml, key, text, true)
}

pub fn remove_property(yaml: &str, key: &str) -> String {
    let Some(f) = read_properties(yaml).into_iter().find(|x| x.key == key) else {
        return yaml.to_string();
    };
    splice_lines(yaml, f.start..f.end, std::iter::empty())
}

// ---- Whole-note front matter & modified-time stamping (`src/properties.js`) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteFront<'a> {
    pub yaml: &'a str,
    pub from: usize,
    pub to: usize,
    /// Byte offset right after `close` (`---` / `...` + optional spaces/tabs),
    /// matching `Block::Raw { kind: RawKind::FrontMatter }` source end.
    pub close_end: usize,
}

/// The end of a note's first line, its line ending included, when it opens front matter.
fn front_open_end(text: &str) -> Option<usize> {
    if !text.starts_with("---") {
        return None;
    }
    let open = text.split_inclusive('\n').next()?;
    crate::strip_eol(open)[3..].bytes().all(|b| b == b' ' || b == b'\t').then_some(open.len())
}

/// Splits a note's leading YAML front matter matching Electron `src/properties.js::splitFront`.
pub fn split_front(text: &str) -> Option<NoteFront<'_>> {
    let open_end = front_open_end(text)?;
    if !text[..open_end].ends_with('\n') {
        return None;
    }

    let bytes = text.as_bytes();
    let mut line_start = open_end;
    let mut line_idx = 0usize;
    while line_start < text.len() {
        let line_end = match text[line_start..].find('\n') {
            Some(rel) => line_start + rel,
            None => text.len(),
        };
        let content_end = if line_end > line_start && bytes[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        if line_idx >= 1 {
            let line = &text[line_start..content_end];
            if is_closing_fence(line) {
                let yaml_end = if line_start >= 2 && bytes[line_start - 2] == b'\r' {
                    line_start - 2
                } else {
                    line_start - 1
                };
                return Some(NoteFront {
                    yaml: &text[open_end..yaml_end],
                    from: open_end,
                    to: yaml_end,
                    close_end: content_end,
                });
            }
        }
        if line_end == text.len() {
            break;
        }
        line_start = line_end + 1;
        line_idx += 1;
    }
    None
}

/// Whether `text` opens front matter that it does not close.
pub(crate) fn has_unclosed_front(text: &str) -> bool {
    front_open_end(text).is_some() && split_front(text).is_none()
}

/// Replaces the note's front-matter YAML, preserving the note's line endings
/// (`src/properties.js::withFront`).
fn replace_front(text: &str, front: NoteFront<'_>, yaml: &str) -> String {
    let probe_end = (front.to + 2).min(text.len());
    let has_crlf = text.as_bytes()[..probe_end].windows(2).any(|w| w == b"\r\n");
    let eol = if has_crlf { "\r\n" } else { "\n" };
    let body = yaml.replace("\r\n", "\n").replace('\n', eol);
    format!("{}{body}{}", &text[..front.from], &text[front.to..])
}

pub fn is_modified_key(key: &str) -> bool {
    matches!(known_property(key), Some((_, PropIcon::Clock)))
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

fn civil_secs(y: i32, m: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    days_from_civil(y, m, d) * 86400
        + i64::from(h) * 3600
        + i64::from(mi) * 60
        + i64::from(s)
}

/// Local wall-clock timestamp with subsecond precision and UTC offset, used for
/// modified-time stamping (`src/properties.js::restampValue`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StampTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    pub offset_minutes: i32,
}

impl StampTime {
    pub fn now() -> Self {
        #[cfg(windows)]
        {
            #[repr(C)]
            #[derive(Clone, Copy)]
            struct SystemTime {
                w_year: u16,
                w_month: u16,
                w_day_of_week: u16,
                w_day: u16,
                w_hour: u16,
                w_minute: u16,
                w_second: u16,
                w_milliseconds: u16,
            }
            unsafe extern "system" {
                fn GetSystemTime(lp_system_time: *mut SystemTime);
                fn GetLocalTime(lp_system_time: *mut SystemTime);
                fn SystemTimeToTzSpecificLocalTime(
                    lp_time_zone_information: *const core::ffi::c_void,
                    lp_universal_time: *const SystemTime,
                    lp_local_time: *mut SystemTime,
                ) -> i32;
            }
            let zero = SystemTime {
                w_year: 0,
                w_month: 0,
                w_day_of_week: 0,
                w_day: 0,
                w_hour: 0,
                w_minute: 0,
                w_second: 0,
                w_milliseconds: 0,
            };
            let mut utc_st = zero;
            let mut local_st = zero;
            unsafe {
                GetSystemTime(&mut utc_st);
                if SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc_st, &mut local_st) == 0 {
                    GetLocalTime(&mut local_st);
                }
            }
            let utc_secs = civil_secs(
                i32::from(utc_st.w_year),
                u32::from(utc_st.w_month),
                u32::from(utc_st.w_day),
                u32::from(utc_st.w_hour),
                u32::from(utc_st.w_minute),
                u32::from(utc_st.w_second),
            );
            let local_secs = civil_secs(
                i32::from(local_st.w_year),
                u32::from(local_st.w_month),
                u32::from(local_st.w_day),
                u32::from(local_st.w_hour),
                u32::from(local_st.w_minute),
                u32::from(local_st.w_second),
            );
            return Self {
                year: i32::from(local_st.w_year),
                month: u32::from(local_st.w_month),
                day: u32::from(local_st.w_day),
                hour: u32::from(local_st.w_hour),
                minute: u32::from(local_st.w_minute),
                second: u32::from(local_st.w_second),
                millisecond: u32::from(local_st.w_milliseconds),
                offset_minutes: ((local_secs - utc_secs) / 60) as i32,
            };
        }
        #[cfg(unix)]
        {
            #[repr(C, align(8))]
            struct TmBuf {
                fields: [i32; 32],
            }
            unsafe extern "C" {
                fn localtime_r(timep: *const i64, result: *mut TmBuf) -> *mut TmBuf;
            }
            let dur = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let secs = dur.as_secs() as i64;
            let ms = dur.subsec_millis();
            let mut tm = TmBuf { fields: [0; 32] };
            unsafe {
                if !localtime_r(&secs, &mut tm).is_null() {
                    let year = tm.fields[5] + 1900;
                    let month = (tm.fields[4] + 1) as u32;
                    let day = tm.fields[3] as u32;
                    let hour = tm.fields[2] as u32;
                    let minute = tm.fields[1] as u32;
                    let second = (tm.fields[0] as u32).min(59);
                    let local_secs = civil_secs(year, month, day, hour, minute, second);
                    return Self {
                        year,
                        month,
                        day,
                        hour,
                        minute,
                        second,
                        millisecond: ms,
                        offset_minutes: ((local_secs - secs) / 60) as i32,
                    };
                }
            }
        }
        #[allow(unreachable_code)]
        Self {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            millisecond: 0,
            offset_minutes: 0,
        }
    }

    pub fn utc_parts(self) -> (i32, u32, u32, u32, u32, u32, u32) {
        let local_secs = civil_secs(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        );
        let utc_secs = local_secs - i64::from(self.offset_minutes) * 60;
        let days = utc_secs.div_euclid(86400);
        let rem = utc_secs.rem_euclid(86400) as u32;
        let (year, month, day) = civil_from_days(days);
        let hour = rem / 3600;
        let minute = (rem % 3600) / 60;
        let second = rem % 60;
        (year, month, day, hour, minute, second, self.millisecond)
    }

    pub fn to_local_timestamp(self) -> crate::ctxanchor::LocalTimestamp {
        crate::ctxanchor::LocalTimestamp {
            year: self.year,
            month: self.month,
            day: self.day,
            hour: self.hour,
            minute: self.minute,
        }
    }

    /// Parses `"YYYY-MM-DD[T ]HH:MM[:SS[.frac]][Z|[+-]HH[:]MM]"` for scripts/tests.
    pub fn parse(s: &str) -> Option<Self> {
        let m = parse_stamp_format(s.trim())?;
        let (Some(hour), Some(minute)) = (m.hour, m.minute) else {
            return None;
        };
        let second = m.second.unwrap_or(0);
        let millisecond = m
            .frac
            .and_then(|frac_str| {
                let ms_str: String = frac_str.chars().take(3).collect();
                format!("{ms_str:0<3}").parse().ok()
            })
            .unwrap_or(0);
        let offset_minutes = match m.zone {
            StampZone::None => Self::now().offset_minutes,
            StampZone::Utc => 0,
            StampZone::Offset { minutes, .. } => minutes,
        };
        Some(Self {
            year: m.year,
            month: m.month,
            day: m.day,
            hour,
            minute,
            second,
            millisecond,
            offset_minutes,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StampZone {
    None,
    Utc,
    Offset { minutes: i32, has_colon: bool },
}

fn parse_stamp_format(s: &str) -> Option<ScannedDateTime<'_>> {
    let p = scan_iso_datetime(s)?;
    if (p.zone != StampZone::None && p.sep.is_none())
        || (p.zone == StampZone::None && !p.gap.is_empty())
        || !p.gap.bytes().all(|c| c.is_ascii_whitespace())
    {
        return None;
    }
    Some(p)
}

/// Formats `now` matching the date/time format of `value` (`src/properties.js::restampValue`),
/// or returns `None` if `value` is not a recognized timestamp format.
pub fn restamp_value(value: &str, now: StampTime) -> Option<String> {
    let fmt = parse_stamp_format(value.trim())?;
    let utc = fmt.zone == StampZone::Utc;
    let (yr, mo, dy, hr, mi, sc, ms) = if utc {
        now.utc_parts()
    } else {
        (
            now.year,
            now.month,
            now.day,
            now.hour,
            now.minute,
            now.second,
            now.millisecond,
        )
    };
    let mut out = format!("{yr:04}-{mo:02}-{dy:02}");
    let Some(sep) = fmt.sep else {
        return Some(out);
    };
    out.push(sep);
    out.push_str(&format!("{hr:02}:{mi:02}"));
    if fmt.second.is_some() {
        out.push_str(&format!(":{sc:02}"));
        if let Some(flen) = fmt.frac.map(str::len) {
            let ms3 = format!("{ms:03}");
            out.push('.');
            if flen <= 3 {
                out.push_str(&ms3[..flen]);
            } else {
                out.push_str(&ms3);
                for _ in 3..flen {
                    out.push('0');
                }
            }
        }
    }
    match fmt.zone {
        StampZone::None => Some(out),
        StampZone::Utc => {
            out.push_str(fmt.gap);
            out.push('Z');
            Some(out)
        }
        StampZone::Offset { has_colon, .. } => {
            let sign = if now.offset_minutes < 0 { '-' } else { '+' };
            let abs = now.offset_minutes.abs();
            out.push_str(fmt.gap);
            out.push(sign);
            out.push_str(&format!("{:02}", abs / 60));
            if has_colon {
                out.push(':');
            }
            out.push_str(&format!("{:02}", abs % 60));
            Some(out)
        }
    }
}

/// Updates existing single-line modified-time properties in `text` when `text != base`
/// and the property was not manually changed since `base` (`src/properties.js::restampNote`).
pub fn restamp_note(text: &str, base: &str, now: StampTime) -> String {
    if text == base {
        return text.to_string();
    }
    let Some(front) = split_front(text) else {
        return text.to_string();
    };
    let before: HashMap<String, String> = split_front(base)
        .map(|bf| read_properties(bf.yaml))
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.key, f.raw))
        .collect();
    let mut yaml = front.yaml.to_string();
    for f in read_properties(front.yaml) {
        if !is_modified_key(&f.key) || f.end - f.start != 1 {
            continue;
        }
        if before.get(&f.key) != Some(&f.raw) {
            continue;
        }
        if let Some(next) = restamp_value(&f.text, now) {
            if next != f.text {
                yaml = set_property(&yaml, &f.key, &next);
            }
        }
    }
    if yaml == front.yaml {
        text.to_string()
    } else {
        replace_front(text, front, &yaml)
    }
}

// ---- Document integration for front matter & source editing ----

impl Document {
    /// Whether `p` addresses a `Block::Raw { kind: RawKind::FrontMatter }`.
    pub fn is_frontmatter(&self, p: &TextPath) -> bool {
        self.frontmatter_source(p).is_some()
    }

    /// Raw source of the front-matter block at `p`, if any.
    pub fn frontmatter_source(&self, p: &TextPath) -> Option<&str> {
        if p.cell.is_some() || !p.steps.is_empty() {
            return None;
        }
        match self.node(p) {
            Some(Block::Raw {
                source,
                kind: RawKind::FrontMatter,
            }) => Some(source.as_str()),
            _ => None,
        }
    }

    /// Replaces the YAML body of front-matter block `block_ix`, preserving its
    /// opening/closing delimiters (`PropertiesView.write`).
    pub fn set_frontmatter_yaml(&mut self, block_ix: usize, new_yaml: &str) -> bool {
        let p = TextPath::top(block_ix);
        let Some(Block::Raw {
            source,
            kind: RawKind::FrontMatter,
        }) = self.node_mut(&p)
        else {
            return false;
        };
        let parts = split_frontmatter_block(source);
        let next = join_frontmatter_block(parts.lead, new_yaml, parts.tail);
        if next == *source {
            return false;
        }
        *source = next;
        true
    }

    /// Replaces the full raw source of the front-matter block at `p`.
    pub fn set_frontmatter_source(&mut self, p: &TextPath, next_source: String) -> bool {
        if p.cell.is_some() || !p.steps.is_empty() {
            return false;
        }
        let Some(Block::Raw {
            source,
            kind: RawKind::FrontMatter,
        }) = self.node_mut(p)
        else {
            return false;
        };
        if *source == next_source {
            return false;
        }
        *source = next_source;
        true
    }

    /// Whether the block immediately following front-matter `block_ix` is a
    /// level-one heading (Electron `PropertiesView.bodyHeading`).
    pub fn frontmatter_has_leading_h1(&self, block_ix: usize) -> bool {
        matches!(
            self.blocks.get(block_ix + 1).map(|e| &e.block),
            Some(Block::Heading { level: 1, .. })
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRICKY_YAML: &str = concat!(
        "\"a: b\": hello # trailing comment\n",
        "'x': 'it''s ok'\n",
        "-foo: bar\n",
        "spaced   :   value\n",
        "tags: [a, \"b, c\", 'd''e']\n",
        "aliases:\n",
        "  - first\n",
        "  - \"second, item\"\n",
        "flag_raw: true\n",
        "flag_upper: FALSE\n",
        "flag_quoted: \"true\"\n",
        "when: 2026-03-14\n",
        "link: https://example.com/a?b=1\n",
        "num: 42\n",
        "nested:\n",
        "  a: 1\n",
        "block: |\n",
        "  hi\n",
        "inline: {a: 1}",
    );

    #[test]
    fn format_date_matches_electron_zh_cn() {
        assert_eq!(format_date_for("2026-03-14", false, Lang::Zh), "2026年3月14日");
        assert_eq!(format_date_for("2026-03-14", true, Lang::Zh), "2026年3月14日星期六");
        assert_eq!(
            format_date_for("2026-03-14 14:32", false, Lang::Zh),
            "2026年3月14日 14:32"
        );
        assert_eq!(
            format_date_for("2026-03-14T14:32:00Z", true, Lang::Zh),
            "2026年3月14日星期六 14:32"
        );
        assert_eq!(
            format_date_for("2026-11-26 09:05:12+08:00", true, Lang::Zh),
            "2026年11月26日星期四 09:05"
        );
        assert_eq!(
            format_date_for("2026-03-14T00:00", false, Lang::Zh),
            "2026年3月14日 00:00"
        );
    }

    #[test]
    fn format_date_matches_electron_en_us() {
        assert_eq!(format_date_for("2026-03-14", false, Lang::En), "March 14, 2026");
        assert_eq!(
            format_date_for("2026-03-14", true, Lang::En),
            "Saturday, March 14, 2026"
        );
        assert_eq!(
            format_date_for("2026-03-14 14:32", false, Lang::En),
            "March 14, 2026 14:32"
        );
        assert_eq!(
            format_date_for("2026-03-14T14:32:00Z", true, Lang::En),
            "Saturday, March 14, 2026 14:32"
        );
        assert_eq!(
            format_date_for("2026-11-26 09:05:12+08:00", true, Lang::En),
            "Thursday, November 26, 2026 09:05"
        );
        assert_eq!(
            format_date_for("2026-03-14T00:00", false, Lang::En),
            "March 14, 2026 00:00"
        );
    }

    #[test]
    fn reads_all_property_kinds_matching_electron() {
        let fields = read_properties(TRICKY_YAML);
        assert_eq!(fields.len(), 15);

        assert_eq!(fields[0].key, "a: b");
        assert_eq!(fields[0].raw, "hello");
        assert_eq!(fields[0].kind, PropKind::Text);

        assert_eq!(fields[1].key, "x");
        assert_eq!(fields[1].text, "it's ok");

        assert_eq!(fields[2].key, "-foo");
        assert_eq!(fields[2].text, "bar");

        assert_eq!(fields[3].key, "spaced");
        assert_eq!(fields[3].text, "value");

        assert_eq!(fields[4].key, "tags");
        assert_eq!(fields[4].kind, PropKind::List);
        assert!(!fields[4].block);
        assert_eq!(fields[4].items, vec!["a", "\"b", "c\"", "d'e"]);
        assert_eq!(edit_text(&fields[4]), "a, \"b, c\", d'e");

        assert_eq!(fields[5].key, "aliases");
        assert_eq!(fields[5].kind, PropKind::List);
        assert!(fields[5].block);
        assert_eq!(fields[5].items, vec!["first", "second, item"]);
        assert_eq!(edit_text(&fields[5]), "first, second, item");

        assert_eq!(fields[6].kind, PropKind::Bool);
        assert_eq!(fields[7].kind, PropKind::Bool);
        assert_eq!(fields[7].text, "FALSE");
        assert_eq!(fields[8].kind, PropKind::Text);
        assert_eq!(fields[8].text, "true");

        assert_eq!(fields[9].kind, PropKind::Date);
        assert_eq!(fields[10].kind, PropKind::Url);
        assert_eq!(fields[11].kind, PropKind::Text);
        assert_eq!(fields[11].text, "42");

        assert_eq!(fields[12].kind, PropKind::Complex);
        assert_eq!(fields[12].text, "a: 1");
        assert_eq!(fields[13].kind, PropKind::Complex);
        assert_eq!(fields[13].text, "|\nhi");
        assert_eq!(fields[14].kind, PropKind::Complex);
        assert_eq!(fields[14].text, "{a: 1}");
    }

    #[test]
    fn yaml_scalar_quoting_matches_electron() {
        let cases = [
            ("", ""),
            ("hello", "hello"),
            ("hello world", "hello world"),
            ("a: b", "\"a: b\""),
            ("a:b", "a:b"),
            ("x # y", "\"x # y\""),
            ("x#y", "x#y"),
            (" leading", "\" leading\""),
            ("trailing ", "\"trailing \""),
            ("-dash", "\"-dash\""),
            ("?q", "\"?q\""),
            (":colon", "\":colon\""),
            ("[arr]", "\"[arr]\""),
            ("{obj}", "\"{obj}\""),
            ("#hash", "\"#hash\""),
            ("&amp", "\"&amp\""),
            ("*star", "\"*star\""),
            ("!bang", "\"!bang\""),
            ("|pipe", "\"|pipe\""),
            (">gt", "\">gt\""),
            ("'sq", "\"'sq\""),
            ("\"dq", "\"\\\"dq\""),
            ("%pct", "\"%pct\""),
            ("@at", "\"@at\""),
            ("`bt", "\"`bt\""),
            ("true", "\"true\""),
            ("FALSE", "\"FALSE\""),
            ("null", "\"null\""),
            ("yes", "\"yes\""),
            ("no", "\"no\""),
            ("on", "\"on\""),
            ("off", "\"off\""),
            ("~", "\"~\""),
            ("42", "\"42\""),
            ("-3.5", "\"-3.5\""),
            ("1e5", "\"1e5\""),
            ("1_000", "\"1_000\""),
            (".5", "\".5\""),
        ];
        for (input, expected) in cases {
            assert_eq!(yaml_scalar(input), expected, "scalar {input:?}");
        }
    }

    #[test]
    fn set_add_remove_match_electron_oracle() {
        let s1 = set_property(TRICKY_YAML, "aliases", "x, y，z");
        assert!(s1.contains("aliases:\n  - x\n  - y\n  - z\n"));

        let s2 = set_property(TRICKY_YAML, "aliases", "");
        assert!(s2.contains("aliases: []\n"));

        let s3 = set_property(TRICKY_YAML, "tags", "one, a: b, [c]");
        assert!(s3.contains("tags: [one, \"a: b\", \"[c]\"]\n"));

        let s4 = set_property(TRICKY_YAML, "flag_upper", "true");
        assert!(s4.contains("flag_upper: true\n"));

        let s5 = set_property(TRICKY_YAML, "num", "99");
        assert!(s5.contains("num: 99\n"));

        let s6 = set_property(TRICKY_YAML, "num", "abc");
        assert!(s6.contains("num: abc\n"));

        let s7 = set_property(TRICKY_YAML, "when", "tomorrow: soon");
        assert!(s7.contains("when: \"tomorrow: soon\"\n"));

        assert_eq!(
            add_property("a: 1\n\n", "b:c", "  true  "),
            "a: 1\n\"b:c\": \"true\""
        );
        assert_eq!(
            add_property("a: 1\nb: 2", "a", "hello # world"),
            "a: \"hello # world\"\nb: 2"
        );
        assert!(!remove_property(TRICKY_YAML, "aliases").contains("aliases:"));
        assert_eq!(remove_property("only: 1", "only"), "");
    }

    // A new list property holds one item per name, not all names as one text.
    #[test]
    fn new_tags_and_aliases_are_written_as_a_list() {
        assert_eq!(add_property("", "tags", "work, home"), "tags: [work, home]");
        assert_eq!(add_property("a: 1", "Aliases", "x，y"), "a: 1\nAliases: [x, y]");
        assert_eq!(set_property("tags:\na: 1", "tags", "work"), "tags: [work]\na: 1");
        assert_eq!(add_property("", "description", "one, two"), "description: one, two");
        // One text that is there already stays one text.
        assert_eq!(set_property("tags: old", "tags", "new, more"), "tags: new, more");
        let fields = read_properties("tags: [work, home]");
        assert_eq!(fields[0].items, ["work", "home"]);
    }

    // What the card writes for a value with " #" is read back whole.
    #[test]
    fn a_number_sign_in_a_quoted_value_is_no_comment() {
        for text in ["Meeting #3", "say \"a #1\" #2", "it's #1", "back\\slash #4"] {
            let yaml = add_property("", "title", text);
            assert_eq!(read_properties(&yaml)[0].text, text, "{yaml}");
        }
        let items = |yaml: &str| read_properties(yaml)[0].items.clone();
        assert_eq!(items("tags: [work, \"C #\"] # mine"), ["work", "C #"]);
        assert_eq!(items("tags: ['it''s #1', b]"), ["it's #1", "b"]);
        let text = |yaml: &str| read_properties(yaml)[0].text.clone();
        assert_eq!(text("a: \"x\" # note"), "x");
        assert_eq!(text("a: plain \"x # note"), "plain \"x");
        assert_eq!(text("a: 'open # note"), "'open");
    }

    #[test]
    fn document_frontmatter_round_trip_matches_electron() {
        let src = "---\ntitle: Hello\ndate: 2026-03-14\ntags: [a, b]\n---\n\nBody.\n";
        let mut doc = Document::open(src);
        let parts = split_frontmatter_block(doc.frontmatter_source(&TextPath::top(0)).unwrap());
        let next = set_property(parts.yaml, "title", "Renamed: Note");
        assert!(doc.set_frontmatter_yaml(0, &next));
        assert_eq!(
            doc.save(),
            "---\ntitle: \"Renamed: Note\"\ndate: 2026-03-14\ntags: [a, b]\n---\n\nBody.\n"
        );
    }

    #[test]
    fn split_front_and_with_front_match_electron() {
        assert_eq!(split_front("# no\n"), None);
        assert_eq!(split_front("---\n---\n"), None);
        let src = "---\na: 1\n---\nbody";
        let f = split_front(src).unwrap();
        assert_eq!(f.yaml, "a: 1");
        assert_eq!(f.from, 4);
        assert_eq!(f.to, 8);
        assert_eq!(f.close_end, 12);
        assert_eq!(
            replace_front("---\na: 1\n---\nx", split_front("---\na: 1\n---\nx").unwrap(), "a: 2\nb: 3"),
            "---\na: 2\nb: 3\n---\nx"
        );

        let crlf_dots = "---\r\na: 1\r\nb: 2\r\n...\r\n";
        let f2 = split_front(crlf_dots).unwrap();
        assert_eq!(f2.yaml, "a: 1\r\nb: 2");
        assert_eq!(
            replace_front(crlf_dots, f2, "a: 1\nb: 3"),
            "---\r\na: 1\r\nb: 3\r\n...\r\n"
        );
        assert_eq!(
            replace_front("---\r\na: 1\r\n---\r\nx", split_front("---\r\na: 1\r\n---\r\nx").unwrap(), "a: 1\nb: 2"),
            "---\r\na: 1\r\nb: 2\r\n---\r\nx"
        );
    }

    #[test]
    fn restamp_value_matches_all_electron_formats() {
        // 2026-03-14 09:05:07.250 -05:00 -> UTC 2026-03-14T14:05:07.250Z
        let now = StampTime {
            year: 2026,
            month: 3,
            day: 14,
            hour: 9,
            minute: 5,
            second: 7,
            millisecond: 250,
            offset_minutes: -300,
        };
        let cases = [
            ("2020-01-02", "2026-03-14"),
            ("2020-01-02 03:04", "2026-03-14 09:05"),
            ("2020-01-02T03:04", "2026-03-14T09:05"),
            ("2020-01-02T03:04:05", "2026-03-14T09:05:07"),
            ("2020-01-02 03:04:05.1", "2026-03-14 09:05:07.2"),
            (
                "2020-01-02T03:04:05.0000000+08:00",
                "2026-03-14T09:05:07.2500000-05:00",
            ),
            ("2020-01-02T03:04:05+0800", "2026-03-14T09:05:07-0500"),
            ("2020-01-02 03:04 +08:00", "2026-03-14 09:05 -05:00"),
            ("2020-01-02T03:04:05Z", "2026-03-14T14:05:07Z"),
            ("2020-01-02T03:04:05.000Z", "2026-03-14T14:05:07.250Z"),
        ];
        for (was, is) in cases {
            assert_eq!(restamp_value(was, now).as_deref(), Some(is), "{was}");
        }
        for odd in [
            "2020/01/02",
            "2020年1月2日",
            "yesterday",
            "",
            "2020-01-02Z",
            "1700000000",
        ] {
            assert_eq!(restamp_value(odd, now), None, "{odd}");
        }

        // Positive offset crossing UTC day boundary: 2026-03-14 02:05 +08:00 -> 2026-03-13T18:05Z
        let utc_prev = StampTime {
            year: 2026,
            month: 3,
            day: 14,
            hour: 2,
            minute: 5,
            second: 0,
            millisecond: 0,
            offset_minutes: 480,
        };
        assert_eq!(
            restamp_value("2020-01-02T03:04:05Z", utc_prev).as_deref(),
            Some("2026-03-13T18:05:00Z")
        );
    }

    #[test]
    fn restamp_note_matches_electron_rules() {
        let now = StampTime {
            year: 2026,
            month: 3,
            day: 14,
            hour: 9,
            minute: 5,
            second: 7,
            millisecond: 250,
            offset_minutes: -300,
        };
        let base = "---\ntitle: T\nmodified: 2020-01-02 03:04\n---\n\nText.\n";
        let edited = base.replace("Text.", "Text, more.");
        let stamped = edited.replace("2020-01-02 03:04", "2026-03-14 09:05");
        assert_eq!(restamp_note(&edited, base, now), stamped);
        // Nothing changed: byte-for-byte identical.
        assert_eq!(restamp_note(base, base, now), base);
        // Already stamped as base: saving again changes nothing.
        assert_eq!(restamp_note(&stamped, &stamped, now), stamped);

        // `updated` quoted, unreadable `lastmod` kept untouched.
        let two = "---\nupdated: \"2020-01-02\"\nlastmod: 2020年1月2日\n---\nA\n";
        assert_eq!(
            restamp_note(&two.replace('A', "B"), two, now),
            "---\nupdated: 2026-03-14\nlastmod: 2020年1月2日\n---\nB\n"
        );

        // No modified time: none added; no front matter: unchanged.
        let plain = "---\ntitle: T\n---\nA\n";
        assert_eq!(restamp_note(&plain.replace('A', "B"), plain, now), plain.replace('A', "B"));
        assert_eq!(restamp_note("B\n", "A\n", now), "B\n");

        // Manually changed modified time is preserved.
        let by_hand = edited.replace("2020-01-02 03:04", "2019-05-05 05:05");
        assert_eq!(restamp_note(&by_hand, base, now), by_hand);

        // New note whose template gave it a modified time.
        assert_eq!(
            restamp_note(
                "---\nmodified: 2020-01-02\n---\nA",
                "---\nmodified: 2020-01-02\n---\n",
                now
            ),
            "---\nmodified: 2026-03-14\n---\nA"
        );

        // Windows CRLF line breaks preserved.
        let crlf = base.replace('\n', "\r\n");
        let crlf_edited = crlf.replace("Text.", "X");
        let crlf_expected = stamped
            .replace("Text, more.", "X")
            .replace('\n', "\r\n");
        assert_eq!(restamp_note(&crlf_edited, &crlf, now), crlf_expected);

        // Document round trip when updating frontmatter source slice.
        let mut doc = Document::open(&edited);
        let out = restamp_note(&doc.save(), base, now);
        let f = split_front(&out).unwrap();
        assert!(doc.set_frontmatter_source(&TextPath::top(0), out[..f.close_end].to_string()));
        assert_eq!(doc.save(), stamped);
    }
}
