//! Size and alignment of a line of images, as Electron keeps them in a note
//! and writes them after an edit (`src/image-layout.js`, the `image` and
//! `paragraph` writers of `src/rich/markdown.js`):
//!
//! - resized: `<img src="a.png" alt="A" width="60%">`
//! - aligned (left or right; centre is the default and needs nothing):
//!   `<p align="right"><img src="a.png" alt="A" width="40%"></p>`
//! - neither: `![A](a.png)`
//!
//! A line of images is a paragraph of images only, or an HTML
//! block of `<img>` tags (wrapped in `<p align>` or not). An edit writes the
//! line again and reads it back as the block the note would read.

use crate::images::parse_inline_image;
use crate::model::{Block, Inline};
use crate::read::parse_blocks;

mod gaps;
mod structure;
pub use gaps::*;
pub use structure::*;

/// One image of a line, its attributes as Electron's tree holds them.
#[derive(Debug, Clone, PartialEq)]
pub struct LineImage {
    pub src: String,
    pub alt: String,
    pub title: Option<String>,
    /// As written: `"60%"`, or pixels (`"300"`).
    pub width: Option<String>,
    /// `"left"`, `"center"` or `"right"`, from the `<p align>` around the line.
    pub align: Option<String>,
}

/// A line of images and what stands between them (spaces, line breaks).
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub images: Vec<LineImage>,
    /// `seps[i]` comes before image `i + 1`.
    pub seps: Vec<String>,
}

// --- Electron's `readImgTag` / `readImgLine` / `readAlignedLine` -------------

fn decode(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let name_len = tail[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map_or(tail.len() - 1, |n| n);
        let name = &tail[1..1 + name_len];
        if name.is_empty() || !tail[1 + name_len..].starts_with(';') {
            out.push('&');
            rest = &tail[1..];
            continue;
        }
        let key = name.to_ascii_lowercase();
        let ch = match key.as_str() {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            _ => {
                let code = if let Some(h) = key.strip_prefix("#x") {
                    u32::from_str_radix(h, 16).ok()
                } else if let Some(d) = key.strip_prefix('#') {
                    d.parse::<u32>().ok()
                } else {
                    None
                };
                match code.filter(|&c| c > 0 && c < 0x110000).and_then(char::from_u32) {
                    Some(c) => Some(c),
                    None => return None,
                }
            }
        };
        out.push(ch.unwrap());
        rest = &tail[2 + name_len..];
    }
    out.push_str(rest);
    Some(out)
}

fn encode(value: &str) -> String {
    let mut out = String::new();
    let mut last_break = false;
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' | '\n' => {
                if !last_break {
                    out.push(' ');
                }
                last_break = true;
                continue;
            }
            c => out.push(c),
        }
        last_break = false;
    }
    out
}

fn is_width(w: &str) -> bool {
    let w = w.strip_suffix('%').unwrap_or(w);
    let (int, frac) = w.split_once('.').map_or((w, None), |(a, b)| (a, Some(b)));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(int) && int.len() <= 4 && frac.is_none_or(digits)
}

/// The image an `<img>` tag at the start of `text` stands for, and the
/// tag's length; `None` for a tag with other attributes or no address.
pub fn read_img_tag(text: &str) -> Option<(LineImage, usize)> {
    let b = text.as_bytes();
    if !b.get(..4).is_some_and(|head| head.eq_ignore_ascii_case(b"<img")) {
        return None;
    }
    let mut i = 4;
    let mut image = LineImage { src: String::new(), alt: String::new(), title: None, width: None, align: None };
    let mut src = None;
    let mut seen: Vec<String> = Vec::new();
    loop {
        let ws = i;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b'>' {
            i += 1;
            break;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'>') {
            i += 2;
            break;
        }
        if i == ws {
            return None;
        }
        let start = i;
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b':') {
            return None;
        }
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b':' | b'.' | b'-')) {
            i += 1;
        }
        let name = text[start..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if b.get(j) != Some(&b'=') {
            return None; // an attribute without a value
        }
        j += 1;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let raw = match b.get(j)? {
            q @ (b'"' | b'\'') => {
                let end = text[j + 1..].find(*q as char)? + j + 1;
                let v = &text[j + 1..end];
                j = end + 1;
                v
            }
            _ => {
                let s = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && !matches!(b[j], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`') {
                    j += 1;
                }
                if j == s {
                    return None;
                }
                &text[s..j]
            }
        };
        i = j;
        if !matches!(name.as_str(), "src" | "alt" | "title" | "width") || seen.contains(&name) {
            return None;
        }
        let value = decode(raw)?;
        match name.as_str() {
            "src" => src = Some(value),
            "alt" => image.alt = value,
            "title" => image.title = Some(value),
            _ => image.width = Some(value),
        }
        seen.push(name);
    }
    image.src = src.filter(|s| !s.is_empty())?;
    if image.width.as_deref().is_some_and(|w| !is_width(w)) {
        return None;
    }
    if image.title.as_deref() == Some("") {
        image.title = None;
    }
    Some((image, i))
}

/// `<img>` tags only, with white space between: the images and what lies
/// between them.
fn read_img_line(text: &str) -> Option<Line> {
    let mut line = Line { images: Vec::new(), seps: Vec::new() };
    let mut at = 0;
    let mut sep = String::new();
    while at < text.len() {
        let ws = text[at..].len() - text[at..].trim_start().len();
        sep.push_str(&text[at..at + ws]);
        at += ws;
        if at >= text.len() {
            break;
        }
        let (image, len) = read_img_tag(&text[at..])?;
        if !line.images.is_empty() {
            line.seps.push(std::mem::take(&mut sep));
        }
        sep.clear();
        line.images.push(image);
        at += len;
    }
    (!line.images.is_empty()).then_some(line)
}

/// A whole HTML block that is a line of images, wrapped for alignment or not.
fn read_html_line(source: &str) -> Option<Line> {
    let text = source.trim_end();
    for (open, close) in [("<p", "</p>"), ("<div", "</div>")] {
        if text.len() < open.len() + close.len()
            || !text.as_bytes()[..open.len()].eq_ignore_ascii_case(open.as_bytes())
            || !text.as_bytes()[text.len() - close.len()..].eq_ignore_ascii_case(close.as_bytes())
        {
            continue;
        }
        let head_end = text.find('>')?;
        let head = text[open.len()..head_end].trim();
        let attr = head.strip_prefix("align").or_else(|| head.strip_prefix("ALIGN"))?.trim_start();
        let value = attr.strip_prefix('=')?.trim_start();
        let value = value.trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        if !matches!(value.as_str(), "left" | "center" | "right") || text[open.len()..head_end].starts_with(|c: char| !c.is_whitespace()) {
            return None;
        }
        let inner = text[head_end + 1..text.len() - close.len()].trim();
        if inner.is_empty()
            || inner.as_bytes().windows(close.len()).any(|w| w.eq_ignore_ascii_case(close.as_bytes()))
        {
            return None;
        }
        let mut line = read_img_line(inner)?;
        for image in &mut line.images {
            image.align = Some(value.clone());
        }
        return Some(line);
    }
    let trimmed = text.trim();
    (!trimmed.contains('\n')).then(|| read_img_line(trimmed)).flatten()
}

/// Markdown-it's `normalizeLink` for the addresses a note has: characters
/// other than letters, digits and `;/?:@&=+$,-_.!~*'()#` percent-encoded,
/// a `%` that already starts an escape kept.
pub fn normalize_link(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            out.push_str(&src[i..i + 3]);
            i += 3;
            continue;
        }
        if c.is_ascii_alphanumeric() || b";/?:@&=+$,-_.!~*'()#".contains(&c) {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
        i += 1;
    }
    out
}

/// Whether an HTML raw block represents a resized or aligned image line.
pub fn is_html_image_line(source: &str) -> bool {
    read_html_line(source).is_some()
}

/// If `source` is an HTML image-only block, returns `Some(line_align)` without copying `source`.
pub fn html_image_line_align(source: &str) -> Option<Option<crate::images::ImageAlign>> {
    let line = read_html_line(source)?;
    let align = line_align(&line).and_then(|a| match a {
        "left" => Some(crate::images::ImageAlign::Left),
        "center" => Some(crate::images::ImageAlign::Center),
        "right" => Some(crate::images::ImageAlign::Right),
        _ => None,
    });
    Some(align)
}

fn push_sep_inlines(out: &mut Vec<Inline>, sep: &str) {
    for (i, part) in sep.split('\n').enumerate() {
        if i > 0 {
            out.push(Inline::SoftBreak);
        }
        let part = part.strip_suffix('\r').unwrap_or(part);
        if !part.is_empty() {
            out.push(Inline::Text { text: part.to_string(), marks: crate::model::Marks::default() });
        }
    }
}

/// Converts an HTML image-only block (`<img>` or `<p align="..."><img></p>`)
/// into editable inline atoms plus its line-level alignment, if any.
pub fn html_image_line_inlines(source: &str) -> Option<(Vec<Inline>, Option<crate::images::ImageAlign>)> {
    let line = read_html_line(source)?;
    let align = line_align(&line).and_then(|a| match a {
        "left" => Some(crate::images::ImageAlign::Left),
        "center" => Some(crate::images::ImageAlign::Center),
        "right" => Some(crate::images::ImageAlign::Right),
        _ => None,
    });
    let mut inlines = Vec::new();
    for (i, img) in line.images.iter().enumerate() {
        if i > 0 {
            let sep = line.seps.get(i - 1).map_or(" ", String::as_str);
            push_sep_inlines(&mut inlines, sep);
        }
        inlines.push(Inline::Raw { source: write_image(img) });
    }
    Some((inlines, align))
}

/// Rebuilds an HTML image-line block from edited inlines and preserved alignment
/// when `inlines` is still image-only; returns `None` if text was added.
pub fn html_image_line_from_inlines(
    inlines: &[Inline],
    align: Option<crate::images::ImageAlign>,
) -> Option<Block> {
    let mut line = line_of(&Block::Paragraph(inlines.to_vec()))?;
    let align_str = align.and_then(|a| match a {
        crate::images::ImageAlign::Left => Some("left".to_string()),
        crate::images::ImageAlign::Center => Some("center".to_string()),
        crate::images::ImageAlign::Right => Some("right".to_string()),
    });
    for img in &mut line.images {
        img.align = align_str.clone();
    }
    as_block(&line)
}

/// One attribute span inside an `<img ...>` tag: `(value_range, quote_char)`.
struct AttrSpan {
    remove: std::ops::Range<usize>,
    val: std::ops::Range<usize>,
    quote: Option<u8>,
}

struct ImgAttrSpans {
    src: Option<AttrSpan>,
    alt: Option<AttrSpan>,
    title: Option<AttrSpan>,
    close_at: usize,
}

fn single_line_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_cr = false;
    for ch in raw.chars() {
        match ch {
            '\r' => {
                out.push(' ');
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    out.push(' ');
                }
                prev_cr = false;
            }
            _ => {
                prev_cr = false;
                out.push(ch);
            }
        }
    }
    out
}

fn escape_md_title(raw: &str) -> String {
    let clean = single_line_title(raw);
    let mut out = String::with_capacity(clean.len());
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

fn img_attr_spans(tag: &str) -> Option<ImgAttrSpans> {
    let b = tag.as_bytes();
    if !b.get(..4).is_some_and(|head| head.eq_ignore_ascii_case(b"<img")) {
        return None;
    }
    let mut i = 4;
    let mut src = None;
    let mut alt = None;
    let mut title = None;
    loop {
        let ws = i;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b'>' {
            return Some(ImgAttrSpans { src, alt, title, close_at: i });
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'>') {
            return Some(ImgAttrSpans { src, alt, title, close_at: i });
        }
        if i == ws {
            return None;
        }
        let start = i;
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b':') {
            return None;
        }
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b':' | b'.' | b'-')) {
            i += 1;
        }
        let name = tag[start..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        if b.get(j) != Some(&b'=') {
            return None;
        }
        j += 1;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let (val, quote, next_i) = match b.get(j)? {
            q @ (b'"' | b'\'') => {
                let end = tag[j + 1..].find(*q as char)? + j + 1;
                (j..end + 1, Some(*q), end + 1)
            }
            _ => {
                let s = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && !matches!(b[j], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`') {
                    j += 1;
                }
                if j == s {
                    return None;
                }
                (s..j, None, j)
            }
        };
        let remove_start = if b.get(next_i).is_some_and(|c| !c.is_ascii_whitespace() && *c != b'>' && *c != b'/') {
            start
        } else {
            ws
        };
        i = next_i;
        let span = AttrSpan { remove: remove_start..next_i, val, quote };
        match name.as_str() {
            "src" => src = Some(span),
            "alt" => alt = Some(span),
            "title" => title = Some(span),
            _ => {}
        }
    }
}

fn patch_img_tag_attrs(
    tag: &str,
    new_src: Option<&str>,
    new_alt: Option<&str>,
    new_title: Option<&str>,
) -> Option<String> {
    if new_src.is_some_and(str::is_empty) {
        return None;
    }
    let spans = img_attr_spans(tag)?;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    let push_attr = |edits: &mut Vec<(std::ops::Range<usize>, String)>,
                     span: Option<&AttrSpan>,
                     attr_name: &str,
                     val: &str| {
        let encoded = encode(val);
        match span {
            Some(AttrSpan { val: r, quote: Some(b'"'), .. }) => edits.push((r.start + 1..r.end - 1, encoded)),
            Some(AttrSpan { val: r, .. }) => edits.push((r.clone(), format!("\"{encoded}\""))),
            None => {
                let insert_at = tag[..spans.close_at].trim_end().len();
                edits.push((insert_at..insert_at, format!(" {attr_name}=\"{encoded}\"")));
            }
        }
    };
    if let Some(s) = new_src {
        push_attr(&mut edits, spans.src.as_ref(), "src", s);
    }
    if let Some(a) = new_alt {
        push_attr(&mut edits, spans.alt.as_ref(), "alt", a);
    }
    if let Some(t) = new_title {
        let clean = single_line_title(t);
        if clean.is_empty() {
            if let Some(t_span) = spans.title.as_ref() {
                edits.push((t_span.remove.clone(), String::new()));
            }
        } else {
            push_attr(&mut edits, spans.title.as_ref(), "title", &clean);
        }
    }
    edits.sort_by(|a, b| b.0.start.cmp(&a.0.start).then_with(|| b.0.end.cmp(&a.0.end)));
    let mut out = tag.to_string();
    for (range, rep) in edits {
        out.replace_range(range, &rep);
    }
    Some(out)
}

fn scan_bracketed(s: &str, open_at: usize) -> Option<usize> {
    let b = s.as_bytes();
    if b.get(open_at) != Some(&b'[') {
        return None;
    }
    let mut i = open_at + 1;
    let mut depth = 1usize;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        match b[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn scan_md_inline_title(source: &str, after_dest: usize) -> Option<Option<(std::ops::Range<usize>, std::ops::Range<usize>)>> {
    let b = source.as_bytes();
    let mut k = after_dest;
    while k < b.len() && b[k].is_ascii_whitespace() {
        k += 1;
    }
    match b.get(k).copied() {
        Some(b')') => Some(None),
        Some(q @ (b'"' | b'\'')) => {
            let mut p = k + 1;
            while p < b.len() {
                if b[p] == b'\\' && p + 1 < b.len() {
                    p += 2;
                    continue;
                }
                if b[p] == q {
                    return Some(Some((after_dest..p + 1, k..p + 1)));
                }
                p += 1;
            }
            None
        }
        Some(b'(') => {
            let mut p = k + 1;
            let mut depth = 1usize;
            while p < b.len() {
                if b[p] == b'\\' && p + 1 < b.len() {
                    p += 2;
                    continue;
                }
                match b[p] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(Some((after_dest..p + 1, k..p + 1)));
                        }
                    }
                    _ => {}
                }
                p += 1;
            }
            None
        }
        _ => None,
    }
}

fn patch_md_image_attrs(
    source: &str,
    new_src: Option<&str>,
    new_alt: Option<&str>,
    new_title: Option<&str>,
) -> Option<String> {
    if new_src.is_some_and(str::is_empty) || !source.starts_with("![") {
        return None;
    }
    let alt_end = scan_bracketed(source, 1)?;
    let b = source.as_bytes();
    if b.get(alt_end + 1) == Some(&b'(') {
        let mut j = alt_end + 2;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let dest_span = if b.get(j) == Some(&b'<') {
            let mut k = j + 1;
            while k < b.len() {
                if b[k] == b'\\' && k + 1 < b.len() {
                    k += 2;
                    continue;
                }
                if b[k] == b'>' {
                    break;
                }
                k += 1;
            }
            if k >= b.len() {
                return None;
            }
            j..k + 1
        } else {
            let mut k = j;
            let mut parens = 0usize;
            while k < b.len() {
                if b[k] == b'\\' && k + 1 < b.len() {
                    k += 2;
                    continue;
                }
                match b[k] {
                    c if c.is_ascii_whitespace() => break,
                    b'(' => parens += 1,
                    b')' => {
                        if parens == 0 {
                            break;
                        }
                        parens -= 1;
                    }
                    _ => {}
                }
                k += 1;
            }
            j..k
        };
        let title_span = scan_md_inline_title(source, dest_span.end)?;
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        if let Some(s) = new_src {
            edits.push((dest_span.clone(), address(s)));
        }
        if let Some(a) = new_alt {
            edits.push((2..alt_end, if a.is_empty() { String::new() } else { esc(a) }));
        }
        if let Some(t) = new_title {
            let clean = escape_md_title(t);
            match title_span {
                Some((with_ws, token)) => {
                    if clean.is_empty() {
                        edits.push((with_ws, String::new()));
                    } else {
                        edits.push((token, format!("\"{clean}\"")));
                    }
                }
                None if !clean.is_empty() => {
                    edits.push((dest_span.end..dest_span.end, format!(" \"{clean}\"")));
                }
                None => {}
            }
        }
        edits.sort_by(|a, b| b.0.start.cmp(&a.0.start).then_with(|| b.0.end.cmp(&a.0.end)));
        let mut out = source.to_string();
        for (range, rep) in edits {
            out.replace_range(range, &rep);
        }
        return Some(out);
    }
    // Reference image (`![alt][ref]`, `![alt][]`, or `![alt]`).
    let spec = parse_inline_image(source)?;
    if new_src.is_some() || new_title.is_some() {
        let src = new_src.unwrap_or(&spec.src);
        let alt = new_alt.unwrap_or(&spec.alt);
        let title = match new_title {
            Some(t) => {
                let clean = single_line_title(t);
                (!clean.is_empty()).then_some(clean)
            }
            None => spec.title.as_deref().map(str::to_owned),
        };
        return Some(write_image(&LineImage {
            src: src.to_string(),
            alt: alt.to_string(),
            title,
            width: None,
            align: None,
        }));
    }
    if let Some(a) = new_alt {
        let escaped_alt = if a.is_empty() { String::new() } else { esc(a) };
        let tail = &source[alt_end + 1..];
        if tail.is_empty() || tail == "[]" {
            let orig_ref = &source[2..alt_end];
            return Some(format!("![{escaped_alt}][{orig_ref}]"));
        }
        let mut out = source.to_string();
        out.replace_range(2..alt_end, &escaped_alt);
        return Some(out);
    }
    Some(source.to_string())
}

fn find_ith_img_tag(text: &str, index: usize) -> Option<std::ops::Range<usize>> {
    let mut at = 0;
    let mut seen = 0usize;
    while at < text.len() {
        let ws = text[at..].len() - text[at..].trim_start().len();
        at += ws;
        if at >= text.len() {
            break;
        }
        let (_, len) = read_img_tag(&text[at..])?;
        if seen == index {
            return Some(at..at + len);
        }
        seen += 1;
        at += len;
    }
    None
}

/// Patches only the changed `src`, `alt`, and/or `title` of image `index` in `line_src`,
/// keeping every other token, attribute, separator, and formatting byte-for-byte.
pub(crate) fn patch_line_image_source(
    line_src: &str,
    index: usize,
    new_src: Option<&str>,
    new_alt: Option<&str>,
    new_title: Option<&str>,
) -> Option<String> {
    if new_src.is_some_and(str::is_empty) {
        return None;
    }
    let span = line_image_span(line_src, index)?;
    let token = &line_src[span.clone()];
    let patched = if token.starts_with('<') {
        patch_img_tag_attrs(token, new_src, new_alt, new_title)?
    } else {
        patch_md_image_attrs(token, new_src, new_alt, new_title)?
    };
    let mut out = line_src.to_string();
    out.replace_range(span, &patched);
    Some(out)
}

fn line_image_span(line_src: &str, index: usize) -> Option<std::ops::Range<usize>> {
    let trimmed = line_src.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    for tag in ["p", "div"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        if !lower.starts_with(&open) || !lower.ends_with(&close) {
            continue;
        }
        let head_end = trimmed.find('>')?;
        let inner_start = head_end + 1;
        let inner_end = trimmed.len() - close.len();
        let rel = find_ith_img_tag(&line_src[inner_start..inner_end], index)?;
        return Some(inner_start + rel.start..inner_start + rel.end);
    }
    if let Some(span) = find_ith_img_tag(trimmed, index) {
        return Some(span);
    }
    // Paragraph of inline images (`![...](...)`, `![...][...]`, or inline `<img>`).
    let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
        // Only where the images stand is read below.
        crate::read::lookup_active_ref_def(&broken.reference).map(|_| ("".into(), "".into()))
    };
    let events: Vec<_> = pulldown_cmark::Parser::new_with_broken_link_callback(
        line_src,
        crate::read::options(),
        Some(&mut cb),
    )
    .into_offset_iter()
    .collect();
    let mut seen = 0usize;
    let mut i = 0usize;
    while i < events.len() {
        let (ev, range) = &events[i];
        match ev {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { .. }) => {
                if seen == index {
                    return Some(range.clone());
                }
                seen += 1;
                let mut depth = 1usize;
                i += 1;
                while i < events.len() && depth > 0 {
                    match events[i].0 {
                        pulldown_cmark::Event::Start(_) => depth += 1,
                        pulldown_cmark::Event::End(_) => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
            pulldown_cmark::Event::InlineHtml(raw) if read_img_tag(raw).is_some() => {
                if seen == index {
                    return Some(range.clone());
                }
                seen += 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The line of images a block is, if it is one (with un-normalized `src`).
pub fn raw_line_of(block: &Block) -> Option<Line> {
    line_of_inner(block, false)
}

/// The line of images a block is, if it is one.
pub fn line_of(block: &Block) -> Option<Line> {
    line_of_inner(block, true)
}

fn line_of_inner(block: &Block, normalize: bool) -> Option<Line> {
    let maybe_norm = |s: String| if normalize { normalize_link(&s) } else { s };
    match block {
        Block::Raw { kind: crate::model::RawKind::Html, source } => {
            let mut line = read_html_line(source)?;
            for image in &mut line.images {
                image.src = maybe_norm(std::mem::take(&mut image.src));
            }
            Some(line)
        }
        Block::Paragraph(inlines) if crate::images::is_image_line(inlines) => {
            let mut line = Line { images: Vec::new(), seps: Vec::new() };
            let mut sep = String::new();
            for inline in inlines {
                match inline {
                    Inline::Raw { source } => {
                        let image = if source.starts_with('<') {
                            let (image, len) = read_img_tag(source)?;
                            (len == source.len()).then_some(image)?
                        } else {
                            let spec = parse_inline_image(source)?;
                            let title = spec.title.as_deref().map(str::to_owned);
                            LineImage { src: spec.src.to_string(), alt: spec.alt, title, width: None, align: None }
                        };
                        if !line.images.is_empty() {
                            line.seps.push(std::mem::take(&mut sep));
                        }
                        sep.clear();
                        line.images.push(LineImage { src: maybe_norm(image.src), ..image });
                    }
                    Inline::SoftBreak => sep.push('\n'),
                    Inline::Text { text, .. } => sep.push_str(text),
                    _ => return None,
                }
            }
            (!line.images.is_empty()).then_some(line)
        }
        _ => None,
    }
}

// --- Writing (Electron's `imgTag`, `image` and `paragraph` writers) ----------

/// A percentage as Electron writes it: at most one decimal, no trailing zero.
pub fn percent(value: f32) -> String {
    let v = (value * 10.0).round() / 10.0;
    let s = format!("{v:.1}");
    format!("{}%", s.strip_suffix(".0").unwrap_or(&s))
}

/// An image as an `<img>` tag.
pub fn img_tag(image: &LineImage) -> String {
    let mut out = format!("<img src=\"{}\" alt=\"{}\"", encode(&image.src), encode(&image.alt));
    if let Some(t) = image.title.as_deref().filter(|t| !t.is_empty()) {
        out.push_str(&format!(" title=\"{}\"", encode(t)));
    }
    if let Some(w) = image.width.as_deref().filter(|w| !w.is_empty()) {
        out.push_str(&format!(" width=\"{}\"", encode(w)));
    }
    out.push('>');
    out
}

/// prosemirror-markdown's `esc` with Electron's extra characters.
fn esc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let word = |c: Option<&char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
        let entity = c == '&' && {
            let rest: String = chars[i + 1..].iter().collect();
            let name = rest.strip_prefix('#').unwrap_or(&rest);
            let n = name.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').count();
            n > 0 && name[name.char_indices().nth(n).map_or(name.len(), |(k, _)| k)..].starts_with(';')
        };
        let escape = match c {
            '`' | '*' | '\\' | '~' | '[' | ']' | '$' | '<' => true,
            '_' => !(i > 0 && i + 1 < chars.len() && word(chars.get(i - 1)) && word(chars.get(i + 1))),
            '&' => entity,
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn address(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    crate::write::write_link_target(&mut out, url, "");
    out
}

/// An image as Markdown: an `<img>` tag when resized or aligned.
pub fn write_image(image: &LineImage) -> String {
    if image.width.is_some() || image.align.is_some() {
        return img_tag(image);
    }
    let title = image
        .title
        .as_deref()
        .filter(|t| !t.is_empty())
        .map_or(String::new(), |t| format!(" \"{}\"", escape_md_title(t)));
    format!("![{}]({}{})", esc(&image.alt), address(&image.src), title)
}

/// The side every image of the line is aligned to, else `None`.
pub fn line_align(line: &Line) -> Option<&str> {
    let first = line.images.first()?.align.as_deref()?;
    line.images.iter().all(|i| i.align.as_deref() == Some(first)).then_some(first)
}

/// A line of images as Markdown.
pub fn write_line(line: &Line) -> String {
    let mut body = String::new();
    for (i, image) in line.images.iter().enumerate() {
        if i > 0 {
            body.push_str(line.seps.get(i - 1).map_or(" ", String::as_str));
        }
        body.push_str(&write_image(image));
    }
    match line_align(line) {
        Some(a) => format!("<p align=\"{a}\">{body}</p>"),
        None => body,
    }
}

/// `line` written and read back as one block.
fn as_block(line: &Line) -> Option<Block> {
    let mut blocks = parse_blocks(&write_line(line));
    (blocks.len() == 1).then(|| blocks.pop()).flatten()
}

/// Where an image stands: alone on its line, or in a row of images.
pub fn is_alone(block: &Block) -> bool {
    line_of(block).is_some_and(|l| l.images.len() == 1)
}

/// The block with image `index` of its line given `width` (`None`: its own
/// size). `None` when the block is no line of images or nothing changes.
pub fn with_width(block: &Block, index: usize, width: Option<String>) -> Option<Block> {
    let mut line = line_of(block)?;
    let image = line.images.get_mut(index)?;
    if image.width == width {
        return None;
    }
    image.width = width;
    as_block(&line)
}

/// The block with its one image aligned to `align` (`None`: centred, the
/// default). Only an image alone on its line is aligned, as in Electron.
pub fn with_align(block: &Block, align: Option<&str>) -> Option<Block> {
    let mut line = line_of(block)?;
    if line.images.len() != 1 {
        return None;
    }
    let align = align.filter(|a| *a != "center").map(str::to_string);
    let image = &mut line.images[0];
    if image.align == align {
        return None;
    }
    image.align = align;
    as_block(&line)
}

/// The share (a percentage of the text column) a resize to `px` gives, out
/// of `room`: between 5% and 100%, as Electron's handles allow.
pub fn share_of(px: f32, room: f32) -> f32 {
    if room <= 0.0 {
        return 100.0;
    }
    (px / room * 100.0).clamp(5.0, 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RawKind;

    fn block(src: &str) -> Block {
        let mut b = parse_blocks(src);
        assert_eq!(b.len(), 1, "{src}: {b:?}");
        b.pop().unwrap()
    }

    fn text(b: &Block) -> String {
        match b {
            Block::Raw { source, .. } => source.clone(),
            other => crate::write::write_block(other),
        }
    }

    #[test]
    fn reads_the_forms_electron_reads() {
        let l = line_of(&block("![A](a.png)")).unwrap();
        assert_eq!(l.images[0], LineImage { src: "a.png".into(), alt: "A".into(), title: None, width: None, align: None });
        let l = line_of(&block("<img src=\"a.png\" alt=\"A\" width=\"60%\">")).unwrap();
        assert_eq!(l.images[0].width.as_deref(), Some("60%"));
        let l = line_of(&block("<p align=\"right\"><img src=\"b.png\" alt=\"B\" width=\"40%\"></p>")).unwrap();
        assert_eq!(l.images[0].align.as_deref(), Some("right"));
        let l = line_of(&block("<img src=\"a.png\" alt=\"\" width=\"49%\"> <img src=\"b.png\" alt=\"\" width=\"49%\">")).unwrap();
        assert_eq!((l.images.len(), l.seps.clone()), (2, vec![" ".to_string()]));
        // Attributes this layout does not write: not a line of images.
        assert!(line_of(&block("<img src=\"a.png\" class=\"x\">")).is_none());
        assert!(line_of(&block("text ![A](a.png)")).is_none());
        assert!(line_of(&block("<p>hello</p>")).is_none());
    }

    #[test]
    fn resize_writes_an_img_tag_with_a_percentage() {
        let b = with_width(&block("![A](a.png)"), 0, Some(percent(60.0))).unwrap();
        assert!(matches!(&b, Block::Raw { kind: RawKind::Html, .. }));
        assert_eq!(text(&b), "<img src=\"a.png\" alt=\"A\" width=\"60%\">");
        let b = with_width(&b, 0, Some(percent(37.25))).unwrap();
        assert_eq!(text(&b), "<img src=\"a.png\" alt=\"A\" width=\"37.3%\">");
        // Back to its own size, not aligned: Markdown again.
        let b = with_width(&b, 0, None).unwrap();
        assert!(matches!(&b, Block::Paragraph(_)));
        assert_eq!(text(&b), "![A](a.png)");
        // In a row: only that image's width.
        let row = block("<img src=\"a.png\" alt=\"\" width=\"49%\"> <img src=\"b.png\" alt=\"\" width=\"49%\">");
        let b = with_width(&row, 1, Some(percent(30.0))).unwrap();
        assert_eq!(text(&b), "<img src=\"a.png\" alt=\"\" width=\"49%\"> <img src=\"b.png\" alt=\"\" width=\"30%\">");
        assert!(with_width(&row, 1, Some("49%".into())).is_none());
    }

    #[test]
    fn align_wraps_the_line_in_p_align_and_centre_takes_it_off() {
        let b = with_align(&block("![A](a.png)"), Some("right")).unwrap();
        assert_eq!(text(&b), "<p align=\"right\"><img src=\"a.png\" alt=\"A\"></p>");
        let b = with_align(&b, Some("left")).unwrap();
        assert_eq!(text(&b), "<p align=\"left\"><img src=\"a.png\" alt=\"A\"></p>");
        let b = with_align(&b, Some("center")).unwrap();
        assert_eq!(text(&b), "![A](a.png)");
        let sized = block("<p align=\"right\"><img src=\"b.png\" alt=\"B\" width=\"40%\"></p>");
        let b = with_align(&sized, None).unwrap();
        assert_eq!(text(&b), "<img src=\"b.png\" alt=\"B\" width=\"40%\">");
        let b = with_width(&sized, 0, Some("55%".into())).unwrap();
        assert_eq!(text(&b), "<p align=\"right\"><img src=\"b.png\" alt=\"B\" width=\"55%\"></p>");
        // A row is not aligned from an image.
        assert!(with_align(&block("<img src=\"a.png\" alt=\"\" width=\"49%\"> <img src=\"b.png\" alt=\"\" width=\"49%\">"), Some("right")).is_none());
    }

    #[test]
    fn writing_escapes_as_electron_does() {
        let b = with_width(&block("![a & \"c\" \\$x](my%20pic.png \"t\")"), 0, Some("50%".into())).unwrap();
        assert_eq!(text(&b), "<img src=\"my%20pic.png\" alt=\"a &amp; &quot;c&quot; $x\" title=\"t\" width=\"50%\">");
        let b = with_width(&b, 0, None).unwrap();
        assert_eq!(text(&b), "![a & \"c\" \\$x](my%20pic.png \"t\")");
        assert_eq!(normalize_link("图 1.png"), "%E5%9B%BE%201.png");
        assert_eq!(percent(100.0), "100%");
        assert_eq!(percent(5.04), "5%");
        assert_eq!(share_of(2000.0, 800.0), 100.0);
        assert_eq!(share_of(10.0, 800.0), 5.0);
    }
}
