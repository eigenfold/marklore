use marklore_core::edit::{Caret, TextPath};
use marklore_core::{
    Block, Document, RawKind, codeblock, footnotes, imglayout, properties, rawview, table,
};

const ALL_CONSTRUCTS_LF: &str = r#"---
title: CRLF Parity Note
tags:
  - alpha
  - beta
---

# Top Heading

Intro paragraph with a [reference link][ref] and `inline code` and $x + y$.

## Nested Folds

<details>
<summary><span style="color:#c00">Outer Summary</span></summary>

Outer body paragraph.

<details>
<summary>Inner Plot</summary>

![fig](<img dir/a b.png>)
Caption directly below image.

</details>

- item in fold

</details>

<details open>
<summary>Already Open</summary>

Open fold body.

</details>

## Lists and Tasks

- plain item one
- <details>
  <summary>List Fold</summary>

  List fold body.

  </details>
- plain item two

- [ ] unchecked task
- [x] checked task

## Table

| Left | Center | Right |
| :--- | :---: | ---: |
| **bold** | $a|b$ | pipe \| ok |
| `code` | *em* | plain |

## Display Math

$$e = mc^2$$

$$
a = 1 \\
b = 2
$$

## Code Blocks

```rust
fn main() {
    println!("hello");
}
```

    let indented = 1;
    let second = 2;

## Columns

<div class="columns">
<div class="column" data-width="55%">

Left column paragraph.

</div>
<div class="column" data-width="45%">

Right column text.

![right](<img dir/b.png>)

</div>
</div>

## Raw HTML Blocks

<div align="center">Centered <b>bold</b> HTML</div>

<pre>
code 1
code 2
</pre>

<!-- hidden comment -->

<p align="center">
<img src="img dir/a b.png" width="120">
<img src="img dir/b.png" width="120">
</p>

## Footnotes and References

Paragraph with footnote[^fn1] and inline^[inline note].

[^fn1]: First paragraph of footnote.

    Second paragraph of footnote.

[ref]: https://example.com "Example"

Paragraph after reference definition.

## Blockquote

> Quoted intro.
>
> <details>
> <summary>Quoted fold</summary>
>
> Quoted fold body.
>
> </details>
"#;

fn strip_cr(s: &str) -> String {
    s.replace('\r', "")
}

fn diff_blocks(path: &str, lf: &[Block], crlf: &[Block], diffs: &mut Vec<String>) {
    if lf.len() != crlf.len() {
        diffs.push(format!(
            "{path}: block count differs lf={} crlf={}\n  lf={lf:?}\n  crlf={crlf:?}",
            lf.len(),
            crlf.len()
        ));
        return;
    }
    for (i, (a, b)) in lf.iter().zip(crlf.iter()).enumerate() {
        let loc = format!("{path}[{i}]");
        diff_block(&loc, a, b, diffs);
    }
}

fn diff_block(loc: &str, a: &Block, b: &Block, diffs: &mut Vec<String>) {
    match (a, b) {
        (Block::Paragraph(ia), Block::Paragraph(ib)) => {
            if ia != ib {
                diffs.push(format!("{loc} Paragraph differs:\n  lf={ia:?}\n  crlf={ib:?}"));
            }
        }
        (
            Block::Heading { level: la, content: ca },
            Block::Heading { level: lb, content: cb },
        ) => {
            if la != lb || ca != cb {
                diffs.push(format!(
                    "{loc} Heading differs:\n  lf=({la}, {ca:?})\n  crlf=({lb}, {cb:?})"
                ));
            }
        }
        (
            Block::List { start: sa, marker: ma, tight: ta, items: ia },
            Block::List { start: sb, marker: mb, tight: tb, items: ib },
        ) => {
            if sa != sb || ma != mb || ta != tb || ia.len() != ib.len() {
                diffs.push(format!(
                    "{loc} List header/len differs: lf=({sa:?},{ma:?},{ta},{}) crlf=({sb:?},{mb:?},{tb},{})",
                    ia.len(),
                    ib.len()
                ));
                return;
            }
            for (k, (xa, xb)) in ia.iter().zip(ib.iter()).enumerate() {
                if xa.task != xb.task {
                    diffs.push(format!(
                        "{loc}.item[{k}] task differs: lf={:?} crlf={:?}",
                        xa.task, xb.task
                    ));
                }
                diff_blocks(&format!("{loc}.item[{k}]"), &xa.blocks, &xb.blocks, diffs);
            }
        }
        (Block::MathDisplay { tex: ta }, Block::MathDisplay { tex: tb }) => {
            if ta != tb {
                diffs.push(format!("{loc} MathDisplay differs:\n  lf={ta:?}\n  crlf={tb:?}"));
            }
        }
        (Block::Quote(ca), Block::Quote(cb)) => {
            diff_blocks(&format!("{loc}.quote"), ca, cb, diffs);
        }
        (
            Block::Details { fold: fa, children: ca },
            Block::Details { fold: fb, children: cb },
        ) => {
            if fa.open != fb.open
                || strip_cr(&fa.head) != strip_cr(&fb.head)
                || strip_cr(&fa.tail) != strip_cr(&fb.tail)
                || strip_cr(&fa.close) != strip_cr(&fb.close)
            {
                diffs.push(format!(
                    "{loc} Details fold metadata differs:\n  lf={fa:?}\n  crlf={fb:?}"
                ));
            }
            diff_blocks(&format!("{loc}.details"), ca, cb, diffs);
        }
        (Block::Columns(ca), Block::Columns(cb)) => {
            if ca.len() != cb.len() {
                diffs.push(format!(
                    "{loc} Columns len differs: lf={} crlf={}",
                    ca.len(),
                    cb.len()
                ));
                return;
            }
            for (k, (xa, xb)) in ca.iter().zip(cb.iter()).enumerate() {
                if xa.width != xb.width {
                    diffs.push(format!(
                        "{loc}.col[{k}] width differs: lf={:?} crlf={:?}",
                        xa.width, xb.width
                    ));
                }
                diff_blocks(&format!("{loc}.col[{k}]"), &xa.blocks, &xb.blocks, diffs);
            }
        }
        (
            Block::Raw { source: sa, kind: ka, .. },
            Block::Raw { source: sb, kind: kb, .. },
        ) => {
            if ka != kb {
                diffs.push(format!("{loc} Raw kind differs: lf={ka:?} crlf={kb:?}"));
                return;
            }
            let va = rawview::parse(*ka, sa);
            let vb = rawview::parse(*kb, sb);
            if va != vb {
                diffs.push(format!(
                    "{loc} RawView({ka:?}) differs:\n  lf={va:?}\n  crlf={vb:?}"
                ));
            }
            match ka {
                RawKind::FrontMatter => {
                    let pa = properties::split_frontmatter_block(sa);
                    let pb = properties::split_frontmatter_block(sb);
                    if strip_cr(pa.lead) != strip_cr(pb.lead)
                        || strip_cr(pa.yaml) != strip_cr(pb.yaml)
                        || pb.yaml.ends_with('\r')
                        || strip_cr(pa.tail) != strip_cr(pb.tail)
                    {
                        diffs.push(format!(
                            "{loc} split_frontmatter_block differs:\n  lf={pa:?}\n  crlf={pb:?}"
                        ));
                    }
                    let props_a = properties::read_properties(pa.yaml);
                    let props_b = properties::read_properties(pb.yaml);
                    if props_a != props_b {
                        diffs.push(format!(
                            "{loc} read_properties differs:\n  lf={props_a:?}\n  crlf={props_b:?}"
                        ));
                    }
                }
                RawKind::Table => {
                    let ta = table::Table::parse(sa);
                    let tb = table::Table::parse(sb);
                    if ta != tb {
                        diffs.push(format!(
                            "{loc} Table::parse differs:\n  lf={ta:?}\n  crlf={tb:?}"
                        ));
                    }
                }
                RawKind::Code => {
                    let ca = codeblock::parse(sa);
                    let cb = codeblock::parse(sb);
                    if ca != cb {
                        diffs.push(format!(
                            "{loc} codeblock::parse differs:\n  lf={ca:?}\n  crlf={cb:?}"
                        ));
                    }
                }
                RawKind::Html => {
                    if imglayout::is_html_image_line(sa) != imglayout::is_html_image_line(sb) {
                        diffs.push(format!(
                            "{loc} is_html_image_line differs: lf={} crlf={}",
                            imglayout::is_html_image_line(sa),
                            imglayout::is_html_image_line(sb)
                        ));
                    } else if imglayout::is_html_image_line(sa) {
                        let ia = imglayout::html_image_line_inlines(sa);
                        let ib = imglayout::html_image_line_inlines(sb);
                        if ia != ib {
                            diffs.push(format!(
                                "{loc} html_image_line_inlines differs:\n  lf={ia:?}\n  crlf={ib:?}"
                            ));
                        }
                    }
                }
                RawKind::IndexRun | RawKind::Other => {
                    if sb.ends_with('\r') {
                        diffs.push(format!("{loc} Raw(Other) keeps trailing \\r: {sb:?}"));
                    }
                    if footnotes::is_footnote_def_source(sa)
                        != footnotes::is_footnote_def_source(sb)
                    {
                        diffs.push(format!(
                            "{loc} is_footnote_def_source differs: lf={} crlf={}",
                            footnotes::is_footnote_def_source(sa),
                            footnotes::is_footnote_def_source(sb)
                        ));
                    }
                    let fa = footnotes::parse_footnote_def(sa);
                    let fb = footnotes::parse_footnote_def(sb);
                    if fa != fb {
                        diffs.push(format!(
                            "{loc} parse_footnote_def differs:\n  lf={fa:?}\n  crlf={fb:?}"
                        ));
                    }
                }
                RawKind::Quote | RawKind::Rule => {}
            }
        }
        _ => {
            diffs.push(format!(
                "{loc} block kind mismatch:\n  lf={a:?}\n  crlf={b:?}"
            ));
        }
    }
}

#[test]
fn crlf_block_tree_and_views_match_lf() {
    let lf = ALL_CONSTRUCTS_LF;
    let crlf = lf.replace('\n', "\r\n");

    let doc_lf = Document::open(lf);
    let doc_crlf = Document::open(&crlf);

    assert_eq!(doc_lf.save(), lf, "LF open+save roundtrip");
    assert_eq!(doc_crlf.save(), crlf, "CRLF open+save roundtrip");

    let mut diffs = Vec::new();
    let front_lf = properties::split_front(lf);
    let front_crlf = properties::split_front(&crlf);
    match (front_lf, front_crlf) {
        (Some(fa), Some(fb)) => {
            if strip_cr(fa.yaml) != strip_cr(fb.yaml) {
                diffs.push(format!(
                    "split_front yaml differs:\n  lf={:?}\n  crlf={:?}",
                    fa.yaml, fb.yaml
                ));
            }
        }
        _ => diffs.push(format!("split_front differs: lf={front_lf:?} crlf={front_crlf:?}")),
    }

    let blocks_lf: Vec<Block> = doc_lf.blocks.iter().map(|e| e.block.clone()).collect();
    let blocks_crlf: Vec<Block> = doc_crlf.blocks.iter().map(|e| e.block.clone()).collect();
    diff_blocks("root", &blocks_lf, &blocks_crlf, &mut diffs);

    assert!(
        diffs.is_empty(),
        "CRLF vs LF differences ({}):\n{}",
        diffs.len(),
        diffs.join("\n\n")
    );
}

fn check_line_endings(s: &str, expect_crlf: bool, ctx: &str) {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if expect_crlf {
            if b == b'\n' {
                assert!(
                    i > 0 && bytes[i - 1] == b'\r',
                    "{ctx}: bare \\n at byte {i} in {:?}",
                    &s[i.saturating_sub(20)..(i + 20).min(s.len())]
                );
            } else if b == b'\r' {
                assert!(
                    bytes.get(i + 1) == Some(&b'\n'),
                    "{ctx}: bare \\r at byte {i} in {:?}",
                    &s[i.saturating_sub(20)..(i + 20).min(s.len())]
                );
            }
        } else {
            assert_ne!(b, b'\r', "{ctx}: unexpected \\r at byte {i}");
        }
    }
}

fn split_lines_with_eol(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in s.match_indices('\n') {
        out.push(&s[start..=i]);
        start = i + 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn assert_single_line_edit(
    orig: &str,
    saved: &str,
    expect_crlf: bool,
    old_sub: &str,
    new_sub: &str,
    ctx: &str,
) {
    check_line_endings(saved, expect_crlf, ctx);
    let orig_lines = split_lines_with_eol(orig);
    let saved_lines = split_lines_with_eol(saved);
    assert_eq!(
        orig_lines.len(),
        saved_lines.len(),
        "{ctx}: line count changed ({} -> {})",
        orig_lines.len(),
        saved_lines.len()
    );
    let mut changed = Vec::new();
    for (i, (a, b)) in orig_lines.iter().zip(saved_lines.iter()).enumerate() {
        if a != b {
            changed.push((i, *a, *b));
        }
    }
    assert_eq!(
        changed.len(),
        1,
        "{ctx}: expected exactly 1 changed line, got {}: {changed:?}",
        changed.len()
    );
    let (_, a, b) = changed[0];
    assert_eq!(b, a.replacen(old_sub, new_sub, 1), "{ctx}: unexpected diff on edited line");
    assert_eq!(Document::open(saved).save(), saved, "{ctx}: edited note fails round-trip");
}

fn find_path_containing(doc: &Document, needle: &str) -> TextPath {
    doc.text_paths()
        .into_iter()
        .chain((0..doc.blocks.len()).flat_map(|b| doc.places_in(b)))
        .find(|p| doc.flat(p).is_some_and(|f| f.text.contains(needle)))
        .unwrap_or_else(|| panic!("no text_path containing {needle:?}"))
}

fn edit_appending(orig: &str, expect_crlf: bool, needle: &str, suffix: &str, ctx: &str) {
    let mut doc = Document::open(orig);
    let path = find_path_containing(&doc, needle);
    let flat = doc.flat(&path).unwrap();
    let at = flat.text.find(needle).unwrap() + needle.len();
    doc.insert_text(&Caret { path, at }, suffix);
    let saved = doc.save();
    assert_single_line_edit(
        orig,
        &saved,
        expect_crlf,
        needle,
        &format!("{needle}{suffix}"),
        ctx,
    );
}

#[test]
fn editing_each_construct_changes_only_edited_line_and_keeps_eol() {
    let lf = ALL_CONSTRUCTS_LF;
    let crlf = lf.replace('\n', "\r\n");

    for (label, orig, expect_crlf) in [("lf", lf, false), ("crlf", crlf.as_str(), true)] {
        // 1. Front matter property
        {
            let mut doc = Document::open(orig);
            let src = doc.frontmatter_source(&TextPath::top(0)).unwrap();
            let parts = properties::split_frontmatter_block(src);
            let next_yaml = properties::set_property(parts.yaml, "title", "Updated Note");
            assert!(doc.set_frontmatter_yaml(0, &next_yaml));
            let saved = doc.save();
            assert_single_line_edit(
                orig,
                &saved,
                expect_crlf,
                "CRLF Parity Note",
                "Updated Note",
                &format!("{label}/frontmatter"),
            );
        }

        // 2. Fold/unfold leaves bytes unchanged
        {
            let mut doc = Document::open(orig);
            let fold_ix = doc
                .blocks
                .iter()
                .position(|e| matches!(e.block, Block::Details { .. }))
                .unwrap();
            let fold_path = TextPath::top(fold_ix);
            assert!(doc.set_folded(&fold_path, false));
            assert_eq!(doc.save(), orig, "{label}/unfold changed bytes");
            assert!(doc.set_folded(&fold_path, true));
            assert_eq!(doc.save(), orig, "{label}/refold changed bytes");
        }

        // 3. Single-line edits across every construct
        let cases = [
            ("heading", "Top Heading", " Edited"),
            ("paragraph", "Intro paragraph", " here"),
            ("details-outer-summary", "Outer Summary", " X"),
            ("details-outer-body", "Outer body paragraph.", " More."),
            ("details-inner-caption", "Caption directly below image.", " Updated."),
            ("details-open-body", "Open fold body.", " Extra."),
            ("list-item", "plain item one", " edited"),
            ("list-details-summary", "List Fold", " X"),
            ("list-details-body", "List fold body.", " More."),
            ("task-item", "unchecked task", " done"),
            ("table-cell", "plain", " cell"),
            ("math-single", "mc^2", "+1"),
            ("math-multi", "b = 2", "+c"),
            ("code-fenced", "println!(\"hello\");", " // ok"),
            ("code-indented", "let second = 2;", " // two"),
            ("columns-left", "Left column paragraph.", " Left."),
            ("columns-right", "Right column text.", " Right."),
            ("footnote-ref-para", "Paragraph with footnote", " edited"),
            ("quote-para", "Quoted intro.", " More."),
            ("quote-details-summary", "Quoted fold", " X"),
            ("quote-details-body", "Quoted fold body.", " More."),
        ];
        for (name, needle, suffix) in cases {
            edit_appending(orig, expect_crlf, needle, suffix, &format!("{label}/{name}"));
        }
    }
}

#[test]
fn inserting_newlines_in_crlf_blocks_keeps_only_crlf() {
    let crlf = ALL_CONSTRUCTS_LF.replace('\n', "\r\n");

    let split_targets = [
        ("paragraph", "Intro paragraph"),
        ("list-item", "plain item one"),
        ("details-body", "Outer body paragraph."),
        ("columns-left", "Left column paragraph."),
        ("quote-para", "Quoted intro."),
    ];
    for (name, needle) in split_targets {
        let mut doc = Document::open(&crlf);
        let path = find_path_containing(&doc, needle);
        let flat = doc.flat(&path).unwrap();
        let at = flat.text.find(needle).unwrap() + needle.len();
        let next_caret = doc.enter(&Caret { path, at });
        doc.insert_text(&next_caret, "Inserted line.");
        let saved = doc.save();
        check_line_endings(&saved, true, &format!("enter/{name}"));
        assert!(saved.contains("Inserted line."), "enter/{name} missing inserted text");
        assert_eq!(Document::open(&saved).save(), saved, "enter/{name} round-trip");
    }
}
