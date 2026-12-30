//! Note properties (YAML front matter, `Block::Raw { kind: RawKind::FrontMatter }`):
//! parsing, date formatting, quoting, and line-by-line YAML updates ported
//! from Electron (`src/properties.js` and `src/rich/properties.js`).

use std::borrow::Cow;
use std::collections::HashMap;

use crate::doc::Document;
use crate::edit::TextPath;
use crate::i18n::{Lang, is_en, lang, t};
use crate::localtime::{LocalTime, days_from_civil};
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
    let (open, from) = line_at(source, 0);
    if open.starts_with("---") && from > open.len() {
        // The end of the YAML, and the start of the last line.
        let (mut to, mut last) = (from, from);
        loop {
            let (line, next) = line_at(source, last);
            if next > last + line.len() {
                (to, last) = (last + line.len(), next);
                continue;
            }
            if is_closing_fence(line.trim_end()) {
                return FrontMatterParts {
                    lead: &source[..from],
                    yaml: &source[from..to],
                    tail: line,
                };
            }
            break;
        }
    }
    FrontMatterParts {
        lead: "---\n",
        yaml: "",
        tail: "---",
    }
}

fn is_closing_fence(line: &str) -> bool {
    matches!(line.trim_end_matches(' '), "---" | "...")
}

/// Whether a front-matter source holds nothing but blank lines and fences, one
/// or both of them gone too.
pub fn frontmatter_is_blank(source: &str) -> bool {
    split_lines(source).iter().all(|l| l.trim().is_empty() || is_closing_fence(l.trim_end()))
}

/// Joins front-matter parts back into a raw block source (`PropertiesView.write`).
pub fn join_frontmatter_block(lead: &str, yaml: &str, tail: &str) -> String {
    let body = yaml.trim_end_matches(LINE_BREAKS);
    if body.is_empty() {
        format!("{lead}{tail}")
    } else {
        format!("{lead}{}{}{tail}", with_line_end_of(lead, body), line_end(lead))
    }
}

/// The line break an opening line ends with.
fn line_end(lead: &str) -> &str {
    &lead[lead.trim_end_matches(LINE_BREAKS).len()..]
}

/// `yaml` with the line ends of the front matter that opens with `lead`.
fn with_line_end_of(lead: &str, yaml: &str) -> String {
    split_lines(yaml).join(line_end(lead))
}

/// Each line's byte range, excluding its break, and the offset after the
/// break. Includes the empty line at EOF when the note ends with a break.
pub fn line_ranges(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, usize)> + '_ {
    let mut at = Some(0);
    std::iter::from_fn(move || {
        let start = at?;
        let (line, next) = line_at(text, start);
        let end = start + line.len();
        at = (next != end).then_some(next);
        Some((start..end, next))
    })
}

/// The lines of a note or its YAML, with CRLF, CR and LF treated alike.
pub fn split_lines(text: &str) -> Vec<&str> {
    line_ranges(text).map(|(range, _)| &text[range]).collect()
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
    has_second: bool,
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
    let mut has_second = false;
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
        pos += 6;
        if pos + 3 <= b.len()
            && b[pos] == b':'
            && b[pos + 1].is_ascii_digit()
            && b[pos + 2].is_ascii_digit()
        {
            has_second = true;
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
        if !matches!(zb.first(), Some(b'+' | b'-')) {
            return None;
        }
        if zb.len() == 5 && zb[1..5].iter().all(u8::is_ascii_digit) {
            StampZone::Offset { has_colon: false }
        } else if zb.len() == 6
            && zb[1..3].iter().all(u8::is_ascii_digit)
            && zb[3] == b':'
            && zb[4..6].iter().all(u8::is_ascii_digit)
        {
            StampZone::Offset { has_colon: true }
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
        has_second,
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
fn is_technical(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "onenote_id" | "level" | "id" | "uuid" | "notebook" | "section"
    ) || k.starts_with('_')
        || k.ends_with("_id")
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

/// The properties of a note as its card shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardLayout {
    /// The title that stands above the card.
    pub title: Option<PropertyField>,
    pub shown: Vec<PropertyField>,
    /// Those kept for tools, folded under "另 N 项".
    pub technical: Vec<PropertyField>,
}

impl CardLayout {
    /// The rows of the card from top to bottom, with those that start folded.
    pub fn rows(&self) -> impl Iterator<Item = &PropertyField> {
        self.shown.iter().chain(&self.technical)
    }

    /// The date shown in the line that sums the card up (`when` in `propertiesCard`).
    pub fn when(&self) -> Option<&PropertyField> {
        ["created", "date", "modified", "updated"].iter().find_map(|key| {
            self.rows().find(|f| f.key.eq_ignore_ascii_case(key) && !f.text.is_empty())
        })
    }
}

/// What the properties card of a note shows, in which order. With `title_above`, when no
/// heading of the note names it, the `title` property that is a line of text stands above the
/// card instead of in it.
pub fn card_layout(yaml: &str, title_above: bool) -> CardLayout {
    let mut fields = read_properties(yaml);
    let is_title = |f: &PropertyField| {
        f.key.eq_ignore_ascii_case("title")
            && !matches!(f.kind, PropKind::List | PropKind::Bool | PropKind::Complex)
            && !f.text.trim().is_empty()
    };
    let title_ix = if title_above { fields.iter().position(is_title) } else { None };
    let title = title_ix.map(|ix| fields.remove(ix));
    let (technical, shown) = fields.into_iter().partition(|f| is_technical(&f.key));
    CardLayout { title, shown, technical }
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

/// A note's front matter. Offsets count bytes of the whole text, a byte order
/// mark included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteFront<'a> {
    /// The fences and what is between them, as `Block::Raw { kind:
    /// RawKind::FrontMatter }` holds it.
    pub source: &'a str,
    pub yaml: &'a str,
    pub from: usize,
    pub to: usize,
    /// The start of the first line behind the closing fence.
    pub body: usize,
}

const LINE_BREAKS: [char; 2] = ['\r', '\n'];

/// The line at `at` without its line break, and where the next one starts. A
/// lone `\r` ends a line too, as the Markdown parser reads it.
fn line_at(text: &str, at: usize) -> (&str, usize) {
    let rest = &text[at..];
    let line = rest.split(LINE_BREAKS).next().unwrap_or(rest);
    let eol = match rest[line.len()..].as_bytes() {
        [b'\r', b'\n', ..] => 2,
        [_, ..] => 1,
        [] => 0,
    };
    (line, at + line.len() + eol)
}

/// Where a note's front matter opens (behind a byte order mark) and where its
/// YAML begins. A blank line or a closing fence below the opening one makes it
/// a rule.
fn front_open(text: &str) -> Option<(usize, usize)> {
    let start = text.len() - text.strip_prefix('\u{feff}').unwrap_or(text).len();
    let (open, from) = line_at(text, start);
    if !open.strip_prefix("---")?.bytes().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let (first, _) = line_at(text, from);
    let blank = first.bytes().all(|b| b.is_ascii_whitespace() || b == b'\x0b');
    (!blank && !is_closing_fence(first)).then_some((start, from))
}

/// The YAML front matter a note begins with. This is the one place that decides
/// where it begins and ends, by the rule of the Markdown parser that draws the
/// note (`Tag::MetadataBlock`): fences not indented, the first line below the
/// opening one neither blank nor a fence, the closing one `---` or `...` with
/// only spaces behind it.
pub fn split_front(text: &str) -> Option<NoteFront<'_>> {
    let (start, from) = front_open(text)?;
    let (mut at, mut to) = (from, from);
    while at < text.len() {
        let (line, next) = line_at(text, at);
        if is_closing_fence(line) {
            return Some(NoteFront {
                source: &text[start..at + line.len()],
                yaml: &text[from..to],
                from,
                to,
                body: next,
            });
        }
        to = at + line.len();
        at = next;
    }
    None
}

/// What a note holds behind its front matter, without a byte order mark.
pub(crate) fn behind_front(text: &str) -> &str {
    split_front(text).map_or_else(|| text.strip_prefix('\u{feff}').unwrap_or(text), |front| &text[front.body..])
}

/// `text` with spaces in place of its front matter, line breaks kept: what is
/// searched for links and headings, every one of them at the byte and in the
/// line it has in the note.
pub fn front_blanked(text: &str) -> Cow<'_, str> {
    let Some(front) = split_front(text) else {
        return Cow::Borrowed(text);
    };
    let blank = |b: u8| if LINE_BREAKS.contains(&char::from(b)) { char::from(b) } else { ' ' };
    let mut out: String = text[..front.body].bytes().map(blank).collect();
    out.push_str(&text[front.body..]);
    Cow::Owned(out)
}

/// How many lines of a note its front matter takes.
pub(crate) fn front_lines(text: &str) -> usize {
    split_front(text).map_or(0, |front| split_lines(front.source).len())
}

/// The bytes of line `line` of `text` (behind any byte order mark), without
/// its line ending. Lines count from 0, as `IndexListEntry::line` does, and a
/// lone `\r` ends a line too.
pub fn line_byte_range(text: &str, line: usize) -> Option<std::ops::Range<usize>> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bom = text.len() - body.len();
    line_ranges(body).nth(line).map(|(range, _)| bom + range.start..bom + range.end)
}

/// Whether `text` opens front matter that it does not close.
pub(crate) fn has_unclosed_front(text: &str) -> bool {
    front_open(text).is_some() && split_front(text).is_none()
}

/// Replaces the note's front-matter YAML, preserving the note's line endings
/// (`src/properties.js::withFront`).
fn replace_front(text: &str, front: NoteFront<'_>, yaml: &str) -> String {
    let lead = &text[..front.from];
    format!("{lead}{}{}", with_line_end_of(lead, yaml), &text[front.to..])
}

pub fn is_modified_key(key: &str) -> bool {
    matches!(known_property(key), Some((_, PropIcon::Clock)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StampZone {
    None,
    Utc,
    Offset { has_colon: bool },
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
pub fn restamp_value(value: &str, now: LocalTime) -> Option<String> {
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
    if fmt.has_second {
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
        StampZone::Offset { has_colon } => {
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
pub fn restamp_note(text: &str, base: &str, now: LocalTime) -> String {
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
                ..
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
            ..
        }) = self.node_mut(&p)
        else {
            return false;
        };
        let parts = split_frontmatter_block(source);
        let next = join_frontmatter_block(parts.lead, new_yaml, parts.tail);
        if next == *source {
            return false;
        }
        crate::edit::replace_source(source, None, &next, None);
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
            ..
        }) = self.node_mut(p)
        else {
            return false;
        };
        if *source == next_source {
            return false;
        }
        crate::edit::replace_source(source, None, &next_source, None);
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

/// Notes, each with the byte where its front matter ends, a byte order mark
/// counted (0: it has none), and whether the lines `title: Front`,
/// `# In front`, a comment and a link to `in.md` are text of the note. A front
/// matter with them ends at the byte, or the note goes on with `# Body` and a
/// link to `out.md`.
#[cfg(test)]
pub(crate) fn front_samples() -> Vec<(String, usize, bool)> {
    const LINES: &str = "title: Front\nstatus: open\n# In front\n<!-- in front -->\n- [In](in.md)\n";
    const BODY: &str = "# Body\n\n- [Out](out.md)\n\nText.\n";
    let mut out = Vec::new();
    // Front matter, and what the note holds behind it.
    for (front, rest) in [
        ("", "BODY"),
        ("---\nLINES---\n", "\nBODY"),
        ("---\nLINES...\n", "\nBODY"),
        // Two fences in a row.
        ("", "---\n---\n\nBODY"),
        ("", "---\n---"),
        // A blank first line, and one of spaces.
        ("", "---\n\nLINES---\n\nBODY"),
        ("", "---\n \t \nLINES---\n\nBODY"),
        // An indented fence.
        ("", "  ---\nLINES---\n\nBODY"),
        ("", "---\nLINES ---\n\nBODY"),
        // White space behind the fences: a tab does not close.
        ("--- \t\nLINES---  \n", "\nBODY"),
        ("", "---\nLINES---\t\n\nBODY"),
        // Windows line ends, and a byte order mark.
        ("---\r\nLINES---\r\n", "\r\nBODY"),
        ("", "---\r\n---\r\n\r\nBODY"),
        ("", "---\r\n\r\nLINES---\r\n\r\nBODY"),
        ("\u{feff}---\nLINES---\n", "\nBODY"),
        ("", "\u{feff}---\n---\n\nBODY"),
        // Never closed.
        ("", "---\nLINESBODY"),
        // Without a line end.
        ("---\nLINES---", ""),
        // One fence alone.
        ("", "---"),
        ("", "---\n"),
    ] {
        let eol_of = format!("{front}{rest}");
        let fill = |part: &str| crate::match_crlf(&eol_of, &part.replace("LINES", LINES).replace("BODY", BODY));
        let (front, rest) = (fill(front), fill(rest));
        out.push((format!("{front}{rest}"), front.len(), rest.contains("In front")));
    }
    out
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

    /// Every line end the fences know divides the properties too, and the ones
    /// a note has are written again.
    #[test]
    fn a_property_edited_leaves_the_others_whatever_ends_the_lines() {
        for eol in ["\n", "\r\n", "\r"] {
            let note = |a: &str| ["---", a, "b: 2", "---", "Text.", ""].join(eol);
            let mut doc = Document::open(&note("a: 1"));
            let parts = split_frontmatter_block(doc.frontmatter_source(&TextPath::top(0)).unwrap());
            let keys: Vec<String> = read_properties(parts.yaml).into_iter().map(|f| f.key).collect();
            assert_eq!(keys, ["a", "b"], "{eol:?}");
            let next = set_property(parts.yaml, "a", "3");
            assert!(doc.set_frontmatter_yaml(0, &next));
            assert_eq!(doc.save(), note("a: 3"), "{eol:?}");

            let stamped = |day: &str| note(&format!("modified: {day}"));
            let now = LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 7,
                millisecond: 250,
                offset_minutes: 0,
            };
            let base = stamped("2020-01-02");
            let typed = |text: &str| text.replace("Text.", "More.");
            assert_eq!(restamp_note(&typed(&base), &base, now), typed(&stamped("2026-03-14")), "{eol:?}");
        }
        // An opening line alone, and a last line that is no fence.
        for source in ["---\r", "---\ra: 1\r"] {
            assert_eq!(split_frontmatter_block(source).lead, "---\n", "{source:?}");
        }
    }

    /// What is searched for links and headings keeps the places of the note.
    #[test]
    fn blanked_front_matter_keeps_bytes_and_lines() {
        for (note, end, _) in front_samples() {
            let seen = front_blanked(&note);
            assert_eq!(seen.len(), note.len(), "{note:?}");
            assert_eq!(seen[end..], note[end..], "{note:?}");
            assert!(seen[..end].trim().is_empty(), "{note:?}");
            assert_eq!(seen.lines().count(), note.lines().count(), "{note:?}");
        }
    }

    /// Where front matter begins and ends is asked in one place, and the
    /// parser that draws the note gives the same answer.
    #[test]
    fn the_parser_and_the_owner_agree_where_front_matter_ends() {
        use pulldown_cmark::{Event, Parser, Tag};
        let parser_opens = |text: &str| {
            matches!(
                Parser::new_ext(text, crate::read::options()).next(),
                Some(Event::Start(Tag::MetadataBlock(_)))
            )
        };
        for (note, end, _) in front_samples() {
            let text = note.trim_start_matches('\u{feff}');
            let block = &text[..end.saturating_sub(note.len() - text.len())];
            let source = (end > 0).then(|| block.trim_end_matches(LINE_BREAKS));
            let front = split_front(&note);
            assert_eq!(front.map_or(0, |f| f.body), end, "{note:?}");
            assert_eq!(front.map(|f| f.source), source, "{note:?}");
            assert_eq!(behind_front(&note), &text[block.len()..], "{note:?}");
            assert_eq!(front_lines(&note), block.lines().count(), "{note:?}");

            assert_eq!(parser_opens(text), end > 0, "{note:?}");
            let doc = Document::open(&note);
            assert_eq!(doc.has_frontmatter(), end > 0, "{note:?}");
            assert_eq!(doc.frontmatter_source(&TextPath::top(0)), source, "{note:?}");
            assert_eq!(doc.save(), note);
        }
        // A lone `\r` ends a line for the parser too.
        for (note, end) in [("---\ra: 1\r---\rText.\r", 13), ("---\r\ra: 1\r---\r\rText.\r", 0)] {
            assert_eq!(split_front(note).map_or(0, |f| f.body), end, "{note:?}");
            assert_eq!(parser_opens(note), end > 0, "{note:?}");
        }
    }

    /// Properties emptied in the editor stay the note's front matter, and no
    /// second one goes in front of them. Written and read again, the two
    /// fences are two rules.
    #[test]
    fn emptied_front_matter_is_kept_and_read_again_as_two_rules() {
        let mut doc = Document::open("---\na: 1\n---\n\nBody.\n");
        assert!(doc.set_frontmatter_source(&TextPath::top(0), "---\n---".into()));
        assert!(doc.has_frontmatter() && doc.frontmatter_emptied());
        assert_eq!(doc.frontmatter_yaml(), Some(""));
        assert!(!doc.insert_frontmatter("b: 2"));
        let saved = doc.save();
        assert_eq!(saved, "---\n---\n\nBody.\n");

        assert_eq!(split_front(&saved), None);
        let again = Document::open(&saved);
        assert!(!again.has_frontmatter());
        for block in &again.blocks[..2] {
            assert!(
                matches!(&block.block, Block::Raw { source, kind: RawKind::Rule, .. } if source == "---"),
                "{:?}",
                block.block
            );
        }
        assert_eq!(again.save(), saved);

        // The model still knows the block it holds: typed into, it is front matter.
        assert!(doc.set_frontmatter_yaml(0, "b: 2"));
        assert_eq!(doc.save(), "---\nb: 2\n---\n\nBody.\n");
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
        assert_eq!(f.source, "---\na: 1\n---");
        assert_eq!(behind_front(src), "body");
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
        let now = LocalTime {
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
        let utc_prev = LocalTime {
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
        let now = LocalTime {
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
        assert!(doc.set_frontmatter_source(&TextPath::top(0), f.source.to_string()));
        assert_eq!(doc.save(), stamped);
    }
}
