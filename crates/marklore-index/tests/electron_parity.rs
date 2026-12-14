//! Library search checked against Electron's own desktop/note-search.mjs:
//! `electron-expected.txt` is what its `searchNotes` gives for each query
//! in `queries.tsv` over the notes in `fixture/` (run under Electron's node,
//! maxHits 4 as main.mjs asks), printed as `print` prints here.

use marklore_core::collate::locale_compare;
use marklore_index::query::{search_notes, Results};
use marklore_index::store::{Note, Store};
use std::path::Path;
use std::sync::Arc;

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir.join(rel)).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if e.file_type().unwrap().is_dir() {
            walk(dir, &r, out);
        } else if name.ends_with(".md") {
            let text = std::fs::read_to_string(dir.join(&r)).unwrap();
            out.push((r, text.trim_start_matches('\u{feff}').to_string()));
        }
    }
}

fn print(query: &str, max: usize, found: &Results, out: &mut Vec<String>) {
    out.push(format!("## {query} max={max}"));
    out.push(format!("terms: {}", found.terms.join(" | ")));
    out.push(format!("total: {}", found.total));
    for r in &found.results {
        out.push(format!("{} name_hit={} count={}", r.path, r.name_hit, r.count));
        for h in &r.hits {
            let snippet: String = h
                .snippet
                .iter()
                .map(|(t, m)| if *m { format!("[[{t}]]") } else { t.clone() })
                .collect();
            out.push(format!(
                "  {}:{} h={} s={} | {snippet}",
                h.line,
                h.column,
                u8::from(h.heading),
                h.section
            ));
        }
    }
}

#[test]
fn searches_as_electron() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    walk(&here.join("fixture"), "", &mut files);
    let mut store = Store::default();
    for (path, text) in files {
        let note = Note::searchable(&path, 0.0, text);
        store.notes.insert(note.key.clone(), Arc::new(note));
    }
    let queries = std::fs::read_to_string(here.join("queries.tsv")).unwrap();
    let mut out = Vec::new();
    for line in queries.lines().filter(|l| !l.trim().is_empty()) {
        let (max, query) = line.split_once('\t').unwrap();
        let max: usize = max.parse().unwrap();
        let found = search_notes(&store, query, max, 4, locale_compare);
        print(query, max, &found, &mut out);
    }
    let expected = std::fs::read_to_string(here.join("electron-expected.txt")).unwrap();
    let got = out.join("\n") + "\n";
    for (i, (g, e)) in got.lines().zip(expected.lines()).enumerate() {
        assert_eq!(g, e, "line {}", i + 1);
    }
    assert_eq!(got.lines().count(), expected.lines().count());
}
