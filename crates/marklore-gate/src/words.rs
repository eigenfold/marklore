//! Word boundaries for double-click and Ctrl+arrows, from ICU's word
//! segmenter with its dictionary for Chinese and Japanese, as Chromium (and
//! so the Electron editor) finds them; and the one visible character (grapheme
//! cluster) that an arrow, Backspace or Delete takes.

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
/// ending there when `at` is just after one. An offset past the end or inside
/// a character is clamped down to a character boundary.
pub fn word_at(text: &str, at: usize) -> Range<usize> {
    let at = text.floor_char_boundary(at.min(text.len()));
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

/// Most bytes looked at beside the caret for one grapheme step: far more
/// than one cluster takes, so a key press never segments a long paragraph.
const GRAPHEME_SPAN: usize = 256;

fn grapheme_breaks(piece: &str) -> Vec<usize> {
    thread_local! {
        static GRAPHEME_SEGMENTER: icu_segmenter::GraphemeClusterSegmenterBorrowed<'static> =
            icu_segmenter::GraphemeClusterSegmenter::new();
    }
    GRAPHEME_SEGMENTER.with(|seg| seg.segment_str(piece).collect())
}

/// Delete and Right: the end of the visible character (grapheme cluster)
/// at `at`. An object (`ATOM`) is a step of its own.
pub fn grapheme_next(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    let piece = &text[at..text.ceil_char_boundary((at + GRAPHEME_SPAN).min(text.len()))];
    let Some(first) = piece.chars().next() else { return at };
    let end = grapheme_breaks(piece).into_iter().find(|&b| b > 0).unwrap_or(piece.len());
    let end = if first == ATOM { first.len_utf8() } else { piece[..end].find(ATOM).unwrap_or(end) };
    at + end.max(first.len_utf8())
}

/// Backspace and Left: the start of the visible character before `at`. An
/// object is a step of its own.
pub fn grapheme_prev(text: &str, at: usize) -> usize {
    let at = text.floor_char_boundary(at.min(text.len()));
    let mut lo = text.floor_char_boundary(at.saturating_sub(GRAPHEME_SPAN));
    // A cluster starts before every ASCII character but a line feed: from
    // there the piece segments as the whole text does.
    if let Some(i) = text.as_bytes()[lo..at].iter().position(|&b| b.is_ascii() && b != b'\n') {
        lo += i;
    }
    let piece = &text[lo..at];
    let Some(last) = piece.chars().next_back() else { return at };
    let last_start = piece.len() - last.len_utf8();
    let start = grapheme_breaks(piece).into_iter().filter(|&b| b < piece.len()).last().unwrap_or(0);
    let start = if last == ATOM {
        last_start
    } else {
        piece[start..].rfind(ATOM).map_or(start, |i| start + i + ATOM.len_utf8())
    };
    lo + start.min(last_start)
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
    fn a_grapheme_step_takes_one_visible_character_and_an_object_alone() {
        let flag = "\u{1F1E9}\u{1F1EA}";
        for g in [
            "\u{1F44D}\u{1F3FD}",                         // thumbs up, skin tone
            flag,                                         // a flag
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}", // a family
            "\u{2764}\u{FE0F}",                           // a heart with U+FE0F
            "e\u{301}",                                   // a combining accent
        ] {
            let t = format!("a{g}b");
            assert_eq!(grapheme_next(&t, 1), 1 + g.len(), "{g:?}");
            assert_eq!(grapheme_prev(&t, 1 + g.len()), 1, "{g:?}");
        }
        // An object stays one step, even with a mark after it.
        let t = format!("a{ATOM}\u{301}b");
        assert_eq!(grapheme_next(&t, 1), 1 + ATOM.len_utf8());
        assert_eq!(grapheme_prev(&t, 1 + ATOM.len_utf8()), 1);
        // Far into a long paragraph, flags side by side pair as written.
        let t = format!("{}{flag}{flag}", "x".repeat(1000));
        assert_eq!(grapheme_prev(&t, t.len()), t.len() - flag.len());
        assert_eq!(grapheme_next(&t, 1000), 1000 + flag.len());
        let t = format!("{flag}{flag}{flag}");
        assert_eq!(grapheme_prev(&t, t.len()), t.len() - flag.len());
        // The ends.
        assert_eq!(grapheme_next("ab", 2), 2);
        assert_eq!(grapheme_prev("ab", 0), 0);
    }

    #[test]
    fn chinese_words_by_dictionary() {
        let t = "中文和公式混排";
        let w = word_at(t, 0);
        assert!(w.end < t.len(), "{w:?}: a word, not the whole run");
    }

    #[test]
    fn word_at_table_covers_cjk_spaces_contractions_underscores_atoms_and_clamping() {
        const CASES: &[(&str, usize, usize, usize, &str)] = &[
            ("hello world", 5, 0, 5, "space between words picks preceding word"),
            ("don't", 1, 0, 5, "apostrophe contraction stays one word"),
            ("hello world_two!", 8, 6, 15, "underscore joins identifier"),
            ("hello world_two!", 15, 6, 15, "punctuation right after word picks word"),
            ("hello !", 6, 6, 7, "standalone punctuation after space"),
            ("a\u{FFFC}!", 1, 1, 4, "placeholder ATOM is its own word"),
            ("a\u{FFFC} ", 4, 1, 4, "space right after placeholder picks ATOM"),
            ("a\u{FFFC}b", 2, 1, 4, "mid-character offset inside ATOM clamps to ATOM"),
            ("a中b", 2, 1, 4, "mid-character offset inside CJK char clamps to char"),
            ("hello", 99, 0, 5, "offset past end clamps to last word"),
            ("hello world", 999, 6, 11, "offset past end on multi-word clamps to last word"),
            ("", 5, 0, 0, "offset past end of empty text returns 0..0"),
        ];
        for &(text, at, lo, hi, label) in CASES {
            let got = word_at(text, at);
            assert_eq!(got, lo..hi, "{label}: text={text:?} at={at}");
            assert!(text.is_char_boundary(got.start) && text.is_char_boundary(got.end), "{label}");
        }
        // CJK dictionary segmentation: verify split and mid-char clamping without
        // pinning a single ICU dictionary word length.
        let t = "中文和公式混排";
        let w = word_at(t, 0);
        assert!(w.start == 0 && w.end > 0 && w.end < t.len() && t.is_char_boundary(w.end), "{w:?}");
        assert_eq!(word_at(t, 1), w, "mid-character byte 1 clamps to first CJK word");
        assert_eq!(word_at(t, 2), w, "mid-character byte 2 clamps to first CJK word");
        let tail = word_at(t, 999);
        assert!(tail.start < tail.end && tail.end == t.len() && t.is_char_boundary(tail.start), "{tail:?}");
    }
}
