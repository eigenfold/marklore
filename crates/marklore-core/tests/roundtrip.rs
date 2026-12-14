//! ARCHITECTURE.md L2 and L3: open → save is byte-identical, and an edit changes bytes
//! only inside the edited block. `quiet-traps.md` holds exactly what Quiet.md
//! rewrote in a real-library test (HTML anchors, `$$` blocks, tables with `$a|b$`,
//! list indents and markers, backslashes in formulas).

use marklore_core::{Block, Document, Inline, ListItem, Marks, round_trips};

const FIXTURES: &[(&str, &str)] = &[
    ("rich-mixed.md", include_str!("fixtures/rich-mixed.md")),
    ("quiet-traps.md", include_str!("fixtures/quiet-traps.md")),
];

fn variants(src: &str) -> Vec<(String, String)> {
    vec![
        ("as is".into(), src.to_string()),
        ("CRLF".into(), src.replace('\n', "\r\n")),
        ("BOM".into(), format!("\u{feff}{src}")),
        ("no final newline".into(), src.trim_end().to_string()),
        ("extra blank lines".into(), src.replace("\n\n", "\n\n\n")),
    ]
}

#[test]
fn every_fixture_round_trips_byte_for_byte() {
    for (name, src) in FIXTURES {
        for (how, text) in variants(src) {
            let saved = Document::open(&text).save();
            assert!(saved == text, "{name} ({how}) changed on open/save:\n--- saved ---\n{saved}\n--- source ---\n{text}");
        }
    }
}

#[test]
fn blank_and_tiny_notes_round_trip() {
    for src in ["", "\n", "\n\n\n", "a", "# t", "$$x$$", "- a", "<div>x</div>", "---\na: 1\n---\n"] {
        assert!(round_trips(src), "{src:?}");
    }
}

/// The byte range where `a` and `b` differ (common prefix and suffix cut).
fn diff_range(a: &str, b: &str) -> (usize, usize, usize) {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut p = 0;
    while p < ab.len() && p < bb.len() && ab[p] == bb[p] {
        p += 1;
    }
    let mut s = 0;
    while s < ab.len() - p && s < bb.len() - p && ab[ab.len() - 1 - s] == bb[bb.len() - 1 - s] {
        s += 1;
    }
    (p, ab.len() - s, bb.len() - s)
}

fn find(doc: &Document, pred: impl Fn(&Block) -> bool) -> usize {
    doc.blocks.iter().position(|e| pred(&e.block)).expect("block not found")
}

fn paragraph_starting(doc: &Document, start: &str) -> usize {
    find(doc, |b| matches!(b, Block::Paragraph(i) if marklore_core::model::plain(i).starts_with(start)))
}

#[test]
fn editing_a_word_changes_only_that_spot() {
    let src = include_str!("fixtures/quiet-traps.md");
    let mut doc = Document::open(src);
    let i = paragraph_starting(&doc, "结尾一段");
    if let Block::Paragraph(inl) = &mut doc.blocks[i].block {
        if let Some(Inline::Text { text, .. }) = inl.first_mut() {
            *text = text.replace("结尾一段", "最后一段");
        }
    }
    let saved = doc.save();
    let (from, to_src, to_saved) = diff_range(src, &saved);
    assert_eq!(&src[from..to_src], "结尾");
    assert_eq!(&saved[from..to_saved], "最后");
    // The block kept its own `__粗体__` (not rewritten as `**粗体**`).
    assert!(saved.contains("结尾一段".replace("结尾", "最后").as_str()) && saved.contains("__粗体__"));
}

#[test]
fn editing_a_formula_keeps_single_backslashes() {
    let src = include_str!("fixtures/quiet-traps.md");
    let mut doc = Document::open(src);
    let i = paragraph_starting(&doc, "把光标放在");
    if let Block::Paragraph(inl) = &mut doc.blocks[i].block {
        for x in inl.iter_mut() {
            if let Inline::Math { tex, .. } = x {
                if tex == r"\alpha" {
                    *tex = r"\gamma".to_string();
                }
            }
        }
    }
    let saved = doc.save();
    assert_eq!(saved, src.replacen(r"$\alpha$中文", r"$\gamma$中文", 1));
}

#[test]
fn adding_a_list_item_leaves_other_blocks_alone() {
    let src = include_str!("fixtures/quiet-traps.md");
    let mut doc = Document::open(src);
    let i = find(&doc, |b| matches!(b, Block::List { start: None, .. }));
    if let Block::List { items, .. } = &mut doc.blocks[i].block {
        items.push(ListItem::new(
            None,
            vec![Block::Paragraph(vec![Inline::Text { text: "第三项".into(), marks: Marks::default() }])],
        ));
    }
    let saved = doc.save();
    assert_eq!(saved, src.replacen("  - 嵌套的一项\n", "  - 嵌套的一项\n- 第三项\n", 1));
    for keep in ["<a id=\"anchor-1\"></a>", "| $a|b$ | 管道 |", "3) 第三条", "1.  宽一点的编号", "$$\n\\int_0^1"] {
        assert!(saved.contains(keep), "lost {keep:?}");
    }
}

#[test]
fn a_new_block_is_written_and_separated() {
    let src = "# t\n\nfirst\n";
    let mut doc = Document::open(src);
    doc.blocks.insert(
        1,
        marklore_core::Entry {
            block: Block::Paragraph(vec![Inline::Text { text: "new *x*".into(), marks: Marks::default() }]),
            origin: None,
        },
    );
    assert_eq!(doc.save(), "# t\n\nnew \\*x\\*\n\nfirst\n");
}

#[test]
fn removing_a_block_keeps_the_rest() {
    let src = "a\n\nb\n\nc\n";
    let mut doc = Document::open(src);
    doc.blocks.remove(1);
    assert_eq!(doc.save(), "a\n\nc\n");
}
