//! ARCHITECTURE.md L13: checks the core against real notes where they live, read-only,
//! and prints counts only (no note text, no paths unless `--names`).
//!
//! roundtrip-check <folder>... [--names] [--edits]
//!
//! For every `.md` file: does open → save give the file back byte for byte;
//! can every block be kept (editable); and for every block, does writing it
//! from the tree read back as the same block (how well an edited block of
//! that kind would be written).
//!
//! `--edits` (gate case G5): in every note that round-trips, types a character
//! at the end of the first text of up to 40 blocks, one at a time, in memory:
//! saving may change only that block's own bytes, the result reads back as
//! one note that round-trips, and deleting the character again gives the file
//! back byte for byte. Nothing is written to disk.
//! One exception is Electron's own rule, kept on purpose: an edited block whose
//! text starts with `<` is followed by a blank line (`src/rich/markdown.js`,
//! write: HTML goes on to the next blank line), so a single line break after
//! it becomes a blank line; such cases are listed as failures with their gap.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use marklore_core::write::{checked, reads_as, write_with};
use marklore_core::edit::{Caret, TextPath};
use marklore_core::{Block, Document};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")) {
            out.push(p);
        }
    }
}

fn kind(b: &Block) -> &'static str {
    match b {
        Block::Paragraph(_) => "paragraph",
        Block::Heading { .. } => "heading",
        Block::List { .. } => "list",
        Block::MathDisplay { .. } => "math",
        Block::Quote(_) => "quote",
        Block::Details { .. } => "details",
        Block::Columns(_) => "columns",
        Block::Raw { .. } => "raw",
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let names = args.iter().any(|a| a == "--names");
    let edits = args.iter().any(|a| a == "--edits");
    let cjk_emphasis = args.iter().any(|a| a == "--cjk-emphasis");
    marklore_core::read::set_cjk_emphasis(cjk_emphasis);
    let mut ed = EditStats::default();
    let mut files = Vec::new();
    for a in args.iter().filter(|a| !a.starts_with("--")) {
        let p = Path::new(a);
        if p.is_file() {
            files.push(p.to_path_buf());
        } else {
            walk(p, &mut files);
        }
    }
    let t0 = Instant::now();
    let (mut total, mut exact, mut editable, mut unreadable, mut bytes) = (0, 0, 0, 0, 0usize);
    // kind -> (blocks, written back as itself unescaped-or-escaped, plain writing reads back)
    let mut per_kind: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    let mut failed = Vec::new();
    for f in &files {
        let Ok(src) = marklore_core::library::read_text_capped(f) else {
            unreadable += 1;
            continue;
        };
        total += 1;
        bytes += src.len();
        let doc = Document::open(&src);
        if doc.save() == src {
            exact += 1;
            if edits {
                edit_check(&doc, &src, &mut ed, names.then_some(f.as_path()));
            }
        } else {
            failed.push(f.clone());
        }
        if doc.editable() {
            editable += 1;
        }
        for s in doc.slots() {
            let e = per_kind.entry(kind(&s.node)).or_default();
            e.0 += 1;
            if checked(&s.node).is_some() {
                e.1 += 1;
            }
            if reads_as(&write_with(&s.node, false), &s.node) {
                e.2 += 1;
            }
        }
    }
    let ms = t0.elapsed().as_millis();
    println!("notes {total} ({} MB), unreadable {unreadable}, {ms} ms", bytes / 1_000_000);
    println!("open+save byte-identical: {exact} / {total}");
    println!("every block kept (editable): {editable} / {total}");
    println!("blocks by kind: count, written from the tree reads back (escaped if needed), plain writing reads back");
    for (k, (n, ok, plain)) in &per_kind {
        println!("  {k:<10} {n:>7}  {ok:>7} ({:.1}%)  {plain:>7}", 100.0 * *ok as f64 / (*n).max(1) as f64);
    }
    if edits {
        println!(
            "G5 edits: {} typed in {} notes; only the edited block changed: {}; reads back and round-trips: {}; deleting it gives the file back: {}",
            ed.tried, ed.notes, ed.contained, ed.reopened, ed.reverted
        );
        for (k, n) in &ed.failed_by_kind {
            println!("  G5 failures in {k} blocks: {n}");
        }
    }
    if names {
        for f in &failed {
            println!("not identical: {}", f.display());
        }
    } else if !failed.is_empty() {
        println!("{} not identical (run with --names to list them)", failed.len());
    }
}

#[derive(Default)]
struct EditStats {
    notes: usize,
    tried: usize,
    contained: usize,
    reopened: usize,
    reverted: usize,
    failed_by_kind: BTreeMap<&'static str, usize>,
}

/// G5 on one note (see the module comment). `name` set: failures are listed
/// by file and block number, never with note text.
fn edit_check(doc: &Document, src: &str, st: &mut EditStats, name: Option<&Path>) {
    // Where each block's own text lies in `src`: the lead comes first, then
    // every block's text and the gap after it.
    let slots = doc.slots();
    let body: usize = slots.iter().map(|s| s.text.as_deref().map_or(0, str::len) + s.gap.len()).sum();
    let mut at = src.len() - body;
    let mut spans = Vec::with_capacity(slots.len());
    for s in slots {
        let len = s.text.as_deref().map_or(0, str::len);
        spans.push(at..at + len);
        at += len + s.gap.len();
    }
    let with_text: Vec<usize> = (0..doc.blocks.len()).filter(|&b| !doc.text_paths_in(b).is_empty()).collect();
    if with_text.is_empty() {
        return;
    }
    st.notes += 1;
    let step = with_text.len().div_ceil(40);
    const TYPED: &str = "\u{4e2d}";
    for &b in with_text.iter().step_by(step) {
        st.tried += 1;
        let path: TextPath = doc.text_paths_in(b)[0].clone();
        let Some(flat) = doc.flat(&path) else { continue };
        let mut d = doc.clone();
        let caret = Caret { path: path.clone(), at: flat.text.len() };
        let after = d.insert_text(&caret, TYPED);
        let saved = d.save();
        let prefix = src.bytes().zip(saved.bytes()).take_while(|(a, b)| a == b).count();
        let suffix = src.bytes().rev().zip(saved.bytes().rev()).take_while(|(a, b)| a == b).count();
        let span = doc.blocks[b].origin.and_then(|k| spans.get(k).cloned());
        let contained = span.as_ref().is_some_and(|s| prefix >= s.start && suffix >= src.len() - s.end);
        let reopened = {
            let again = Document::open(&saved);
            again.save() == saved && saved.contains(TYPED)
        };
        d.delete_range(&path, caret.at, after.at);
        let reverted = d.save() == src;
        st.contained += usize::from(contained);
        st.reopened += usize::from(reopened);
        st.reverted += usize::from(reverted);
        if !(contained && reopened && reverted) {
            *st.failed_by_kind.entry(kind(&doc.blocks[b].block)).or_default() += 1;
            if let Some(n) = name {
                // Structure only: where the change starts and ends relative
                // to the block, the whitespace gap after it, whether the
                // block starts with `<`.
                let (start, end) = span.clone().map_or((0, 0), |s| (s.start, s.end));
                let gap = doc.blocks[b].origin.map(|k| slots[k].gap.clone()).unwrap_or_default();
                let lt = src[start..end].starts_with('<');
                println!(
                    "G5 failed: {} block {b} (contained {contained}, reopened {reopened}, reverted {reverted}; change from {:+} to {:+} bytes around the block, gap {gap:?}, starts with < {lt})",
                    n.display(),
                    prefix as i64 - start as i64,
                    (src.len() - suffix) as i64 - end as i64,
                );
            }
        }
    }
}
