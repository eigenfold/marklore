//! HTML block and inline tag sanitization for standalone export (`export.rs`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use super::{
    ExportContext, ExportError, ExportOptions, ExportReadingStyle, LinkAction, escape_html,
    read_options, render_inline_markdown, render_nested_markdown, validate_inline_markdown,
};
use crate::export_css::EXPORT_CSS;
use crate::htmlmark::{HIGHLIGHT_COLORS, TEXT_COLORS, parse_css_color};
use crate::i18n::{t, t_plural, tf};
use crate::images::{ImageSpec, parse_img_tag, parse_width};
use crate::model::{Block, Inline, RawKind};
use crate::properties::{PropIcon, PropKind, card_layout, format_date, kind_icon, known_property};
use crate::rawview::decode_entities;

#[path = "export_html_tokens.rs"]
mod html_tokens;
use html_tokens::{HtmlToken, HtmlTokens};
pub use html_tokens::{HtmlPart, scan_html_parts};
pub(crate) use html_tokens::split_tags_and_text;
#[cfg(test)]
pub(super) use html_tokens::take_comment_bytes;

const ALLOWED_HTML_TAGS: &[&str] = &[
    "span", "mark", "u", "ins", "sub", "sup", "small", "kbd", "b", "i", "strong", "em", "s",
    "del", "font", "code", "br", "wbr", "a", "details", "summary", "div", "p", "table", "thead",
    "tbody", "tfoot", "tr", "th", "td", "caption", "colgroup", "col", "ul", "ol", "li", "dl",
    "dt", "dd", "blockquote", "pre", "hr", "h1", "h2", "h3", "h4", "h5", "h6", "section",
    "article", "aside", "header", "footer", "nav", "main", "figure", "figcaption", "center",
    "address", "abbr", "cite", "q", "dfn", "var", "samp", "time", "data", "bdi", "bdo", "ruby",
    "rt", "rp", "rb", "rtc", "big", "tt", "strike", "label",
];

const FORBIDDEN_TAGS: &[&str] = &[
    "script", "style", "iframe", "form", "button", "textarea", "select", "video", "audio",
    "object", "embed", "noscript", "head", "meta", "link", "base", "title",
];

fn is_void_html_tag(tag: &str) -> bool {
    matches!(tag, "br" | "wbr" | "hr" | "col" | "input")
}

fn is_table_part(tag: &str) -> bool {
    matches!(tag, "thead" | "tbody" | "tfoot" | "tr" | "th" | "td" | "caption" | "colgroup" | "col")
}

fn is_heading_tag(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

pub(super) fn tag_name_and_rest(trimmed: &str) -> Option<(bool, String, &str, bool)> {
    if !trimmed.starts_with('<') || !trimmed.ends_with('>') {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let closing = inner.starts_with('/');
    let after_slash = inner.strip_prefix('/').unwrap_or(inner).trim_start();
    let tag_end = after_slash
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(after_slash.len());
    let tag = after_slash[..tag_end].to_ascii_lowercase();
    if tag.is_empty() {
        return None;
    }
    let self_close = !closing && trimmed.ends_with("/>");
    let rest = after_slash[tag_end..].trim_end_matches('/').trim();
    Some((closing, tag, rest, self_close))
}

fn sanitize_checkbox_input(rest: &str) -> Option<String> {
    let mut is_checkbox = false;
    let mut is_checked = false;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let n_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = rest[n_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val: Option<String> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = Some(decode_entities(&rest[vs..i]));
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(decode_entities(&rest[vs..i]));
            }
        }
        if name == "type" && val.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("checkbox")) {
            is_checkbox = true;
        } else if name == "checked" {
            is_checked = true;
        }
    }
    if !is_checkbox {
        return None;
    }
    let chk = if is_checked { " checked=\"\"" } else { "" };
    Some(format!(r#"<input type="checkbox" disabled=""{chk}>"#))
}

/// The allowed form of one HTML tag. `force_open` opens a `<details>` that the
/// export option would leave closed.
fn sanitize_html_tag(raw: &str, ctx: &mut ExportContext<'_>, force_open: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
        return String::new();
    }
    let Some((closing, tag, rest, self_close)) = tag_name_and_rest(trimmed) else {
        return escape_html(&decode_entities(raw));
    };
    if tag == "input" && !closing {
        return sanitize_checkbox_input(rest).unwrap_or_default();
    }
    if FORBIDDEN_TAGS.contains(&tag.as_str()) || !ALLOWED_HTML_TAGS.contains(&tag.as_str()) {
        return String::new();
    }
    if closing {
        return format!("</{tag}>");
    }
    let has_link_resolver = ctx.link_resolver.is_some();
    let id_prefix = ctx.id_prefix.clone();
    let force = force_open || !ctx.interactive_folds();
    let mut resolve_cb = |href: &str| ctx.resolve_href(href);
    let cb_opt: Option<&mut dyn FnMut(&str) -> LinkAction> = if tag == "a" {
        Some(&mut resolve_cb)
    } else {
        None
    };
    let (attrs, unwrap_link) = sanitize_tag_attrs_with(
        &tag,
        rest,
        id_prefix.as_deref(),
        force,
        cb_opt,
    );
    if tag == "a" && has_link_resolver && unwrap_link {
        ctx.out_of_set_links += 1;
        return String::new();
    }
    let is_void = is_void_html_tag(&tag);
    if is_void {
        format!("<{tag}{attrs}>")
    } else if self_close {
        format!("<{tag}{attrs}></{tag}>")
    } else {
        format!("<{tag}{attrs}>")
    }
}

fn sanitize_tag_attrs_with<'r>(
    tag: &str,
    attr_str: &str,
    id_prefix: Option<&str>,
    force_open: bool,
    mut link_resolver: Option<&mut (dyn FnMut(&str) -> LinkAction + 'r)>,
) -> (String, bool) {
    let mut out = String::new();
    let mut details_seen_open = false;
    let mut i = 0;
    let bytes = attr_str.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let n_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = attr_str[n_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val: Option<String> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = Some(decode_entities(&attr_str[vs..i]));
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(decode_entities(&attr_str[vs..i]));
            }
        }
        if name.is_empty()
            || name.starts_with("on")
            || name.starts_with("data-")
            || matches!(
                name.as_str(),
                "srcset" | "autofocus" | "contenteditable" | "formaction" | "form" | "name"
            )
        {
            continue;
        }
        let allowed = matches!(
            name.as_str(),
            "style"
                | "class"
                | "title"
                | "align"
                | "color"
                | "open"
                | "id"
                | "colspan"
                | "rowspan"
                | "scope"
                | "headers"
                | "span"
                | "width"
                | "height"
                | "border"
                | "cellpadding"
                | "cellspacing"
                | "start"
                | "type"
                | "reversed"
                | "value"
                | "valign"
                | "dir"
                | "lang"
                | "datetime"
                | "role"
                | "aria-label"
                | "aria-hidden"
                | "aria-level"
                | "aria-sort"
        ) || (tag == "a" && matches!(name.as_str(), "href" | "rel"));
        if !allowed {
            continue;
        }
        if name == "href" {
            if let Some(ref mut v) = val {
                if let Some(resolver) = link_resolver.as_deref_mut() {
                    match resolver(v) {
                        LinkAction::Keep(new_href) => *v = new_href,
                        LinkAction::Unwrap => {
                            return (String::new(), true);
                        }
                    }
                }
                if !is_safe_href(v) {
                    continue;
                }
            }
        }
        if name == "id" {
            if let (Some(prefix), Some(v)) = (id_prefix, val.as_mut()) {
                let t = v.trim();
                if !t.is_empty() {
                    *v = format!("{prefix}-{t}");
                }
            }
        }
        if name == "style" {
            if let Some(ref v) = val {
                let norm = decorate_inline_style(tag, v);
                if !norm.is_empty() {
                    out.push_str(&format!(r#" style="{}""#, escape_html(&norm)));
                }
                continue;
            }
        }
        if tag == "details" && name == "open" {
            details_seen_open = true;
            continue;
        }
        match val {
            Some(v) => out.push_str(&format!(r#" {name}="{}""#, escape_html(&v))),
            None => out.push_str(&format!(r#" {name}="""#)),
        }
    }
    if tag == "details" && (force_open || details_seen_open) {
        out.push_str(r#" open="""#);
    }
    (out, false)
}

pub(super) fn is_safe_href(href: &str) -> bool {
    let norm: String = href
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .collect();
    let lower = norm.to_ascii_lowercase();
    !(lower.starts_with("javascript:") || lower.starts_with("vbscript:") || lower.starts_with("data:"))
}

/// Keeps web, mail, telephone, and internal-anchor links in PDF export; local
/// and relative note/file links become plain text (`src/export.js:144`).
pub(super) fn is_pdf_kept_href(href: &str) -> bool {
    let h = href.trim_start();
    h.starts_with('#')
        || h.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("http:"))
        || h.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("https:"))
        || h.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
        || h.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("tel:"))
}

fn extract_attr_ci(tag: &str, target: &str) -> Option<String> {
    let inner = tag.strip_prefix('<')?.strip_suffix('>')?.trim_end_matches('/');
    let after_name = inner.split_once(char::is_whitespace)?.1;
    let bytes = after_name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let n_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &after_name[n_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val: Option<&str> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = Some(&after_name[vs..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(&after_name[vs..i]);
            }
        }
        if name.eq_ignore_ascii_case(target) {
            return Some(decode_entities(val.unwrap_or("")));
        }
    }
    None
}

fn extract_href_attr(tag: &str) -> Option<String> {
    extract_attr_ci(tag, "href")
}

pub(super) fn parse_export_img_tag(tag: &str) -> Option<(ImageSpec, Option<String>)> {
    let spec = parse_img_tag(tag)?;
    let height = extract_attr_ci(tag, "height").and_then(|raw| {
        let t = raw.trim();
        parse_width(t).map(|_| t.to_string())
    });
    Some((spec, height))
}

fn is_url_stop(ch: char) -> bool {
    ch.is_ascii_whitespace()
        || ch.is_ascii_control()
        || matches!(ch, '<' | '>' | '"' | '\'' | '`')
        || matches!(ch, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}')
}

fn trim_url_trailing(url: &str, mut extra_closers: isize) -> &str {
    let mut end = url.len();
    while end > 0 {
        let Some(ch) = url[..end].chars().next_back() else {
            break;
        };
        if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | ']' | '}') {
            end -= ch.len_utf8();
        } else if ch == ')' && extra_closers > 0 {
            extra_closers -= 1;
            end -= 1;
        } else {
            break;
        }
    }
    &url[..end]
}

pub(super) fn linkify_bare_urls(text: &str) -> String {
    if !text.contains("://") {
        return escape_html(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while pos < text.len() {
        let rest = &text[pos..];
        let found = rest.match_indices("http").find_map(|(start, prefix)| {
            let tail = &rest[start + prefix.len()..];
            if tail.starts_with("://") {
                Some((start, 7))
            } else if tail.starts_with("s://") {
                Some((start, 8))
            } else {
                None
            }
        });
        let Some((rel, scheme_len)) = found else {
            out.push_str(&escape_html(rest));
            break;
        };
        let abs = pos + rel;
        let prev_ok = text[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '/');
        if !prev_ok {
            out.push_str(&escape_html(&text[pos..abs + scheme_len]));
            pos = abs + scheme_len;
            continue;
        }
        let mut end = abs + scheme_len;
        let mut extra_closers = 0;
        for ch in text[end..].chars() {
            if is_url_stop(ch) {
                break;
            }
            extra_closers += match ch {
                ')' => 1,
                '(' => -1,
                _ => 0,
            };
            end += ch.len_utf8();
        }
        let url = trim_url_trailing(&text[abs..end], extra_closers);
        if url.len() <= scheme_len {
            out.push_str(&escape_html(&text[pos..abs + scheme_len]));
            pos = abs + scheme_len;
            continue;
        }
        out.push_str(&escape_html(&text[pos..abs]));
        let esc = escape_html(url);
        out.push_str(&format!(r#"<a href="{esc}" rel="noreferrer">{esc}</a>"#));
        pos = abs + url.len();
    }
    out
}

/// Strips `<a href="...">...</a>` wrappers for non-web/non-anchor links in
/// raw HTML blocks and front-matter links when exporting to PDF.
pub(crate) fn strip_pdf_local_links(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut kept_stack: Vec<bool> = Vec::new();
    for part in split_tags_and_text(html) {
        if part.starts_with('<') && part.ends_with('>') {
            let lower = part.to_ascii_lowercase();
            if lower == "<a>" || lower.starts_with("<a ") {
                let drop = extract_href_attr(part).is_some_and(|href| !is_pdf_kept_href(&href));
                kept_stack.push(!drop);
                if !drop {
                    out.push_str(part);
                }
                continue;
            }
            if lower == "</a>" {
                if kept_stack.pop().unwrap_or(true) {
                    out.push_str(part);
                }
                continue;
            }
        }
        out.push_str(part);
    }
    out
}

fn split_css_declarations(style: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = style.as_bytes();
    let mut start = 0;
    let mut i = 0;
    let mut quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' {
                i += 1;
                if let Some(ch) = style[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bytes.len() { i + 2 } else { bytes.len() };
            continue;
        }
        if b == b'\\' {
            i += 1;
            if let Some(ch) = style[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
            continue;
        }
        if b == b';' {
            out.push(&style[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= style.len() {
        out.push(&style[start..]);
    }
    out
}

fn split_css_decl(part: &str) -> Option<(&str, &str)> {
    let bytes = part.as_bytes();
    let mut i = 0;
    let mut quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' {
                i += 1;
                if let Some(ch) = part[i..].chars().next() {
                    i += ch.len_utf8();
                }
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < bytes.len() { i + 2 } else { bytes.len() };
            continue;
        }
        if b == b'\\' {
            i += 1;
            if let Some(ch) = part[i..].chars().next() {
                i += ch.len_utf8();
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
            continue;
        }
        if b == b':' {
            return Some((&part[..i], &part[i + 1..]));
        }
        i += 1;
    }
    None
}

fn css_is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn css_ident_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() {
            if css_is_ws(bytes[i]) {
                i += 1;
            } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = if i + 1 < bytes.len() { i + 2 } else { bytes.len() };
            } else {
                break;
            }
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'!' {
            tokens.push("!".to_string());
            i += 1;
            continue;
        }
        let mut tok = String::new();
        while i < bytes.len() {
            if css_is_ws(bytes[i])
                || bytes[i] == b'!'
                || (bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*'))
            {
                break;
            }
            if bytes[i] == b'\\' {
                i += 1;
                if i >= bytes.len() {
                    tok.push('\u{FFFD}');
                    break;
                }
                let first = bytes[i];
                if first.is_ascii_hexdigit() {
                    let start = i;
                    let mut count = 0;
                    while i < bytes.len() && count < 6 && bytes[i].is_ascii_hexdigit() {
                        i += 1;
                        count += 1;
                    }
                    let code = u32::from_str_radix(&s[start..i], 16).unwrap_or(0);
                    let ch = char::from_u32(code).filter(|_| code != 0).unwrap_or('\u{FFFD}');
                    tok.push(ch.to_ascii_lowercase());
                    if i < bytes.len() && css_is_ws(bytes[i]) {
                        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                } else if matches!(first, b'\n' | b'\r' | 0x0c) {
                    tok.push('\u{FFFD}');
                    if first == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                        i += 2;
                    } else {
                        i += 1;
                    }
                } else {
                    let ch = s[i..].chars().next().unwrap();
                    tok.push(ch.to_ascii_lowercase());
                    i += ch.len_utf8();
                }
            } else {
                let ch = s[i..].chars().next().unwrap();
                tok.push(ch.to_ascii_lowercase());
                i += ch.len_utf8();
            }
        }
        if !tok.is_empty() {
            tokens.push(tok);
        }
    }
    tokens
}

fn is_disallowed_position(raw_key: &str, raw_val: &str) -> bool {
    let kt = css_ident_tokens(raw_key);
    if kt.len() != 1 || kt[0] != "position" {
        return false;
    }
    let vt = css_ident_tokens(raw_val);
    match vt.as_slice() {
        [v] => v == "fixed" || v == "sticky",
        [v, bang, imp] => (v == "fixed" || v == "sticky") && bang == "!" && imp == "important",
        _ => false,
    }
}

fn decorate_inline_style(tag: &str, style: &str) -> String {
    let mut parts_out = Vec::new();
    let mut mark_matched = false;
    for part in split_css_declarations(style) {
        let Some((k, v)) = split_css_decl(part) else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        if is_disallowed_position(k, v) {
            continue;
        }
        let lower_v = val.to_ascii_lowercase();
        if lower_v.contains("expression") || lower_v.contains("url(") || val.contains('<') {
            continue;
        }
        if tag == "span" && key == "color" {
            if let Some(c) = parse_css_color(val) {
                if let Some((idx, (_, light_hex, _))) = TEXT_COLORS
                    .iter()
                    .enumerate()
                    .find(|(_, (_, hex, _))| parse_css_color(hex) == Some(c))
                {
                    parts_out.push(format!("color: var(--folio-color-{idx}, {light_hex})"));
                    continue;
                }
            }
        }
        if tag == "mark" && (key == "background-color" || key == "background") {
            if let Some(c) = parse_css_color(val) {
                if let Some((idx, (_, light_hex, _))) = HIGHLIGHT_COLORS
                    .iter()
                    .enumerate()
                    .find(|(_, (_, hex, _))| parse_css_color(hex) == Some(c))
                {
                    parts_out.push(format!(
                        "background-color: var(--folio-highlight-{idx}, {light_hex})"
                    ));
                    mark_matched = true;
                    continue;
                }
            }
        }
        parts_out.push(format!("{key}: {val}"));
    }
    if mark_matched {
        parts_out.push("color: var(--folio-highlight-ink, #000000)".to_string());
    }
    parts_out.join("; ")
}

fn has_attr_ci(attrs: &str, target: &str) -> bool {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let n_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[n_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut has_val = false;
        if i < bytes.len() && bytes[i] == b'=' {
            has_val = true;
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
        }
        if has_val && name.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    false
}

pub(crate) fn is_anchor_only_inline(html: &str) -> bool {
    let mut rest = html.trim();
    if rest.is_empty() {
        return false;
    }
    let mut count = 0usize;
    while !rest.is_empty() {
        let Some(after_open) = rest.strip_prefix("<a") else {
            return false;
        };
        if !after_open.chars().next().is_some_and(char::is_whitespace) {
            return false;
        }
        let Some(token) = HtmlTokens::new(rest).next().filter(|token| token.start == 0) else {
            return false;
        };
        let attrs = &rest[2..token.end - 1];
        if !has_attr_ci(attrs, "id") && !has_attr_ci(attrs, "name") {
            return false;
        }
        let after_gt = &rest[token.end..];
        let Some(tail) = after_gt.strip_prefix("</a>") else {
            return false;
        };
        count += 1;
        rest = tail.trim_start();
    }
    count > 0
}

pub(super) fn ends_with_joinable_details_opener(raw: &str) -> bool {
    let raw = raw.trim_end();
    let mut tokens = HtmlTokens::whole_block(raw);
    let last = std::iter::from_fn(|| tokens.next()).last();
    // A closer from the next block could swallow otherwise visible content.
    tokens.can_join_next_block()
        && last.is_some_and(|token| token.end == raw.len() && token.is_opener("details"))
}

pub(super) fn starts_with_summary_opener(raw: &str) -> bool {
    HtmlTokens::new(raw.trim_start())
        .next()
        .is_some_and(|token| token.start == 0 && token.is_opener("summary"))
}

/// Whether `raw` holds a comment, a fold tag or a raw-text element, which end
/// a summary label or change what the HTML after them means.
pub(super) fn has_fold_or_raw_text_html(raw: &str) -> bool {
    const PREFIXES: &[&[u8]] = &[
        b"<script", b"<style", b"<textarea", b"<title", b"<xmp", b"<plaintext",
        b"<noscript", b"<iframe", b"<noembed", b"<noframes", b"<!--",
        b"<details", b"</details", b"<summary", b"</summary",
    ];
    raw.match_indices('<').any(|(start, _)| {
        let tail = &raw.as_bytes()[start..];
        PREFIXES.iter().any(|prefix| {
            tail.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        })
    })
}

/// Whether export finds in `raw` just complete folds and other plain HTML.
/// `label` is the summary label the reader reads as Markdown.
fn holds_whole_folds(raw: &str, details_depth: &mut usize, label: Option<Range<usize>>) -> bool {
    if !has_fold_or_raw_text_html(raw) {
        return true;
    }

    let tokens = HtmlTokens::new(raw).collect();
    let mut i = 0;
    let mut text_start = 0;
    while let Some(token) = tokens.get(i) {
        if has_fold_or_raw_text_html(&raw[text_start..token.start]) {
            return false;
        }
        let part = &raw[token.start..token.end];
        if token.is_opener("details") {
            let Some(summary) = first_child_summary(raw, &tokens, i) else {
                return false;
            };
            if !summary.has_unambiguous_tags(raw, &tokens, i)
                || label.as_ref().is_some_and(|label| *label != (tokens[i + 1].end..tokens[summary.close].start))
            {
                return false;
            }
            *details_depth += 1;
            i = summary.close + 1;
            text_start = tokens[summary.close].end;
            continue;
        }
        if token.tag.is_some_and(|tag| tag.closing && tag.name.eq_ignore_ascii_case("details")) {
            if *details_depth == 0 || !is_unambiguous_tag(part) {
                return false;
            }
            *details_depth -= 1;
        } else if has_fold_or_raw_text_html(part) {
            return false;
        }
        text_start = token.end;
        i += 1;
    }
    !has_fold_or_raw_text_html(&raw[text_start..])
}

/// `block` is the source offset of the HTML block. A `<details>` becomes a
/// custom fold when its summary renders as Markdown without changing its
/// meaning; `markdown_label` is the label the reader reads as Markdown. Any
/// other fold stays plain HTML, and the folds next to it are not affected.
pub(super) fn render_html_block(
    raw: &str,
    block: usize,
    block_line_base: Option<usize>,
    markdown_label: bool,
    state: &mut HtmlBlockState,
    html_cursor: super::export_footnotes::HtmlCursorResult,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Some((align, inner)) = parse_aligned_img_block(trimmed) {
        let imgs = parse_img_list(inner);
        if !imgs.is_empty() {
            let is_row = imgs.len() > 1 && imgs.iter().all(|(s, _)| s.width.is_some());
            let base = if is_row { "image-row" } else { "image-line" };
            return crate::export::render_image_group_html(&imgs, is_row, Some(base), Some(align), ctx);
        }
    }
    let imgs = parse_img_list(trimmed);
    if !imgs.is_empty() {
        let is_row = imgs.len() > 1 && imgs.iter().all(|(s, _)| s.width.is_some());
        let base = if is_row { "image-row" } else { "image-line" };
        return crate::export::render_image_group_html(&imgs, is_row, Some(base), None, ctx);
    }
    if ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH
        && let Some(cols) = crate::columns::parse(trimmed)
    {
        let leading_breaks = raw[..raw.len() - raw.trim_start().len()].matches('\n').count();
        let offsets = crate::columns::Containers::new(trimmed).whole().unwrap_or_default();
        let cols: Vec<(crate::columns::Column, Option<usize>)> = cols
            .into_iter()
            .enumerate()
            .map(|(k, col)| {
                let base = block_line_base.and_then(|base| {
                    let above = trimmed[..offsets.get(k)?.start].matches('\n').count();
                    Some(base + leading_breaks + above)
                });
                (col, base)
            })
            .collect();
        let col_blocks = match html_cursor {
            super::export_footnotes::HtmlCursorResult::RawHtml(p) => {
                match crate::rawview::parse(RawKind::Html, trimmed) {
                    crate::rawview::RawView::Columns(parsed) => {
                        Some((p, parsed.into_iter().map(|(_, blocks)| blocks).collect()))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        return render_columns(&cols, col_blocks, ctx);
    }
    let summary_paths = match &html_cursor {
        super::export_footnotes::HtmlCursorResult::RawHtml(html_path)
            if !markdown_label
                && (ctx.footnotes.active_owner_is_some()
                    || ctx.footnotes.index.block_has_refs(html_path.block)) =>
        {
            crate::rawview::html_summary_paths(trimmed, html_path)
        }
        _ => HashMap::new(),
    };

    let ref_defs = std::sync::Arc::clone(&ctx.footnotes.ref_defs);
    // Markdown code in a label may show `<script>`, so such a block is first
    // read without skipping raw text.
    let mut tokens = Vec::new();
    let mut markdown_summary = None;
    if markdown_label {
        tokens = HtmlTokens::new(trimmed).collect();
        markdown_summary = custom_summary(trimmed, &tokens, 0, true, &ref_defs);
    }
    if markdown_summary.is_none() {
        tokens = HtmlTokens::whole_block(trimmed).collect();
    }
    let mut out = String::new();
    let mut text_start = 0;
    let mut i = 0;
    while let Some(token) = tokens.get(i) {
        out.push_str(&escape_html(&decode_entities(&trimmed[text_start..token.start])));
        text_start = token.end;
        let Some(tag) = token.tag else {
            i += 1;
            continue;
        };
        let part = &trimmed[token.start..token.end];
        let name = tag.name.to_ascii_lowercase();
        if !tag.closing && name == "img" {
            if let Some((spec, height)) = parse_export_img_tag(part) {
                out.push_str(&ctx.resolve_and_render_img_with_height(&spec, height.as_deref())?);
            }
            i += 1;
            continue;
        }

        let at = (block, token.start);
        let never_closed = state.never_closed.contains(&at);
        if token.is_opener("details") && !never_closed
            && let Some(summary) = if markdown_label {
                markdown_summary.take()
            } else {
                custom_summary(trimmed, &tokens, i, false, &ref_defs)
            }
        {
            let opener = tokens[i + 1];
            let details = sanitize_html_tag(part, ctx, false);
            out.push_str("<details data-export-fold=\"\"");
            out.push_str(&details["<details".len()..]);
            out.push_str(&trimmed[token.end..opener.start]);
            out.push_str(&sanitize_html_tag(&trimmed[opener.start..opener.end], ctx, false));
            if let Some(heading) = summary.heading {
                out.push_str(&sanitize_html_tag(&trimmed[heading.start..heading.end], ctx, false));
            }
            let summary_place = if markdown_label {
                html_cursor.details_summary_path().map(|p| ctx.footnotes.make_place(p))
            } else {
                summary_paths.get(&token.start).map(|p| ctx.footnotes.make_place(p.clone()))
            };
            out.push_str(&render_inline_markdown(&trimmed[summary.label], summary_place, ctx)?);
            if let Some(heading) = summary.heading {
                out.push_str(&format!("</{}>", heading.tag.unwrap().name.to_ascii_lowercase()));
            }
            out.push_str("</summary>");
            text_start = tokens[summary.close].end;
            i = summary.close + 1;
            state.open(name, at);
            continue;
        }
        i += 1;
        state.emit_tag(part, at, never_closed, false, &mut out, false, None, ctx);
    }
    out.push_str(&escape_html(&decode_entities(&trimmed[text_start..])));
    if out.trim().is_empty() {
        out.clear();
    } else if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

struct Summary<'a> {
    close: usize,
    label: Range<usize>,
    heading: Option<HtmlToken<'a>>,
}

impl Summary<'_> {
    /// Whether Markdown sees the fold's own three tags as the HTML walk does.
    fn has_unambiguous_tags(&self, src: &str, tokens: &[HtmlToken<'_>], details: usize) -> bool {
        [details, details + 1, self.close].into_iter()
            .all(|k| is_unambiguous_tag(&src[tokens[k].start..tokens[k].end]))
    }
}

/// The summary of the `<details>` token `details`, when its fold can be a custom one.
fn custom_summary<'a>(
    src: &'a str, tokens: &[HtmlToken<'a>], details: usize, markdown_label: bool, ref_defs: &crate::refdefs::RefDefs,
) -> Option<Summary<'a>> {
    first_child_summary(src, tokens, details).filter(|summary| {
        summary.has_unambiguous_tags(src, tokens, details)
            && validate_inline_markdown(&src[summary.label.clone()], markdown_label, ref_defs)
    })
}

/// A complete first-child summary, with an optional whole-label heading.
fn first_child_summary<'a>(src: &'a str, tokens: &[HtmlToken<'a>], details: usize) -> Option<Summary<'a>> {
    let opener = tokens.get(details + 1)?;
    if !src[tokens[details].end..opener.start].trim().is_empty() || !opener.is_opener("summary") {
        return None;
    }
    let first_label_token = details + 2;
    let close = first_label_token + tokens[first_label_token..].iter().position(|token| {
        token.tag.is_some_and(|tag| {
            tag.name.eq_ignore_ascii_case("summary") || tag.name.eq_ignore_ascii_case("details")
        })
    })?;
    let closer = tokens[close];
    if !closer.tag.is_some_and(|tag| tag.closing && tag.name.eq_ignore_ascii_case("summary"))
        || src[opener.end..closer.start].ends_with('\\')
    {
        return None;
    }
    let label = opener.end..closer.start;
    if let [first, .., last] = &tokens[first_label_token..close]
        && let (Some(open), Some(end)) = (first.tag, last.tag)
        && open.is_heading() && !open.closing && !open.self_close
        && end.closing && end.name.eq_ignore_ascii_case(open.name)
        && src[label.start..first.start].trim().is_empty() && src[last.end..label.end].trim().is_empty()
        && is_unambiguous_tag(&src[first.start..first.end])
        && is_unambiguous_tag(&src[last.start..last.end])
        // A same-name tag inside, even in code, would leave the wrapper ambiguous.
        && !tokens[first_label_token + 1..close - 1].iter()
            .any(|token| token.tag.is_some_and(|tag| tag.name.eq_ignore_ascii_case(open.name)))
    {
        return Some(Summary { close, label: first.end..last.start, heading: Some(*first) });
    }
    Some(Summary { close, label, heading: None })
}

fn is_unambiguous_tag(raw: &str) -> bool {
    let wrapped = format!("x {raw}");
    !raw[1..].contains(['`', '<'])
        && Parser::new(&wrapped).into_offset_iter().any(|(ev, range)| {
            matches!(ev, Event::InlineHtml(_)) && range == (2..wrapped.len())
        })
}

#[cfg(test)]
thread_local! {
    /// Event visits during `try_columns_parse` boundary resolution, for linear-time tests.
    static COL_EVENT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FOLD_EVENT_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FOLD_READER_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_col_event_visits() {
    COL_EVENT_VISITS.set(0);
}

#[cfg(test)]
pub(super) fn col_event_visits() -> usize {
    COL_EVENT_VISITS.get()
}

fn count_col_event_visit(n: usize) {
    #[cfg(test)]
    COL_EVENT_VISITS.set(COL_EVENT_VISITS.get() + n);
    #[cfg(not(test))]
    let _ = n;
}

struct ColumnEventIndex {
    html_parent: std::collections::HashMap<usize, usize>,
    sibling_end: std::collections::HashMap<(usize, usize), (usize, usize)>,
}

impl ColumnEventIndex {
    fn build(parse_src: &str, events: &[(Event<'_>, Range<usize>)]) -> Self {
        count_col_event_visit(events.len());
        let mut html_parent = std::collections::HashMap::new();
        let mut sibling_end = std::collections::HashMap::new();
        let mut stack: Vec<usize> = Vec::new();
        let src_len = parse_src.len();
        for (idx, (ev, range)) in events.iter().enumerate() {
            match ev {
                Event::Start(_) => {
                    let parent = stack.last().map_or(0, |&p| p + 1);
                    if matches!(ev, Event::Start(Tag::HtmlBlock)) {
                        html_parent.insert(idx, parent);
                    }
                    stack.push(idx);
                }
                Event::End(_) => {
                    if let Some(start_idx) = stack.pop() {
                        let parent = stack.last().map_or(0, |&p| p + 1);
                        let raw_start = events[start_idx].1.start.min(src_len);
                        let raw_end = events[start_idx].1.end.min(src_len);
                        let trimmed = super::trim_line_breaks_end(parse_src, raw_start, raw_end);
                        if raw_start < trimmed {
                            sibling_end.insert((parent, trimmed), (idx + 1, raw_end));
                        }
                    }
                }
                _ => {
                    let parent = stack.last().map_or(0, |&p| p + 1);
                    let raw_start = range.start.min(src_len);
                    let raw_end = range.end.min(src_len);
                    let trimmed = super::trim_line_breaks_end(parse_src, raw_start, raw_end);
                    if raw_start < trimmed {
                        sibling_end.insert((parent, trimmed), (idx + 1, raw_end));
                    }
                }
            }
        }
        Self { html_parent, sibling_end }
    }
}

/// Shared column-container scanner and lazy sibling-event boundary index for
/// one prepared document.
pub(super) struct ColumnEvents<'a> {
    pub(super) containers: crate::columns::Containers<'a>,
    indexes: std::cell::RefCell<std::collections::HashMap<(usize, usize), ColumnEventIndex>>,
    /// By the offset of a container opening in a list item: where it ends,
    /// and its columns (with each column's start offset in the outer source)
    /// without the item's indent.
    pub(super) list_columns: HashMap<usize, (usize, Vec<(crate::columns::Column, usize)>)>,
}

impl<'a> ColumnEvents<'a> {
    pub(super) fn new(src: &'a str, orig: &str, events: &[(Event<'_>, Range<usize>)]) -> Self {
        let mut columns = Self {
            containers: crate::columns::Containers::new(src),
            indexes: std::cell::RefCell::new(std::collections::HashMap::new()),
            list_columns: HashMap::new(),
        };
        if src.contains("<div class=\"columns\">") {
            // Each open item: its range, the column its first block starts at
            // (code starts past its own indent), and the containers opening
            // directly in it.
            let mut items: Vec<(Range<usize>, Option<usize>, Vec<usize>)> = Vec::new();
            for (event, range) in events {
                if let Some((item, content @ None, _)) = items.last_mut() {
                    let indent = crate::read::list_item_indent(src, item.start, None);
                    *content = Some(indent.min(quote_col_indent(src, range.start)));
                }
                match event {
                    Event::Start(Tag::Item) => items.push((range.clone(), None, Vec::new())),
                    Event::Start(Tag::HtmlBlock) => {
                        if let Some((_, _, starts)) = items.last_mut()
                            && src[range.start..].trim_start_matches(' ').starts_with("<div class=\"columns\">")
                        {
                            starts.push(range.start);
                        }
                    }
                    Event::End(TagEnd::Item) => {
                        if let Some((item, Some(content), starts)) = items.pop()
                            && !starts.is_empty()
                        {
                            columns.index_item(src, orig, &starts, item.end, content);
                        }
                    }
                    _ => {}
                }
            }
        }
        columns
    }

    // A list item's text continues at the column its first block starts at,
    // past the indent of every enclosing item. Strip that many columns, and
    // no more, before scanning: the tags can be four spaces in, and a body
    // keeps just the indent it has beyond the item's.
    // Keep the original line ends for the sibling check on the document events.
    fn index_item(&mut self, src: &str, orig: &str, starts: &[usize], end: usize, content: usize) {
        let first = starts[0];
        let indent = content.min(quote_col_indent(src, first));
        let mut text = String::new();
        let mut original = String::new();
        let mut lines = Vec::new();
        let mut at = first;
        for line in src[first..end].split_inclusive('\n') {
            let next = at + line.len();
            let strip = if at == first { 0 } else { indent };
            let offset = text.len();
            let Some(orig_line) = orig.get(at..next) else { return };
            crate::read::push_stripped_cols(&mut text, line, strip, false);
            crate::read::push_stripped_cols(&mut original, orig_line, strip, false);
            lines.push((at, offset, next - usize::from(line.ends_with('\n'))));
            at = next;
        }
        let containers = crate::columns::Containers::new(&text);
        let mut through = first;
        for &start in starts {
            if start < through {
                continue;
            }
            let row = lines.partition_point(|&(at, _, _)| at <= start) - 1;
            let offset = lines[row].1;
            if let Some(len) = containers.len_at(offset)
                && let Some(cols) = containers.parse_at_with_offsets(offset, &original)
            {
                let cols_outer = cols
                    .into_iter()
                    .map(|(col, col_off)| {
                        let col_row = lines.partition_point(|&(_, pos, _)| pos <= col_off).saturating_sub(1);
                        let outer_col_start = lines[col_row].0 + col_off.saturating_sub(lines[col_row].1);
                        (col, outer_col_start)
                    })
                    .collect();
                let last = lines.partition_point(|&(_, pos, _)| pos < offset + len) - 1;
                through = lines[last].2;
                self.list_columns.insert(start, (through, cols_outer));
            }
        }
    }

    pub(super) fn closing_sibling(
        &self,
        parse_src: &str,
        events: &[(Event<'_>, Range<usize>)],
        scope_end: usize,
        i: usize,
        start: usize,
        end_off: usize,
    ) -> Option<usize> {
        count_col_event_visit(1);
        let key = (events.as_ptr() as usize, events.len());
        let mut indexes = self.indexes.borrow_mut();
        let index = indexes
            .entry(key)
            .or_insert_with(|| ColumnEventIndex::build(parse_src, events));
        let &parent = index.html_parent.get(&i)?;
        let &(next_i, raw_end) = index.sibling_end.get(&(parent, end_off))?;
        if next_i <= i || next_i > scope_end {
            return None;
        }
        if next_i < scope_end && events[next_i].1.start < end_off {
            return None;
        }
        (super::trim_line_breaks_end(parse_src, start, raw_end) == end_off).then_some(next_i)
    }
}

/// A raw block must balance its own tags. A reader opener must open just
/// that fold, or export could consume a different closing block.
fn agrees_with_reader(text: &str, label: Option<Range<usize>>) -> bool {
    let mut depth = 0;
    let opener = label.is_some();
    holds_whole_folds(text, &mut depth, label) && depth == usize::from(opener)
}

enum Part<'a> {
    Item, Quote, End,
    Open(&'a crate::details::Fold, &'a [Inline]),
    Close(&'a str),
    Raw(&'a str),
}

fn reader_parts<'a>(blocks: &'a [Block], out: &mut Vec<Part<'a>>) {
    for block in blocks {
        match block {
            Block::Details { fold, children } => {
                let (label, body) = crate::details::parts(children);
                out.push(Part::Open(fold, label));
                reader_parts(body, out);
                out.push(Part::Close(&fold.close));
            }
            Block::Raw { source, kind: RawKind::Html, .. } => out.push(Part::Raw(source)),
            Block::Quote(children) => {
                out.push(Part::Quote);
                reader_parts(children, out);
                out.push(Part::End);
            }
            Block::List { items, .. } => {
                for item in items {
                    out.push(Part::Item);
                    reader_parts(&item.blocks, out);
                    out.push(Part::End);
                }
            }
            _ => {}
        }
    }
}

/// Quote prefixes and footnote indentation are reparsed by the reader.
/// Match all HTML blocks in order, including both ends and raw siblings.
/// Returns the event indexes of the blocks that open a fold.
pub(super) fn container_folds(
    src: &str,
    events: &[(Event<'_>, Range<usize>)],
    marker: Option<char>,
    footnote: bool,
) -> Option<Vec<usize>> {
    // Bound recursive folds, list prefixes (also after a footnote header),
    // inline nesting and display ranges scanned per paragraph by read::split.
    let folds = src.as_bytes().windows(8).filter(|w| w.eq_ignore_ascii_case(b"<details")).count();
    let prefix = |c: char| c.is_ascii_digit() || " \t>-*+.)".contains(c);
    if !(1..=32).contains(&folds)
        || src.split(['\r', '\n', ':']).any(|s| s.len() - s.trim_start_matches(prefix).len() > 64)
        || src.matches(['$', '\\', '<', '[']).count() > 256 || src.contains("<div class=\"columns\">")
    {
        return None;
    }
    let src = super::unmask(src, marker);
    #[cfg(test)]
    FOLD_READER_BYTES.set(FOLD_READER_BYTES.get() + src.len());
    let blocks = if footnote { crate::footnotes::parse_footnote_def(&src)?.1 } else { crate::read::parse_blocks(&src) };
    let mut parts = Vec::new();
    reader_parts(&blocks, &mut parts);
    let mut parts = parts.into_iter();
    let mut paired = Vec::new();
    for (i, (event, _)) in events.iter().enumerate() {
        let matched = match event {
            Event::Start(Tag::Item) => matches!(parts.next()?, Part::Item),
            Event::Start(Tag::BlockQuote(_)) => matches!(parts.next()?, Part::Quote),
            Event::End(TagEnd::Item | TagEnd::BlockQuote(_)) => matches!(parts.next()?, Part::End),
            Event::Start(Tag::HtmlBlock) => {
                let end = super::skip_event(events, i);
                let raw = super::unmask(&super::raw_html_block(&events[i + 1..end - 1]), marker);
                let text = raw.trim_end_matches('\n');
                match parts.next()? {
                    Part::Open(fold, label) => {
                        let (head, summary, tail) = crate::details::match_open(text)?;
                        let range = head.len()..head.len() + summary.len();
                        paired.push(i);
                        head == fold.head && tail == fold.tail
                            && crate::rawview::parse_cell_inlines(&summary).as_slice() == label
                            && agrees_with_reader(text, Some(range))
                    }
                    Part::Close(close) => text == close && crate::details::is_close(text),
                    Part::Raw(source) => text == source && agrees_with_reader(text, None),
                    _ => false,
                }
            }
            _ => continue,
        };
        if !matched {
            return None;
        }
    }
    parts.next().is_none().then_some(paired)
}

/// Pair top-level HTML blocks iteratively. A nested container contributes
/// labels only when the reader and export agree on the entire sequence.
/// Returns the event indexes of the blocks that open a fold whose label the
/// reader reads as Markdown.
pub(super) fn markdown_summary_folds(
    src: &str,
    events: &[(Event<'_>, Range<usize>)],
    marker: Option<char>,
    containers: &crate::columns::Containers<'_>,
) -> Vec<usize> {
    let (mut depth, mut open, mut paired) = (0usize, Vec::new(), Vec::new());
    let mut i = 0;
    while let Some((event, range)) = events.get(i) {
        match event {
            Event::Start(tag) if (depth == 0 && matches!(tag, Tag::BlockQuote(_) | Tag::FootnoteDefinition(_)))
                || (depth == 1 && matches!(tag, Tag::Item)) =>
            {
                let end = super::skip_event(events, i);
                #[cfg(test)]
                FOLD_EVENT_VISITS.set(FOLD_EVENT_VISITS.get() + (end - i).max(1));
                let footnote = matches!(tag, Tag::FootnoteDefinition(_));
                let folds = src.get(range.clone())
                    .and_then(|text| container_folds(text, &events[i..end], marker, footnote));
                paired.extend(folds.into_iter().flatten().map(|k| i + k));
                i = end;
                continue;
            }
            Event::Start(Tag::HtmlBlock) if depth == 0 => {
                let mut end = super::skip_event(events, i);
                if let Some(len) = containers.len_at(range.start) {
                    // The reader may read a column container as one block, which
                    // hides the folds inside it; no fold open before it is relaxed.
                    open.clear();
                    while events.get(end).is_some_and(|(_, next)| next.start < range.start + len) {
                        end = super::skip_event(events, end);
                    }
                } else {
                    let text = super::unmask(&super::raw_html_block(&events[i + 1..end - 1]), marker);
                    let label = reader_summary_label(&text);
                    if crate::details::is_close(&text) {
                        paired.extend(open.pop());
                    } else {
                        let opens = label.is_some();
                        if (opens || !open.is_empty()) && !agrees_with_reader(&text, label) {
                            open.clear();
                        } else if opens {
                            open.push(i);
                        }
                    }
                }
                #[cfg(test)]
                FOLD_EVENT_VISITS.set(FOLD_EVENT_VISITS.get() + (end - i).max(1));
                i = end;
                continue;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        #[cfg(test)]
        FOLD_EVENT_VISITS.set(FOLD_EVENT_VISITS.get() + 1);
        i += 1;
    }
    paired.sort_unstable();
    paired
}

/// Inline `<details>` tags, by event index, that a later tag among `events`
/// closes. Any other one stays open, as it could hide the text after it. Tags
/// in an image's alternative text are not written, so they close nothing.
pub(super) fn closed_inline_folds(events: &[(Event<'_>, Range<usize>)]) -> Vec<usize> {
    let (mut open, mut closed) = (Vec::new(), Vec::new());
    let mut i = 0;
    while let Some((event, _)) = events.get(i) {
        if matches!(event, Event::Start(Tag::Image { .. })) {
            i = super::skip_event(events, i);
            continue;
        }
        if let Event::InlineHtml(html) = event
            && let Some((closing, tag, _, self_close)) = tag_name_and_rest(html.trim())
            && tag == "details"
        {
            if closing {
                closed.extend(open.pop());
            } else if !self_close {
                open.push(i);
            }
        }
        i += 1;
    }
    closed.sort_unstable();
    closed
}

/// Byte range of the reader's whole Markdown label in an HTML block.
fn reader_summary_label(text: &str) -> Option<Range<usize>> {
    let (head, label, _) = crate::details::match_open(text)?;
    Some(head.len()..head.len() + label.len())
}

/// Whether a summary label exports natively. A label the note reader shows
/// as raw HTML keeps the strict test: an angle bracket only in allowed
/// inline HTML or in a code span holding no tag. A label it reads as
/// Markdown (`markdown`) is parsed as Markdown.
pub(super) fn is_summary_label(src: &str, events: &[(Event<'_>, Range<usize>)], markdown: bool) -> bool {
    if markdown { is_markdown_summary_label(src, events) } else { is_raw_html_summary_label(src, events) }
}

fn is_allowed_label_html(src: &str, range: &Range<usize>) -> bool {
    src.get(range.clone())
        .filter(|s| !s.contains('`'))
        .and_then(tag_name_and_rest)
        .is_some_and(|(_, name, _, _)| {
            matches!(name.as_str(), "b" | "i" | "em" | "strong" | "code" | "a" | "br" | "span")
        })
}

fn is_raw_html_summary_label(src: &str, events: &[(Event<'_>, Range<usize>)]) -> bool {
    // Require angle openers to belong to allowed inline HTML or be literal
    // text in a complete code span. Backticks must belong to code.
    let mut text_start = 0;
    for (event, range) in events {
        let valid = match event {
            Event::InlineMath(_) | Event::DisplayMath(_)
                if src.get(range.clone()).is_none_or(|s| s.contains('\n')) =>
            {
                return false;
            }
            Event::InlineHtml(_) => is_allowed_label_html(src, range),
            Event::Code(_) => src.get(range.clone())
                .is_some_and(|s| HtmlTokens::new(s).next().is_none()),
            _ => continue,
        };
        if !valid || src.get(text_start..range.start).is_none_or(|s| s.contains(['<', '`'])) {
            return false;
        }
        text_start = range.end;
    }
    !src[text_start..].contains(['<', '`'])
}

fn is_markdown_summary_label(src: &str, events: &[(Event<'_>, Range<usize>)]) -> bool {
    // Every tag the HTML walk sees must be allowed inline HTML, or literal text
    // wholly inside a complete code span or an inline link's destination and
    // title. Elsewhere `<` may only start no tag, and backticks must be escaped.
    let mut tags = Vec::new();
    let mut code = Vec::new();
    let mut dests = Vec::new();
    let mut text = Vec::new();
    for (i, (event, range)) in events.iter().enumerate() {
        match event {
            Event::InlineMath(_) | Event::DisplayMath(_)
                if src.get(range.clone()).is_none_or(|s| s.contains('\n')) =>
            {
                return false;
            }
            Event::InlineHtml(_) if !is_allowed_label_html(src, range) => return false,
            Event::InlineHtml(_) => tags.push(range.clone()),
            Event::Code(_) => code.push(range.clone()),
            Event::Text(_) => text.push(range.clone()),
            Event::Start(Tag::Link { link_type: LinkType::Inline, .. }) => {
                let dest = link_destination(events, i);
                if src.get(dest.clone()).is_none_or(|s| s.contains('`')) {
                    return false;
                }
                dests.push(dest);
            }
            _ => {}
        }
    }
    let literal_lt = |at: Range<usize>| covers(&tags, &at) || covers(&code, &at) || covers(&dests, &at);
    let mut walk = HtmlTokens::new(src);
    std::iter::from_fn(|| walk.next()).all(|token| {
        let at = token.start..token.end;
        tags.binary_search_by_key(&at.start, |tag| tag.start).is_ok_and(|k| tags[k] == at)
            || covers(&code, &at)
            || covers(&dests, &at)
    }) && src.match_indices(['<', '`']).all(|(at, mark)| {
        let at = at..at + 1;
        if mark == "`" {
            return covers(&code, &at)
                || (covers(&text, &at) && crate::backlinks::is_escaped(src.as_bytes(), at.start));
        }
        let opens_tag = src[at.end..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
        !opens_tag || literal_lt(at)
    })
}

/// Source after an inline link's text: `](<destination> "title")`.
fn link_destination(events: &[(Event<'_>, Range<usize>)], start: usize) -> Range<usize> {
    let link = &events[start].1;
    let mut text_end = link.start;
    let mut depth = 0usize;
    for (event, range) in &events[start + 1..] {
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) if depth == 0 => break,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        text_end = text_end.max(range.end);
    }
    text_end..link.end
}

/// Whether `inner` lies within one of the sorted, disjoint `ranges`.
fn covers(ranges: &[Range<usize>], inner: &Range<usize>) -> bool {
    let k = ranges.partition_point(|range| range.start <= inner.start);
    k > 0 && inner.end <= ranges[k - 1].end
}

/// Gives raw HTML blocks their source back, line breaks and quote or list
/// markers included; only a recognized label is parsed as math there. The
/// blocks are those of the masked text: math that reaches across raw HTML
/// stays math, as in the reader.
pub fn restore_raw_html_math(
    src: &str,
    masked: crate::mathdelim::MaskedMath,
) -> (String, HashMap<usize, crate::mathdelim::MathToken>) {
    let crate::mathdelim::MaskedMath { src: mut parse_src, mut tokens, .. } = masked;
    if !src.contains('<') {
        return (parse_src, tokens);
    }
    // Source put back may end its block sooner and let another start after it.
    for _ in 0..8 {
        let blocks: Vec<_> = Parser::new_ext(&parse_src, read_options())
            .into_offset_iter()
            .filter_map(|(event, range)| matches!(event, Event::Start(Tag::HtmlBlock)).then_some(range))
            .collect();
        let masked = tokens.len();
        let mut bytes = parse_src.into_bytes();
        tokens.retain(|&start, tok| {
            let block = blocks.partition_point(|block| block.end <= start);
            if blocks.get(block).is_none_or(|block| start < block.start) {
                return true;
            }
            let range = start..tok.end;
            bytes[range.clone()].copy_from_slice(&src.as_bytes()[range]);
            false
        });
        parse_src = String::from_utf8(bytes).expect("complete source spans are UTF-8");
        if tokens.len() == masked {
            break;
        }
    }
    (parse_src, tokens)
}

pub(super) fn append_fold_css(css: &mut String, reading_style: ExportReadingStyle) {
    css.push_str(&EXPORT_CSS.replace(
        "details:not(.front-matter):not(.fm-more):not(.note-section)",
        "details[data-export-fold]:not(.front-matter):not(.fm-more):not(.note-section)",
    ));
    let native = "details:not([data-export-fold], .front-matter, .fm-more, .note-section)";
    let padding = if reading_style == ExportReadingStyle::Compact { "10px 14px" } else { "12px 16px" };
    css.push_str(&format!(
        "\n{native} {{ padding: {padding}; border: 1px solid #d9ddda; border-radius: 5px; margin: var(--exp-details-m); }}\n\
         {native} > summary {{ font-weight: 600; }}\n"
    ));
}

const MAX_QUOTE_REPARSE_DEPTH: usize = 32;

pub(super) enum SeqFrame<'b, 'e> {
    Blocks {
        events: &'b [(Event<'e>, Range<usize>)],
        i: usize,
        out: String,
        html_state: HtmlBlockState,
        is_quote: bool,
        pop_cursor: bool,
    },
    List {
        start: Option<u64>,
        events: &'b [(Event<'e>, Range<usize>)],
        i: usize,
        items_html: Vec<String>,
        has_task: bool,
        is_tight: bool,
        list_cursor: Option<(crate::edit::TextPath, Vec<Vec<Block>>)>,
        item_ix: usize,
    },
    ListItem {
        body: &'b [(Event<'e>, Range<usize>)],
        m: usize,
        is_tight: bool,
        task: Option<bool>,
        empty_para_task: bool,
        item_buf: String,
        loose_run: Vec<(Event<'e>, Range<usize>)>,
        pop_cursor: bool,
        html_state: HtmlBlockState,
    },
}

fn push_child_html(parent: Option<&mut SeqFrame<'_, '_>>, html: String) -> Option<String> {
    match parent {
        Some(SeqFrame::Blocks { out, .. }) => { out.push_str(&html); None }
        Some(SeqFrame::ListItem { item_buf, .. }) => { item_buf.push_str(&html); None }
        Some(SeqFrame::List { items_html, .. }) => { items_html.push(html); None }
        None => Some(html),
    }
}

fn flush_item_inlines(
    buf: &super::ParseBuf<'_>, slice: &[(Event<'_>, Range<usize>)], wrap_p: bool,
    html_state: &mut HtmlBlockState, out: &mut String, ctx: &mut ExportContext<'_>,
) -> Result<(), ExportError> {
    let outer = std::mem::take(&mut ctx.left_out_closers);
    let res = super::render_split_inlines(buf, slice, wrap_p, Some(html_state), ctx);
    let closers = std::mem::replace(&mut ctx.left_out_closers, outer);
    let mut html = res?;
    super::close_after_text(closers, html_state, &mut html);
    out.push_str(&html);
    Ok(())
}

pub(super) fn try_reparsed_quote(
    buf: &super::ParseBuf<'_>, events: &[(Event<'_>, Range<usize>)],
    start_idx: usize, end_idx: usize, ctx: &mut ExportContext<'_>,
) -> Result<Option<String>, ExportError> {
    if ctx.footnotes.quote_reparse_depth >= MAX_QUOTE_REPARSE_DEPTH {
        return Ok(None);
    }
    let (start_off, end_off) = (
        events[start_idx].1.start.min(buf.orig_src.len()),
        events[start_idx].1.end.min(buf.orig_src.len()),
    );
    let Some(raw_check) = buf.orig_src.get(start_off..end_off) else { return Ok(None) };
    if !quote_needs_reparse(raw_check) {
        return Ok(None);
    }
    let raw = super::unmask(raw_check, buf.marker);
    let (inner, layers) = peel_quote_layers(&raw, quote_col_indent(buf.orig_src, start_off));
    let has_outer_label = events[start_idx + 1..end_idx]
        .iter()
        .any(|(ev, r)| matches!(ev, Event::Start(Tag::HtmlBlock)) && buf.markdown_labels.contains(&r.start));
    let prep = super::prepare_export_source(&inner);
    let _cjk_guard = super::CjkMapGuard(super::EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone())));
    let inner_events = super::part_events(&prep, &ctx.footnotes);
    let columns = ColumnEvents::new(&prep.parse_src, &prep.orig_src, &inner_events);
    let (prev_qdepth, prev_rdepth) = (ctx.footnotes.quote_depth, ctx.footnotes.quote_reparse_depth);
    ctx.footnotes.quote_depth = prev_qdepth.saturating_add(layers);
    ctx.footnotes.quote_reparse_depth = prev_rdepth + 1;
    let labels: HashSet<usize> = if inner.contains("<div class=\"columns\">") {
        // `container_folds` reads no quote that holds columns.
        (*super::markdown_labels(&prep, &inner_events, &columns, &ctx.footnotes)).clone()
    } else if has_outer_label
        && ctx.footnotes.inline_depth == 0
        && ctx.footnotes.quote_depth <= crate::quote::MAX_QUOTE_DEPTH
    {
        container_folds(&prep.orig_src, &inner_events, prep.marker, false)
            .unwrap_or_default()
            .into_iter()
            .map(|k| inner_events[k].1.start)
            .collect()
    } else {
        HashSet::new()
    };
    let inner_line_starts = if buf.line_base.is_some() {
        super::source_line_starts(&prep.parse_src)
    } else {
        Vec::new()
    };
    let inner_buf = super::ParseBuf {
        in_table_cell: false, parse_src: &prep.parse_src, orig_src: &prep.orig_src,
        marker: prep.marker, math_tokens: Some(&prep.math_tokens),
        columns: &columns, markdown_labels: &labels,
        line_starts: &inner_line_starts,
        line_base: buf.whole_note_line(start_off).map(|l| (l - 1) as usize),
    };
    let pushed = ctx.footnotes.push_quote(layers);
    let rendered = render_block_sequence(&inner_buf, &inner_events, ctx);
    if pushed {
        ctx.footnotes.pop_cursor();
    }
    ctx.footnotes.quote_depth = prev_qdepth;
    ctx.footnotes.quote_reparse_depth = prev_rdepth;
    let inner_html = rendered?;
    if inner_html.is_empty() {
        return Ok(Some(String::new()));
    }
    let mut wrapped = String::with_capacity(inner_html.len() + layers * 27);
    for _ in 0..layers { wrapped.push_str("<blockquote>\n"); }
    wrapped.push_str(&inner_html);
    for _ in 0..layers { wrapped.push_str("</blockquote>\n"); }
    Ok(Some(wrapped))
}

pub(super) fn render_block_sequence(
    buf: &super::ParseBuf<'_>, events: &[(Event<'_>, Range<usize>)], ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let split_cols = ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH;
    run_seq_frames(buf, SeqFrame::Blocks {
        events, i: 0, out: String::new(),
        html_state: super::html_block_state(buf, events, split_cols, &ctx.footnotes.ref_defs),
        is_quote: false,
        pop_cursor: false,
    }, ctx)
}

pub(super) fn run_seq_frames<'b, 'e>(
    buf: &super::ParseBuf<'_>, initial: SeqFrame<'b, 'e>, ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let saved_qdepth = ctx.footnotes.quote_depth;
    let saved_cursor_depth = ctx.footnotes.cursor_depth();
    let res = (|| -> Result<String, ExportError> {
        let mut frames = vec![initial];
        loop {
            let (mut push, mut finish) = (None::<SeqFrame<'b, 'e>>, None::<String>);
            let split_cols = ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH;
            match frames.last_mut().unwrap() {
                SeqFrame::Blocks { events, i, out, html_state, is_quote, pop_cursor } => {
                    let events = *events;
                    while *i < events.len() {
                        let old_i = *i;
                        if let Some((cols_html, next_i)) = super::try_columns_block(buf, events, old_i, ctx)? {
                            out.push_str(&cols_html);
                            *i = next_i;
                        } else if matches!(events[old_i].0, Event::Start(Tag::BlockQuote(_))) {
                            let end = super::skip_event(events, old_i);
                            *i = end;
                            if let Some(html) = try_reparsed_quote(buf, events, old_i, end, ctx)? {
                                out.push_str(&html);
                            } else {
                                let pushed = ctx.footnotes.push_quote(1);
                                let sub = &events[old_i + 1..end - 1];
                                ctx.footnotes.quote_depth += 1;
                                push = Some(SeqFrame::Blocks {
                                    events: sub, i: 0, out: String::new(), is_quote: true, pop_cursor: pushed,
                                    html_state: super::html_block_state(buf, sub, split_cols, &ctx.footnotes.ref_defs),
                                });
                                break;
                            }
                        } else if let Event::Start(Tag::List(start)) = events[old_i].0 {
                            let end = super::skip_event(events, old_i);
                            *i = end;
                            let list_cursor = ctx.footnotes.take_list();
                            push = Some(SeqFrame::List {
                                start, events: &events[old_i + 1..end - 1],
                                i: 0, items_html: Vec::new(), has_task: false, is_tight: true,
                                list_cursor, item_ix: 0,
                            });
                            break;
                        } else {
                            let (html, end) = super::render_next_block(buf, events, old_i, html_state, ctx)?;
                            out.push_str(&html);
                            *i = end;
                        }
                    }
                    if push.is_none() {
                        if *pop_cursor {
                            ctx.footnotes.pop_cursor();
                        }
                        let mut html = std::mem::take(out);
                        std::mem::take(html_state).close_all(&mut html);
                        if *is_quote {
                            ctx.footnotes.quote_depth = ctx.footnotes.quote_depth.saturating_sub(1);
                            html = if html.is_empty() { String::new() } else { format!("<blockquote>\n{html}</blockquote>\n") };
                        }
                        finish = Some(html);
                    }
                }
                SeqFrame::List { start, events, i, items_html, has_task, is_tight, list_cursor, item_ix } => {
                    let events = *events;
                    while *i < events.len() {
                        if let Event::Start(Tag::Item) = events[*i].0 {
                            let end = super::skip_event(events, *i);
                            let inner = &events[*i + 1..end - 1];
                            *i = end;
                            let cur_ix = *item_ix;
                            *item_ix += 1;
                            let item_blocks = list_cursor
                                .as_ref()
                                .and_then(|(_, items)| items.get(cur_ix).cloned());
                            let (mut task, mut empty_para_task, mut k) = (None, false, 0);
                            if let Some((Event::TaskListMarker(checked), _)) = inner.first() {
                                task = Some(*checked); *has_task = true; k = 1;
                            } else if let Some((Event::Start(Tag::Paragraph), _)) = inner.first()
                                && let Some((Event::TaskListMarker(checked), _)) = inner.get(1)
                            {
                                task = Some(*checked); *has_task = true;
                            } else if let Some((checked, was_para, skip_to)) = empty_task_marker(inner, buf.marker) {
                                task = Some(checked); *has_task = true; empty_para_task = was_para; k = skip_to;
                            }
                            if inner[k..].iter().any(|(e, _)| matches!(e, Event::Start(Tag::Paragraph))) || empty_para_task {
                                *is_tight = false;
                            }
                            let body = &inner[k..];
                            let pushed = if let (Some((lp, _)), Some(blocks)) = (list_cursor.as_ref(), item_blocks) {
                                ctx.footnotes.push_list_item(lp, cur_ix, blocks);
                                true
                            } else {
                                false
                            };
                            if *is_tight && !body.iter().any(|(e, _)| super::is_block_start(e)) {
                                let (mut item_inner, mut dummy) = (String::new(), HtmlBlockState::default());
                                let res = flush_item_inlines(buf, body, false, &mut dummy, &mut item_inner, ctx);
                                if pushed {
                                    ctx.footnotes.pop_cursor();
                                }
                                res?;
                                items_html.push(format_list_item(item_inner, task, empty_para_task));
                            } else {
                                push = Some(SeqFrame::ListItem {
                                    body, m: 0, is_tight: *is_tight, task, empty_para_task,
                                    item_buf: String::new(), loose_run: Vec::new(), pop_cursor: pushed,
                                    html_state: super::html_block_state(buf, body, split_cols, &ctx.footnotes.ref_defs),
                                });
                                break;
                            }
                        } else {
                            *i += 1;
                        }
                    }
                    if push.is_none() {
                        finish = Some(format_list(*start, std::mem::take(items_html), *has_task));
                    }
                }
                SeqFrame::ListItem { body, m, is_tight, task, empty_para_task, item_buf, loose_run, pop_cursor, html_state } => {
                    let body = *body;
                    while *m < body.len() {
                        let old_m = *m;
                        if super::is_block_start(&body[old_m].0) {
                            if !loose_run.is_empty() {
                                flush_item_inlines(buf, loose_run, !*is_tight, html_state, item_buf, ctx)?;
                                loose_run.clear();
                            }
                            if let Some((cols_html, next_m)) = super::try_columns_block(buf, body, old_m, ctx)? {
                                item_buf.push_str(&cols_html);
                                *m = next_m;
                            } else if matches!(body[old_m].0, Event::Start(Tag::Paragraph)) && *is_tight {
                                let bend = super::skip_event(body, old_m);
                                flush_item_inlines(buf, &body[old_m + 1..bend - 1], false, html_state, item_buf, ctx)?;
                                *m = bend;
                            } else if matches!(body[old_m].0, Event::Start(Tag::BlockQuote(_))) {
                                let bend = super::skip_event(body, old_m);
                                *m = bend;
                                if let Some(html) = try_reparsed_quote(buf, body, old_m, bend, ctx)? {
                                    item_buf.push_str(&html);
                                } else {
                                    let pushed = ctx.footnotes.push_quote(1);
                                    let sub = &body[old_m + 1..bend - 1];
                                    ctx.footnotes.quote_depth += 1;
                                    push = Some(SeqFrame::Blocks {
                                        events: sub, i: 0, out: String::new(), is_quote: true, pop_cursor: pushed,
                                        html_state: super::html_block_state(buf, sub, split_cols, &ctx.footnotes.ref_defs),
                                    });
                                    break;
                                }
                            } else if let Event::Start(Tag::List(sub_start)) = body[old_m].0 {
                                let bend = super::skip_event(body, old_m);
                                *m = bend;
                                let list_cursor = ctx.footnotes.take_list();
                                push = Some(SeqFrame::List {
                                    start: sub_start, events: &body[old_m + 1..bend - 1],
                                    i: 0, items_html: Vec::new(), has_task: false, is_tight: true,
                                    list_cursor, item_ix: 0,
                                });
                                break;
                            } else {
                                let (html, bend) = super::render_next_block(buf, body, old_m, html_state, ctx)?;
                                item_buf.push_str(&html);
                                *m = bend;
                            }
                        } else {
                            let bend = super::skip_event(body, old_m);
                            loose_run.extend(body[old_m..bend].iter().cloned());
                            *m = bend;
                        }
                    }
                    if push.is_none() {
                        if !loose_run.is_empty() {
                            flush_item_inlines(buf, loose_run, !*is_tight, html_state, item_buf, ctx)?;
                            loose_run.clear();
                        }
                        if *pop_cursor {
                            ctx.footnotes.pop_cursor();
                        }
                        let mut html = std::mem::take(item_buf);
                        std::mem::take(html_state).close_all(&mut html);
                        finish = Some(format_list_item(html, *task, *empty_para_task));
                    }
                }
            }
            if let Some(frame) = push {
                frames.push(frame);
            } else if let Some(html) = finish {
                frames.pop();
                if let Some(done) = push_child_html(frames.last_mut(), html) {
                    return Ok(done);
                }
            }
        }
    })();
    ctx.footnotes.truncate_cursors(saved_cursor_depth);
    ctx.footnotes.quote_depth = saved_qdepth;
    res
}

pub(super) fn empty_task_marker(
    events: &[(Event<'_>, Range<usize>)],
    marker: Option<char>,
) -> Option<(bool, bool, usize)> {
    let parse_box = |ev: &Event<'_>| -> Option<bool> {
        let Event::Text(t) = ev else { return None };
        match super::unmask(t, marker).as_str() {
            "[ ]" => Some(false),
            "[x]" | "[X]" => Some(true),
            _ => None,
        }
    };
    let tail_only_list = |start: usize| {
        start == events.len()
            || (matches!(events.get(start), Some((Event::Start(Tag::List(_)), _)))
                && super::skip_event(events, start) == events.len())
    };
    if matches!(events.first(), Some((Event::Start(Tag::Paragraph), _))) {
        let pend = super::skip_event(events, 0);
        if pend == 3 && tail_only_list(pend) {
            return parse_box(&events[1].0).map(|checked| (checked, true, pend));
        }
        return None;
    }
    if let Some((ev, _)) = events.first()
        && tail_only_list(1)
    {
        return parse_box(ev).map(|checked| (checked, false, 1));
    }
    None
}

pub(super) fn format_list_item(mut item_inner: String, task: Option<bool>, empty_para_task: bool) -> String {
    if empty_para_task {
        item_inner = format!("<p></p>\n{item_inner}");
    }
    if let Some(checked) = task {
        let chk = if checked { " checked=\"\"" } else { "" };
        let box_html = format!("<input class=\"task-list-item-checkbox\" disabled=\"\"{chk} type=\"checkbox\"> ");
        let content = if item_inner.starts_with("<p>") {
            format!("<p>{box_html}{}", &item_inner[3..])
        } else {
            format!("{box_html}{item_inner}")
        };
        format!("<li class=\"task-list-item\">{content}</li>\n")
    } else {
        format!("<li>{item_inner}</li>\n")
    }
}

pub(super) fn format_list(start: Option<u64>, items_html: Vec<String>, has_task: bool) -> String {
    let tag = if start.is_some() { "ol" } else { "ul" };
    let mut attrs = String::new();
    if has_task {
        attrs.push_str(" class=\"contains-task-list\"");
    }
    if let Some(n) = start.filter(|&n| n != 1) {
        attrs.push_str(&format!(" start=\"{n}\""));
    }
    format!("<{tag}{attrs}>\n{}</{tag}>\n", items_html.join(""))
}

/// Whether a quote slice needs its `> ` markers stripped and reparsed:
/// either it holds a column container or an HTML tag split across lines.
pub(super) fn quote_needs_reparse(raw: &str) -> bool {
    if !raw.contains('\n') || !raw.contains('<') {
        return false;
    }
    if raw.contains("<div class=\"columns\">") {
        return true;
    }
    let bytes = raw.as_bytes();
    let mut i = 0;
    while let Some(rel) = raw[i..].find('<') {
        let lt = i + rel;
        i = lt + 1;
        let Some(&next) = bytes.get(i) else { break };
        let valid_start = next.is_ascii_alphabetic()
            || matches!(next, b'!' | b'?')
            || (next == b'/' && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic));
        if !valid_start {
            continue;
        }
        let mut quote: Option<u8> = None;
        for &b in &bytes[i..] {
            if b == b'\n' {
                return true;
            }
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' || b == b'<' {
                break;
            }
        }
    }
    false
}

/// Column offset from the start of its line to `start_off` (tab stops of 4).
pub(super) fn quote_col_indent(src: &str, start_off: usize) -> usize {
    let start = start_off.min(src.len());
    let line_start = src[..start].rfind('\n').map_or(0, |k| k + 1);
    let mut col = 0;
    for &b in &src.as_bytes()[line_start..start] {
        if b == b'\t' {
            col += 4 - (col % 4);
        } else {
            col += 1;
        }
    }
    col
}

fn strip_leading_cols(line: &str, max_cols: usize) -> std::borrow::Cow<'_, str> {
    if max_cols == 0 {
        return std::borrow::Cow::Borrowed(line);
    }
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut col = 0;
    while i < bytes.len() && col < max_cols {
        match bytes[i] {
            b' ' => {
                col += 1;
                i += 1;
            }
            b'\t' => {
                let next = col + (4 - (col % 4));
                if next > max_cols {
                    let mut s = String::with_capacity((next - max_cols) + (line.len() - i - 1));
                    for _ in 0..(next - max_cols) {
                        s.push(' ');
                    }
                    s.push_str(&line[i + 1..]);
                    return std::borrow::Cow::Owned(s);
                }
                col = next;
                i += 1;
            }
            _ => break,
        }
    }
    std::borrow::Cow::Borrowed(&line[i..])
}

fn strip_quote_layer(source: &str, col_indent: usize) -> String {
    let mut inner = String::with_capacity(source.len());
    for (idx, raw_line) in source.split('\n').enumerate() {
        if idx > 0 {
            inner.push('\n');
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let shifted = if idx > 0 {
            strip_leading_cols(line, col_indent)
        } else {
            std::borrow::Cow::Borrowed(line)
        };
        let trimmed = shifted.trim_start_matches(' ');
        let indent = shifted.len() - trimmed.len();
        if indent <= 3
            && let Some(rest) = trimmed.strip_prefix('>')
        {
            if let Some(after_sp) = rest.strip_prefix(' ') {
                inner.push_str(after_sp);
            } else if let Some(after_tab) = rest.strip_prefix('\t') {
                let expand = 4 - ((indent + 1) % 4);
                for _ in 1..expand {
                    inner.push(' ');
                }
                inner.push_str(after_tab);
            } else {
                inner.push_str(rest);
            }
        } else {
            inner.push_str(&shifted);
        }
    }
    inner
}

fn line_starts_with_quote(raw_line: &str) -> bool {
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let trimmed = line.trim_start_matches(' ');
    line.len() - trimmed.len() <= 3 && trimmed.starts_with('>')
}

/// Strips one quote layer (using `col_indent` on continuation lines) and any
/// further layers that cover every remaining line, returning the peeled text
/// and the number of layers removed.
pub(super) fn peel_quote_layers(raw: &str, col_indent: usize) -> (String, usize) {
    let mut cur = strip_quote_layer(raw, col_indent);
    let mut layers = 1usize;
    loop {
        let check = cur.strip_suffix('\n').unwrap_or(&cur);
        if check.is_empty() || !check.split('\n').all(line_starts_with_quote) {
            break;
        }
        cur = strip_quote_layer(&cur, 0);
        layers += 1;
    }
    (cur, layers)
}

/// A tag in a raw HTML block: the block's source offset, and the tag's in the trimmed block.
type TagAt = (usize, usize);

/// The HTML elements open within one container (block sequence or inline run).
#[derive(Default)]
pub(super) struct HtmlBlockState {
    /// `(tag_name, tag_at, live)`, where `live` is false once an earlier
    /// segment boundary already emitted the closing tag or the opener was suppressed.
    open: Vec<(String, TagAt, bool)>,
    counts: HashMap<String, usize>,
    never_closed: HashSet<TagAt>,
    in_heading: bool,
}

impl HtmlBlockState {
    pub(super) fn in_heading() -> Self {
        Self { in_heading: true, ..Self::default() }
    }

    /// The state to render a sequence with, once `track` has seen its blocks.
    /// A `<details>` still open then would hide the rest of the sequence when
    /// closed, so it renders open.
    pub(super) fn into_start(self) -> Self {
        let mut never_closed = self.never_closed;
        never_closed.extend(self.open.into_iter().filter(|(name, _, _)| name == "details").map(|(_, at, _)| at));
        Self { never_closed, ..Self::default() }
    }

    /// Follows the tags of a block as `render_html_block` does.
    pub(super) fn track(
        &mut self, raw: &str, block: usize, markdown_label: bool, ref_defs: &crate::refdefs::RefDefs,
    ) {
        let raw = raw.trim();
        let markdown_label = markdown_label
            && custom_summary(raw, &HtmlTokens::new(raw).collect(), 0, true, ref_defs).is_some();
        let mut closed = String::new();
        for token in HtmlTokens::whole_block(raw).collect() {
            let Some(tag) = token.tag else { continue };
            let name = tag.name.to_ascii_lowercase();
            self.step_tag(tag.closing, name, tag.self_close, (block, token.start), false, &mut closed, None, None);
            if markdown_label {
                break; // The rest of the block is its label.
            }
        }
    }

    /// Follows the tags in the text of a paragraph or heading. What the text
    /// ends of the blocks before it is closed after the whole text, so a fold
    /// ended before more of the text would hide that when closed: it renders open.
    pub(super) fn track_text(
        &mut self, events: &[(Event<'_>, Range<usize>)], marker: Option<char>, in_heading: bool,
    ) {
        let mut text = if in_heading { Self::in_heading() } else { Self::default() };
        let (mut out, mut left_out, mut ended) = (String::new(), Vec::new(), Vec::new());
        let mut link_depth = 0usize;
        let mut i = 0;
        while let Some((event, _)) = events.get(i) {
            let shown = match event {
                Event::Start(Tag::Link { .. }) => {
                    link_depth += 1;
                    false
                }
                Event::End(TagEnd::Link) => {
                    link_depth = link_depth.saturating_sub(1);
                    false
                }
                Event::InlineHtml(html) => {
                    let raw = super::unmask(html, marker);
                    if parse_export_img_tag(&raw).is_some() {
                        true
                    } else {
                        text.track_inline(
                            &raw,
                            (0, i),
                            link_depth > 0,
                            &mut out,
                            &mut left_out,
                            (!in_heading).then_some(self),
                        );
                        is_visible_void_html(&raw)
                    }
                }
                Event::Text(t) => !t.trim().is_empty(),
                Event::Start(Tag::Image { .. }) => true,
                Event::Start(_) | Event::End(_) | Event::SoftBreak | Event::HardBreak => false,
                _ => true,
            };
            if shown {
                self.never_closed.extend(ended.drain(..));
            }
            for name in left_out.drain(..) {
                if self.counts.get(&name).copied().unwrap_or_default() > 0
                    && let Some(from) = self.open.iter().rposition(|(open, _, _)| *open == name)
                {
                    ended.extend(self.open[from..].iter().filter(|(name, _, _)| name == "details").map(|(_, at, _)| *at));
                    self.close(&name, &mut out);
                }
            }
            // The alternative text of an image is not written.
            i = if matches!(event, Event::Start(Tag::Image { .. })) { super::skip_event(events, i) } else { i + 1 };
        }
    }

    pub(super) fn has_open_wrappers(&self) -> bool {
        !self.open.is_empty()
    }

    fn has_open_list(&self) -> bool {
        ["ul", "ol"].iter().any(|list| self.counts.get(*list).copied().unwrap_or_default() > 0)
    }

    fn has_live_list(&self) -> bool {
        self.open.iter().any(|(name, _, live)| *live && matches!(name.as_str(), "ul" | "ol"))
    }

    fn has_open_table(&self) -> bool {
        self.counts.get("table").copied().unwrap_or_default() > 0
    }

    pub(super) fn has_live(&self, target: &str) -> bool {
        self.open.iter().any(|(name, _, live)| *live && name == target)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_tag(
        &mut self,
        closing: bool,
        name: String,
        self_close: bool,
        at: TagAt,
        in_link: bool,
        out: &mut String,
        mut left_out: Option<&mut Vec<String>>,
        outer: Option<&mut HtmlBlockState>,
    ) -> bool {
        if !ALLOWED_HTML_TAGS.contains(&name.as_str()) {
            return !closing && name == "input";
        }
        if is_void_html_tag(&name) {
            if closing {
                return false;
            }
            if name == "col"
                && !self.has_live("table")
                && (self.has_open_table() || !outer.as_deref().is_some_and(|o| o.has_live("table")))
            {
                return false;
            }
            return true;
        }
        if closing {
            return match self.close_tracked(&name, out) {
                Some(live) => live,
                None => {
                    if is_table_part(&name)
                        && !self.has_open_table()
                        && let Some(outer) = outer
                        && outer.has_open_table()
                        && outer.counts.get(&name).copied().unwrap_or_default() > 0
                    {
                        self.close_inline_open(out);
                        return outer.close_tracked(&name, out) == Some(true);
                    }
                    if let Some(lo) = left_out.as_deref_mut() {
                        lo.push(name);
                    }
                    false
                }
            };
        }
        if name == "li" {
            if !self.has_open_list() {
                return false;
            }
            let live = self.has_live_list();
            if !self_close {
                self.open_with(name, at, live);
            }
            return live;
        }
        if is_table_part(&name) {
            if self.has_open_table() {
                let live = self.has_live("table");
                if !self_close {
                    self.open_with(name, at, live);
                }
                return live;
            }
            if let Some(outer) = outer
                && outer.has_open_table()
            {
                let live = outer.has_live("table");
                if !self_close {
                    outer.open_with(name, at, live);
                }
                return live;
            }
            return false;
        }
        if (self.in_heading && is_heading_tag(&name)) || (in_link && name == "a") {
            if !self_close {
                self.open_with(name, at, false);
            }
            return false;
        }
        if !self_close {
            self.open(name, at);
        }
        true
    }

    fn close_inline_open(&mut self, out: &mut String) {
        while let Some((inner, _, live)) = self.open.pop() {
            *self.counts.get_mut(&inner).unwrap() -= 1;
            if live {
                out.push_str(&format!("</{inner}>"));
            }
        }
    }

    fn track_inline(
        &mut self,
        raw: &str,
        at: TagAt,
        in_link: bool,
        out: &mut String,
        left_out: &mut Vec<String>,
        outer: Option<&mut HtmlBlockState>,
    ) {
        if let Some((closing, name, _, self_close)) = tag_name_and_rest(raw.trim()) {
            self.step_tag(closing, name, self_close, at, in_link, out, Some(left_out), outer);
        }
    }

    /// Updates state and appends the sanitized form of a raw HTML tag (or
    /// escaped text when `raw` is not a tag) to `out`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_tag(
        &mut self,
        raw: &str,
        at: TagAt,
        force_open: bool,
        in_link: bool,
        out: &mut String,
        note_left_out: bool,
        outer: Option<&mut HtmlBlockState>,
        ctx: &mut ExportContext<'_>,
    ) {
        let trimmed = raw.trim();
        if trimmed.starts_with("<!--") && trimmed.ends_with("-->") {
            return;
        }
        let Some((closing, name, _, self_close)) = tag_name_and_rest(trimmed) else {
            out.push_str(&escape_html(&decode_entities(raw)));
            return;
        };
        let left_out = note_left_out.then_some(&mut ctx.left_out_closers);
        if !self.step_tag(closing, name.clone(), self_close, at, in_link, out, left_out, outer) {
            return;
        }
        let sanitized = sanitize_html_tag(raw, ctx, force_open);
        if !closing && !self_close && sanitized.is_empty() && name == "a" {
            if let Some(top) = self.open.last_mut()
                && top.0 == "a"
            {
                top.2 = false;
            }
            return;
        }
        out.push_str(&sanitized);
    }

    fn open(&mut self, name: String, at: TagAt) {
        self.open_with(name, at, true);
    }

    fn open_with(&mut self, name: String, at: TagAt, live: bool) {
        *self.counts.entry(name.clone()).or_default() += 1;
        self.open.push((name, at, live));
    }

    fn close_tracked(&mut self, name: &str, out: &mut String) -> Option<bool> {
        if self.counts.get(name).copied().unwrap_or_default() == 0 {
            return None;
        }
        while let Some((inner, _, live)) = self.open.pop() {
            *self.counts.get_mut(&inner).unwrap() -= 1;
            if inner == name {
                return Some(live);
            }
            if live {
                out.push_str(&format!("</{inner}>"));
            }
        }
        None
    }

    pub(super) fn close(&mut self, name: &str, out: &mut String) -> bool {
        self.close_tracked(name, out) == Some(true)
    }

    /// Closes elements still open in the emitted HTML at the end of a segment
    /// while keeping them on the logical stack so later segments pair with them.
    pub(super) fn close_segment(&mut self, out: &mut String) {
        for (name, _, live) in self.open.iter_mut().rev() {
            if *live {
                out.push_str(&format!("</{name}>\n"));
                *live = false;
            }
        }
    }

    pub(super) fn close_all(self, out: &mut String) {
        for (name, _, live) in self.open.into_iter().rev() {
            if live {
                out.push_str(&format!("</{name}>\n"));
            }
        }
    }
}

fn is_visible_void_html(raw: &str) -> bool {
    let Some((closing, tag, rest, _)) = tag_name_and_rest(raw.trim()) else {
        return false;
    };
    !closing && (tag == "hr" || (tag == "input" && sanitize_checkbox_input(rest).is_some()))
}

pub(crate) fn parse_aligned_img_block(s: &str) -> Option<(&'static str, &str)> {
    let lower = s.to_ascii_lowercase();
    let tag = if lower.starts_with("<p ") || lower.starts_with("<p\t") {
        "p"
    } else if lower.starts_with("<div ") || lower.starts_with("<div\t") {
        "div"
    } else {
        return None;
    };
    let gt = s.find('>')?;
    let close_tag = format!("</{tag}>");
    if !lower.ends_with(&close_tag) {
        return None;
    }
    let close_start = s.len().checked_sub(close_tag.len())?;
    if gt >= close_start {
        return None;
    }
    let open_attrs = s[tag.len() + 1..gt].trim();
    let after_align = open_attrs
        .get(..5)
        .filter(|h| h.eq_ignore_ascii_case("align"))
        .map(|_| open_attrs[5..].trim_start())?;
    let after_eq = after_align.strip_prefix('=')?.trim_start();
    let val = if let Some(rest) = after_eq.strip_prefix('"') {
        let q_end = rest.find('"')?;
        if !rest[q_end + 1..].trim().is_empty() {
            return None;
        }
        &rest[..q_end]
    } else if let Some(rest) = after_eq.strip_prefix('\'') {
        let q_end = rest.find('\'')?;
        if !rest[q_end + 1..].trim().is_empty() {
            return None;
        }
        &rest[..q_end]
    } else if after_eq.chars().any(char::is_whitespace) {
        return None;
    } else {
        after_eq
    };
    let align = if val.eq_ignore_ascii_case("left") {
        "left"
    } else if val.eq_ignore_ascii_case("right") {
        "right"
    } else if val.eq_ignore_ascii_case("center") {
        "center"
    } else {
        return None;
    };
    let inner = s[gt + 1..close_start].trim();
    Some((align, inner))
}

fn parse_img_list(s: &str) -> Vec<(ImageSpec, Option<String>)> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        if !rest.starts_with('<') {
            return Vec::new();
        }
        let Some(gt) = rest.find('>') else {
            return Vec::new();
        };
        let tag = &rest[..=gt];
        let Some(spec) = parse_export_img_tag(tag) else {
            return Vec::new();
        };
        out.push(spec);
        rest = rest[gt + 1..].trim_start();
    }
    out
}

fn icon_svg(icon: PropIcon) -> &'static str {
    match icon {
        PropIcon::Text => r#"<path d="M5 7V5h14v2M12 5v14m-3 0h6"/>"#,
        PropIcon::Calendar => {
            r#"<rect x="3.5" y="5" width="17" height="15" rx="2"/><path d="M3.5 10h17M8 3v4m8-4v4"/>"#
        }
        PropIcon::Clock => r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7.5V12l3 2"/>"#,
        PropIcon::Tag => {
            r#"<path d="M3.5 12.5V4.5a1 1 0 0 1 1-1h8l8 8-9 9-8-8Z"/><circle cx="8.5" cy="8.5" r="1.3"/>"#
        }
        PropIcon::Notebook => {
            r#"<path d="M6 3.5h12a1 1 0 0 1 1 1v15a1 1 0 0 1-1 1H6Z"/><path d="M9 3.5v17M4 8h4m-4 4h4m-4 4h4"/>"#
        }
        PropIcon::Folder => {
            r#"<path d="M3 8V5.5A1.5 1.5 0 0 1 4.5 4H9l2 3h8.5A1.5 1.5 0 0 1 21 8.5v10a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5V8Z"/><path d="M3 10h18"/>"#
        }
        PropIcon::ListBullet => r#"<path d="M9 6h12M9 12h12M9 18h12M3 6h1M3 12h1M3 18h1"/>"#,
        PropIcon::Link => {
            r#"<path d="m10 14 4-4m-6 2-2 2a4 4 0 0 0 6 6l3-3m1-5 2-2a4 4 0 0 0-6-6L9 7"/>"#
        }
        PropIcon::Check => r#"<path d="m5 12 4 4L19 6"/>"#,
    }
}

fn prop_icon_html(icon: PropIcon) -> String {
    format!(
        r#"<svg class="ui-icon" xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">{}</svg>"#,
        icon_svg(icon)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FmTitleMode {
    ShowAsTitle,
    KeepAsRow,
    Omit,
}

/// `open`: the card and its technical rows start open (PDF and expanded
/// export); interactive HTML starts them folded.
pub(crate) fn render_properties_card(yaml: &str, has_leading_h1: bool, open: bool) -> String {
    render_properties_card_with_title_mode(
        yaml,
        if has_leading_h1 { FmTitleMode::KeepAsRow } else { FmTitleMode::ShowAsTitle },
        open,
    )
}

pub(crate) fn render_properties_card_with_title_mode(yaml: &str, mode: FmTitleMode, open: bool) -> String {
    let above = card_layout(yaml, true);
    let page = match &above.title {
        Some(title) if mode == FmTitleMode::ShowAsTitle => format!(
            r#"<div class="fm-title" role="heading" aria-level="1">{}</div>"#,
            escape_html(&title.text)
        ),
        _ => String::new(),
    };
    // A title alone makes no card.
    if above.rows().next().is_none() {
        return if page.is_empty() {
            "<div class=\"fm-none\" hidden=\"\"></div>\n".to_string()
        } else {
            format!("{page}\n")
        };
    }
    let card = if mode == FmTitleMode::KeepAsRow { card_layout(yaml, false) } else { above };

    let mut line = String::new();
    if let Some(w) = card.when() {
        let s = if w.kind == PropKind::Date {
            format_date(&w.text, true)
        } else {
            w.text.clone()
        };
        line.push_str(&format!(r#"<span class="fm-when">{}</span>"#, escape_html(&s)));
    }
    line.push_str(&format!(
        r#"<span class="fm-count">{}</span>"#,
        t_plural(card.rows().count(), "{} 项属性", "{} property", "{} properties")
    ));

    let render_row = |f: &crate::properties::PropertyField| -> String {
        let (label, icon) = match known_property(&f.key) {
            Some((lbl, ic)) => (lbl, ic),
            None => (f.key.as_str(), kind_icon(f.kind)),
        };
        let empty = format!(r#"<span class="fm-empty">{}</span>"#, t("空"));
        let val_html = match f.kind {
            PropKind::List => {
                if f.items.is_empty() {
                    empty
                } else {
                    f.items
                        .iter()
                        .map(|x| format!(r#"<span class="fm-pill">{}</span>"#, escape_html(x)))
                        .collect()
                }
            }
            PropKind::Bool => {
                let on = f.text.eq_ignore_ascii_case("true");
                let label_yn = if on { t("是") } else { t("否") };
                let cls = if on { "fm-check fm-check-on" } else { "fm-check" };
                format!(r#"<span class="{cls}" role="img" aria-label="{label_yn}"></span>"#)
            }
            PropKind::Date => escape_html(&format_date(&f.text, false)),
            PropKind::Url => {
                let u = escape_html(&f.text);
                format!(r#"<a href="{u}">{u}</a>"#)
            }
            _ => {
                if f.text.is_empty() {
                    empty
                } else if f.key.eq_ignore_ascii_case("notebook")
                    || f.key.eq_ignore_ascii_case("section")
                {
                    format!(r#"<span class="fm-pill">{}</span>"#, escape_html(&f.text))
                } else {
                    escape_html(&f.text)
                }
            }
        };
        format!(
            r#"<div class="fm-row"><span class="fm-key" title="{}">{}<span>{}</span></span><span class="fm-value">{}</span></div>"#,
            escape_html(&f.key),
            prop_icon_html(icon),
            escape_html(label),
            val_html
        )
    };

    let open_attr = if open { r#" open="""# } else { "" };
    let mut rows: String = card.shown.iter().map(render_row).collect();
    if !card.technical.is_empty() {
        let tool_rows: String = card.technical.iter().map(render_row).collect();
        rows.push_str(&format!(
            r#"<details class="fm-more"{open_attr}><summary>{}</summary>{}</details>"#,
            tf!("另 {} 项", card.technical.len()),
            tool_rows
        ));
    }
    format!(
        "{page}<details class=\"front-matter\"{open_attr}><summary>{line}</summary><div class=\"fm-rows\">{rows}</div></details>\n"
    )
}

/// The spans of `note`'s section headings (`outline::section_headings`, read
/// from the whole note as the editor reads it) moved into `body`, the part of
/// `note` after its front matter, with CRLF and lone CR read as LF. Empty when
/// no section is folded for this export or when the spans do not move over
/// exactly (no heading folds are applied then).
pub(crate) fn body_section_spans_from_doc(
    opts: &ExportOptions,
    doc: &crate::Document,
    note: &str,
    body: &str,
) -> Vec<Range<usize>> {
    if !opts.interactive_folds() || opts.folded_headings.is_empty() {
        return Vec::new();
    }
    let Some(fm_raw) = note.len().checked_sub(body.len()).filter(|&fm| note.get(fm..) == Some(body)) else {
        return Vec::new();
    };
    let Some(spans) = crate::outline::section_heading_spans_from_doc(doc, note) else {
        return Vec::new();
    };
    if !spans.iter().all(|r| r.start >= fm_raw) {
        return Vec::new();
    }
    if !note.contains('\r') {
        return spans.into_iter().map(|r| r.start - fm_raw..r.end - fm_raw).collect();
    }
    let mut to_norm = Vec::with_capacity(note.len() + 1);
    let bytes = note.as_bytes();
    let mut n_pos = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        to_norm.push(n_pos);
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            to_norm.push(n_pos);
            i += 2;
        } else {
            i += 1;
        }
        n_pos += 1;
    }
    to_norm.push(n_pos);
    let fm_norm = to_norm[fm_raw];
    spans
        .into_iter()
        .filter_map(|r| {
            let s = *to_norm.get(r.start)?;
            let e = *to_norm.get(r.end)?;
            (s >= fm_norm).then_some(s - fm_norm..e - fm_norm)
        })
        .collect()
}

pub(crate) enum FragmentResolution {
    Exact(String),
    Ambiguous,
    Unresolved,
}

pub(crate) fn is_footnote_anchor_in_counts(ref_counts: &[usize], anchor: &str) -> bool {
    if let Some(rest) = anchor.strip_prefix("fnref") {
        let (n_s, occ) = match rest.split_once(':') {
            Some((n, k)) => match k.parse::<usize>() {
                Ok(k) => (n, k),
                Err(_) => return false,
            },
            None => (rest, 0),
        };
        let Ok(n) = n_s.parse::<usize>() else { return false };
        return n >= 1 && ref_counts.get(n - 1).is_some_and(|&cnt| occ < cnt);
    }
    if let Some(rest) = anchor.strip_prefix("fn") {
        let Ok(n) = rest.parse::<usize>() else { return false };
        return n >= 1 && n <= ref_counts.len();
    }
    false
}

pub(crate) fn resolve_exported_fragment(
    authored_ids: &HashSet<String>,
    is_footnote: impl Fn(&str) -> bool,
    table: &crate::slug::HeadingTable,
    anchor: &str,
) -> FragmentResolution {
    if authored_ids.contains(anchor) || is_footnote(anchor) {
        return FragmentResolution::Exact(anchor.to_string());
    }
    if let Some(h) = table.resolve(anchor) {
        return FragmentResolution::Exact(h.id.clone());
    }
    if table.is_ambiguous_legacy(anchor) {
        return FragmentResolution::Ambiguous;
    }
    FragmentResolution::Unresolved
}

pub(super) fn render_columns(
    cols: &[(crate::columns::Column, Option<usize>)],
    col_blocks: Option<(crate::edit::TextPath, Vec<Vec<crate::model::Block>>)>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let mut out = String::from("<div class=\"columns\">\n");
    for (c, (col, col_line_base)) in cols.iter().enumerate() {
        if let Some(w) = col.width {
            out.push_str(&format!("<div class=\"column\" style=\"--share: {w}\">\n"));
        } else {
            out.push_str("<div class=\"column\">\n");
        }
        let pushed = if let Some((base, vecs)) = col_blocks.as_ref()
            && let Some(blocks) = vecs.get(c)
        {
            ctx.footnotes.push_column(base, c, blocks.clone());
            true
        } else {
            false
        };
        let prev_quote = ctx.footnotes.quote_depth;
        if prev_quote <= crate::quote::MAX_QUOTE_DEPTH {
            ctx.footnotes.quote_depth = 0;
        }
        ctx.footnotes.column_depth += 1;
        let body = render_nested_markdown(&col.body, *col_line_base, ctx);
        ctx.footnotes.column_depth -= 1;
        ctx.footnotes.quote_depth = prev_quote;
        if pushed {
            ctx.footnotes.pop_cursor();
        }
        out.push_str(&body?);
        out.push_str("</div>\n");
    }
    out.push_str("</div>\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::{ExportOptions, NoopHighlighter, PlainFormulaRenderer, export_html_document};

    fn article_of(md: &str) -> String {
        let opts = ExportOptions { name: "sample.md".to_string(), ..Default::default() };
        let html = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        html[html.find("<article>").unwrap()..html.find("</article>").unwrap()].to_string()
    }

    /// A fold the note reader reads with a Markdown summary: the summary
    /// line is a block of its own, paired with a `</details>` block.
    fn markdown_fold(label: &str) -> String {
        format!("<details>\n<summary>{label}</summary>\n\nBody\n\n</details>\n")
    }

    /// A fold written as one raw HTML block, whose summary the reader shows as HTML.
    fn raw_html_fold(label: &str) -> String {
        format!("<details>\n<summary>{label}</summary>\n<p>Body</p>\n</details>")
    }

    fn summary_of(label: &str) -> String {
        let art = article_of(&markdown_fold(label));
        let summary = art
            .strip_prefix("<article><details data-export-fold=\"\">\n<summary>")
            .and_then(|rest| rest.strip_suffix("</summary>\n<p>Body</p>\n</details>\n"));
        summary.unwrap_or_else(|| panic!("not a custom fold: {art}")).to_string()
    }

    /// Checks how many folds are custom ones and how many stay plain HTML.
    fn assert_folds(md: &str, custom: usize, plain: usize) -> String {
        let article = article_of(md);
        let found = article.matches("<details data-export-fold=\"\"").count();
        assert_eq!((found, article.matches("<details").count() - found), (custom, plain), "{md}\n{article}");
        article
    }

    fn assert_plain(md: &str) {
        assert_folds(md, 0, 1);
    }

    #[test]
    fn literal_lt_in_markdown_summary_keeps_custom_fold() {
        assert_eq!(summary_of("x < y"), "x &lt; y");
        assert_eq!(summary_of("1 <= 2 and `<b>` < 3"), "1 &lt;= 2 and <code>&lt;b&gt;</code> &lt; 3");
    }

    #[test]
    fn tag_in_markdown_summary_code_span_keeps_custom_fold() {
        assert_eq!(summary_of("Use `<b>` for bold"), "Use <code>&lt;b&gt;</code> for bold");
        assert_eq!(summary_of("Type `<b>this</b>`"), "Type <code>&lt;b&gt;this&lt;/b&gt;</code>");
        assert_eq!(summary_of("Close with `</p>`"), "Close with <code>&lt;/p&gt;</code>");
    }

    #[test]
    fn angle_link_destination_in_markdown_summary_keeps_custom_fold() {
        let inline = |md: &str| {
            let body = article_of(md);
            body.strip_prefix("<article><p>").and_then(|rest| rest.strip_suffix("</p>\n")).unwrap().to_string()
        };
        let link = inline("[Guide](<team notes.md>)");
        assert!(link.starts_with("<a href=\"team notes.md\""), "{link}");
        assert_eq!(summary_of("[Guide](<team notes.md>)"), link);
        assert_eq!(summary_of("[Guide](<span>)"), inline("[Guide](<span>)"));
        assert_eq!(summary_of("[Guide](<team notes.md> \"<b>\")"), inline("[Guide](<team notes.md> \"<b>\")"));
    }

    #[test]
    fn raw_html_summary_keeps_the_strict_test() {
        // The reader shows these labels as HTML: backticks stay literal and tags apply.
        for label in ["Type `<b>this</b>`", "x < y", "Use `<b>` for bold", "[Guide](<team notes.md>)"] {
            assert_plain(&format!("<details open>\n<summary>{label}</summary>\n<p>Body</p>\n</details>"));
            assert_plain(&raw_html_fold(label));
        }
        // A blank line between `<details>` and `<summary>` also leaves the summary HTML.
        assert_plain("<details>\n\n<summary>Type `<b>this</b>`</summary>\n\nBody\n\n</details>\n");
        // Without a `</details>` block of its own, the reader does not pair the fold.
        assert_plain("<details>\n<summary>Type `<b>this</b>`</summary>\n\nBody\n\n<p>End</p>\n</details>\n");
    }

    #[test]
    fn ambiguous_markdown_summary_stays_plain() {
        for label in [
            // A tag that starts inside a code span and ends after it.
            "`<span title='` here '>x",
            // A tag opener in plain label text.
            "x <u>y</u>",
            // A code span holding the closer of the label's heading wrapper.
            "<h2>Show `</h2>`</h2>",
        ] {
            assert_plain(&markdown_fold(label));
        }
        // A comment next to the fold does not matter.
        let md = markdown_fold("x < y");
        assert_eq!(article_of(&format!("{md}\n<!-- note -->\n")), article_of(&md));
    }

    #[test]
    fn only_the_summary_the_reader_reads_whole_gets_the_markdown_test() {
        // The reader reads one fold whose label runs to the last `</summary>`;
        // export sees two folds, so neither summary is the reader's label.
        let article = assert_folds("<details>\n<summary>Outer</summary><details><summary>Use `<b>`</summary>\n\nBody\n\n</details>\n\n</details>\n", 1, 1);
        assert!(article.contains("<details data-export-fold=\"\">\n<summary>Outer</summary>"), "{article}");
    }

    #[test]
    fn escaped_backtick_in_markdown_summary_keeps_custom_fold() {
        assert_eq!(summary_of(r"a \` b"), "a ` b");
        assert_eq!(summary_of(r"Use \`foo\` here"), "Use `foo` here");
        assert_eq!(summary_of(r"a \` b < c"), "a ` b &lt; c");
        // An escaped backslash before a lone backtick is still an unescaped backtick.
        assert_plain(&markdown_fold(r"a \\` b"));
        assert_plain(&markdown_fold(r"a \` <script>"));
        assert_plain(&raw_html_fold(r"a \` b"));
    }

    #[test]
    fn only_matching_container_folds_get_the_markdown_test() {
        let label = "[Guide](<team notes.md>)";
        // The reader reads the column container as one block, so the inner
        // close does not end the outer fold and its opener stays raw HTML.
        let article = assert_folds(&format!("<details open>\n<summary>{label}</summary>\n\n<div class=\"columns\">\n<div class=\"column\">\n\n<details><summary>Inner</summary>\n<p>Body</p>\n\n</details>\n\n</div>\n</div>\n\n</details>\n<p>After</p>\n"), 1, 1);
        assert!(article.contains("<details data-export-fold=\"\"><summary>Inner</summary>"), "{article}");
        // The reader's quote reparse keeps the tab before `>`, so it does not see the opener.
        assert_plain(&format!("-   > <details open>\n\t> <summary>{label}</summary>\n    >\n    > Body\n    >\n    > </details>\n"));
        // Quote, list and column folds that the reader parses as Block::Details now keep custom folds.
        let expected_link = "<details data-export-fold=\"\">\n<summary><a href=\"team notes.md\" rel=\"noreferrer\">Guide</a></summary>\n<p>Body</p>\n</details>\n";
        assert_eq!(
            article_of(&format!("> <details>\n> <summary>{label}</summary>\n>\n> Body\n>\n> </details>\n")),
            format!("<article><blockquote>\n{expected_link}</blockquote>\n"),
        );
        assert_eq!(
            article_of(&format!("- item\n\n  {}", markdown_fold(label).replace('\n', "\n  "))),
            format!("<article><ul>\n<li><p>item</p>\n{expected_link}</li>\n</ul>\n"),
        );
        let columns = "<div class=\"columns\">\n<div class=\"column\">\n\n";
        assert_eq!(
            article_of(&format!("{columns}{}\n</div>\n</div>\n", markdown_fold(label))),
            format!("<article><div class=\"columns\">\n<div class=\"column\">\n{expected_link}</div>\n</div>\n"),
        );
        // A fold after a column container is still read whole.
        let after = article_of(&format!("{columns}Left\n\n</div>\n</div>\n\n{}", markdown_fold(label)));
        assert!(after.contains("<summary><a href=\"team notes.md\""), "{after}");
    }

    #[test]
    fn container_markdown_folds_keep_custom_fold() {
        let cases = [
            ("x < y", "x &lt; y"),
            ("Use `<b>`", "Use <code>&lt;b&gt;</code>"),
            ("[Guide](<team notes.md>)", "<a href=\"team notes.md\" rel=\"noreferrer\">Guide</a>"),
            (r"a \` b", "a ` b"),
        ];
        for (label, expected_label) in cases {
            let fold_html = format!("<details data-export-fold=\"\">\n<summary>{expected_label}</summary>\n<p>Body</p>\n</details>\n");
            let list_md = format!("- <details>\n  <summary>{label}</summary>\n\n  Body\n\n  </details>\n");
            assert_eq!(
                article_of(&list_md),
                format!("<article><ul>\n<li>{fold_html}</li>\n</ul>\n"),
                "list: {label}",
            );
            let quote_md = format!("> <details>\n> <summary>{label}</summary>\n>\n> Body\n>\n> </details>\n");
            assert_eq!(
                article_of(&quote_md),
                format!("<article><blockquote>\n{fold_html}</blockquote>\n"),
                "quote: {label}",
            );
            let col_md = format!("<div class=\"columns\">\n<div class=\"column\">\n\n<details>\n<summary>{label}</summary>\n\nBody\n\n</details>\n\n</div>\n</div>\n");
            assert_eq!(
                article_of(&col_md),
                format!("<article><div class=\"columns\">\n<div class=\"column\">\n{fold_html}</div>\n</div>\n"),
                "column: {label}",
            );
            let fn_md = format!("Note[^1].\n\n[^1]:\n    <details>\n    <summary>{label}</summary>\n\n    Body\n\n    </details>\n");
            assert_eq!(
                article_of(&fn_md),
                format!(
                    "<article><p>Note<sup class=\"footnote-ref\"><a href=\"#fn1\" id=\"fnref1\">[1]</a></sup>.</p>\n\
                     <hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n\
                     <li id=\"fn1\" class=\"footnote-item\">{fold_html}<a href=\"#fnref1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></li>\n\
                     </ol>\n</section>\n",
                ),
                "footnote: {label}",
            );
        }
    }

    #[test]
    fn container_fold_edge_cases_match_reader() {
        // Same-line footnote def opener and multiline display math before a quoted fold.
        let same_line_fn = "Note[^1].\n\n[^1]: <details>\n    <summary>x < y</summary>\n\n    Body\n\n    </details>\n";
        let fn_art = article_of(same_line_fn);
        assert!(fn_art.contains("<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n"), "{fn_art}");

        let math_before_quote = "\\[\na + b\n\\]\n\n> <details>\n> <summary>Use `<b>`</summary>\n>\n> Body\n>\n> </details>\n";
        let mq_art = article_of(math_before_quote);
        assert!(mq_art.contains("<blockquote>\n<details data-export-fold=\"\">\n<summary>Use <code>&lt;b&gt;</code></summary>\n<p>Body</p>\n</details>\n</blockquote>\n"), "{mq_art}");

        // Nested folds inside a quote both keep custom folds.
        let nested_quote = "> <details>\n> <summary>x < y</summary>\n>\n> <details>\n> <summary>`<b>`</summary>\n>\n> Body\n>\n> </details>\n>\n> </details>\n";
        let nq_art = article_of(nested_quote);
        assert!(nq_art.contains("<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<details data-export-fold=\"\">\n<summary><code>&lt;b&gt;</code></summary>\n<p>Body</p>\n</details>\n</details>\n"), "{nq_art}");

        // Unpaired outer opener followed by an identical paired inner fold: both keep the strict test.
        assert_folds("> <details>\n> <summary>x < y</summary>\n>\n> Body 1\n>\n> <details>\n> <summary>x < y</summary>\n>\n> Body 2\n>\n> </details>\n>\n> <p>End</p>\n> </details>\n", 0, 2);
        // Raw HTML folds inside containers keep the strict test.
        assert_plain("- <details>\n  <summary>x < y</summary>\n  <p>Body</p>\n  </details>\n");
        assert_plain("> <details>\n> <summary>Use `<b>`</summary>\n> <p>Body</p>\n> </details>\n");
        assert_plain("Note[^1].\n\n[^1]:\n    <details>\n    <summary>[Guide](<team notes.md>)</summary>\n    <p>Body</p>\n    </details>\n");
        // Quotes past MAX_QUOTE_DEPTH stay RawKind::Quote in the reader, so their folds keep the strict test.
        let deep = "> ".repeat(9);
        assert_plain(&format!("{deep}<details>\n{deep}<summary>x < y</summary>\n{deep}\n{deep}Body\n{deep}\n{deep}</details>\n"));
    }

    #[test]
    fn container_labels_still_escape_code_and_strip_unsafe_links_and_attributes() {
        let md = concat!(
            "> <details onclick=\"bad()\">\n",
            "> <summary onmouseover=\"bad()\">`<img>` [Guide](<javascript:bad>)</summary>\n",
            ">\n> Body\n>\n> </details>\n",
        );
        assert_eq!(article_of(md), concat!(
            "<article><blockquote>\n<details data-export-fold=\"\">\n",
            "<summary><code>&lt;img&gt;</code> <a>Guide</a></summary>\n",
            "<p>Body</p>\n</details>\n</blockquote>\n",
        ));
    }

    #[test]
    fn raw_inner_opener_cannot_move_the_outer_close_past_after() {
        let md = concat!(
            "> <details>\n> <summary>x < y</summary>\n>\n",
            "> <details>\n> <summary>Inner</summary>\n> <p>Body</p>\n>\n",
            "> </details>\n>\n> After\n>\n> <p>End</p>\n> </details>\n",
        );
        let article = assert_folds(md, 1, 1);
        assert!(article.contains("<p>Body</p>\n</details>\n<p>After</p>\n<p>End</p>\n</details>"), "{article}");

        // Net depth alone cannot detect a raw close followed by a replacement opener.
        assert_folds(concat!(
            "> <details>\n> <summary>x < y</summary>\n>\n",
            "> <p>Body</p>\n> </details>\n> <details>\n> <summary>Inner</summary>\n>\n",
            "> After\n>\n> </details>\n",
        ), 1, 1);

        // A self-contained raw fold doesn't shift either boundary.
        let balanced = md.replace("Body</p>\n>\n", "Body</p>\n").replace("> <p>End</p>\n", "");
        let article = article_of(&balanced);
        assert!(article.contains("<summary>x &lt; y</summary>"), "{article}");
        assert_eq!(article.matches("data-export-fold").count(), 2, "{article}");
    }

    #[test]
    fn mixed_fold_in_a_document_or_column_keeps_the_strict_test() {
        // The raw inner opener takes the close that the reader gives to the outer fold.
        let mixed = concat!(
            "<details>\n<summary>x < y</summary>\n\n<details>\n<summary>Inner</summary>\n<p>Body</p>\n\n",
            "</details>\n\nAfter\n\n<p>End</p>\n</details>\n",
        );
        let column = |body: &str| format!("<div class=\"columns\">\n<div class=\"column\">\n\n{body}\n</div>\n</div>\n");
        assert_folds(mixed, 1, 1);
        assert_folds(&column(mixed), 1, 1);
        // A raw fold closed in its own block moves neither end.
        let whole = mixed.replace("Body</p>\n\n", "Body</p>\n").replace("<p>End</p>\n", "");
        for md in [whole.clone(), column(&whole)] {
            let article = article_of(&md);
            assert_eq!(article.matches("data-export-fold").count(), 2, "{article}");
            assert!(article.contains("</details>\n<p>After</p>\n</details>"), "{article}");
        }
    }

    #[test]
    fn long_and_nested_columns_keep_custom_folds() {
        let column = |body: &str| format!("<div class=\"columns\">\n<div class=\"column\">\n\n{body}\n</div>\n</div>\n");
        let body = format!("{}\n{}", "- item\n".repeat(400), markdown_fold("x < y"));
        for md in [column(&body), column(&column(&markdown_fold("x < y")))] {
            let article = article_of(&md);
            assert!(article.contains("<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n"), "{article}");
        }
        let limit = (0..16).fold(markdown_fold("x < y"), |body, _| column(&body));
        assert_folds(&limit, 1, 0);
        assert!(!article_of(&column(&limit)).contains("data-export-fold"));

        // Nested columns stop recursing at columns::MAX_COL_DEPTH (matching the reader).
        let wcol = |body: &str| {
            format!("<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n{body}\n</div>\n</div>\n")
        };
        let over = (0..crate::columns::MAX_COL_DEPTH + 1).fold("Leaf\n".to_string(), |body, _| wcol(&body));
        let art = article_of(&over);
        assert_eq!(art.matches("style=\"--share: 50\"").count(), crate::columns::MAX_COL_DEPTH, "{art}");

        let deep = (0..200).fold("Leaf\n".to_string(), |body, _| wcol(&body));
        let deep_art = article_of(&deep);
        assert_eq!(deep_art.matches("style=\"--share: 50\"").count(), crate::columns::MAX_COL_DEPTH);
    }

    #[test]
    fn identical_labels_do_not_share_a_pair_across_items() {
        let paired = "- <details>\n  <summary>x < y</summary>\n\n  Body\n\n  </details>\n";
        let raw = "- <details>\n  <summary>x < y</summary>\n\n  Body\n\n  <p>End</p>\n  </details>\n";
        for (md, start) in [(format!("{paired}\n{raw}"), 0), (format!("{raw}\n{paired}"), raw.len() + 1)] {
            let events: Vec<_> = super::Parser::new_ext(&md, super::read_options()).into_offset_iter().collect();
            let columns = crate::columns::Containers::new(&md);
            let folds = super::markdown_summary_folds(&md, &events, None, &columns);
            assert_eq!(folds.len(), 1);
            assert_eq!(events[folds[0]].1.start, start + 2);
            assert_folds(&md, 1, 1);
        }
    }

    #[test]
    fn footnote_body_start_is_the_readers_even_after_a_nonbreaking_space() {
        let md = "Note[^1].\n\n[^1]:\u{a0}\n\n    <details>\n    <summary>x < y</summary>\n\n    Body\n\n    </details>\n";
        let article = article_of(md);
        assert!(article.contains("<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n"), "{article}");
    }

    /// How many labels the reader reads as Markdown, the events the search
    /// visits, and the bytes it parses again.
    fn label_search(md: &str) -> (usize, usize, usize) {
        use super::super::{ColumnEvents, FootnoteState, markdown_labels, prepare_export_source};
        let prep = prepare_export_source(md);
        let events = prep.events();
        let columns = ColumnEvents::new(&prep.parse_src, &prep.orig_src, &events);
        super::FOLD_EVENT_VISITS.set(0);
        super::FOLD_READER_BYTES.set(0);
        let labels = markdown_labels(&prep, &events, &columns, &FootnoteState::default());
        (labels.len(), super::FOLD_EVENT_VISITS.get(), super::FOLD_READER_BYTES.get())
    }

    #[test]
    fn deeply_paired_folds_do_not_build_a_recursive_tree() {
        let md = format!("{}Body\n\n{}", "<details>\n<summary>Label</summary>\n\n".repeat(2048), "</details>\n\n".repeat(2048));
        let (labels, visits, bytes) = label_search(&md);
        assert_eq!((labels, bytes), (2048, 0));
        assert!(visits >= 4096);
        let quoted = format!("> {}", md.replace('\n', "\n> "));
        let (labels, _, bytes) = label_search(&quoted);
        assert_eq!((labels, bytes), (0, 0));
        // The fold limit must hold independently of the display/inline budget.
        let quoted = format!("> {}> Body\n>\n{}", "> <details>\n> <summary>Label</summary>\n>\n".repeat(33),
            "> </details>\n>\n".repeat(33));
        assert_eq!(label_search(&quoted).2, 0);
        let footnote = format!("Note[^1]\n\n[^1]: {}body\n\n    <details>\n    <summary>x < y</summary>\n\n    </details>\n", "- ".repeat(40));
        assert_eq!(label_search(&footnote).2, 0);
    }

    #[test]
    fn display_math_before_a_fold_is_never_split_by_the_reader() {
        let fold = "> <details>\n> <summary>x < y</summary>\n>\n> Body\n>\n> </details>\n";
        let measure = |n| {
            let (labels, visits, bytes) = label_search(&format!("{}{fold}", "$$x$$\n\n".repeat(n)));
            assert!(labels == 1 && visits >= n);
            assert!(bytes > 0 && bytes <= fold.len());
            visits
        };
        let small = measure(1024);
        assert!(measure(4096) <= 4 * small);
        // Even inside one quote, never pass an unbounded display table to split.
        let (labels, _, bytes) = label_search(&format!("{}{fold}", "> $$x$$\n>\n".repeat(1024)));
        assert_eq!((labels, bytes), (0, 0));
    }

    #[test]
    fn reader_summary_label_matches_the_reader_in_linear_time() {
        let text = "<details>\n<summary>a</summary> b </Summary>\n";
        assert_eq!(super::reader_summary_label(text).map(|r| &text[r]), Some("a</summary> b "));
        for text in [
            "<details>\n<summary>Plan</summary>\n",
            "<details open>\r\n<summary class=\"x\">Plan</SUMMARY> \t\r\n",
            "<DETAILS>  <summary>a</summary> b </Summary>",
            "<details>\n<summary>a</summary> b",
            "<details>\n<summary>a\nb</summary>",
            "<details>\n\n<summary>a</summary>",
            "<details>\n<summary></summary>",
            "<details>\n<summary>",
            "<details><summary>",
        ] {
            let expected = crate::details::match_open(text).map(|(head, label, _)| head.len()..head.len() + label.len());
            assert_eq!(super::reader_summary_label(text), expected, "{text:?}");
        }
        let measure = |n: usize, tail: &str| {
            let text = format!("<details>\n<summary>{}{tail}", "</summary>".repeat(n));
            crate::details::take_match_open_bytes();
            let got = super::reader_summary_label(&text);
            (got, crate::details::take_match_open_bytes(), text.len())
        };
        for (tail, ok) in [("x\n", false), (" \r\n", true)] {
            let (got_s, small, _) = measure(10_000, tail);
            let (got_l, large, len_l) = measure(40_000, tail);
            assert_eq!(got_s.is_some(), ok, "{tail:?}");
            assert_eq!(got_l.is_some(), ok, "{tail:?}");
            assert!(small > 0, "{tail:?}");
            assert!(large <= 5 * small, "{tail:?}: {large} vs {small}");
            assert!(large <= 4 * len_l, "{tail:?}: {large} bytes for {len_l}-byte input");
        }
    }

    #[test]
    fn label_search_is_linear_in_document_size() {
        use super::super::read_options;
        // Math over raw HTML stays math, and holds no label.
        let md = format!("\\[\n{}\\]\n", "<!-- x -->\n".repeat(100_000));
        assert_eq!(label_search(&md).0, 0);
        // The fold scan itself, over as many top-level HTML blocks, and over
        // as many column containers.
        let measure_visits = |src: &str| {
            let events: Vec<_> = pulldown_cmark::Parser::new_ext(src, read_options()).into_offset_iter().collect();
            let containers = crate::columns::Containers::new(src);
            super::FOLD_EVENT_VISITS.set(0);
            crate::columns::reset_steps();
            assert!(super::markdown_summary_folds(src, &events, None, &containers).is_empty());
            (super::FOLD_EVENT_VISITS.get(), events.len(), crate::columns::step_count())
        };
        let (small_v, _, _) = measure_visits(&"<!-- x -->\n".repeat(5_000));
        let (large_v, large_e, _) = measure_visits(&"<!-- x -->\n".repeat(20_000));
        assert!(small_v > 0 && large_v <= 5 * small_v && large_v <= 2 * large_e, "{small_v} {large_v} {large_e}");

        let column = "<div class=\"columns\">\n<div class=\"column\">\n\nLeft\n\n</div>\n</div>\n\n";
        let (small_cv, _, small_steps) = measure_visits(&column.repeat(2_000));
        let large_col_src = column.repeat(8_000);
        let (large_cv, large_ce, large_steps) = measure_visits(&large_col_src);
        let lines = large_col_src.split('\n').count();
        assert!(small_cv > 0 && large_cv <= 5 * small_cv && large_cv <= 2 * large_ce, "{small_cv} {large_cv} {large_ce}");
        assert!(small_steps > 0 && large_steps <= 5 * small_steps && large_steps <= 4 * lines, "{small_steps} {large_steps} {lines}");
    }

    #[test]
    fn stray_and_unclosed_tags_stay_inside_their_container() {
        // One run names every case that differs.
        let mut bad = Vec::new();
        macro_rules! check {
            ($got:expr, $want:expr, $($what:tt)+) => {{
                let (got, want) = ($got, $want);
                if got != want {
                    bad.push(format!("{}\n  got  {got:?}\n  want {want:?}", format!($($what)+)));
                }
            }};
        }
        let tbl_label = super::escape_html(crate::i18n::t("表格，可横向滚动"));
        let stray_closers = [
            "</li>", "</ul>", "</ol>", "</blockquote>", "</summary>", "</details>",
            "</table>", "</thead>", "</tbody>", "</tfoot>", "</tr>", "</th>", "</td>",
            "</caption>", "</colgroup>", "</a>", "</h2>", "</p>", "</div>",
        ];
        let table_closers = ["</table>", "</thead>", "</tbody>", "</tfoot>", "</tr>", "</th>", "</td>", "</caption>", "</colgroup>"];
        for close in stray_closers {
            check!(article_of(&format!("{close}\n\nAfter\n")), "<article><p>After</p>\n", "block {close}");
            check!(article_of(&format!("a {close} b\n")), "<article><p>a  b</p>\n", "para {close}");
            check!(article_of(&format!("- a {close} b\n- c\n")), "<article><ul>\n<li>a  b</li>\n<li>c</li>\n</ul>\n", "tight list {close}");
            check!(
                article_of(&format!("- {close}\n\n  after\n- next\n")),
                "<article><ul>\n<li><p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ul>\n",
                "list block {close}",
            );
            check!(
                article_of(&format!("> {close}\n>\n> after\n")),
                "<article><blockquote>\n<p>after</p>\n</blockquote>\n",
                "quote block {close}",
            );
            check!(article_of(&format!("> a {close} b\n")), "<article><blockquote>\n<p>a  b</p>\n</blockquote>\n", "quote para {close}");
            let cell_mid = if table_closers.contains(&close) { super::escape_html(close) } else { String::new() };
            check!(
                article_of(&format!("| H |\n| --- |\n| a {close} b |\n")),
                format!("<article><div class=\"table-scroll folio-table-soft\" role=\"region\" aria-label=\"{tbl_label}\"><table>\n<thead>\n<tr>\n<th>H</th>\n</tr>\n</thead>\n<tbody>\n<tr>\n<td>a {cell_mid} b</td>\n</tr>\n</tbody>\n</table>\n</div>\n"),
                "table cell {close}",
            );
            check!(
                article_of(&format!("<div class=\"columns\">\n<div class=\"column\">\n\n{close}\n\nafter\n\n</div>\n</div>\n")),
                if close == "</div>" {
                    // This one closes the column, as in the reader.
                    "<article><div class=\"columns\">\n<div class=\"column\">\n</div>\n<p>after</p>\n</div>\n"
                } else {
                    "<article><div class=\"columns\">\n<div class=\"column\">\n<p>after</p>\n</div>\n</div>\n"
                },
                "column {close}",
            );
        }

        let unclosed = [
            ("<table>", "<table>", "</table>"),
            ("<a href=\"https://example.com\">", "<a href=\"https://example.com\">", "</a>"),
            ("<h2>", "<h2>", "</h2>"),
            ("<p>", "<p>", "</p>"),
            ("<ul>", "<ul>", "</ul>"),
            ("<blockquote>", "<blockquote>", "</blockquote>"),
            ("<details>", "<details open=\"\">", "</details>"),
            ("<div>", "<div>", "</div>"),
        ];
        for (open, emitted, close) in unclosed {
            check!(
                article_of(&format!("a {open}b\n\nAfter\n")),
                format!("<article><p>a {emitted}b{close}\n</p>\n<p>After</p>\n"),
                "para unclosed {open}",
            );
            let (blk, blk_end) = (format!("{emitted}\n"), format!("{close}\n"));
            check!(article_of(&format!("{open}\n\nAfter\n")), format!("<article>{blk}<p>After</p>\n{blk_end}"), "block unclosed {open}");
            check!(
                article_of(&format!("- {open}\n\n  after\n- next\n")),
                format!("<article><ul>\n<li>{blk}<p>after</p>\n{blk_end}</li>\n<li><p>next</p>\n</li>\n</ul>\n"),
                "list unclosed {open}",
            );
            check!(
                article_of(&format!("> {open}\n>\n> after\n\noutside\n")),
                format!("<article><blockquote>\n{blk}<p>after</p>\n{blk_end}</blockquote>\n<p>outside</p>\n"),
                "quote unclosed {open}",
            );
            let cell = if open == "<table>" {
                "a &lt;table&gt;b".to_string()
            } else {
                format!("a {emitted}b{close}\n")
            };
            check!(
                article_of(&format!("| H |\n| --- |\n| a {open}b |\n")),
                format!("<article><div class=\"table-scroll folio-table-soft\" role=\"region\" aria-label=\"{tbl_label}\"><table>\n<thead>\n<tr>\n<th>H</th>\n</tr>\n</thead>\n<tbody>\n<tr>\n<td>{cell}</td>\n</tr>\n</tbody>\n</table>\n</div>\n"),
                "cell unclosed {open}",
            );
            check!(
                article_of(&format!("<div class=\"columns\">\n<div class=\"column\">\n\n{open}\n\nafter\n\n</div>\n</div>\n")),
                format!("<article><div class=\"columns\">\n<div class=\"column\">\n{blk}<p>after</p>\n{blk_end}</div>\n</div>\n"),
                "column unclosed {open}",
            );
        }

        // Stray child start tags require an open parent list/table.
        for (src, expected) in [
            ("<li>x</li>\n", "<article>x\n"),
            ("<td>x</td>\n", "<article>x\n"),
            ("<tr><td>x</td></tr>\n", "<article>x\n"),
            ("<col>\n", "<article>"),
            ("a <li>x</li> b\n", "<article><p>a x b</p>\n"),
            ("a <td>x</td> b\n", "<article><p>a x b</p>\n"),
            ("a <tr><td>x</td></tr> b\n", "<article><p>a x b</p>\n"),
            ("a <col> b\n", "<article><p>a  b</p>\n"),
            ("> <td>x</td>\n", "<article><blockquote>\nx\n</blockquote>\n"),
            ("- <li>x</li>\n- y\n", "<article><ul>\n<li>x\n</li>\n<li>y</li>\n</ul>\n"),
            ("<div class=\"columns\">\n<div class=\"column\">\n\n<td>x</td>\n\n</div>\n</div>\n", "<article><div class=\"columns\">\n<div class=\"column\">\nx\n</div>\n</div>\n"),
        ] {
            check!(article_of(src), expected, "{src:?}");
        }

        // Headings keep inner heading tags and stray closers from splitting them.
        for (src, expected) in [
            ("## Title <h3>sub</h3>\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title-sub\">Title sub</h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title <h2>sub\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title-sub\">Title sub</h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title </h2>\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title\">Title </h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title <a href=\"https://example.com\">x\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title-x\">Title <a href=\"https://example.com\">x</a>\n</h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title <table>x\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title-x\">Title <table>x</table>\n</h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title </table>\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title\">Title </h2></summary><div class=\"section-body\"></div></details>"),
            ("## Title </summary>\n", "<article><details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"title\">Title </h2></summary><div class=\"section-body\"></div></details>"),
        ] {
            check!(article_of(src), expected, "{src:?}");
        }

        // Raw anchor tags inside a Markdown link cannot close or nest it.
        for src in [
            "[Click </a> here](https://example.com)\n",
            "[Click <a href=\"https://other.test\">here</a> end](https://example.com)\n",
            "[Click <a href=\"https://other.test\">here end](https://example.com)\n",
        ] {
            let expected = if src.contains("</a> here") {
                "<article><p><a href=\"https://example.com\" rel=\"noreferrer\">Click  here</a></p>\n"
            } else {
                "<article><p><a href=\"https://example.com\" rel=\"noreferrer\">Click here end</a></p>\n"
            };
            check!(article_of(src), expected, "{src:?}");
        }

        // Balanced raw HTML stays byte-for-byte identical.
        for (src, expected) in [
            ("<table><colgroup><col></colgroup><thead><tr><th>H</th></tr></thead><tbody><tr><td>D</td></tr></tbody></table>\n", "<article><table><colgroup><col></colgroup><thead><tr><th>H</th></tr></thead><tbody><tr><td>D</td></tr></tbody></table>\n"),
            ("<ul><li>one</li><li>two</li></ul>\n", "<article><ul><li>one</li><li>two</li></ul>\n"),
            ("<blockquote><p>q</p></blockquote>\n", "<article><blockquote><p>q</p></blockquote>\n"),
            ("Go <a href=\"https://example.com\">here</a> and <table><tr><td>1</td></tr></table>.\n", "<article><p>Go <a href=\"https://example.com\">here</a> and <table><tr><td>1</td></tr></table>.</p>\n"),
            ("- <table><tr><td>1</td></tr></table>\n", "<article><ul>\n<li><table><tr><td>1</td></tr></table>\n</li>\n</ul>\n"),
            ("> <table><tr><td>1</td></tr></table>\n", "<article><blockquote>\n<table><tr><td>1</td></tr></table>\n</blockquote>\n"),
            ("<div class=\"columns\">\n<div class=\"column\">\n\n<table><tr><td>1</td></tr></table>\n\n</div>\n</div>\n", "<article><div class=\"columns\">\n<div class=\"column\">\n<table><tr><td>1</td></tr></table>\n</div>\n</div>\n"),
        ] {
            check!(article_of(src), expected, "balanced {src:?}");
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn folds_in_columns_inside_quotes_keep_custom_fold() {
        let md = "> <div class=\"columns\">\n> <div class=\"column\" data-width=\"60%\">\n>\n> <details>\n> <summary>x < y</summary>\n>\n> Body\n>\n> </details>\n>\n> </div>\n> <div class=\"column\" data-width=\"40%\">\n>\n> Right\n>\n> </div>\n> </div>\n";
        assert_eq!(
            article_of(md),
            "<article><blockquote>\n<div class=\"columns\">\n<div class=\"column\" style=\"--share: 60\">\n<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n</div>\n<div class=\"column\" style=\"--share: 40\">\n<p>Right</p>\n</div>\n</div>\n</blockquote>\n",
        );

        let nested = "> > <div class=\"columns\">\n> > <div class=\"column\">\n> >\n> > <details>\n> > <summary>Use `<b>`</summary>\n> >\n> > Body\n> >\n> > </details>\n> >\n> > </div>\n> > </div>\n";
        assert_eq!(
            article_of(nested),
            "<article><blockquote>\n<blockquote>\n<div class=\"columns\">\n<div class=\"column\">\n<details data-export-fold=\"\">\n<summary>Use <code>&lt;b&gt;</code></summary>\n<p>Body</p>\n</details>\n</div>\n</div>\n</blockquote>\n</blockquote>\n",
        );

        let list_quote = "- > <div class=\"columns\">\n  > <div class=\"column\">\n  >\n  > <details>\n  > <summary>[Guide](<team notes.md>)</summary>\n  >\n  > Body\n  >\n  > </details>\n  >\n  > </div>\n  > </div>\n";
        assert_eq!(
            article_of(list_quote),
            "<article><ul>\n<li><blockquote>\n<div class=\"columns\">\n<div class=\"column\">\n<details data-export-fold=\"\">\n<summary><a href=\"team notes.md\" rel=\"noreferrer\">Guide</a></summary>\n<p>Body</p>\n</details>\n</div>\n</div>\n</blockquote>\n</li>\n</ul>\n",
        );

        let deep = "> ".repeat(9);
        let over = format!("{deep}<div class=\"columns\">\n{deep}<div class=\"column\">\n{deep}\n{deep}<details>\n{deep}<summary>x < y</summary>\n{deep}\n{deep}Body\n{deep}\n{deep}</details>\n{deep}\n{deep}</div>\n{deep}</div>\n");
        let expected_over = format!(
            "<article>{}<div class=\"columns\">\n<div class=\"column\">\n<details>\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n</div>\n</div>\n{}",
            "<blockquote>\n".repeat(9),
            "</blockquote>\n".repeat(9),
        );
        assert_eq!(article_of(&over), expected_over);
    }

    #[test]
    fn a_fold_beside_columns_in_a_quote_keeps_its_markdown_label() {
        let columns = "<div class=\"columns\">\n<div class=\"column\">\n\nLeft\n\n</div>\n</div>\n";
        let columns_html = "<div class=\"columns\">\n<div class=\"column\">\n<p>Left</p>\n</div>\n</div>\n";
        let fold = markdown_fold("x < y");
        let fold_html = "<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n";
        for (inner, html) in [
            (format!("{columns}\n{fold}"), format!("{columns_html}{fold_html}")),
            (format!("{fold}\n{columns}"), format!("{fold_html}{columns_html}")),
        ] {
            let md: String = inner.lines().map(|line| format!("> {line}\n")).collect();
            assert_eq!(article_of(&md), format!("<article><blockquote>\n{html}</blockquote>\n"), "{md}");
        }
    }

    #[test]
    fn multiline_start_tags_inside_quotes_strip_quote_markers() {
        for (src, expected) in [
            ("> Hello <span\n> title=\"a\">world</span>\n", "<article><blockquote>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n"),
            ("> Hello <span title=\"a\n> b\">world</span>\n", "<article><blockquote>\n<p>Hello <span title=\"a\nb\">world</span></p>\n</blockquote>\n"),
            ("> Hello <a\n> href=\"https://example.com\"\n> title=\"link\">click</a>\n", "<article><blockquote>\n<p>Hello <a href=\"https://example.com\" title=\"link\">click</a></p>\n</blockquote>\n"),
            ("> Hello <a\n> href=\"https://example.com\">click\n", "<article><blockquote>\n<p>Hello <a href=\"https://example.com\">click</a>\n</p>\n</blockquote>\n"),
            ("> > Hello <span\n> > title=\"a\">world</span>\n", "<article><blockquote>\n<blockquote>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n</blockquote>\n"),
            ("- > Hello <span\n  > title=\"a\">world</span>\n", "<article><ul>\n<li><blockquote>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n</li>\n</ul>\n"),
            (
                "> Hello <span\n> title=\"a\">world</span>\n>\n> <details>\n> <summary>x < y</summary>\n>\n> Body\n>\n> </details>\n",
                "<article><blockquote>\n<p>Hello <span title=\"a\">world</span></p>\n<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n</blockquote>\n",
            ),
        ] {
            assert_eq!(article_of(src), expected, "{src:?}");
        }
    }

    #[test]
    fn lf_and_crlf_export_identically_for_containers_and_quotes() {
        let lf = concat!(
            "<table>\n\nAfter\n\n",
            "## Title <h3>sub</h3>\n\n",
            "> Hello <span\n> title=\"a\">world</span>\n\n",
            "> <div class=\"columns\">\n> <div class=\"column\" data-width=\"50%\">\n>\n> <details>\n> <summary>x < y</summary>\n>\n> Body\n>\n> </details>\n>\n> </div>\n> </div>\n",
        );
        let expected = concat!(
            "<article><table>\n<p>After</p>\n",
            "<h2 id=\"title-sub\">Title sub</h2>\n",
            "<blockquote>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n",
            "<blockquote>\n<div class=\"columns\">\n<div class=\"column\" style=\"--share: 50\">\n",
            "<details data-export-fold=\"\">\n<summary>x &lt; y</summary>\n<p>Body</p>\n</details>\n",
            "</div>\n</div>\n</blockquote>\n",
            "</table>\n",
        );
        let crlf = lf.replace('\n', "\r\n");
        assert_eq!(article_of(lf), expected);
        assert_eq!(article_of(&crlf), expected);
    }

    #[test]
    fn columns_inside_list_preserve_formulas_footnotes_pipes_and_cjk() {
        let quoted = concat!(
            "- intro\n\n",
            "  <div class=\"columns\">\n",
            "  <div class=\"column\">\n\n",
            "  See \\(x\\) and ^[note].\n\n",
            "  </div>\n",
            "  </div>\n",
        );
        assert_eq!(
            article_of(quoted),
            concat!(
                "<article><ul>\n<li><p>intro</p>\n",
                "<div class=\"columns\">\n<div class=\"column\">\n",
                "<p>See <span class=\"formula\"><span class=\"katex\">x</span></span> and ",
                "<sup class=\"footnote-ref\"><a href=\"#fn1\" id=\"fnref1\">[1]</a></sup>.</p>\n",
                "</div>\n</div>\n</li>\n</ul>\n",
                "<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n",
                "<li id=\"fn1\" class=\"footnote-item\"><p>note <a href=\"#fnref1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
                "</ol>\n</section>\n",
            ),
        );

        let rich_line = "  See \\(x\\), \\(|a|\\), ^[脚注 \\(|b|\\)], [^1], [^2], 中文，**定义：**其中。";
        let rich_list = format!(
            "- intro\n\n  <div class=\"columns\">\n  <div class=\"column\">\n\n{rich_line}\n\n  [^2]: 栏内 \\(|d|\\)\n\n  </div>\n  </div>\n\n[^1]: 栏外 \\(|c|\\)\n",
        );
        let rich_inner_html = concat!(
            "<div class=\"columns\">\n<div class=\"column\">\n",
            "<p>See <span class=\"formula\"><span class=\"katex\">x</span></span>, ",
            "<span class=\"formula\"><span class=\"katex\">|a|</span></span>, ",
            "<sup class=\"footnote-ref\"><a href=\"#fn1\" id=\"fnref1\">[1]</a></sup>, ",
            "<sup class=\"footnote-ref\"><a href=\"#fn2\" id=\"fnref2\">[2]</a></sup>, ",
            "<sup class=\"footnote-ref\"><a href=\"#fn3\" id=\"fnref3\">[3]</a></sup>, ",
            "中文，<strong>定义：</strong>其中。</p>\n",
            "</div>\n</div>\n",
        );
        let rich_footnotes = concat!(
            "<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n",
            "<li id=\"fn1\" class=\"footnote-item\"><p>脚注 <span class=\"formula\"><span class=\"katex\">|b|</span></span> <a href=\"#fnref1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
            "<li id=\"fn2\" class=\"footnote-item\"><p>栏外 <span class=\"formula\"><span class=\"katex\">|c|</span></span> <a href=\"#fnref2\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
            "<li id=\"fn3\" class=\"footnote-item\"><p>栏内 <span class=\"formula\"><span class=\"katex\">|d|</span></span> <a href=\"#fnref3\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
            "</ol>\n</section>\n",
        );
        assert_eq!(
            crate::read::with_cjk_emphasis(true, || article_of(&rich_list)),
            format!("<article><ul>\n<li><p>intro</p>\n{rich_inner_html}</li>\n</ul>\n{rich_footnotes}"),
        );

        let quote_line = "  See \\(x\\), \\(|a|\\), ^[脚注 \\(|b|\\)], [^1], 中文，**定义：**其中。";
        let rich_quote_list = format!(
            "> - intro\n>\n>   <div class=\"columns\">\n>   <div class=\"column\">\n>\n> {quote_line}\n>\n>   </div>\n>   </div>\n\n[^1]: 栏外 \\(|c|\\)\n",
        );
        let quote_inner_html = concat!(
            "<div class=\"columns\">\n<div class=\"column\">\n",
            "<p>See <span class=\"formula\"><span class=\"katex\">x</span></span>, ",
            "<span class=\"formula\"><span class=\"katex\">|a|</span></span>, ",
            "<sup class=\"footnote-ref\"><a href=\"#fn1\" id=\"fnref1\">[1]</a></sup>, ",
            "<sup class=\"footnote-ref\"><a href=\"#fn2\" id=\"fnref2\">[2]</a></sup>, ",
            "中文，<strong>定义：</strong>其中。</p>\n",
            "</div>\n</div>\n",
        );
        let quote_footnotes = concat!(
            "<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n",
            "<li id=\"fn1\" class=\"footnote-item\"><p>脚注 <span class=\"formula\"><span class=\"katex\">|b|</span></span> <a href=\"#fnref1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
            "<li id=\"fn2\" class=\"footnote-item\"><p>栏外 <span class=\"formula\"><span class=\"katex\">|c|</span></span> <a href=\"#fnref2\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n",
            "</ol>\n</section>\n",
        );
        assert_eq!(
            crate::read::with_cjk_emphasis(true, || article_of(&rich_quote_list)),
            format!("<article><blockquote>\n<ul>\n<li><p>intro</p>\n{quote_inner_html}</li>\n</ul>\n</blockquote>\n{quote_footnotes}"),
        );
    }

    #[test]
    fn footnotes_of_the_note_reach_notes_and_columns_inside_list_columns() {
        let column = |body: &str| {
            format!("- intro\n\n  <div class=\"columns\">\n  <div class=\"column\">\n\n{body}\n  </div>\n  </div>\n\n[^1]: outside\n")
        };
        let number = |n: usize| format!("<sup class=\"footnote-ref\"><a href=\"#fn{n}\" id=\"fnref{n}\">[{n}]</a></sup>");

        let html = article_of(&column("  Text[^2]\n\n  [^2]: inside[^1]\n"));
        assert!(html.contains(&format!("Text{}", number(1))), "{html}");
        assert!(html.contains(&format!("inside{}", number(2))), "{html}");
        assert!(html.contains("<p>outside "), "{html}");

        let nested = "  <div class=\"columns\">\n  <div class=\"column\">\n\n  Deep[^1]\n\n  </div>\n  </div>\n";
        let html = article_of(&column(nested));
        assert_eq!(html.matches("<div class=\"columns\">").count(), 2, "{html}");
        assert!(html.contains(&format!("Deep{}", number(1))), "{html}");
        assert!(html.contains("<p>outside "), "{html}");
    }

    #[test]
    fn footnotes_of_the_note_reach_reparsed_quotes_columns_and_inline_footnotes() {
        let number = |n: usize| format!("<sup class=\"footnote-ref\"><a href=\"#fn{n}\" id=\"fnref{n}\">[{n}]</a></sup>");
        let note = |n: usize, body: &str| {
            format!("<li id=\"fn{n}\" class=\"footnote-item\"><p>{body} <a href=\"#fnref{n}\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>\n")
        };
        let columns = "<div class=\"columns\">\n<div class=\"column\">\n";
        let ends = "</div>\n</div>\n";
        let (first, second) = (number(1), number(2));
        let outside = note(1, "outside");
        for (md, body, notes) in [
            (
                "> Hello <span\n> title=\"a\">world</span>[^1]\n".to_string(),
                format!("<blockquote>\n<p>Hello <span title=\"a\">world</span>{first}</p>\n</blockquote>\n"),
                outside.clone(),
            ),
            (
                format!("{columns}\nText[^1]\n\n{ends}"),
                format!("{columns}<p>Text{first}</p>\n{ends}"),
                outside,
            ),
            (
                format!("{columns}\nText[^2]\n\n[^2]: inside[^1]\n\n{ends}"),
                format!("{columns}<p>Text{first}</p>\n{ends}"),
                note(1, &format!("inside{second}")) + &note(2, "outside"),
            ),
            (
                "Text^[see [^1] there]\n".to_string(),
                format!("<p>Text{first}</p>\n"),
                note(1, &format!("see {second} there")) + &note(2, "outside"),
            ),
        ] {
            assert_eq!(
                article_of(&format!("{md}\n[^1]: outside\n")),
                format!(
                    "<article>{body}<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n{notes}</ol>\n</section>\n"
                ),
                "{md}",
            );
        }
    }

    #[test]
    fn list_columns_keep_only_the_body_indent_and_close_their_own_tags() {
        for (intro, indent) in [("- intro", "  "), ("- outer\n  - intro", "    "), ("10. intro", "    ")] {
            let md = format!(
                "{intro}\n\n{indent}<div class=\"columns\">\n{indent}<div class=\"column\">\n\n\
                 {indent}<section>\n\n{indent}正文 \\(|a|\\)[^1]\n\n{indent}  续 \\(|b|\\)\n\n\
                 {indent}</div>\n{indent}<div class=\"column\">\n\n\
                 {indent}    代码 \\(|a|\\)[^1]\n\n{indent}</div>\n{indent}</div>\n\n\
                 After[^1]\n\n[^1]: 栏外\n"
            );
            let article = article_of(&md);
            assert!(article.contains(concat!(
                "<div class=\"columns\">\n<div class=\"column\">\n<section>\n",
                "<p>正文 <span class=\"formula\"><span class=\"katex\">|a|</span></span>",
                "<sup class=\"footnote-ref\"><a href=\"#fn1\" id=\"fnref1\">[1]</a></sup></p>\n",
                "<p>续 <span class=\"formula\"><span class=\"katex\">|b|</span></span></p>\n",
                "</section>\n</div>\n<div class=\"column\">\n",
                "<pre><code>代码 \\(|a|\\)[^1]\n</code></pre>\n</div>\n</div>\n",
            )), "{md}\n{article}");
            assert!(article.contains(concat!(
                "<li id=\"fn1\" class=\"footnote-item\"><p>栏外 ",
                "<a href=\"#fnref1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a> ",
                "<a href=\"#fnref1:1\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a></p>\n</li>",
            )), "{md}\n{article}");
        }
    }

    #[test]
    fn columns_after_code_at_an_item_start_keep_their_body_indent() {
        for first in ["-     code", "-\n      code"] {
            for extra in [" ", "  ", "   "] {
                let md = format!(
                    "{first}\n\n  {extra}<div class=\"columns\">\n  {extra}<div class=\"column\">\n\n      deep\n\n  {extra}</div>\n  {extra}</div>\n"
                );
                assert_eq!(article_of(&md), concat!(
                    "<article><ul>\n<li><pre><code>code\n</code></pre>\n",
                    "<div class=\"columns\">\n<div class=\"column\">\n",
                    "<pre><code>deep\n</code></pre>\n</div>\n</div>\n</li>\n</ul>\n",
                ), "{md}");
            }
        }
    }

    #[test]
    fn standalone_columns_keep_their_full_indent() {
        let md = "  <div class=\"columns\">\n  <div class=\"column\">\n\n    正文 \\(|a|\\)\n\n  </div>\n  </div>\n";
        assert_eq!(article_of(md), concat!(
            "<article><div class=\"columns\">\n<div class=\"column\">\n",
            "<pre><code>正文 \\(|a|\\)\n</code></pre>\n</div>\n</div>\n",
        ));
    }

    #[test]
    fn reparsed_quote_keeps_whole_note_link_def_precedence() {
        let with_outer = concat!(
            "[r]: /first\n\n",
            "> [go][r]\n>\n> [r]: /second\n>\n> Hello <span\n> title=\"a\">world</span>\n",
        );
        assert_eq!(
            article_of(with_outer),
            "<article><blockquote>\n<p><a href=\"/first\" rel=\"noreferrer\">go</a></p>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n",
        );

        let only_inner = concat!(
            "> [go][r]\n>\n> [r]: /second\n>\n> Hello <span\n> title=\"a\">world</span>\n",
        );
        assert_eq!(
            article_of(only_inner),
            "<article><blockquote>\n<p><a href=\"/second\" rel=\"noreferrer\">go</a></p>\n<p>Hello <span title=\"a\">world</span></p>\n</blockquote>\n",
        );
    }

    #[test]
    fn raw_html_table_spanning_paragraphs_keeps_cell_boundary() {
        let raw_tbl = "<table><tr><td>\n\nA</td><td>B\n\n</td></tr></table>\n";
        assert_eq!(
            article_of(raw_tbl),
            "<article><table><tr><td>\n<p>A</td><td>B</p>\n</td></tr></table>\n",
        );

        // Export-generated Markdown tables stay isolated from raw cell tags.
        let tbl_label = super::escape_html(crate::i18n::t("表格，可横向滚动"));
        let md_tbl = "| H |\n| --- |\n| A</td><td>B |\n";
        assert_eq!(
            article_of(md_tbl),
            format!(
                "<article><div class=\"table-scroll folio-table-soft\" role=\"region\" aria-label=\"{tbl_label}\"><table>\n<thead>\n<tr>\n<th>H</th>\n</tr>\n</thead>\n<tbody>\n<tr>\n<td>A&lt;/td&gt;&lt;td&gt;B</td>\n</tr>\n</tbody>\n</table>\n</div>\n",
            ),
        );
        let after_md_tbl = "| H |\n| --- |\n| x |\n\nA</td><td>B\n";
        assert_eq!(
            article_of(after_md_tbl),
            format!(
                "<article><div class=\"table-scroll folio-table-soft\" role=\"region\" aria-label=\"{tbl_label}\"><table>\n<thead>\n<tr>\n<th>H</th>\n</tr>\n</thead>\n<tbody>\n<tr>\n<td>x</td>\n</tr>\n</tbody>\n</table>\n</div>\n<p>AB</p>\n",
            ),
        );
    }

    #[test]
    fn deep_nesting_exports_without_stack_overflow() {
        let n = 300;
        let deep_q: String = (1..=n).map(|d| format!("{}a\n", "> ".repeat(d))).collect();
        assert_eq!(
            article_of(&deep_q),
            format!("<article>{}{}", "<blockquote>\n<p>a</p>\n".repeat(n), "</blockquote>\n".repeat(n)),
        );

        let prefix = "> ".repeat(n);
        let deep_q_tag = format!("{prefix}Hello <span\n{prefix}title=\"a\">world</span>\n");
        assert_eq!(
            article_of(&deep_q_tag),
            format!("<article>{}<p>Hello <span title=\"a\">world</span></p>\n{}", "<blockquote>\n".repeat(n), "</blockquote>\n".repeat(n)),
        );

        let deep_l: String = (0..n).map(|d| format!("{}- a\n", "  ".repeat(d))).collect();
        let expected_l = format!(
            "<article>{}<ul>\n<li>a</li>\n</ul>\n{}",
            "<ul>\n<li>a".repeat(n - 1),
            "</li>\n</ul>\n".repeat(n - 1),
        );
        assert_eq!(article_of(&deep_l), expected_l);

        let deep_div = format!("{}leaf\n", "<div>".repeat(n));
        assert_eq!(article_of(&deep_div), format!("<article>{}leaf\n{}", "<div>".repeat(n), "</div>\n".repeat(n)));

        let deep_tbl = format!("{}leaf\n", "<table>".repeat(n));
        assert_eq!(article_of(&deep_tbl), format!("<article>{}leaf\n{}", "<table>".repeat(n), "</table>\n".repeat(n)));
    }

    #[test]
    fn raw_inline_styles_strip_fixed_and_sticky_positions() {
        for eol in ["\n", "\r\n"] {
            let cases: &[(&str, &str)] = &[
                (
                    r#"<div style="position:fixed;inset:0;background:red;z-index:9999">X</div>"#,
                    r#"<div style="inset: 0; background: red; z-index: 9999">X</div>"#,
                ),
                (
                    r#"<div style="position:sticky;top:0">X</div>"#,
                    r#"<div style="top: 0">X</div>"#,
                ),
                (
                    r#"<div style="position: sticky">X</div>"#,
                    "<div>X</div>",
                ),
                (
                    r#"<div style="POSITION: FIXED; color: blue">X</div>"#,
                    r#"<div style="color: blue">X</div>"#,
                ),
                (
                    r#"<div style="Position: Sticky !IMPORTANT; color: blue">X</div>"#,
                    r#"<div style="color: blue">X</div>"#,
                ),
                (
                    r#"<div style="position: fixed /*c*/ ! /*c*/ \69 mportant; color: green">X</div>"#,
                    r#"<div style="color: green">X</div>"#,
                ),
                (
                    r#"<div style="/*a*/position/*b*/:/*c*/fixed/*d*/;inset:0">X</div>"#,
                    r#"<div style="inset: 0">X</div>"#,
                ),
                (
                    r#"<div style="/* ; */ position: fixed; color: red">X</div>"#,
                    r#"<div style="color: red">X</div>"#,
                ),
                (
                    r#"<div style="/* : */ position: sticky; color: red">X</div>"#,
                    r#"<div style="color: red">X</div>"#,
                ),
                (
                    r#"<div style="\70 osition: \66 ixed; color: red">X</div>"#,
                    r#"<div style="color: red">X</div>"#,
                ),
                (
                    r#"<div style="\p\o\s\i\t\i\o\n: \73 ticky; color: red">X</div>"#,
                    r#"<div style="color: red">X</div>"#,
                ),
                (
                    "<div style=\"pos\\000069tion: fix\\65\r\nd; color: red\">X</div>",
                    r#"<div style="color: red">X</div>"#,
                ),
                (
                    r#"<div style="&#112;osition:&#102;ixed;color:red">X</div>"#,
                    r#"<div style="color: red">X</div>"#,
                ),
                // Non-fixed/sticky styles stay untouched.
                (
                    r#"<div style="position:relative;inset:0;z-index:2">X</div>"#,
                    r#"<div style="position: relative; inset: 0; z-index: 2">X</div>"#,
                ),
                (
                    r#"<div style="position:absolute;top:1px">X</div>"#,
                    r#"<div style="position: absolute; top: 1px">X</div>"#,
                ),
                (
                    r#"<div style="position:static">X</div>"#,
                    r#"<div style="position: static">X</div>"#,
                ),
                (
                    r#"<div style="background-position:fixed;color:red">X</div>"#,
                    r#"<div style="background-position: fixed; color: red">X</div>"#,
                ),
                (
                    r#"<div style="--position:fixed;color:red">X</div>"#,
                    r#"<div style="--position: fixed; color: red">X</div>"#,
                ),
            ];
            for (input, expected) in cases {
                let md = format!("{input}{eol}");
                let art = article_of(&md);
                assert_eq!(art, format!("<article>{expected}\n"), "eol={eol:?} input={input:?}");
            }
        }
    }
}
