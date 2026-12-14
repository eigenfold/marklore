//! Raw HTML token boundaries for the export sanitizer and fold recognizer.

use std::collections::HashMap;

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

/// A tag walk for HTML that has passed the document preflight.
pub(super) struct HtmlTokens<'a> {
    src: &'a str,
    pos: usize,
    tag_ends: Option<HashMap<usize, usize>>,
}

impl<'a> HtmlTokens<'a> {
    pub(super) fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            tag_ends: None,
        }
    }

    pub(super) fn can_join_next_block(&self) -> bool {
        // The fallback tag index also signals an overlapping malformed quote.
        self.tag_ends.is_none()
    }

    pub(super) fn next(&mut self) -> Option<HtmlToken<'a>> {
        let src = self.src;
        while let Some(rel) = src[self.pos..].find('<') {
            let start = self.pos + rel;
            self.pos = start + 1;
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
            let name = &name[..gt - start - 1 - usize::from(closing)];
            let name = name.split(|c: char| c.is_ascii_whitespace() || c == '/').next().unwrap_or("");
            let self_close = !closing && src[start..self.pos].ends_with("/>");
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
