//! desktop/note-search.mjs: ranking every note for a query, and the lines
//! and snippets of the notes shown. Terms come lower-cased from parseQuery.

use crate::fast;
use crate::js::{self, Offsets};
use crate::parse::{atx, fence_open};
use crate::snippet::{protected_spans, safe_window};
use fancy_regex::Regex;
use marklore_core::linktarget::ENDS_DESTINATION;
use memchr::memmem;
use std::sync::LazyLock;

const BEFORE: i64 = 24;
const WIDTH: i64 = 96;

static TABLE_ROW: LazyLock<Regex> = LazyLock::new(|| js::re(r"^\s*\|.*\|\s*$"));
static HEAD_MARK: LazyLock<Regex> = LazyLock::new(|| js::re(r"^\s{0,3}(?:#{1,6}\s+|>\s?)+"));
static LIST_MARK: LazyLock<Regex> =
    LazyLock::new(|| js::re(r"^\s*(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?"));
static IMAGE: LazyLock<Regex> = LazyLock::new(|| js::re(r"!\[([^\]\n]*)\]\([^)\n]*\)"));
static LINK: LazyLock<Regex> =
    LazyLock::new(|| js::re(&format!(r#"\[([^\]\n]*)\]\((<[^>\n]*>|[^){ENDS_DESTINATION}]*)(?:[ \t]+"[^"\n]*")?\)"#)));
static TAG: LazyLock<Regex> = LazyLock::new(|| js::re_i(r"<\/?[a-z][^>\n]*>"));
static TICKS: LazyLock<Regex> = LazyLock::new(|| js::re(r"`+"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| js::re(r"\s+"));
static ANGLE: LazyLock<Regex> = LazyLock::new(|| js::re(r"^<|>$"));

fn image_line_caption_readable(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.contains("![")
        && !trimmed.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"<img"))
    {
        return None;
    }
    let blocks = marklore_core::read::parse_blocks(trimmed);
    if blocks.len() != 1 {
        return None;
    }
    let line = marklore_core::imglayout::line_of(&blocks[0])?;
    if !line
        .images
        .iter()
        .any(|img| img.title.as_deref().is_some_and(|t| !t.trim().is_empty()))
    {
        return None;
    }
    let parts: Vec<&str> = line
        .images
        .iter()
        .filter_map(|img| {
            img.title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .or_else(|| {
                    let alt = img.alt.trim();
                    (!alt.is_empty()).then_some(alt)
                })
        })
        .collect();
    Some(parts.join(" "))
}

fn readable_segment(line: &str, targets: bool) -> String {
    let text = js::replace_all(&HEAD_MARK, line, "");
    let text = js::replace_all(&LIST_MARK, &text, "");
    if let Some(cap) = image_line_caption_readable(&text) {
        let out = js::replace_all(&SPACES, &cap, " ");
        return js::trim(&out).to_string();
    }
    let text = IMAGE.replace_all(&text, "$1").into_owned();
    let text = LINK
        .replace_all(&text, |c: &fancy_regex::Captures<str>| {
            if targets {
                let href = js::replace_all(&ANGLE, &c[2], "");
                let shown = js::decode_uri(&href, ";/?:@&=+$,#").unwrap_or(href);
                format!("{} ({shown})", &c[1])
            } else {
                c[1].to_string()
            }
        })
        .into_owned();
    let text = js::replace_all(&TAG, &text, "");
    // Emphasis markers go outside formulas only.
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let plain = |part: &str| {
        let p = fast::remove(part, &fast::strong_marks(part));
        let p = fast::remove(&p, &fast::em_marks(&p));
        js::replace_all(&TICKS, &p, "")
    };
    for (a, b) in fast::math(&text) {
        out.push_str(&plain(&text[last..a]));
        out.push_str(&text[a..b]);
        last = b;
    }
    out.push_str(&plain(&text[last..]));
    let out = js::replace_all(&SPACES, &out, " ");
    js::trim(&out).to_string()
}

/// What a line reads as once rendered (note-search.mjs `readable`).
pub fn readable(line: &str, targets: bool) -> String {
    if TABLE_ROW.is_match(line).unwrap() {
        let t = js::trim(line);
        let inner = &t[1..t.len() - 1];
        // split(/(?<!\\)\|/)
        let mut cells = Vec::new();
        let mut from = 0;
        let b = inner.as_bytes();
        for (i, &c) in b.iter().enumerate() {
            if c == b'|' && (i == 0 || b[i - 1] != b'\\') {
                cells.push(&inner[from..i]);
                from = i + 1;
            }
        }
        cells.push(&inner[from..]);
        return cells
            .into_iter()
            .map(|c| readable_segment(js::trim(c), targets))
            .filter(|c| !c.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
    }
    readable_segment(line, targets)
}

/// Every [start, end) (UTF-16) where a term occurs in lower-cased text, in
/// order and without overlaps.
fn occurrences(lower: &str, terms: &[String]) -> Vec<(i64, i64)> {
    let offsets = Offsets::new(lower);
    let mut found = Vec::new();
    for term in terms {
        let mut at = 0;
        while let Some(p) = memmem::find(&lower.as_bytes()[at..], term.as_bytes()) {
            let s = at + p;
            found.push((offsets.at(s), offsets.at(s + term.len())));
            at = s + term.len();
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for r in found {
        if merged.last().is_none_or(|m| r.0 >= m.1) {
            merged.push(r);
        }
    }
    merged
}

pub type Part = (Vec<u16>, bool);

fn snippet(text: &str, ranges: &[(i64, i64)]) -> Vec<Part> {
    let u = js::utf16(text);
    let len = u.len() as i64;
    let mut start = 0;
    let mut end = len;
    if len > WIDTH {
        if let Some(&first) = ranges.first() {
            start = (first.0 - BEFORE).max(0);
            end = len.min(start + WIDTH);
            start = start.min(end - WIDTH).max(0);
            (start, end) = safe_window(len, start, end, first, 240, &protected_spans(text));
        }
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut at = start;
    for &(from, to) in ranges {
        if to <= start || from >= end {
            continue;
        }
        let a = from.max(start);
        let b = to.min(end);
        if a > at {
            parts.push((js::slice16(&u, at, a).to_vec(), false));
        }
        parts.push((js::slice16(&u, a, b).to_vec(), true));
        at = b;
    }
    if at < end {
        parts.push((js::slice16(&u, at, end).to_vec(), false));
    }
    if start > 0 {
        parts.insert(0, (js::utf16("…"), false));
    }
    if end < len {
        parts.push((js::utf16("…"), false));
    }
    parts
}

/// The name without ".md" or ".markdown", lower-cased.
pub fn bare_name(name: &str) -> String {
    let l = name.to_ascii_lowercase();
    let cut = if l.ends_with(".md") {
        name.len() - 3
    } else if l.ends_with(".markdown") {
        name.len() - 9
    } else {
        name.len()
    };
    name[..cut].to_lowercase()
}

/// note-search.mjs `rank`: None when a term is missing.
pub fn rank(bare: &str, lower: &str, terms: &[String]) -> Option<u32> {
    if terms.is_empty()
        || !terms
            .iter()
            .all(|t| bare.contains(t.as_str()) || memmem::find(lower.as_bytes(), t.as_bytes()).is_some())
    {
        return None;
    }
    let bytes = lower.as_bytes();
    let mut count = 0u32;
    let mut headings: Vec<usize> = Vec::new();
    for term in terms {
        let finder = memmem::Finder::new(term.as_bytes());
        let mut at = 0;
        while count < 200 {
            let Some(p) = finder.find(&bytes[at..]) else { break };
            let s = at + p;
            count += 1;
            let line = memchr::memrchr(b'\n', &bytes[..=s]).map_or(0, |x| x + 1);
            if bytes.get(line) == Some(&b'#') && !headings.contains(&line) {
                headings.push(line);
            }
            at = s + term.len();
        }
    }
    let name_hit = terms.iter().all(|t| bare.contains(t.as_str()));
    Some(if name_hit { 1000 } else { 0 } + headings.len() as u32 * 20 + count.min(100))
}

pub struct Hit {
    pub line: u32,
    pub column: u32,
    pub section: String,
    pub heading: bool,
    pub snippet: Vec<Part>,
}

pub struct Found {
    pub name_hit: bool,
    pub count: u32,
    pub hits: Vec<Hit>,
}

fn stack_section(stack: &[(usize, String, bool)]) -> String {
    let slice = if stack.len() > 1 && stack[0].2 {
        &stack[1..]
    } else {
        stack
    };
    slice
        .iter()
        .map(|(_, t, _)| t.as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" › ")
}

/// note-search.mjs `searchNote`: None when a term is missing.
pub fn search_note(name: &str, text: &str, lower_text: &str, terms: &[String], max_hits: usize) -> Option<Found> {
    let bare = bare_name(name);
    if terms.is_empty()
        || !terms
            .iter()
            .all(|t| bare.contains(t.as_str()) || memmem::find(lower_text.as_bytes(), t.as_bytes()).is_some())
    {
        return None;
    }
    let title_line = marklore_core::treeops::leading_heading(text).map(|h| h.line);
    let mut hits: Vec<(Hit, usize)> = Vec::new();
    let mut fence: Option<String> = None;
    let mut stack: Vec<(usize, String, bool)> = Vec::new();
    let mut count = 0u32;
    for (i, line) in marklore_core::properties::split_lines(text).into_iter().enumerate() {
        let open = fence_open(line);
        let open = open.as_ref().map(|c| c.get(1).unwrap().as_str());
        let mut heading: Option<(usize, String, bool)> = None;
        if let Some(f) = &fence {
            if let Some(o) = open {
                if o.as_bytes()[0] == f.as_bytes()[0] && o.len() >= f.len() {
                    fence = None;
                }
            }
        } else if let Some(o) = open {
            fence = Some(o.to_string());
        } else if let Some(c) = atx(line) {
            let level = c.get(1).unwrap().as_str().len();
            let htext = readable(c.get(2).map_or("", |m| m.as_str()), false);
            let is_title = level == 1 && title_line == Some(i);
            heading = Some((level, htext, is_title));
        }
        let lower = line.to_lowercase();
        let push_heading = |stack: &mut Vec<(usize, String, bool)>, heading: Option<(usize, String, bool)>| {
            if let Some((level, htext, is_title)) = heading {
                while stack.last().is_some_and(|(l, _, _)| *l >= level) {
                    stack.pop();
                }
                if !htext.is_empty() {
                    stack.push((level, htext, is_title));
                }
            }
        };
        if !terms.iter().any(|t| lower.contains(t.as_str())) {
            push_heading(&mut stack, heading);
            continue;
        }
        let raw = occurrences(&lower, terms);
        count += raw.len() as u32;
        let shown = readable(line, false);
        let mut display = shown;
        let mut ranges = occurrences(&display.to_lowercase(), terms);
        if ranges.is_empty() {
            display = readable(line, true);
            ranges = occurrences(&display.to_lowercase(), terms);
        }
        if ranges.is_empty() {
            display = js::trim(line).to_string();
            ranges = occurrences(&display.to_lowercase(), terms);
        }
        let distinct = terms.iter().filter(|t| lower.contains(t.as_str())).count();
        hits.push((
            Hit {
                line: i as u32 + 1,
                column: raw[0].0 as u32 + 1,
                section: if heading.is_some() { String::new() } else { stack_section(&stack) },
                heading: heading.is_some(),
                snippet: snippet(&display, &ranges),
            },
            distinct,
        ));
        push_heading(&mut stack, heading);
    }
    let name_hit = terms.iter().all(|t| bare.contains(t.as_str()));
    hits.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.line.cmp(&b.0.line)));
    hits.truncate(max_hits);
    hits.sort_by(|a, b| a.0.line.cmp(&b.0.line));
    Some(Found {
        name_hit,
        count,
        hits: hits.into_iter().map(|(h, _)| h).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_lines() {
        assert_eq!(readable("## A **bold** [link](x.md) `code`", false), "A bold link code");
        assert_eq!(readable("| a | b |", false), "a · b");
        assert_eq!(readable("$a_i^*$ and *em*", false), "$a_i^*$ and em");
        assert_eq!(readable("[x](a%20b.md)", true), "x (a b.md)");
    }

    #[test]
    fn ranking() {
        let terms = vec!["proof".to_string()];
        let text = "# proof\n\nproof and proof";
        assert_eq!(rank("note", &text.to_lowercase(), &terms), Some(20 + 3));
        assert_eq!(rank("proof", &text.to_lowercase(), &terms), Some(1000 + 20 + 3));
        assert_eq!(rank("x", "y", &terms), None);
    }

    #[test]
    fn nested_section_breadcrumbs_exclude_leading_h1_and_pop_siblings() {
        let text = [
            "# Title",
            "",
            "top match",
            "",
            "## Part 1",
            "",
            "first match",
            "",
            "## Part 2",
            "",
            "### Part 2.1",
            "",
            "deep match",
            "",
            "### Part 2.2",
            "",
            "sibling match",
            "",
            "## Part 3",
            "",
            "reset match",
        ]
        .join("\n");
        let found = search_note("Note.md", &text, &text.to_lowercase(), &["match".into()], 20).unwrap();
        let sections: Vec<&str> = found.hits.iter().map(|h| h.section.as_str()).collect();
        assert_eq!(
            sections,
            vec!["Title", "Part 1", "Part 2 › Part 2.1", "Part 2 › Part 2.2", "Part 3"]
        );

        let no_h1 = "## Parent\n\n### Child\n\nhit here\n";
        let found2 = search_note("Plain.md", no_h1, &no_h1.to_lowercase(), &["hit".into()], 10).unwrap();
        assert_eq!(found2.hits[0].section, "Parent › Child");
    }

    #[test]
    fn readable_and_search_include_block_image_captions_only() {
        assert_eq!(readable("![alt](x.png \"图注一\")", false), "图注一");
        assert_eq!(readable("<img src=\"x.png\" alt=\"alt\" title=\"HTML 图注\">", false), "HTML 图注");
        assert_eq!(readable("<p align=\"right\"><img src=\"x.png\" title=\"右对齐\"></p>", false), "右对齐");
        assert_eq!(readable("![a](a.png \"图一\") ![b](b.png \"图二\")", false), "图一 图二");
        assert_eq!(readable("- ![a](a.png \"列表图注\")", false), "列表图注");
        assert_eq!(readable("| ![a](a.png \"单元格图注\") | 说明 |", false), "单元格图注 · 说明");
        assert_eq!(readable("![only alt](x.png)", false), "only alt");
        assert_eq!(readable("文字 ![icon](x.svg \"tip\") 结尾", false), "文字 icon 结尾");

        let note = "# 标题\n\n![alt](a.png \"光学实验结果\")\n";
        let found = search_note("Note.md", note, &note.to_lowercase(), &["光学实验".into()], 10).unwrap();
        assert_eq!(found.hits.len(), 1);
        let snippet_text: String = found.hits[0]
            .snippet
            .iter()
            .map(|(u, _)| String::from_utf16_lossy(u))
            .collect();
        assert_eq!(snippet_text, "光学实验结果");
        assert!(found.hits[0].snippet.iter().any(|(_, hit)| *hit));
    }
}
