//! Markdown quote anchors shared with Electron's comment-anchors.mjs.

use std::borrow::Cow;
use std::ops::Range;

use crate::edits::unix;

const CONTEXT: usize = 32;
pub const MAX_QUOTE: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
}

pub fn anchor_of(text: &str, span: Range<usize>) -> Anchor {
    Anchor {
        quote: text[span.clone()].into(),
        prefix: utf16_suffix(&text[..span.start], CONTEXT).into(),
        suffix: utf16_prefix(&text[span.end..], CONTEXT).into(),
    }
}

pub fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

pub fn utf16_suffix(text: &str, max: usize) -> &str {
    let mut units = 0;
    let mut start = text.len();
    for (at, c) in text.char_indices().rev() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        start = at;
    }
    &text[start..]
}

/// Locate the occurrence with the closest surrounding text, including
/// overlapping occurrences. Ties go to the first occurrence. A mark made in
/// a note with `\r\n` line ends is found in its text with `\n` as well, the
/// form the assistant's tools read notes in.
pub fn locate_anchor(text: &str, quote: &str, prefix: &str, suffix: &str) -> Option<Range<usize>> {
    let [quote, prefix, suffix] = [quote, prefix, suffix]
        .map(|part| if text.contains('\r') { Cow::Borrowed(part) } else { unix(part) });
    let quote = &*quote;
    let step = quote.chars().next()?.len_utf8();
    let prefix: Vec<_> = prefix.encode_utf16().collect();
    let suffix: Vec<_> = suffix.encode_utf16().collect();
    let mut best = None;
    let mut from = 0;
    while let Some(offset) = text[from..].find(quote) {
        let at = from + offset;
        let end = at + quote.len();
        let mut utf16 = [0; 2];
        let before: Vec<_> = text[..at]
            .chars()
            .rev()
            .flat_map(|c| {
                let encoded = c.encode_utf16(&mut utf16);
                [encoded.last().copied(), (encoded.len() == 2).then(|| encoded[0])]
            })
            .flatten()
            .take(CONTEXT)
            .collect();
        let shared_before = before.iter().zip(prefix.iter().rev()).take_while(|(a, b)| a == b).count();
        let shared_after = text[end..]
            .encode_utf16()
            .take(CONTEXT)
            .zip(suffix.iter().copied())
            .take_while(|(a, b)| a == b)
            .count();
        let score = shared_before + shared_after;
        if best.as_ref().is_none_or(|(_, high)| score > *high) {
            best = Some((at..end, score));
        }
        from = at + step;
    }
    best.map(|(span, _)| span)
}

pub(crate) fn line_at(text: &str, at: usize) -> usize {
    text.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locate(text: &str, anchor: &Anchor) -> Option<Range<usize>> {
        locate_anchor(text, &anchor.quote, &anchor.prefix, &anchor.suffix)
    }

    #[test]
    fn electron_examples() {
        let text = "Alpha beta.\n\nThe proof holds.\n\nAgain: the proof holds.\n";
        let quote = "the proof holds";
        let at = text.rfind(quote).unwrap();
        let anchor = anchor_of(text, at..at + quote.len());
        assert_eq!(anchor.quote, quote);
        let edited = format!("# New title\n\n{}", text.replace("Alpha", "Gamma"));
        let at = locate(&edited, &anchor).unwrap().start;
        assert_eq!(at, edited.rfind(quote).unwrap());
        assert_eq!(line_at(&edited, at), 7);
        assert_eq!(locate(text, &anchor_of(text, 13..28)), Some(13..28));
        assert_eq!(locate("gone", &anchor), None);
        assert_eq!(locate_anchor(text, "", "", ""), None);
    }

    #[test]
    fn resolves_duplicates_after_changes_before_inside_and_after() {
        let text = "first aba; second aba here";
        let anchor = anchor_of(text, 18..21);
        assert_eq!(locate("new first aba; second aba here", &anchor), Some(22..25));
        assert_eq!(locate("first aba; second aba elsewhere", &anchor), Some(18..21));
        assert_eq!(locate("first axe; second axe here", &anchor), None);
        assert_eq!(locate_anchor("aaaa", "aa", "aa", ""), Some(2..4));
    }

    #[test]
    fn a_mark_made_with_crlf_line_ends_is_found_in_the_text_without_them() {
        let text = "One.\r\n\r\nfirst\r\nsecond\r\n\r\nTwo.\r\n\r\nfirst\r\nsecond\r\n\r\nEnd.\r\n";
        let quote = "first\r\nsecond";
        let at = text.rfind(quote).unwrap();
        let anchor = anchor_of(text, at..at + quote.len());
        assert_eq!(locate(text, &anchor), Some(at..at + quote.len()));
        let read = unix(text);
        let at = read.rfind("first\nsecond").unwrap();
        assert_eq!(locate(&read, &anchor), Some(at..at + quote.len() - 1));
    }

    #[test]
    fn counts_context_in_utf16_without_splitting_scalars() {
        let before = format!("x{}", "😀".repeat(16));
        let after = format!("{}x", "汉".repeat(32));
        let text = format!("{before}quote{after}");
        let at = before.len();
        let anchor = anchor_of(&text, at..at + 5);
        assert_eq!(anchor.prefix, "😀".repeat(16));
        assert_eq!(anchor.suffix, "汉".repeat(32));
        assert_eq!(locate(&text, &anchor), Some(at..at + 5));
        assert_eq!(utf16_prefix(&format!("a{}b", "😀"), 2), "a");
        assert_eq!(utf16_prefix(&format!("a{}b", "😀"), 3), "a😀");
        assert_eq!(utf16_suffix(&format!("a{}b", "😀"), 2), "b");
        assert_eq!(utf16_suffix(&format!("a{}b", "😀"), 3), "😀b");
    }
}
