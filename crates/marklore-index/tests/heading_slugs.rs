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
fn index_matches_html_anchors_rule_table() {
    let table = include_str!("../../marklore-core/tests/fixtures/rules/html-anchors.tsv");
    for row in table.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        let line: u32 = cols[2].parse().unwrap();
        let want: Vec<(&str, u32)> = cols[3]
            .split(' ')
            .filter(|t| *t != "-")
            .map(|t| (t.split('>').next().unwrap(), line))
            .collect();
        let parsed = parse_note(&cols[1].replace("␊", "\n"), "n.md");
        let got: Vec<(&str, u32)> =
            parsed.anchors.iter().filter(|a| !a.heading_kind).map(|a| (a.id.as_str(), a.line)).collect();
        assert_eq!(got, want, "{}", cols[0]);
        assert!(want.iter().all(|(id, _)| parsed.has_anchor(id)), "{}", cols[0]);
        if cols[4] != "-" {
            assert!(!parsed.has_anchor(cols[4]), "{}: unexpected {}", cols[0], cols[4]);
        }
        // Hand-written legacy entity spelling must resolve to its element.
        if cols[6] != "-" {
            let old_name = cols[6].split('>').next().unwrap();
            assert!(parsed.has_anchor(old_name), "{}: missing old {old_name}", cols[0]);
        }
    }
}

#[test]
fn index_matches_html_places_rule_table() {
    let table = include_str!("../../marklore-core/tests/fixtures/rules/html-places.tsv");
    for row in table.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        let (what, md, entries_raw) = (cols[0], cols[1].replace("␊", "\n"), cols[6]);
        let parsed = parse_note(&md, "n.md");
        let got: Vec<String> = parsed
            .anchors
            .iter()
            .filter(|a| !a.heading_kind)
            .map(|a| {
                format!(
                    "{}@{}|{}|{}",
                    a.id,
                    a.line,
                    a.heading.as_deref().unwrap_or(""),
                    String::from_utf16_lossy(&a.label)
                )
            })
            .collect();
        let want: Vec<&str> = entries_raw.split(';').collect();
        assert_eq!(got, want, "{what}");
    }
}

#[test]
fn index_matches_heading_anchors_rule_table() {
    let table = include_str!("../../marklore-core/tests/fixtures/rules/heading-anchors.tsv");
    let mut parts = Vec::new();
    let mut want = Vec::new();
    let mut legacies = Vec::new();
    let mut ambigs = Vec::new();
    for line in table.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        let md = cols[1].replace("␊", "\n").replace("<BOM>", "\u{feff}");
        let start_line: u32 = cols[2].split('-').next().unwrap().parse().unwrap();
        parts.push(md);
        want.push((cols[3].to_string(), start_line));
        for old in [cols[4], cols[5], cols[6]] {
            if let Some(target) = old.strip_prefix("shadow:") {
                legacies.push(target.to_string());
            } else if old != "-" && old != "none" {
                legacies.push(old.to_string());
            }
        }
        if cols[7] != "-" {
            ambigs.push(cols[7].to_string());
        }
    }
    let src = format!("{}\n\n[r]: bar.md\n[Logo]: logo.png\n\n[^1]: x\n", parts.join("\n\n"));
    let parsed = parse_note(&src, "n.md");
    let got: Vec<(String, u32)> = parsed
        .anchors
        .iter()
        .filter(|a| a.heading_kind)
        .map(|a| (a.id.clone(), a.line))
        .collect();
    assert_eq!(got, want, "index heading ids and lines");
    for old in legacies {
        assert!(parsed.has_anchor(&old), "index has_anchor missing {old}");
    }
    for amb in ambigs {
        assert!(!parsed.has_anchor(&amb), "index has_anchor accepted ambiguous {amb}");
    }
    assert!(!parsed.has_anchor("x-y"), "bare `<` must not eat text before HTML tag");

    // Lone-CR quote headings preserve line numbers.
    let cr_parsed = parse_note("> Alpha\r> Beta\r> ---\r\r>     ## Fake\r>\r> ## Target\r", "cr.md");
    let cr_got: Vec<(&str, u32)> = cr_parsed
        .anchors
        .iter()
        .filter(|a| a.heading_kind)
        .map(|a| (a.id.as_str(), a.line))
        .collect();
    assert_eq!(cr_got, vec![("alpha-beta", 1), ("target", 7)]);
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

#[test]
fn links_in_headings_of_quotes_and_lists_are_kept() {
    let parsed = parse_note("- ## One [x](b.md)\n\n> ## Two [y](c.md)\n", "n.md");
    let targets: Vec<_> = parsed.links.iter().map(|l| marklore_index::paths::basename(&l.target)).collect();
    assert_eq!(targets, ["b.md", "c.md"]);
}
