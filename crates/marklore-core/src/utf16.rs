//! Conversions between UTF-8 byte offsets and UTF-16 code-unit offsets
//! (for input methods, backlink line/column jumps, and JS-compatible offsets).

use std::ops::Range;

/// Clamps `r` to a valid UTF-8 slice range inside `s` (`start <= end`,
/// both on character boundaries).
pub fn clamp_range(s: &str, r: Range<usize>) -> Range<usize> {
    let start = s.floor_char_boundary(r.start);
    let end = s.floor_char_boundary(r.end).max(start);
    start..end
}

/// Total length of `s` in UTF-16 code units.
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// UTF-16 code-unit offset corresponding to UTF-8 byte offset `at`
/// (clamped down to a character boundary inside `s`).
pub fn byte_to_utf16(s: &str, at: usize) -> usize {
    s[..s.floor_char_boundary(at)].encode_utf16().count()
}

/// UTF-8 byte offset corresponding to UTF-16 code-unit offset `u`.
/// An offset inside a surrogate pair rounds up to the next character
/// boundary (e.g. `utf16_to_byte("😀a", 1) == 4`), and offsets past the
/// end clamp to `s.len()`.
pub fn utf16_to_byte(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.len()
}

/// Converts a UTF-8 byte range to a UTF-16 code-unit range.
/// Always returns a valid range inside `0..=utf16_len(s)` with `start <= end`.
pub fn range_to_utf16(s: &str, r: Range<usize>) -> Range<usize> {
    let r = clamp_range(s, r);
    byte_to_utf16(s, r.start)..byte_to_utf16(s, r.end)
}

/// Converts a UTF-16 code-unit range to a UTF-8 byte range.
/// Always returns a valid slice range on character boundaries inside `s`
/// with `start <= end`.
pub fn range_from_utf16(s: &str, r: Range<usize>) -> Range<usize> {
    let start = utf16_to_byte(s, r.start);
    let end = utf16_to_byte(s, r.end).max(start);
    start..end
}
