//! A library search as Electron runs it: note-search.mjs `parseQuery`, and
//! native-index.mjs `search` (every note ranked here, the first `max_notes`
//! ordered as `localeCompare` orders their names, then their lines and
//! snippets), and library.js `markWords` for a note's shown name.

use crate::js::{self, is_ws};
use crate::search::{rank, search_note};
use crate::store::{Note, Store};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::sync::Arc;

pub const MAX_TERMS: usize = 8;
pub const MAX_TERM: usize = 100;
/// native-index.mjs `search` default.
pub const MAX_NOTES: usize = 50;
/// Maximum hits collected per note so expanding past 3 hits stays in-memory.
pub const MAX_HITS: usize = 50;
/// main.mjs `searchText` rejects longer queries (UTF-16 units).
pub const MAX_QUERY: usize = 200;

/// One line found: 1-based line, 1-based UTF-16 column of its first hit,
/// the section it is in ("" for a heading), and its snippet as text
/// segments, hits marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub line: u32,
    pub column: u32,
    pub section: String,
    pub heading: bool,
    pub snippet: Vec<(String, bool)>,
}

impl Hit {
    /// The snippet's text, trimmed (library.js `plain`).
    pub fn plain(&self) -> String {
        let all: String = self.snippet.iter().map(|(t, _)| t.as_str()).collect();
        js::trim(&all).to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteResult {
    pub path: String,
    pub name: String,
    pub title: Option<String>,
    pub name_hit: bool,
    pub count: u32,
    pub hits: Vec<Hit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    pub terms: Vec<String>,
    pub total: usize,
    pub results: Vec<NoteResult>,
}

/// note-search.mjs `parseQuery`: `/"([^"]+)"|(\S+)/g`, each term trimmed,
/// lower-cased and cut to MAX_TERM UTF-16 units; at most MAX_TERMS, no
/// repeats.
pub fn parse_query(query: &str) -> Vec<String> {
    let chars: Vec<(usize, char)> = query.char_indices().collect();
    let end_of = |j: usize| chars.get(j).map_or(query.len(), |c| c.0);
    let mut terms: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        if is_ws(c) {
            i += 1;
            continue;
        }
        let mut found = None;
        if c == '"' {
            if let Some(j) = (i + 1..chars.len()).find(|&j| chars[j].1 == '"') {
                if j > i + 1 {
                    found = Some((&query[end_of(i + 1)..chars[j].0], j + 1));
                }
            }
        }
        let (raw, next) = found.unwrap_or_else(|| {
            let mut j = i;
            while j < chars.len() && !is_ws(chars[j].1) {
                j += 1;
            }
            (&query[at..end_of(j)], j)
        });
        i = next;
        let term = cut16(&js::trim(raw).to_lowercase(), MAX_TERM);
        if !term.is_empty() && !terms.contains(&term) {
            terms.push(term);
        }
        if terms.len() >= MAX_TERMS {
            break;
        }
    }
    terms
}

/// `s.slice(0, max)` in UTF-16 units; a pair cut in half is left out.
fn cut16(s: &str, max: usize) -> String {
    let mut units = 0;
    let mut end = 0;
    for (b, c) in s.char_indices() {
        if units + c.len_utf16() > max {
            return s[..b].to_string();
        }
        units += c.len_utf16();
        end = b + c.len_utf8();
    }
    s[..end].to_string()
}

fn search_slice(
    notes: &[&Note],
    query: &str,
    max_notes: usize,
    max_hits: usize,
    order: impl Fn(&str, &str) -> Ordering,
) -> Results {
    let terms = parse_query(query);
    if terms.is_empty() {
        return Results { terms, total: 0, results: Vec::new() };
    }
    let mut candidates: Vec<(&Note, u32)> = notes
        .par_iter()
        .filter(|&&n| n.may_match(&terms))
        .filter_map(|&n| {
            let (_, lower) = n.load_text_and_lower()?;
            rank(&n.bare, &lower, &terms).map(|s| (n, s))
        })
        .collect();
    let total = candidates.len();
    if max_notes == 0 {
        return Results { terms, total, results: Vec::new() };
    }
    if total > max_notes {
        let mut scores: Vec<u32> = candidates.iter().map(|r| r.1).collect();
        let (_, &mut threshold, _) = scores.select_nth_unstable_by(max_notes - 1, |a, b| b.cmp(a));
        candidates.retain(|r| r.1 >= threshold);
    }
    candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| order(&a.0.name, &b.0.name))
            .then_with(|| order(&a.0.path, &b.0.path))
    });
    let shown: Vec<&Note> = candidates.into_iter().take(max_notes).map(|(n, _)| n).collect();
    let results = shown
        .par_iter()
        .filter_map(|&note| {
            let (text, lower) = note.load_text_and_lower()?;
            let found = search_note(&note.name, &text, &lower, &terms, max_hits)?;
            Some(NoteResult {
                path: note.path.clone(),
                name: note.name.clone(),
                title: note.title.clone(),
                name_hit: found.name_hit,
                count: found.count,
                hits: found
                    .hits
                    .into_iter()
                    .map(|h| Hit {
                        line: h.line,
                        column: h.column,
                        section: h.section,
                        heading: h.heading,
                        snippet: h
                            .snippet
                            .into_iter()
                            .map(|(u, mark)| (String::from_utf16_lossy(&u), mark))
                            .collect(),
                    })
                    .collect(),
            })
        })
        .collect();
    Results { terms, total, results }
}

/// native-index.mjs `search`: every note ranked, the candidates that can be
/// among the first `max_notes` ordered by score, then name and path as
/// `order` (localeCompare) orders them; lines and snippets for those shown.
pub fn search_notes(
    store: &Store,
    query: &str,
    max_notes: usize,
    max_hits: usize,
    order: impl Fn(&str, &str) -> Ordering,
) -> Results {
    let notes: Vec<&Note> = store.notes.values().map(Arc::as_ref).collect();
    search_slice(&notes, query, max_notes, max_hits, order)
}

pub fn search_snapshot(
    notes: &[Arc<Note>],
    query: &str,
    max_notes: usize,
    max_hits: usize,
    order: impl Fn(&str, &str) -> Ordering,
) -> Results {
    let refs: Vec<&Note> = notes.iter().map(Arc::as_ref).collect();
    search_slice(&refs, query, max_notes, max_hits, order)
}

/// library.js `markWords`: `text` cut into segments, the terms (lower case)
/// marked wherever they occur, case-insensitively; the earlier and then
/// longer one wins where two overlap.
pub fn mark_words(text: &str, terms: &[String]) -> Vec<(String, bool)> {
    // Lower-cased text and, for each of its bytes, the original char's start.
    let mut lower = String::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (b, c) in text.char_indices() {
        for l in c.to_lowercase() {
            lower.push(l);
            origin.extend(std::iter::repeat_n(b, l.len_utf8()));
        }
    }
    origin.push(text.len());
    let start = |at: usize| origin[at];
    let end = |at: usize| {
        if at == 0 {
            return 0;
        }
        let from = origin[at - 1];
        from + text[from..].chars().next().map_or(0, char::len_utf8)
    };
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for term in terms.iter().filter(|t| !t.is_empty()) {
        let mut at = 0;
        while let Some(p) = lower[at..].find(term.as_str()) {
            let s = at + p;
            ranges.push((s, s + term.len()));
            at = s + term.len();
        }
    }
    ranges.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut at = 0;
    for (a, b) in ranges {
        let (a, b) = (start(a), end(b));
        if a < at {
            continue;
        }
        if a > at {
            out.push((text[at..a].to_string(), false));
        }
        out.push((text[a..b].to_string(), true));
        at = b;
    }
    if at < text.len() || out.is_empty() {
        out.push((text[at..].to_string(), false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries() {
        assert_eq!(parse_query("  Proof  \"Main Theorem\" proof"), vec!["proof", "main theorem"]);
        assert_eq!(parse_query("\"open a\""), vec!["open a"]);
        assert_eq!(parse_query("\"\" x"), vec!["\"\"", "x"]);
        assert_eq!(parse_query("a\"b c\""), vec!["a\"b", "c\""]);
        assert_eq!(parse_query("1 2 3 4 5 6 7 8 9"), vec!["1", "2", "3", "4", "5", "6", "7", "8"]);
        assert_eq!(parse_query("\u{3000}中文\u{3000}检索"), vec!["中文", "检索"]);
        assert!(parse_query(" \t").is_empty());
        assert_eq!(parse_query(&"a".repeat(150))[0].len(), MAX_TERM);
    }

    #[test]
    fn marked_names() {
        let parts = mark_words("Proof of the Main Lemma", &["main".into(), "proof".into()]);
        assert_eq!(
            parts,
            vec![
                ("Proof".into(), true),
                (" of the ".into(), false),
                ("Main".into(), true),
                (" Lemma".into(), false)
            ]
        );
        let parts = mark_words("İx", &["x".into()]);
        assert_eq!(parts, vec![("İ".into(), false), ("x".into(), true)]);
        assert_eq!(mark_words("", &["x".into()]), vec![(String::new(), false)]);
    }

    #[test]
    fn textless_disk_backed_search_matches_in_memory_and_keeps_zero_text() {
        use crate::store::read_note_with;
        let dir = std::env::temp_dir().join(format!("marklore-textless-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let samples = [
            ("alpha_定理.md", "# 标题 Alpha\n\n第一段包含 定理 与 性能 architecture 说明。\n第二行 x 测试。"),
            ("beta.md", "# Beta\n\nOnly Latin architecture and Lemma proof here.\n"),
            ("gamma.md", "# 第三篇\n\n这里只有中文 定理 没有英文性能。\n"),
            ("z_single.md", "# Z\n\nq\n"),
        ];
        let mut mem_store = Store::default();
        let mut disk_loaded = Vec::new();
        for (name, body) in samples {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            let path_s = path.to_string_lossy().to_string();
            let mem_note = Note::new(&path_s, 0.0, body.to_string());
            mem_store.notes.insert(mem_note.key.clone(), Arc::new(mem_note));
            disk_loaded.push(read_note_with(&path_s, true, None, true));
        }
        let mut disk_store = Store::default();
        disk_store.apply(disk_loaded);
        assert!(disk_loaded_zero_text(&disk_store));

        for query in ["定理 性能", "architecture", "alpha", "q", "定理", "missing_xyz"] {
            let mem_res = search_notes(&mem_store, query, 50, 4, str::cmp);
            let disk_res = search_notes(&disk_store, query, 50, 4, str::cmp);
            assert_eq!(disk_res, mem_res, "query mismatch for {query:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);

        fn disk_loaded_zero_text(store: &Store) -> bool {
            let s = store.mem_stats();
            s.notes == 4 && s.text_bytes == 0 && s.lower_bytes == 0 && s.bloom_bytes > 0
        }
    }

    #[test]
    fn note_result_carries_leading_h1_title_for_regular_notes_only() {
        use crate::store::read_note_with;
        let dir = std::env::temp_dir().join(format!("marklore-title-idx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        let cases = [
            ("sub/front.md", "---\ntitle: ignored\n---\n\n# **Bold** Guide\n\nBody target.\n"),
            ("sub/setext.md", "Setext Title\n===\n\nBody target.\n"),
            ("sub/nohead.md", "Intro paragraph target.\n\n# Later Heading\n"),
            ("sub/_目录.md", "# Index Heading\n\n- [front](front.md) target\n"),
            ("sub/SUMMARY.md", "# Summary Heading\n\n- [setext](setext.md) target\n"),
        ];
        let mut mem_store = Store::default();
        let mut disk_loaded = Vec::new();
        for (rel, body) in cases {
            let path = dir.join(rel);
            std::fs::write(&path, body).unwrap();
            let path_s = path.to_string_lossy().to_string();
            let mem_note = Note::new(&path_s, 0.0, body.to_string());
            mem_store.notes.insert(mem_note.key.clone(), Arc::new(mem_note));
            disk_loaded.push(read_note_with(&path_s, true, None, false));
        }
        let mut disk_store = Store::default();
        disk_store.apply(disk_loaded);

        for store in [&mem_store, &disk_store] {
            let res = search_notes(store, "target", 50, 4, str::cmp);
            let titles: std::collections::HashMap<&str, Option<&str>> = res
                .results
                .iter()
                .map(|r| (r.name.as_str(), r.title.as_deref()))
                .collect();
            assert_eq!(titles["front.md"], Some("Bold Guide"));
            assert_eq!(titles["setext.md"], Some("Setext Title"));
            assert_eq!(titles["nohead.md"], None);
            assert_eq!(titles["_目录.md"], None);
            assert_eq!(titles["SUMMARY.md"], None);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
