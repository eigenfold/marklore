//! Raw HTML token boundaries for the export sanitizer and fold recognizer.

use std::collections::HashMap;

use super::tag_name_and_rest;

#[derive(Clone, Copy)]
pub(super) struct HtmlTag<'a> {
    pub(super) name: &'a str,
    pub(super) closing: bool,
    pub(super) self_close: bool,
}

impl HtmlTag<'_> {
    pub(super) fn is_heading(self) -> bool {
        matches!(self.name.as_bytes(), [b'h' | b'H', b'1'..=b'6'])
    }
}

#[derive(Clone, Copy)]
pub(super) struct HtmlToken<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) tag: Option<HtmlTag<'a>>,
}

impl HtmlToken<'_> {
    pub(super) fn is_opener(self, name: &str) -> bool {
        self.tag.is_some_and(|tag| {
            !tag.closing && !tag.self_close && tag.name.eq_ignore_ascii_case(name)
        })
    }
}

/// A walk over the tags of raw HTML.
pub(super) struct HtmlTokens<'a> {
    src: &'a str,
    pos: usize,
    tag_ends: Option<HashMap<usize, usize>>,
    whole_block: bool,
    comment_close_missing: bool,
    script_comment_close: CommentCloseCache,
}

impl<'a> HtmlTokens<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            tag_ends: None,
            whole_block: false,
            comment_close_missing: false,
            script_comment_close: CommentCloseCache::default(),
        }
    }

    /// As the reader shows a raw block: a comment is one token without a tag,
    /// and so is a `<script>` or `<style>` with its body. An unclosed `<!--` is text.
    pub(super) fn whole_block(src: &'a str) -> Self {
        Self { whole_block: true, ..Self::new(src) }
    }

    pub(super) fn collect(mut self) -> Vec<HtmlToken<'a>> {
        std::iter::from_fn(|| self.next()).collect()
    }

    pub(super) fn can_join_next_block(&self) -> bool {
        // The fallback tag index also signals an overlapping malformed quote.
        self.tag_ends.is_none() && !self.comment_close_missing
    }

    pub(super) fn next(&mut self) -> Option<HtmlToken<'a>> {
        let src = self.src;
        while let Some(rel) = src[self.pos..].find('<') {
            let start = self.pos + rel;
            self.pos = start + 1;
            if self.whole_block && src[start..].starts_with("<!--") {
                if self.comment_close_missing {
                    continue;
                }
                let Some(len) = src[start + 4..].find("-->") else {
                    self.comment_close_missing = true;
                    continue;
                };
                self.pos = start + 4 + len + 3;
                return Some(HtmlToken { start, end: self.pos, tag: None });
            }
            let after_lt = &src[self.pos..];
            let closing = after_lt.starts_with('/');
            let name = after_lt.strip_prefix('/').unwrap_or(after_lt);
            if !name.as_bytes().first().is_some_and(|&b| {
                b.is_ascii_alphabetic() || !closing && matches!(b, b'!' | b'?')
            }) {
                continue;
            }
            let Some(gt) = self.tag_end(start) else {
                continue;
            };
            self.pos = gt + 1;
            let inner = &name[..gt - start - 1 - usize::from(closing)];
            let name_end = inner
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(inner.len());
            let name = &inner[..name_end];
            let rest = inner[name_end..].trim();
            let self_close = !closing && super::is_self_closing_attrs(rest);
            if self.whole_block && !closing && !self_close
                && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style"))
            {
                self.pos = skip_raw_close(src.as_bytes(), self.pos, name.as_bytes(), &mut self.script_comment_close);
                return Some(HtmlToken { start, end: self.pos, tag: None });
            }
            let tag = (!name.starts_with(['!', '?'])).then_some(HtmlTag { name, closing, self_close });
            return Some(HtmlToken { start, end: self.pos, tag });
        }
        None
    }

    fn tag_end(&mut self, start: usize) -> Option<usize> {
        if let Some(ends) = &self.tag_ends {
            return ends.get(&start).copied();
        }
        let bytes = self.src.as_bytes();
        let mut quote = None;
        let mut crossed_lt = false;
        for (offset, &b) in bytes[start + 1..].iter().enumerate() {
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                crossed_lt |= b == b'<';
            } else {
                match b {
                    b'"' | b'\'' => quote = Some(b),
                    b'>' => return Some(start + 1 + offset),
                    b'<' => break,
                    _ => {}
                }
            }
        }
        if crossed_lt {
            // A failed candidate can overlap later candidates in its quotes.
            // Index their ends once so malformed quoted tags stay linear.
            let mut ends = HashMap::new();
            let (mut outside, mut single, mut double) = (None, None, None);
            for (i, &b) in bytes.iter().enumerate().rev() {
                match b {
                    b'\'' => std::mem::swap(&mut outside, &mut single),
                    b'"' => std::mem::swap(&mut outside, &mut double),
                    b'>' => outside = Some(i),
                    b'<' => {
                        if let Some(end) = outside.take() {
                            ends.insert(i, end);
                        }
                    }
                    _ => {}
                }
            }
            self.tag_ends = Some(ends);
        }
        None
    }
}

/// One token yielded by `scan_html_parts`: its byte span in the input and,
/// when it is an HTML tag, `(closing, lowercase_tag_name, self_close)`.
pub struct HtmlPart {
    pub range: std::ops::Range<usize>,
    pub tag: Option<(bool, String, bool)>,
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        } else if b == b'<' {
            return None;
        }
        i += 1;
    }
    None
}

fn next_tag_end(s: &str, lt: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let next = *bytes.get(lt + 1)?;
    if next == b'/' {
        bytes
            .get(lt + 2)
            .is_some_and(u8::is_ascii_alphabetic)
            .then(|| find_tag_end(s, lt + 2))
            .flatten()
    } else if next.is_ascii_alphabetic() || next == b'!' || next == b'?' {
        find_tag_end(s, lt + 2)
    } else {
        None
    }
}

fn has_tag_delim(b: u8) -> bool {
    matches!(b, b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Whether `comment` opens a delimited `<script` tag before any delimited `</script`.
fn script_comment_opens_before_close(comment: &[u8]) -> bool {
    const TAG: &[u8] = b"script";
    let mut i = 0;
    while i + 1 + TAG.len() < comment.len() {
        if comment[i] == b'<' {
            if comment[i + 1] == b'/'
                && i + 2 + TAG.len() < comment.len()
                && comment[i + 2..i + 2 + TAG.len()].eq_ignore_ascii_case(TAG)
                && has_tag_delim(comment[i + 2 + TAG.len()])
            {
                return false;
            }
            if comment[i + 1..i + 1 + TAG.len()].eq_ignore_ascii_case(TAG)
                && has_tag_delim(comment[i + 1 + TAG.len()])
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
thread_local! {
    /// Bytes `skip_raw_close` searched for comment ends on this thread.
    static COMMENT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::export) fn take_comment_bytes() -> usize {
    COMMENT_BYTES.replace(0)
}

fn count_comment_bytes(_bytes: usize) {
    #[cfg(test)]
    COMMENT_BYTES.set(COMMENT_BYTES.get() + _bytes);
}

#[derive(Default)]
struct CommentCloseCache {
    /// Next `-->` at or after an earlier search position:
    /// `None` = not searched past current position yet,
    /// `Some(None)` = no `-->` in the rest of the input,
    /// `Some(Some(end))` = next `-->` starts at `end`.
    next: Option<Option<usize>>,
}

impl CommentCloseCache {
    fn find(&mut self, bytes: &[u8], from: usize) -> Option<usize> {
        match self.next {
            Some(None) => return None,
            Some(Some(end)) if end >= from => return Some(end),
            _ => {}
        }
        let close = find_bytes(&bytes[from..], b"-->");
        count_comment_bytes(close.unwrap_or(bytes.len().saturating_sub(from)));
        let found = close.map(|rel| from + rel);
        self.next = Some(found);
        found
    }
}

/// One past the matching `</tag …>` closing a raw-text element starting at
/// `from`, or `bytes.len()` when unclosed (or for `<plaintext>`).
fn skip_raw_close(bytes: &[u8], from: usize, tag: &[u8], comment_close: &mut CommentCloseCache) -> usize {
    if tag == b"plaintext" {
        return bytes.len();
    }
    let is_script = tag.eq_ignore_ascii_case(b"script");
    let mut checked_comment_end = 0usize;
    let mut i = from;
    while i + 2 + tag.len() < bytes.len() {
        if is_script
            && i + 4 > checked_comment_end
            && bytes[i..].starts_with(b"<!--")
        {
            match comment_close.find(bytes, i + 4) {
                Some(end) => {
                    if script_comment_opens_before_close(&bytes[i + 4..end]) {
                        i = end + 3;
                        continue;
                    }
                    checked_comment_end = end;
                }
                None => checked_comment_end = bytes.len(),
            }
        }
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tag.len()].eq_ignore_ascii_case(tag)
            && has_tag_delim(bytes[i + 2 + tag.len()])
        {
            return bytes[i + 2 + tag.len()..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |off| i + 2 + tag.len() + off + 1);
        }
        i += 1;
    }
    bytes.len()
}

/// Walks `s` using the exporter's HTML tag boundaries, omitting HTML comments
/// and the bodies of `raw_tags` (`<script>`, `<style>`, …). Offsets where
/// `is_html` returns `false` stay text so tags inside formulas or code never
/// open or close HTML elements.
pub fn scan_html_parts(
    s: &str,
    raw_tags: &[&str],
    is_html: impl Fn(usize) -> bool,
) -> Vec<HtmlPart> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    let mut text_start = 0;
    let mut comment_close_missing = false;
    let mut script_comment_close = CommentCloseCache::default();
    while pos < bytes.len() {
        let Some(rel) = s[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        if !is_html(lt) {
            pos = lt + 1;
            continue;
        }
        let rest = &s[lt..];
        if rest.starts_with("<!--") {
            if !comment_close_missing {
                if let Some(e) = rest[4..].find("-->") {
                    if text_start < lt {
                        out.push(HtmlPart { range: text_start..lt, tag: None });
                    }
                    pos = lt + 4 + e + 3;
                    text_start = pos;
                    continue;
                }
                comment_close_missing = true;
            }
            pos = lt + 1;
            continue;
        }
        let Some(end) = next_tag_end(s, lt) else {
            pos = lt + 1;
            continue;
        };
        if text_start < lt {
            out.push(HtmlPart { range: text_start..lt, tag: None });
        }
        let slice = &s[lt..=end];
        if let Some((closing, tag, _, self_close)) = tag_name_and_rest(slice.trim()) {
            if !closing && !self_close && raw_tags.contains(&tag.as_str()) {
                pos = skip_raw_close(bytes, end + 1, tag.as_bytes(), &mut script_comment_close);
                text_start = pos;
                continue;
            }
            out.push(HtmlPart {
                range: lt..end + 1,
                tag: Some((closing, tag, self_close)),
            });
        } else {
            out.push(HtmlPart { range: lt..end + 1, tag: None });
        }
        pos = end + 1;
        text_start = pos;
    }
    if text_start < s.len() {
        out.push(HtmlPart { range: text_start..s.len(), tag: None });
    }
    out
}

pub(crate) fn split_tags_and_text(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    let mut text_start = 0;
    // Looked for once: no later comment has an end either.
    let mut comment_close_missing = false;
    while pos < bytes.len() {
        let Some(rel) = s[pos..].find('<') else {
            break;
        };
        let lt = pos + rel;
        let rest = &s[lt..];
        let tag_end = if rest.starts_with("<!--") {
            let end = if comment_close_missing { None } else { rest[4..].find("-->") };
            comment_close_missing = end.is_none();
            end.map(|e| lt + 4 + e + 2)
        } else {
            next_tag_end(s, lt)
        };
        if let Some(end) = tag_end {
            if text_start < lt {
                out.push(&s[text_start..lt]);
            }
            out.push(&s[lt..=end]);
            pos = end + 1;
            text_start = pos;
        } else {
            pos = lt + 1;
        }
    }
    if text_start < s.len() {
        out.push(&s[text_start..]);
    }
    out
}
