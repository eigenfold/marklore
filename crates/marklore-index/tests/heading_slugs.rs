//! The link index gives headings the anchors the editor, outline and export
//! give them (`marklore_core::slug`), and that slug matches Electron's
//! `desktop/slug.mjs` (JS `\p{L}\p{N}\s`) for every character.

use fancy_regex::Regex;
use marklore_core::slug::{SLUG_CASES, heading_slug};
use marklore_index::parse::parse_note;

#[test]
fn index_anchors_match_the_shared_table() {
    let src: String = SLUG_CASES.iter().map(|(h, _)| format!("## {h}\n\n")).collect();
    let ids: Vec<String> =
        parse_note(&src, "n.md").anchors.into_iter().filter(|a| a.heading_kind).map(|a| a.id).collect();
    let want: Vec<&str> = SLUG_CASES.iter().map(|(_, s)| *s).collect();
    assert_eq!(ids, want);
}

#[test]
fn index_matches_heading_anchors_rule_table() {
    let table = include_str!("../../marklore-core/tests/fixtures/rules/heading-anchors.tsv");
    let mut parts = Vec::new();
    let mut want = Vec::new();
    for line in table.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        let md = cols[1].replace("␊", "\n").replace("<BOM>", "\u{feff}");
        parts.push(md);
        want.push(cols[2]);
    }
    let src = format!("{}\n\n[^1]: x\n", parts.join("\n\n"));
    let ids: Vec<String> = parse_note(&src, "n.md")
        .anchors
        .into_iter()
        .filter(|a| a.heading_kind)
        .map(|a| a.id)
        .collect();
    assert_eq!(ids, want);
}

/// `desktop/slug.mjs::headingSlug` written with the JS regular expressions.
fn js_slug(text: &str, strip: &Regex, spaces: &Regex) -> String {
    let lower = text.to_lowercase();
    let kept = strip.replace_all(&lower, "");
    let slug = spaces.replace_all(marklore_index::js::trim(&kept), "-").into_owned();
    if slug.is_empty() { "section".into() } else { slug }
}

#[test]
fn heading_slug_matches_js_for_every_assigned_character() {
    let ws = marklore_index::js::WS;
    let strip = Regex::new(&format!(r"[^\p{{L}}\p{{N}}{ws}_-]")).unwrap();
    let spaces = Regex::new(&format!("[{ws}]+")).unwrap();
    let unassigned = Regex::new(r"^\p{Cn}$").unwrap();
    for cp in 0u32..=0x10FFFF {
        let Some(c) = char::from_u32(cp) else { continue };
        let one = c.to_string();
        if unassigned.is_match(&one).unwrap() {
            continue;
        }
        let text = format!("A{c}b {c}");
        assert_eq!(heading_slug(&text), js_slug(&text, &strip, &spaces), "U+{cp:04X}");
    }
}
