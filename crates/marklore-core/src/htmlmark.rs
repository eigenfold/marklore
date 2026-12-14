//! Inline HTML formatting marks (`<span style="color: …">`, `<mark>`, `<u>`,
//! `<sub>`, `<sup>`, `<small>`, `<kbd>`, `<b>`, `<i>`, `<s>`, `<font>`, …),
//! ported from Electron's `src/rich/markdown.js`, `src/text-colors.js`, and
//! `src/rich/commands.js`.

use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Tag};

use crate::doc::Document;
use crate::edit::{Caret, Flat, TextPath};
use crate::select::ordered;

/// Text inside a pair of inline HTML tags (`<span style="color: …">`,
/// `<mark>`, `<u>`, `<sub>`...): shown as Electron shows it, written back
/// with its tags exactly as they were.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HtmlMark {
    pub tag: String,
    pub open: String,
    pub close: String,
}

/// 8-bit sRGB color parsed from an inline HTML `style` or `color` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// Visual CSS properties extracted from an opening tag's `style` and `color`
/// attributes (matching Electron `src/rich/markdown.js::safeStyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SafeStyle {
    pub color: Option<Rgba8>,
    pub color_inherit: bool,
    pub bg: Option<Rgba8>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strike: Option<bool>,
}

/// Paint actions exposed on the selection bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaintKind {
    Highlight,
    Color,
}

/// Electron `src/text-colors.js::textColors` `(label, light_hex, dark_hex)`.
pub const TEXT_COLORS: &[(&str, &str, &str)] = &[
    ("红色", "#b23c36", "#ee9991"), // i18n-key
    ("橙色", "#9a511f", "#e7b182"), // i18n-key
    ("绿色", "#28704a", "#8dccaa"), // i18n-key
    ("蓝色", "#286ba0", "#8fc6ee"), // i18n-key
    ("紫色", "#7950a0", "#c5a7e8"), // i18n-key
    ("灰色", "#626965", "#b1bbb5"), // i18n-key
];

/// Electron `src/text-colors.js::highlightColors` `(label, light_hex, dark_hex)`.
pub const HIGHLIGHT_COLORS: &[(&str, &str, &str)] = &[
    ("黄色", "#f2d878", "#655628"), // i18n-key
    ("桃色", "#f3c69b", "#694c35"), // i18n-key
    ("绿色", "#bde0bf", "#355a40"), // i18n-key
    ("蓝色", "#bddcee", "#345369"), // i18n-key
    ("紫色", "#dcc8ee", "#574267"), // i18n-key
    ("粉色", "#efc4d1", "#69424f"), // i18n-key
];

/// Inline HTML tags taken as formatting when they come in pairs around text
/// (`src/rich/markdown.js::HTML_TAGS`).
const HTML_TAGS: &[&str] = &[
    "span", "mark", "u", "ins", "sub", "sup", "small", "kbd", "b", "i", "strong", "em", "s", "del",
    "font", "code", "a",
];

const VOID_TAGS: &[&str] = &["br", "wbr", "img", "input", "hr"];

pub fn is_html_mark_tag(tag: &str) -> bool {
    HTML_TAGS.contains(&tag)
}

pub fn is_void_html_tag(tag: &str) -> bool {
    VOID_TAGS.contains(&tag)
}

/// Matches `^<([a-zA-Z][\w-]*)(?:\s[^>]*)?>$` (not self-closing `/>`).
pub fn parse_open_tag(raw: &str) -> Option<String> {
    if !raw.starts_with('<') || !raw.ends_with('>') || raw.ends_with("/>") {
        return None;
    }
    let inner = &raw[1..raw.len() - 1];
    let mut chars = inner.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            end = idx + ch.len_utf8();
        } else if ch.is_ascii_whitespace() {
            break;
        } else {
            return None;
        }
    }
    Some(inner[..end].to_ascii_lowercase())
}

/// Matches `^</([a-zA-Z][\w-]*)\s*>$`.
pub fn parse_close_tag(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix("</")?.strip_suffix('>')?.trim_end();
    let mut chars = inner.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
        return None;
    }
    Some(inner.to_ascii_lowercase())
}

/// True when `raw` is `<a ... id=...>` or `<a ... name=...>`.
pub fn is_anchor_open(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' || !bytes[1].eq_ignore_ascii_case(&b'a') {
        return false;
    }
    if !bytes[2].is_ascii_whitespace() {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    has_word_attr(&lower, "id") || has_word_attr(&lower, "name")
}

/// True when `raw` is `<a ... href=...>`.
pub fn is_href_anchor(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' || !bytes[1].eq_ignore_ascii_case(&b'a') {
        return false;
    }
    if !bytes[2].is_ascii_whitespace() {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    has_word_attr(&lower, "href")
}

fn has_word_attr(lower: &str, attr: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut start = 0;
    while let Some(pos) = lower[start..].find(attr) {
        let idx = start + pos;
        let prev_ok = idx > 0 && !is_word_byte(bytes[idx - 1]);
        if prev_ok {
            let after = lower[idx + attr.len()..].trim_start();
            if after.starts_with('=') {
                return true;
            }
        }
        start = idx + attr.len();
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Pairs matching inline HTML tags inside a flat `pulldown_cmark` event slice,
/// mirroring `src/rich/markdown.js::pairTags`.
/// Returns `(open_event_index -> HtmlMark, close_event_index -> HtmlMark)`.
pub fn pair_html_events(
    events: &[(Event<'_>, Range<usize>)],
) -> (HashMap<usize, HtmlMark>, HashMap<usize, HtmlMark>) {
    let mut opens = HashMap::new();
    let mut closes = HashMap::new();
    let mut stack: Vec<(usize, String)> = Vec::new();

    let mut i = 0usize;
    while i < events.len() {
        match &events[i].0 {
            // Skip inline constructs that `read_inlines` turns into verbatim `Inline::Raw`
            // so tags inside an image alt or reference link cannot pair with outside tags.
            Event::Start(tag)
                if matches!(
                    tag,
                    Tag::Image { .. }
                        | Tag::Link {
                            link_type: LinkType::Reference
                                | LinkType::Collapsed
                                | LinkType::Shortcut
                                | LinkType::Autolink
                                | LinkType::Email
                                | LinkType::WikiLink { .. },
                            ..
                        }
                ) =>
            {
                let mut depth = 1usize;
                i += 1;
                while i < events.len() && depth > 0 {
                    match events[i].0 {
                        Event::Start(_) => depth += 1,
                        Event::End(_) => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
            Event::InlineHtml(raw) => {
                let raw_s = raw.as_ref();
                if parse_close_tag(raw_s).as_deref() == Some("a")
                    && i > 0
                    && matches!(&events[i - 1].0, Event::InlineHtml(prev) if is_anchor_open(prev))
                {
                    // Anchor `<a id="x"></a>` stays a raw anchor pair.
                    if stack.last().is_some_and(|(idx, _)| *idx + 1 == i) {
                        stack.pop();
                    }
                    i += 1;
                    continue;
                }
                if let Some(tag) = parse_open_tag(raw_s) {
                    if is_html_mark_tag(&tag) {
                        stack.push((i, tag));
                    } else if !is_void_html_tag(&tag) {
                        stack.clear();
                    }
                } else if let Some(tag) = parse_close_tag(raw_s) {
                    let top = stack.pop();
                    if let Some((open_ix, open_tag)) = top {
                        if open_tag == tag && open_ix + 1 != i {
                            let open_src = match &events[open_ix].0 {
                                Event::InlineHtml(s) => s.to_string(),
                                _ => String::new(),
                            };
                            let mark = HtmlMark {
                                tag,
                                open: open_src,
                                close: raw_s.to_string(),
                            };
                            opens.insert(open_ix, mark.clone());
                            closes.insert(i, mark);
                        } else {
                            stack.clear();
                        }
                    } else {
                        stack.clear();
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    (opens, closes)
}

/// Extracts quoted `attr="..."` or `attr='...'` value preceded by whitespace.
fn extract_attr<'a>(open: &'a str, attr: &str) -> Option<&'a str> {
    let lower = open.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut start = 0;
    while let Some(pos) = lower[start..].find(attr) {
        let idx = start + pos;
        if idx > 0 && bytes[idx - 1].is_ascii_whitespace() {
            let after_name = &open[idx + attr.len()..];
            let trimmed = after_name.trim_start();
            if let Some(after_eq) = trimmed.strip_prefix('=') {
                let val_start = after_eq.trim_start();
                if let Some(quote) = val_start.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
                    let rest = &val_start[1..];
                    if let Some(end) = rest.find(quote as char) {
                        return Some(&rest[..end]);
                    }
                }
            }
        }
        start = idx + attr.len();
    }
    None
}

fn is_unsafe_css_value(val: &str) -> bool {
    if val.contains('<') || val.contains('>') {
        return true;
    }
    let lower = val.to_ascii_lowercase();
    if lower.contains("expression") {
        return true;
    }
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find("url") {
        let after = lower[pos + idx + 3..].trim_start();
        if after.starts_with('(') {
            return true;
        }
        pos += idx + 3;
    }
    false
}

fn strip_important(val: &str) -> &str {
    let t = val.trim();
    if t.len() >= 10 && t[t.len() - 10..].eq_ignore_ascii_case("!important") {
        t[..t.len() - 10].trim_end()
    } else {
        t
    }
}

fn is_valid_color_attr(val: &str) -> bool {
    !val.is_empty()
        && val
            .chars()
            .all(|c| c == '#' || c.is_ascii_alphanumeric() || c == '_' || matches!(c, '(' | ')' | ',' | '.' | '%' | ' ' | '\t'))
}

/// Parses Electron's whitelisted `style` + `<font color=...>` attributes.
pub fn parse_safe_style(open: &str) -> SafeStyle {
    let mut out = SafeStyle::default();
    if let Some(style) = extract_attr(open, "style") {
        for part in style.split(';') {
            let Some((raw_k, raw_v)) = part.split_once(':') else {
                continue;
            };
            let key = raw_k.trim().to_ascii_lowercase();
            let val = strip_important(raw_v);
            if key.is_empty() || val.is_empty() || is_unsafe_css_value(val) {
                continue;
            }
            match key.as_str() {
                "color" => {
                    if val.eq_ignore_ascii_case("inherit") {
                        out.color_inherit = true;
                        out.color = None;
                    } else if let Some(c) = parse_css_color(val) {
                        out.color_inherit = false;
                        out.color = Some(c);
                    }
                }
                "background-color" => {
                    if let Some(c) = parse_css_color(val) {
                        out.bg = Some(c);
                    }
                }
                "background" => {
                    if let Some(c) = parse_background_color(val) {
                        out.bg = Some(c);
                    }
                }
                "font-weight" => {
                    let lv = val.to_ascii_lowercase();
                    if lv == "bold" || lv == "bolder" {
                        out.bold = Some(true);
                    } else if lv == "normal" || lv == "lighter" {
                        out.bold = Some(false);
                    } else if let Ok(w) = lv.parse::<u16>() {
                        out.bold = Some(w >= 600);
                    }
                }
                "font-style" => {
                    let lv = val.to_ascii_lowercase();
                    if lv == "italic" || lv.starts_with("oblique") {
                        out.italic = Some(true);
                    } else if lv == "normal" {
                        out.italic = Some(false);
                    }
                }
                "text-decoration" => {
                    let lv = val.to_ascii_lowercase();
                    if lv.contains("none") {
                        out.underline = Some(false);
                        out.strike = Some(false);
                    } else {
                        if lv.contains("underline") {
                            out.underline = Some(true);
                        }
                        if lv.contains("line-through") {
                            out.strike = Some(true);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(color_attr) = extract_attr(open, "color") {
        let trimmed = color_attr.trim();
        if is_valid_color_attr(trimmed) {
            if let Some(c) = parse_css_color(trimmed) {
                out.color_inherit = false;
                out.color = Some(c);
            }
        }
    }
    out
}

fn parse_background_color(val: &str) -> Option<Rgba8> {
    if let Some(c) = parse_css_color(val) {
        return Some(c);
    }
    for tok in val.split_whitespace() {
        if let Some(c) = parse_css_color(tok) {
            return Some(c);
        }
    }
    None
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, `rgba(...)`,
/// `hsl(...)`, `hsla(...)`, `transparent`, and CSS named colors.
pub fn parse_css_color(s: &str) -> Option<Rgba8> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_digits(hex);
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba8::rgba(0, 0, 0, 0));
    }
    if let Some(inner) = lower.strip_prefix("rgb(").and_then(|t| t.strip_suffix(')')) {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = lower.strip_prefix("rgba(").and_then(|t| t.strip_suffix(')')) {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = lower.strip_prefix("hsl(").and_then(|t| t.strip_suffix(')')) {
        return parse_hsl_fn(inner);
    }
    if let Some(inner) = lower.strip_prefix("hsla(").and_then(|t| t.strip_suffix(')')) {
        return parse_hsl_fn(inner);
    }
    named_css_color(&lower)
}

fn parse_hex_digits(hex: &str) -> Option<Rgba8> {
    let b = hex.as_bytes();
    let nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let byte = |hi: u8, lo: u8| -> Option<u8> { Some((nibble(hi)? << 4) | nibble(lo)?) };
    match b.len() {
        3 => Some(Rgba8::rgb(
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
        )),
        4 => Some(Rgba8::rgba(
            nibble(b[0])? * 17,
            nibble(b[1])? * 17,
            nibble(b[2])? * 17,
            nibble(b[3])? * 17,
        )),
        6 => Some(Rgba8::rgb(
            byte(b[0], b[1])?,
            byte(b[2], b[3])?,
            byte(b[4], b[5])?,
        )),
        8 => Some(Rgba8::rgba(
            byte(b[0], b[1])?,
            byte(b[2], b[3])?,
            byte(b[4], b[5])?,
            byte(b[6], b[7])?,
        )),
        _ => None,
    }
}

fn split_color_args(inner: &str) -> (Vec<&str>, Option<&str>) {
    if inner.contains(',') {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            return (parts[..3].to_vec(), Some(parts[3]));
        }
        return (parts, None);
    }
    if let Some((rgb_part, alpha_part)) = inner.split_once('/') {
        return (
            rgb_part.split_whitespace().collect(),
            Some(alpha_part.trim()),
        );
    }
    (inner.split_whitespace().collect(), None)
}

fn parse_rgb_component(tok: &str) -> Option<u8> {
    if let Some(pct) = tok.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        Some(((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8)
    } else {
        let v: f32 = tok.parse().ok()?;
        Some(v.clamp(0.0, 255.0).round() as u8)
    }
}

fn parse_alpha(tok: &str) -> Option<u8> {
    if let Some(pct) = tok.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        Some(((v.clamp(0.0, 100.0) / 100.0) * 255.0).round() as u8)
    } else {
        let v: f32 = tok.parse().ok()?;
        Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
    }
}

fn parse_rgb_fn(inner: &str) -> Option<Rgba8> {
    let (args, alpha) = split_color_args(inner);
    if args.len() != 3 {
        return None;
    }
    let r = parse_rgb_component(args[0])?;
    let g = parse_rgb_component(args[1])?;
    let b = parse_rgb_component(args[2])?;
    let a = match alpha {
        Some(tok) => parse_alpha(tok)?,
        None => 255,
    };
    Some(Rgba8::rgba(r, g, b, a))
}

fn parse_hsl_fn(inner: &str) -> Option<Rgba8> {
    let (args, alpha) = split_color_args(inner);
    if args.len() != 3 {
        return None;
    }
    let h_str = args[0].strip_suffix("deg").unwrap_or(args[0]).trim();
    let h: f32 = h_str.parse().ok()?;
    let s: f32 = args[1].strip_suffix('%')?.trim().parse().ok()?;
    let l: f32 = args[2].strip_suffix('%')?.trim().parse().ok()?;
    let a = match alpha {
        Some(tok) => parse_alpha(tok)?,
        None => 255,
    };
    let h = ((h % 360.0) + 360.0) % 360.0 / 360.0;
    let s = (s / 100.0).clamp(0.0, 1.0);
    let l = (l / 100.0).clamp(0.0, 1.0);
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let hue2rgb = |mut t: f32| -> f32 {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            if t < 1.0 / 6.0 {
                return p + (q - p) * 6.0 * t;
            }
            if t < 0.5 {
                return q;
            }
            if t < 2.0 / 3.0 {
                return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
            }
            p
        };
        (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
    };
    Some(Rgba8::rgba(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        a,
    ))
}

/// CSS named colors (sorted by lowercase name for binary search).
const NAMED_COLORS: &[(&str, Rgba8)] = &[
    ("aliceblue", Rgba8::rgb(240, 248, 255)),
    ("antiquewhite", Rgba8::rgb(250, 235, 215)),
    ("aqua", Rgba8::rgb(0, 255, 255)),
    ("aquamarine", Rgba8::rgb(127, 255, 212)),
    ("azure", Rgba8::rgb(240, 255, 255)),
    ("beige", Rgba8::rgb(245, 245, 220)),
    ("bisque", Rgba8::rgb(255, 228, 196)),
    ("black", Rgba8::rgb(0, 0, 0)),
    ("blanchedalmond", Rgba8::rgb(255, 235, 205)),
    ("blue", Rgba8::rgb(0, 0, 255)),
    ("blueviolet", Rgba8::rgb(138, 43, 226)),
    ("brown", Rgba8::rgb(165, 42, 42)),
    ("burlywood", Rgba8::rgb(222, 184, 135)),
    ("cadetblue", Rgba8::rgb(95, 158, 160)),
    ("chartreuse", Rgba8::rgb(127, 255, 0)),
    ("chocolate", Rgba8::rgb(210, 105, 30)),
    ("coral", Rgba8::rgb(255, 127, 80)),
    ("cornflowerblue", Rgba8::rgb(100, 149, 237)),
    ("cornsilk", Rgba8::rgb(255, 248, 220)),
    ("crimson", Rgba8::rgb(220, 20, 60)),
    ("cyan", Rgba8::rgb(0, 255, 255)),
    ("darkblue", Rgba8::rgb(0, 0, 139)),
    ("darkcyan", Rgba8::rgb(0, 139, 139)),
    ("darkgoldenrod", Rgba8::rgb(184, 134, 11)),
    ("darkgray", Rgba8::rgb(169, 169, 169)),
    ("darkgreen", Rgba8::rgb(0, 100, 0)),
    ("darkgrey", Rgba8::rgb(169, 169, 169)),
    ("darkkhaki", Rgba8::rgb(189, 183, 107)),
    ("darkmagenta", Rgba8::rgb(139, 0, 139)),
    ("darkolivegreen", Rgba8::rgb(85, 107, 47)),
    ("darkorange", Rgba8::rgb(255, 140, 0)),
    ("darkorchid", Rgba8::rgb(153, 50, 204)),
    ("darkred", Rgba8::rgb(139, 0, 0)),
    ("darksalmon", Rgba8::rgb(233, 150, 122)),
    ("darkseagreen", Rgba8::rgb(143, 188, 143)),
    ("darkslateblue", Rgba8::rgb(72, 61, 139)),
    ("darkslategray", Rgba8::rgb(47, 79, 79)),
    ("darkslategrey", Rgba8::rgb(47, 79, 79)),
    ("darkturquoise", Rgba8::rgb(0, 206, 209)),
    ("darkviolet", Rgba8::rgb(148, 0, 211)),
    ("deeppink", Rgba8::rgb(255, 20, 147)),
    ("deepskyblue", Rgba8::rgb(0, 191, 255)),
    ("dimgray", Rgba8::rgb(105, 105, 105)),
    ("dimgrey", Rgba8::rgb(105, 105, 105)),
    ("dodgerblue", Rgba8::rgb(30, 144, 255)),
    ("firebrick", Rgba8::rgb(178, 34, 34)),
    ("floralwhite", Rgba8::rgb(255, 250, 240)),
    ("forestgreen", Rgba8::rgb(34, 139, 34)),
    ("fuchsia", Rgba8::rgb(255, 0, 255)),
    ("gainsboro", Rgba8::rgb(220, 220, 220)),
    ("ghostwhite", Rgba8::rgb(248, 248, 255)),
    ("gold", Rgba8::rgb(255, 215, 0)),
    ("goldenrod", Rgba8::rgb(218, 165, 32)),
    ("gray", Rgba8::rgb(128, 128, 128)),
    ("green", Rgba8::rgb(0, 128, 0)),
    ("greenyellow", Rgba8::rgb(173, 255, 47)),
    ("grey", Rgba8::rgb(128, 128, 128)),
    ("honeydew", Rgba8::rgb(240, 255, 240)),
    ("hotpink", Rgba8::rgb(255, 105, 180)),
    ("indianred", Rgba8::rgb(205, 92, 92)),
    ("indigo", Rgba8::rgb(75, 0, 130)),
    ("ivory", Rgba8::rgb(255, 255, 240)),
    ("khaki", Rgba8::rgb(240, 230, 140)),
    ("lavender", Rgba8::rgb(230, 230, 250)),
    ("lavenderblush", Rgba8::rgb(255, 240, 245)),
    ("lawngreen", Rgba8::rgb(124, 252, 0)),
    ("lemonchiffon", Rgba8::rgb(255, 250, 205)),
    ("lightblue", Rgba8::rgb(173, 216, 230)),
    ("lightcoral", Rgba8::rgb(240, 128, 128)),
    ("lightcyan", Rgba8::rgb(224, 255, 255)),
    ("lightgoldenrodyellow", Rgba8::rgb(250, 250, 210)),
    ("lightgray", Rgba8::rgb(211, 211, 211)),
    ("lightgreen", Rgba8::rgb(144, 238, 144)),
    ("lightgrey", Rgba8::rgb(211, 211, 211)),
    ("lightpink", Rgba8::rgb(255, 182, 193)),
    ("lightsalmon", Rgba8::rgb(255, 160, 122)),
    ("lightseagreen", Rgba8::rgb(32, 178, 170)),
    ("lightskyblue", Rgba8::rgb(135, 206, 250)),
    ("lightslategray", Rgba8::rgb(119, 136, 153)),
    ("lightslategrey", Rgba8::rgb(119, 136, 153)),
    ("lightsteelblue", Rgba8::rgb(176, 196, 222)),
    ("lightyellow", Rgba8::rgb(255, 255, 224)),
    ("lime", Rgba8::rgb(0, 255, 0)),
    ("limegreen", Rgba8::rgb(50, 205, 50)),
    ("linen", Rgba8::rgb(250, 240, 230)),
    ("magenta", Rgba8::rgb(255, 0, 255)),
    ("maroon", Rgba8::rgb(128, 0, 0)),
    ("mediumaquamarine", Rgba8::rgb(102, 205, 170)),
    ("mediumblue", Rgba8::rgb(0, 0, 205)),
    ("mediumorchid", Rgba8::rgb(186, 85, 211)),
    ("mediumpurple", Rgba8::rgb(147, 112, 219)),
    ("mediumseagreen", Rgba8::rgb(60, 179, 113)),
    ("mediumslateblue", Rgba8::rgb(123, 104, 238)),
    ("mediumspringgreen", Rgba8::rgb(0, 250, 154)),
    ("mediumturquoise", Rgba8::rgb(72, 209, 204)),
    ("mediumvioletred", Rgba8::rgb(199, 21, 133)),
    ("midnightblue", Rgba8::rgb(25, 25, 112)),
    ("mintcream", Rgba8::rgb(245, 255, 250)),
    ("mistyrose", Rgba8::rgb(255, 228, 225)),
    ("moccasin", Rgba8::rgb(255, 228, 181)),
    ("navajowhite", Rgba8::rgb(255, 222, 173)),
    ("navy", Rgba8::rgb(0, 0, 128)),
    ("oldlace", Rgba8::rgb(253, 245, 230)),
    ("olive", Rgba8::rgb(128, 128, 0)),
    ("olivedrab", Rgba8::rgb(107, 142, 35)),
    ("orange", Rgba8::rgb(255, 165, 0)),
    ("orangered", Rgba8::rgb(255, 69, 0)),
    ("orchid", Rgba8::rgb(218, 112, 214)),
    ("palegoldenrod", Rgba8::rgb(238, 232, 170)),
    ("palegreen", Rgba8::rgb(152, 251, 152)),
    ("paleturquoise", Rgba8::rgb(175, 238, 238)),
    ("palevioletred", Rgba8::rgb(219, 112, 147)),
    ("papayawhip", Rgba8::rgb(255, 239, 213)),
    ("peachpuff", Rgba8::rgb(255, 218, 185)),
    ("peru", Rgba8::rgb(205, 133, 63)),
    ("pink", Rgba8::rgb(255, 192, 203)),
    ("plum", Rgba8::rgb(221, 160, 221)),
    ("powderblue", Rgba8::rgb(176, 224, 230)),
    ("purple", Rgba8::rgb(128, 0, 128)),
    ("rebeccapurple", Rgba8::rgb(102, 51, 153)),
    ("red", Rgba8::rgb(255, 0, 0)),
    ("rosybrown", Rgba8::rgb(188, 143, 143)),
    ("royalblue", Rgba8::rgb(65, 105, 225)),
    ("saddlebrown", Rgba8::rgb(139, 69, 19)),
    ("salmon", Rgba8::rgb(250, 128, 114)),
    ("sandybrown", Rgba8::rgb(244, 164, 96)),
    ("seagreen", Rgba8::rgb(46, 139, 87)),
    ("seashell", Rgba8::rgb(255, 245, 238)),
    ("sienna", Rgba8::rgb(160, 82, 45)),
    ("silver", Rgba8::rgb(192, 192, 192)),
    ("skyblue", Rgba8::rgb(135, 206, 235)),
    ("slateblue", Rgba8::rgb(106, 90, 205)),
    ("slategray", Rgba8::rgb(112, 128, 144)),
    ("slategrey", Rgba8::rgb(112, 128, 144)),
    ("snow", Rgba8::rgb(255, 250, 250)),
    ("springgreen", Rgba8::rgb(0, 255, 127)),
    ("steelblue", Rgba8::rgb(70, 130, 180)),
    ("tan", Rgba8::rgb(210, 180, 140)),
    ("teal", Rgba8::rgb(0, 128, 128)),
    ("thistle", Rgba8::rgb(216, 191, 216)),
    ("tomato", Rgba8::rgb(255, 99, 71)),
    ("turquoise", Rgba8::rgb(64, 224, 208)),
    ("violet", Rgba8::rgb(238, 130, 238)),
    ("wheat", Rgba8::rgb(245, 222, 179)),
    ("white", Rgba8::rgb(255, 255, 255)),
    ("whitesmoke", Rgba8::rgb(245, 245, 245)),
    ("yellow", Rgba8::rgb(255, 255, 0)),
    ("yellowgreen", Rgba8::rgb(154, 205, 50)),
];

fn named_css_color(lower: &str) -> Option<Rgba8> {
    NAMED_COLORS
        .binary_search_by_key(&lower, |(name, _)| *name)
        .ok()
        .map(|ix| NAMED_COLORS[ix].1)
}

/// Contrasting ink (`#000000` or `#ffffff`) for a highlight background,
/// matching `src/text-colors.js::highlightInk`.
pub fn highlight_ink(hex: &str) -> &'static str {
    let Some(c) = parse_css_color(hex) else {
        return "#000000";
    };
    let lin = |u: u8| -> f64 {
        let v = u as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
    if lum > 0.179 { "#000000" } else { "#ffffff" }
}

/// Maps one of Electron's 6 light-mode text palette colors to its dark-mode
/// counterpart (`src/text-colors.js::decorateTextColors` + `src/editing.css`).
pub fn map_dark_text_color(c: Rgba8) -> Option<Rgba8> {
    if c.a != 255 {
        return None;
    }
    for &(_, light_hex, dark_hex) in TEXT_COLORS {
        if parse_css_color(light_hex) == Some(c) {
            return parse_css_color(dark_hex);
        }
    }
    None
}

/// Maps one of Electron's 6 light-mode highlight palette colors to its dark
/// `(background, ink)` pair (`src/text-colors.js::decorateTextColors` + `src/editing.css`).
pub fn map_dark_highlight_color(c: Rgba8) -> Option<(Rgba8, Rgba8)> {
    if c.a != 255 {
        return None;
    }
    for &(_, light_hex, dark_hex) in HIGHLIGHT_COLORS {
        if parse_css_color(light_hex) == Some(c) {
            let bg = parse_css_color(dark_hex)?;
            return Some((bg, Rgba8::rgb(255, 255, 255)));
        }
    }
    None
}

/// Normalizes `#rgb` or `#rrggbb` to lowercase `#rrggbb`.
pub fn validate_hex_color(input: &str) -> Option<String> {
    let s = input.trim();
    let hex = s.strip_prefix('#')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("#{}", hex.to_ascii_lowercase())),
        3 => {
            let b = hex.to_ascii_lowercase();
            let mut out = String::with_capacity(7);
            out.push('#');
            for ch in b.chars() {
                out.push(ch);
                out.push(ch);
            }
            Some(out)
        }
        _ => None,
    }
}

impl PaintKind {
    /// Matches Electron's `paints[action].is(m)` (`src/rich/commands.js`).
    pub fn matches(self, m: &HtmlMark) -> bool {
        match self {
            PaintKind::Highlight => m.tag == "mark",
            PaintKind::Color => {
                if m.tag != "span" {
                    return false;
                }
                let stripped = remove_ascii_case_insensitive(&m.open, "background-color");
                let lower = stripped.to_ascii_lowercase();
                let bytes = lower.as_bytes();
                let mut pos = 0;
                while let Some(idx) = lower[pos..].find("color") {
                    let abs = pos + idx;
                    let prev_ok = abs == 0
                        || bytes[abs - 1].is_ascii_whitespace()
                        || matches!(bytes[abs - 1], b';' | b'"' | b'\'');
                    if prev_ok {
                        let after = lower[abs + 5..].trim_start();
                        if after.starts_with(':') {
                            return true;
                        }
                    }
                    pos = abs + 5;
                }
                false
            }
        }
    }

    /// Creates the canonical Electron `HtmlMark` for `hex` (`src/rich/commands.js`).
    pub fn make_mark(self, hex: &str) -> HtmlMark {
        let c = hex.to_ascii_lowercase();
        match self {
            PaintKind::Highlight => HtmlMark {
                tag: "mark".to_string(),
                open: format!("<mark style=\"background-color: {c}; color: {}\">", highlight_ink(&c)),
                close: "</mark>".to_string(),
            },
            PaintKind::Color => HtmlMark {
                tag: "span".to_string(),
                open: format!("<span style=\"color: {c}\">"),
                close: "</span>".to_string(),
            },
        }
    }
}

fn remove_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> String {
    let lower = haystack.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find(needle_lower) {
        out.push_str(&haystack[pos..pos + idx]);
        pos += idx + needle_lower.len();
    }
    out.push_str(&haystack[pos..]);
    out
}

fn trim_paint_range(text: &str, range: Range<usize>) -> Range<usize> {
    let mut a = range.start;
    let mut b = range.end;
    while a < b {
        let Some(ch) = text[a..b].chars().next() else { break };
        if ch.is_whitespace() {
            a += ch.len_utf8();
        } else {
            break;
        }
    }
    while b > a {
        let Some(ch) = text[a..b].chars().next_back() else { break };
        if ch.is_whitespace() {
            b -= ch.len_utf8();
        } else {
            break;
        }
    }
    if a < b { a..b } else { range }
}

fn non_src_subranges(flat: &Flat, range: Range<usize>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut pos = 0usize;
    for &(len, m) in &flat.marks {
        let end = pos + len;
        let a = range.start.max(pos);
        let b = range.end.min(end);
        if a < b && !m.src {
            match out.last_mut() {
                Some(prev) if prev.end == a => prev.end = b,
                _ => out.push(a..b),
            }
        }
        pos = end;
    }
    out
}

/// Applies or removes highlight (`<mark>`) or text color (`<span style="color: …">`)
/// across the selection `a..b`, matching Electron `src/rich/commands.js::paint`.
pub fn apply_paint_selection(
    doc: &mut Document,
    a: &Caret,
    b: &Caret,
    kind: PaintKind,
    color: Option<&str>,
) -> bool {
    let (s, e) = ordered(a, b);
    if s == e {
        return false;
    }
    let normalized_hex = match color {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return false;
            }
            Some(validate_hex_color(trimmed).unwrap_or_else(|| trimmed.to_ascii_lowercase()))
        }
        None => None,
    };

    let paths: Vec<TextPath> = (s.path.block..=e.path.block)
        .flat_map(|blk| doc.places_in(blk))
        .filter(|p| {
            *p >= s.path
                && *p <= e.path
                && !doc.is_code(p)
                && !doc.is_frontmatter(p)
                && !doc.is_math_display(p)
        })
        .collect();
    if paths.is_empty() {
        return false;
    }

    let mut changed = false;
    for p in &paths {
        let Some(mut flat) = doc.flat(p) else { continue };
        let from = if *p == s.path { s.at } else { 0 }.min(flat.text.len());
        let to = if *p == e.path { e.at } else { flat.text.len() }.min(flat.text.len());
        if from >= to {
            continue;
        }
        let before = flat.html_marks.clone();
        for sub in non_src_subranges(&flat, from..to) {
            flat.update_html_marks(sub.start, sub.end, |marks| {
                marks.retain(|m| !kind.matches(m));
            });
        }
        if let Some(hex) = normalized_hex.as_deref() {
            let paintable = trim_paint_range(&flat.text, from..to);
            let new_mark = kind.make_mark(hex);
            for sub in non_src_subranges(&flat, paintable) {
                flat.update_html_marks(sub.start, sub.end, |marks| {
                    if marks.contains(&new_mark) {
                        return;
                    }
                    match kind {
                        PaintKind::Highlight => {
                            // Keep `<mark>` outside `<span style="color: …">` so highlight ink doesn't hide text color.
                            let pos = marks
                                .iter()
                                .position(|m| PaintKind::Color.matches(m))
                                .unwrap_or(marks.len());
                            marks.insert(pos, new_mark.clone());
                        }
                        PaintKind::Color => {
                            marks.push(new_mark.clone());
                        }
                    }
                });
            }
        }
        if flat.html_marks != before {
            doc.set_flat(p, &flat);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulldown_cmark::{Options, Parser};

    #[test]
    fn pairs_supported_tags_and_ignores_empty_or_unpaired() {
        let src = "<span style=\"color: #b23c36\">red</span> <span></span> <a id=\"x\"></a> <u>un</u> <bad>x</bad>";
        let events: Vec<_> = Parser::new_ext(src, Options::all()).into_offset_iter().collect();
        let (opens, closes) = pair_html_events(&events);
        assert_eq!(opens.len(), 2);
        assert_eq!(closes.len(), 2);
        assert!(opens.values().any(|m| m.tag == "span" && m.open.contains("#b23c36")));
        assert!(opens.values().any(|m| m.tag == "u"));
    }

    #[test]
    fn anchor_inside_mark_preserves_mark_pairing() {
        let src = "<mark><a id=\"a1\"></a>hello</mark>";
        let events: Vec<_> = Parser::new_ext(src, Options::all()).into_offset_iter().collect();
        let (opens, closes) = pair_html_events(&events);
        assert_eq!(opens.len(), 1);
        assert_eq!(closes.len(), 1);
        assert_eq!(opens.values().next().unwrap().tag, "mark");
    }

    #[test]
    fn safe_style_whitelists_and_blocks_unsafe_values() {
        let s = parse_safe_style(r#"<span style="color: #b23c36; background-color: rgb(242, 216, 120); font-weight: bold; font-style: italic; text-decoration: underline line-through; background-image: url(x); width: 99px">"#);
        assert_eq!(s.color, Some(Rgba8::rgb(0xb2, 0x3c, 0x36)));
        assert_eq!(s.bg, Some(Rgba8::rgb(242, 216, 120)));
        assert_eq!(s.bold, Some(true));
        assert_eq!(s.italic, Some(true));
        assert_eq!(s.underline, Some(true));
        assert_eq!(s.strike, Some(true));

        let blocked = parse_safe_style(r#"<span style="color: expression(1); background: url(http://x)">"#);
        assert_eq!(blocked, SafeStyle::default());

        let font = parse_safe_style(r#"<font color="rebeccapurple">"#);
        assert_eq!(font.color, Some(Rgba8::rgb(102, 51, 153)));
    }

    #[test]
    fn css_color_formats_and_dark_palette_mapping() {
        assert_eq!(parse_css_color("#f0a"), Some(Rgba8::rgb(255, 0, 170)));
        assert_eq!(parse_css_color("hsl(120, 100%, 50%)"), Some(Rgba8::rgb(0, 255, 0)));
        assert_eq!(parse_css_color("rgba(10 20 30 / 50%)"), Some(Rgba8::rgba(10, 20, 30, 128)));
        assert_eq!(highlight_ink("#f2d878"), "#000000");
        assert_eq!(highlight_ink("#286ba0"), "#ffffff");
        assert_eq!(
            map_dark_text_color(Rgba8::rgb(0xb2, 0x3c, 0x36)),
            Some(Rgba8::rgb(0xee, 0x99, 0x91))
        );
        assert_eq!(
            map_dark_highlight_color(Rgba8::rgb(0xf2, 0xd8, 0x78)),
            Some((Rgba8::rgb(0x65, 0x56, 0x28), Rgba8::rgb(255, 255, 255)))
        );
    }

    #[test]
    fn paint_kind_matches_and_makes_marks() {
        let hl = PaintKind::Highlight.make_mark("#F2D878");
        assert_eq!(hl.open, "<mark style=\"background-color: #f2d878; color: #000000\">");
        assert!(PaintKind::Highlight.matches(&hl));
        assert!(!PaintKind::Color.matches(&hl));

        let col = PaintKind::Color.make_mark("#B23C36");
        assert_eq!(col.open, "<span style=\"color: #b23c36\">");
        assert!(PaintKind::Color.matches(&col));
        assert!(!PaintKind::Highlight.matches(&col));

        let bg_span = HtmlMark {
            tag: "span".into(),
            open: "<span style=\"background-color: yellow\">".into(),
            close: "</span>".into(),
        };
        assert!(!PaintKind::Color.matches(&bg_span));
        assert_eq!(validate_hex_color(" #AbC "), Some("#aabbcc".to_string()));
        assert_eq!(validate_hex_color("#12345"), None);
    }

    #[test]
    fn reads_writes_and_edits_every_inline_html_tag_kind() {
        use crate::edit::{ATOM, Caret, Flat, TextPath};
        use crate::formula::has_source;
        use crate::model::{Block, Inline, Marks};
        use crate::rules::{FormatMark, toggle_code_selection, toggle_format_selection, wrap_inline_math};
        use crate::select::ordered;

        let tags = [
            r#"<span style="color: #b23c36">red</span>"#,
            r#"<span style="background-color: #f2d878; font-weight: bold; font-style: italic; text-decoration: underline line-through">styled</span>"#,
            r#"<font color="blue">font</font>"#,
            r#"<mark>bare</mark>"#,
            r#"<mark style="background-color: #f2d878; color: #000000">hl</mark>"#,
            r#"<u>u</u>"#,
            r#"<ins>ins</ins>"#,
            r#"<sub>sub</sub>"#,
            r#"<sup>sup</sup>"#,
            r#"<small>small</small>"#,
            r#"<kbd>Ctrl+S</kbd>"#,
            r#"<b>b</b>"#,
            r#"<i>i</i>"#,
            r#"<strong>strong</strong>"#,
            r#"<em>em</em>"#,
            r#"<s>s</s>"#,
            r#"<del>del</del>"#,
            r#"<code>code</code>"#,
            r#"<a href="https://example.com">href</a>"#,
        ];

        for item in tags {
            let src = format!("before {item} after\n\nuntouched **para**\n");
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src, "roundtrip failed for {item}");
            let p = TextPath::top(0);
            let f = doc.flat(&p).unwrap();
            assert_eq!(f.text.matches(ATOM).count(), 0, "{item} should be editable text, not raw ATOM");
            assert!(
                f.html_marks.iter().any(|(_, ms)| !ms.is_empty()),
                "missing html_marks for {item}"
            );
            // Type inside the marked text and check it stays inside the tag.
            let end_of_tag_text = f.text.find(" after").unwrap();
            let c = Caret { path: p.clone(), at: end_of_tag_text };
            doc.insert_text(&c, "X");
            let saved = doc.save();
            let close_pos = item.rfind("</").unwrap();
            let expected_item = format!("{}X{}", &item[..close_pos], &item[close_pos..]);
            assert_eq!(
                saved,
                format!("before {expected_item} after\n\nuntouched **para**\n"),
                "edit inside {item}"
            );
        }

        // Unpaired / empty / non-whitelisted tags stay raw.
        let raw_src = "a <span></span> <a id=\"x\"></a> <unknown>z</unknown> b\n";
        let raw_doc = Document::open(raw_src);
        assert_eq!(raw_doc.save(), raw_src);
        let rf = raw_doc.flat(&TextPath::top(0)).unwrap();
        assert!(rf.html_marks.iter().all(|(_, ms)| ms.is_empty()));
        assert!(rf.text.matches(ATOM).count() >= 4);

        // Paired tags across an inline image stay paired.
        let img_src = "<mark>before ![alt](img.png) after</mark>\n";
        let img_doc = Document::open(img_src);
        assert_eq!(img_doc.save(), img_src);
        let imf = img_doc.flat(&TextPath::top(0)).unwrap();
        assert!(imf.html_marks.iter().all(|(_, ms)| ms.iter().any(|m| m.tag == "mark")));

        // Electron reference C1: highlight crossing **bold $z$ words**
        let mut c1 = Document::open("Some **bold $z$ words**\n");
        let f1 = c1.flat(&TextPath::top(0)).unwrap();
        let a1 = Caret { path: TextPath::top(0), at: 0 };
        let b1 = Caret { path: TextPath::top(0), at: f1.text.find("bold").unwrap() + 4 };
        assert!(apply_paint_selection(&mut c1, &a1, &b1, PaintKind::Highlight, Some("#f2d878")));
        assert_eq!(
            c1.save(),
            "<mark style=\"background-color: #f2d878; color: #000000\">Some </mark>**<mark style=\"background-color: #f2d878; color: #000000\">bold</mark> $z$ words**\n"
        );

        // Electron reference C2 & C3: highlight always wraps color regardless of order
        let mut c2 = Document::open("hello world end\n");
        let a2 = Caret { path: TextPath::top(0), at: 6 };
        let b2 = Caret { path: TextPath::top(0), at: 11 };
        assert!(apply_paint_selection(&mut c2, &a2, &b2, PaintKind::Color, Some("#b23c36")));
        assert!(apply_paint_selection(&mut c2, &a2, &b2, PaintKind::Highlight, Some("#f2d878")));
        assert_eq!(
            c2.save(),
            "hello <mark style=\"background-color: #f2d878; color: #000000\"><span style=\"color: #b23c36\">world</span></mark> end\n"
        );

        let mut c3 = Document::open("hello world end\n");
        assert!(apply_paint_selection(&mut c3, &a2, &b2, PaintKind::Highlight, Some("#f2d878")));
        assert!(apply_paint_selection(&mut c3, &a2, &b2, PaintKind::Color, Some("#b23c36")));
        assert_eq!(c3.save(), c2.save());

        // Remove highlight keeps color; remove color returns to plain text.
        assert!(apply_paint_selection(&mut c3, &a2, &b2, PaintKind::Highlight, None));
        assert_eq!(c3.save(), "hello <span style=\"color: #b23c36\">world</span> end\n");
        assert!(apply_paint_selection(&mut c3, &a2, &b2, PaintKind::Color, None));
        assert_eq!(c3.save(), "hello world end\n");

        // Ctrl+B, inline code, links, and formulas inside marked text
        let mut ops = Document::open("<u>hello $x$ world</u>\n");
        let op = TextPath::top(0);
        let of = ops.flat(&op).unwrap();
        let h_start = of.text.find("hello").unwrap();
        let h_end = h_start + 5;
        assert!(toggle_format_selection(
            &mut ops,
            &Caret { path: op.clone(), at: h_start },
            &Caret { path: op.clone(), at: h_end },
            FormatMark::Strong
        ));
        assert_eq!(ops.save(), "<u>**hello** $x$ world</u>\n");

        let w_start = ops.flat(&op).unwrap().text.find("world").unwrap();
        let w_end = w_start + 5;
        assert!(ops.set_link(&op, w_start, w_end, "https://example.com", ""));
        assert_eq!(ops.save(), "<u>**hello** $x$ [world](https://example.com)</u>\n");

        // Open and close formula inside <u> keeps <u> mark around formula
        let math_at = ops.flat(&op).unwrap().text.find(ATOM).unwrap();
        let mr = ops.open_formula(&op, math_at).unwrap();
        assert!(has_source(&ops.blocks[0].block));
        ops.insert_text(&Caret { path: op.clone(), at: mr.end - 1 }, "+1");
        ops.close_formulas(&op, None);
        assert_eq!(ops.save(), "<u>**hello** $x+1$ [world](https://example.com)</u>\n");

        // Toggle code inside <u>
        let mut code_doc = Document::open("<u>foo</u>\n");
        let cp = TextPath::top(0);
        let (na, nb) = toggle_code_selection(
            &mut code_doc,
            &Caret { path: cp.clone(), at: 0 },
            &Caret { path: cp.clone(), at: 3 },
        )
        .unwrap();
        assert_eq!(code_doc.save(), "<u>`foo`</u>\n");
        assert!(toggle_code_selection(&mut code_doc, &na, &nb).is_some());
        assert_eq!(code_doc.save(), "<u>foo</u>\n");

        // Wrap inline math and copy markdown
        let _ = (ordered, Flat::from_inlines(&[Inline::Text { text: String::new(), marks: Marks::default() }]), Block::empty_paragraph(), wrap_inline_math);
        let copy_doc = Document::open("<mark>alpha beta</mark> gamma\n");
        let ca = Caret { path: TextPath::top(0), at: 6 };
        let cb = Caret { path: TextPath::top(0), at: 16 };
        assert_eq!(copy_doc.copy_markdown(&ca, &cb), "<mark>beta</mark> gamma");
    }
}
