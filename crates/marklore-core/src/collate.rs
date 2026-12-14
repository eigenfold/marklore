//! Text compared as Electron's table sorting compares it (`src/table-sort.js`:
//! `new Intl.Collator(undefined, { numeric: true, sensitivity: "base" })`,
//! the app's locale being en-US): ICU's root collation at the primary level,
//! so case and accents are ignored (`a` = `Á`), `ß` reads as `ss`, and runs
//! of digits compare by their value (`item 2` < `item 10`, `01` = `1`).
//!
//! Each character's primary weight is its rank in `collate_data`, read off
//! Electron's own runtime for the whole Basic Multilingual Plane; Han
//! characters there come in code point order, after Latin letters. Characters
//! past that plane rank after it, by code point.

use std::cmp::Ordering;

use crate::collate_data::{DIGIT_ZEROS, EXPANSIONS, MAX_RANK, RUNS};

/// One unit compared: a run of decimal digits (its value, without leading
/// zeros) or a character's weight.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Number(Vec<u8>),
    Weight(u32),
}

/// The value of `c` when it is a decimal digit (category Nd).
fn digit(c: char) -> Option<u8> {
    let cp = u32::from(c);
    if cp > 0xFFFF {
        return None;
    }
    let i = DIGIT_ZEROS.partition_point(|&z| u32::from(z) <= cp).checked_sub(1)?;
    let d = cp - u32::from(DIGIT_ZEROS[i]);
    (d < 10).then_some(d as u8)
}

/// The weight of `c` alone (0: ignored).
fn weight(c: char) -> u32 {
    let cp = u32::from(c);
    if cp > 0xFFFF {
        return u32::from(MAX_RANK) + 1 + (cp - 0x10000);
    }
    let i = RUNS.partition_point(|r| u32::from(r.0) <= cp) - 1;
    let (start, _, first, rising) = RUNS[i];
    u32::from(first) + if rising == 1 { cp - u32::from(start) } else { 0 }
}

fn keys(text: &str, numeric: bool) -> Vec<Key> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(d) = digit(c).filter(|_| !numeric) {
            out.push(Key::Weight(weight('0') + u32::from(d)));
            continue;
        }
        if let Some(d) = digit(c) {
            let mut value = Vec::new();
            if d != 0 {
                value.push(d);
            }
            while let Some(d) = chars.peek().and_then(|&c| digit(c)) {
                chars.next();
                if d != 0 || !value.is_empty() {
                    value.push(d);
                }
            }
            out.push(Key::Number(value));
            continue;
        }
        let cp = u32::from(c);
        if cp <= 0xFFFF {
            if let Ok(i) = EXPANSIONS.binary_search_by_key(&(cp as u16), |e| e.0) {
                out.extend(EXPANSIONS[i].1.iter().filter(|&&w| w != 0).map(|&w| Key::Weight(u32::from(w))));
                continue;
            }
        }
        match weight(c) {
            0 => {}
            w => out.push(Key::Weight(w)),
        }
    }
    out
}

fn compare_keys(a: &Key, b: &Key) -> Ordering {
    let zero = weight('0');
    match (a, b) {
        (Key::Weight(x), Key::Weight(y)) => x.cmp(y),
        (Key::Number(x), Key::Number(y)) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
        (Key::Number(n), Key::Weight(w)) => (zero + u32::from(n.first().copied().unwrap_or(0))).cmp(w).then(Ordering::Less),
        (Key::Weight(_), Key::Number(_)) => compare_keys(b, a).reverse(),
    }
}

/// `collator.compare(a, b)`.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (a, b) = (keys(a, true), keys(b, true));
    for (x, y) in a.iter().zip(&b) {
        match compare_keys(x, y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    a.len().cmp(&b.len())
}

/// `a.localeCompare(b)` with no options, as Electron's main process orders
/// search results whose scores tie (en-US): the primary weights above with
/// digits one by one (`item 10` < `item 2`), then, where those tie, ICU's
/// later levels approximated: accents by the lower-cased text, then case
/// (lower before upper), then code points.
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let (ka, kb) = (keys(a, false), keys(b, false));
    for (x, y) in ka.iter().zip(&kb) {
        match compare_keys(x, y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    let case = |c: char| if c.is_lowercase() { 0 } else { 1 };
    ka.len()
        .cmp(&kb.len())
        .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        .then_with(|| {
            a.chars()
                .zip(b.chars())
                .find(|(x, y)| x != y)
                .map_or(Ordering::Equal, |(x, y)| case(x).cmp(&case(y)))
        })
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_as_locale_compare() {
        // Each pair as Electron's `a.localeCompare(b)` orders it.
        let less = [
            ("a", "A"),
            ("a", "b"),
            ("A", "b"),
            ("item 10", "item 2"),
            ("a", "á"),
            ("note.md", "Note.md"),
            ("b", "张"),
            ("张", "李"),
            ("a-b", "ab"),
            ("a b", "ab"),
            ("_x", "x"),
            ("1", "a"),
            ("1", "１"),
            ("é", "f"),
            ("abc", "ABC"),
            ("aB", "Ab"),
            ("A", "á"),
        ];
        for (a, b) in less {
            assert_eq!(locale_compare(a, b), Ordering::Less, "{a:?} < {b:?}");
            assert_eq!(locale_compare(b, a), Ordering::Greater, "{b:?} > {a:?}");
        }
        assert_eq!(locale_compare("x", "x"), Ordering::Equal);
    }

    #[test]
    fn compares_at_the_primary_level_with_numbers() {
        assert_eq!(compare("a", "Á"), Ordering::Equal);
        assert_eq!(compare("straße", "strasse"), Ordering::Equal);
        assert_eq!(compare("item 2", "item 10"), Ordering::Less);
        assert_eq!(compare("a01", "a1"), Ordering::Equal);
        assert_eq!(compare("１２", "12"), Ordering::Equal);
        assert_eq!(compare("-", "9"), Ordering::Less);
        assert_eq!(compare("9", "A"), Ordering::Less);
        assert_eq!(compare("b", "张"), Ordering::Less);
        assert_eq!(compare("张", "李"), Ordering::Less);
        assert_eq!(compare("a\u{301}", "a"), Ordering::Equal);
        assert_eq!(compare("", "\u{ad}"), Ordering::Equal);
    }
}
