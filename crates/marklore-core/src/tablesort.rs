//! Sorting a table's rows for viewing, as Electron does (`src/table-sort.js`):
//! a click on a header's sort button orders the body rows by that column,
//! ascending, then descending, then back in their own order. Only the view
//! changes; the Markdown is never rewritten, so there is nothing to undo.
//!
//! A column whose filled cells are all numbers (signs, `1e3`, `1,234`,
//! currency signs, percentages, `(12)` for a negative amount) sorts by value;
//! any other by text, as `collate` compares it. Empty cells stay last either
//! way, and rows that compare equal keep their order.

use std::cmp::Ordering;

use crate::collate;
use crate::model::Inline;

/// The order a table's rows are shown in (`aria-sort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    /// In the order they are written.
    #[default]
    None,
    Ascending,
    Descending,
}

impl Direction {
    /// The order after a click on column `column`'s button of a table shown
    /// sorted by `sorted` (`sortTable`): another column starts ascending;
    /// the same one goes on to descending, then back to none.
    pub fn after_click(sorted: Option<(usize, Direction)>, column: usize) -> Direction {
        match sorted {
            Some((c, Direction::Ascending)) if c == column => Direction::Descending,
            Some((c, Direction::Descending)) if c == column => Direction::None,
            _ => Direction::Ascending,
        }
    }

    /// The mark on the button: `↕`, `↑` or `↓`.
    pub fn mark(self) -> &'static str {
        match self {
            Direction::None => "↕",
            Direction::Ascending => "↑",
            Direction::Descending => "↓",
        }
    }
}

/// White space as JavaScript's `trim` and `\s` take it.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

fn currency(c: char) -> bool {
    matches!(c, '$' | '€' | '£' | '¥')
}

/// Whether `s` is a number as `numericCell`'s pattern reads one:
/// `[+-]?(1,234|1234)(.5)?|.5`, then `e[+-]?7` and `%`, all optional but the
/// digits.
fn number_shape(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let from = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - from
    };
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let lead = digits(&mut i);
    if lead > 0 {
        // `\d{1,3}(,\d{3})+` or `\d+`.
        if lead <= 3 && i < b.len() && b[i] == b',' {
            let mut j = i;
            let mut groups = 0;
            while j + 3 < b.len() && b[j] == b',' && b[j + 1..j + 4].iter().all(u8::is_ascii_digit) {
                j += 4;
                groups += 1;
            }
            if groups > 0 && !(j < b.len() && b[j].is_ascii_digit()) {
                i = j;
            }
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            digits(&mut i);
        }
    } else {
        if !(i < b.len() && b[i] == b'.') {
            return false;
        }
        i += 1;
        if digits(&mut i) == 0 {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if digits(&mut j) == 0 {
            return false;
        }
        i = j;
    }
    if i < b.len() && b[i] == b'%' {
        i += 1;
    }
    i == b.len()
}

/// A cell's value when it reads as a number (`numericCell`).
pub fn numeric_cell(value: &str) -> Option<f64> {
    let mut text = js_trim(value).replace('\u{2212}', "-");
    if text.is_empty() {
        return None;
    }
    // `^\(.*\)$`: `.` takes no line break.
    let accounting = text.len() >= 2
        && text.starts_with('(')
        && text.ends_with(')')
        && !text[1..text.len() - 1].contains(['\n', '\r', '\u{2028}', '\u{2029}']);
    if accounting {
        text = js_trim(&text[1..text.len() - 1]).to_string();
        if text.starts_with(['+', '-']) {
            return None;
        }
    }
    // `^([+-]?)[$€£¥]\s*` → the sign, then `\s*[$€£¥]$` → nothing.
    let (sign, rest) = match text.strip_prefix(['+', '-']) {
        Some(rest) => (&text[..1], rest),
        None => ("", text.as_str()),
    };
    if let Some(c) = rest.chars().next().filter(|&c| currency(c)) {
        text = format!("{sign}{}", rest[c.len_utf8()..].trim_start_matches(js_space));
    }
    if let Some(c) = text.chars().last().filter(|&c| currency(c)) {
        text = text[..text.len() - c.len_utf8()].trim_end_matches(js_space).to_string();
    }
    if !number_shape(&text) {
        return None;
    }
    let percent = text.ends_with('%');
    let bare: String = text.chars().filter(|&c| c != ',' && c != '%').collect();
    // `Number(...)`: Rust reads `1.` and `.5` as JavaScript does.
    let number: f64 = bare.parse().ok()?;
    let number = (number * if accounting { -1.0 } else { 1.0 }) / if percent { 100.0 } else { 1.0 };
    number.is_finite().then_some(number)
}

/// The order of `values` (a column's cells, body rows only) sorted
/// `direction` (`sortedIndices`): `order[i]` is the row shown `i`-th.
pub fn sorted_indices<S: AsRef<str>>(values: &[S], direction: Direction) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..values.len()).collect();
    if direction == Direction::None {
        return indices;
    }
    let text: Vec<&str> = values.iter().map(|v| js_trim(v.as_ref())).collect();
    let numbers: Vec<Option<f64>> = text.iter().map(|t| numeric_cell(t)).collect();
    let numeric = text.iter().zip(&numbers).all(|(t, n)| t.is_empty() || n.is_some());
    let descending = direction == Direction::Descending;
    indices.sort_by(|&a, &b| {
        // Missing values remain at the bottom in either direction.
        if text[a].is_empty() || text[b].is_empty() {
            return text[a].is_empty().cmp(&text[b].is_empty()).then(a.cmp(&b));
        }
        let order = if numeric {
            let (x, y) = (numbers[a].unwrap_or(0.0), numbers[b].unwrap_or(0.0));
            x.partial_cmp(&y).unwrap_or(Ordering::Equal)
        } else {
            collate::compare(text[a], text[b])
        };
        if descending { order.reverse() } else { order }.then(a.cmp(&b))
    });
    indices
}

/// A cell's text as the sorting reads it (`cellText`): what the cell shows,
/// a formula as its TeX source; an image or other inline HTML adds nothing.
pub fn cell_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    push_text(inlines, &mut out);
    out
}

fn push_text(inlines: &[Inline], out: &mut String) {
    for inline in inlines {
        match inline {
            Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
            Inline::Math { tex, .. } => out.push_str(tex),
            Inline::Link { children, .. } | Inline::Html { children, .. } => push_text(children, out),
            Inline::Raw { source } => {
                // An autolink shows its address; tags and images no text.
                if let Some(inner) = source.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                    let address = !inner.contains([' ', '<', '>']) && (inner.contains(':') || inner.contains('@'));
                    if address {
                        out.push_str(inner);
                    }
                } else if !source.starts_with("![") {
                    out.push_str(source);
                }
            }
            Inline::SoftBreak => out.push('\n'),
            Inline::HardBreak => {}
        }
    }
}

/// The rows of a table shown sorted: the column and direction, and the body
/// rows in the order shown (`order[i]`: the body row, 0 the first under the
/// header, shown `i`-th).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortedRows {
    pub column: usize,
    pub direction: Direction,
    pub order: Vec<usize>,
}

/// Sorts `body` (each body row's cells as `cell_text` reads them) by
/// `column` after a click on its button, the table having been shown
/// `sorted` (`sortTable`). `None` when the rows go back to their own order.
pub fn click(body: &[Vec<String>], sorted: Option<(usize, Direction)>, column: usize) -> Option<SortedRows> {
    let direction = Direction::after_click(sorted, column);
    if direction == Direction::None {
        return None;
    }
    let values: Vec<&str> = body.iter().map(|row| row.get(column).map_or("", String::as_str)).collect();
    Some(SortedRows { column, direction, order: sorted_indices(&values, direction) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::cell_inlines;

    #[test]
    fn a_click_cycles_ascending_descending_and_back() {
        assert_eq!(Direction::after_click(None, 1), Direction::Ascending);
        assert_eq!(Direction::after_click(Some((1, Direction::Ascending)), 1), Direction::Descending);
        assert_eq!(Direction::after_click(Some((1, Direction::Descending)), 1), Direction::None);
        assert_eq!(Direction::after_click(Some((0, Direction::Descending)), 1), Direction::Ascending);
        let body = vec![vec!["b".to_string()], vec!["a".to_string()], vec![String::new()]];
        assert_eq!(click(&body, None, 0).map(|s| s.order), Some(vec![1, 0, 2]));
        assert_eq!(click(&body, Some((0, Direction::Ascending)), 0).map(|s| s.order), Some(vec![0, 1, 2]));
        assert_eq!(click(&body, Some((0, Direction::Descending)), 0), None);
    }

    #[test]
    fn a_cell_reads_as_it_shows() {
        let text = |md: &str| cell_text(&cell_inlines(md));
        assert_eq!(text("**12** apples"), "12 apples");
        assert_eq!(text("$x^2$ and `code`"), "x^2 and code");
        assert_eq!(text("[link](http://a.b) &amp; more"), "link & more");
        assert_eq!(text("a\\|b"), "a|b");
        assert_eq!(text("<https://x.y>"), "https://x.y");
        assert_eq!(text("![alt](a.png)x"), "x");
    }
}
