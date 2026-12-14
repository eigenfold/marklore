//! Word boundaries for double-click and Ctrl+arrows, from ICU's word
//! segmenter with its dictionary for Chinese and Japanese, as Chromium (and
//! so the Electron editor) finds them.

use std::ops::Range;

use icu_segmenter::WordSegmenter;
use marklore_core::edit::ATOM;

fn breaks(text: &str) -> Vec<usize> {
    let mut b: Vec<usize> = WordSegmenter::new_auto(Default::default()).segment_str(text).collect();
    if b.first() != Some(&0) {
        b.insert(0, 0);
    }
    if b.last() != Some(&text.len()) {
        b.push(text.len());
    }
    b
}

fn is_space(s: &str) -> bool {
    s.chars().all(|c| c.is_whitespace() && c != ATOM)
}

fn is_word(s: &str) -> bool {
    s.chars().any(|c| c.is_alphanumeric() || c == ATOM)
}

/// The word at `at` (a double-click): the segment holding it, or the word
/// ending there when `at` is just after one.
pub fn word_at(text: &str, at: usize) -> Range<usize> {
    let b = breaks(text);
    let segs: Vec<Range<usize>> = b.windows(2).map(|w| w[0]..w[1]).collect();
    let Some(k) = segs.iter().position(|r| r.contains(&at)).or_else(|| segs.len().checked_sub(1)) else { return at..at };
    if !is_word(&text[segs[k].clone()]) && k > 0 && segs[k - 1].end == at && is_word(&text[segs[k - 1].clone()]) {
        return segs[k - 1].clone();
    }
    segs[k].clone()
}

/// Ctrl+Right (Windows): the start of the next word, past the spaces after
/// this one; the end of the text at the last word.
pub fn word_right(text: &str, at: usize) -> usize {
    let b = breaks(text);
    let mut i = b.iter().position(|&x| x > at).unwrap_or(b.len() - 1);
    while i + 1 < b.len() && is_space(&text[b[i]..b[i + 1]]) {
        i += 1;
    }
    b[i]
}

/// Ctrl+Left: the start of this word, or of the one before (spaces skipped).
pub fn word_left(text: &str, at: usize) -> usize {
    let b = breaks(text);
    let Some(mut i) = b.iter().rposition(|&x| x < at) else { return 0 };
    while i > 0 && is_space(&text[b[i]..b[i + 1].min(at)]) {
        i -= 1;
    }
    b[i]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_words() {
        let t = "hello brave world";
        assert_eq!(word_at(t, 7), 6..11);
        assert_eq!(word_right(t, 0), 6);
        assert_eq!(word_right(t, 6), 12);
        assert_eq!(word_right(t, 12), 17);
        assert_eq!(word_left(t, 17), 12);
        assert_eq!(word_left(t, 12), 6);
        assert_eq!(word_left(t, 8), 6);
    }

    #[test]
    fn chinese_words_by_dictionary() {
        let t = "中文和公式混排";
        let w = word_at(t, 0);
        assert!(w.end < t.len(), "{w:?}: a word, not the whole run");
    }
}
