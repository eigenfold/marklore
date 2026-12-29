//! The pictures a note shows, found in its document model.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::columns;
use crate::doc::Document;
use crate::footnotes::{FootnoteIndex, parse_inline_footnote};
use crate::htmlmark::{parse_close_tag, parse_open_tag};
use crate::images::{ImageSpec, parse_inline_image};
use crate::model::{Block, Inline, RawKind};
use crate::rawview::{self, RawView, html_images};
use crate::read::{Nest, link_tails, parse_blocks, with_ref_defs_arc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteImage {
    /// The line of the note the picture starts on, counted from 1.
    pub line: usize,
    pub src: Arc<str>,
    pub alt: String,
}

/// The pictures of the note `text` in the order they are written: Markdown,
/// reference style and HTML ones, wherever they stand (tables, quotes,
/// columns, folds, footnotes). One written inside code is text, no picture, and
/// neither is one in a footnote definition that no reference leads to.
pub fn note_images(text: &str) -> Vec<NoteImage> {
    let doc = Document::open(text);
    let footnotes = FootnoteIndex::build(&doc);
    // One written in a line of text stands behind the one it is in.
    let shown: HashMap<usize, &[Block]> = footnotes
        .entries
        .iter()
        .rev()
        .filter(|entry| !entry.label.starts_with('^') && entry.def_path.steps.is_empty())
        .map(|entry| (entry.def_path.block, &entry.blocks[..]))
        .collect();
    with_ref_defs_arc(doc.ref_defs_arc(), || {
        let mut finder = Finder {
            text,
            at: 0,
            end: 0,
            tails: Vec::new(),
            line: 1,
            counted: 0,
            pre: Pre::default(),
            nest: Nest::default(),
            images: Vec::new(),
        };
        for (ix, slot) in doc.slots().iter().enumerate() {
            let start = slot.span.start;
            finder.at = finder.at.max(start);
            finder.end = slot.span.end;
            finder.tails = link_tails(&text[slot.span.clone()])
                .into_iter()
                .map(|tail| start + tail.start..start + tail.end)
                .collect();
            // A definition is one of the note itself; elsewhere it is source.
            match (&slot.node, shown.get(&ix)) {
                (Block::Raw { kind: RawKind::Other, .. }, Some(content)) => finder.definition(content),
                (node, _) => finder.read(vec![Part::Block(node.clone())]),
            }
        }
        finder.images
    })
}

enum Part {
    Block(Block),
    Inline(Inline),
    /// Where the line of text read next stands.
    Pre(Pre),
    /// How deep the block read next stands.
    Nest(Nest),
}

/// How a paragraph, heading or cell stands to `<pre>`, whose tags are nodes of
/// their own in it. Only a start tag with its own end tag there holds
/// anything.
#[derive(Default)]
struct Pre {
    /// The pairs around what is read next.
    open: usize,
    /// For each `<pre>` and `</pre>` still to come, last one first, whether it
    /// is one of a pair.
    paired: Vec<bool>,
}

fn blocks(blocks: impl IntoIterator<Item = Block>) -> Vec<Part> {
    blocks.into_iter().map(Part::Block).collect()
}

fn inlines(inlines: impl IntoIterator<Item = Inline>) -> Vec<Part> {
    inlines.into_iter().map(Part::Inline).collect()
}

/// The parts of a paragraph, a heading or a cell.
fn line(content: Vec<Inline>) -> Vec<Part> {
    let mut paired = Vec::new();
    // The start tags whose end tag has not come.
    let mut open = Vec::new();
    let mut nodes: Vec<&Inline> = content.iter().rev().collect();
    while let Some(inline) = nodes.pop() {
        match inline {
            Inline::Html { mark, .. } if mark.tag == "code" => {}
            Inline::Link { children, .. } | Inline::Html { children, .. } => nodes.extend(children.iter().rev()),
            Inline::Raw { source } => match pre_tag(source) {
                Some(PreTag::Start) => {
                    open.push(paired.len());
                    paired.push(false);
                }
                Some(PreTag::End) => {
                    let start = open.pop();
                    if let Some(start) = start {
                        paired[start] = true;
                    }
                    paired.push(start.is_some());
                }
                None => {}
            },
            _ => {}
        }
    }
    paired.reverse();
    let mut parts = vec![Part::Pre(Pre { open: 0, paired })];
    parts.extend(inlines(content));
    parts
}

enum PreTag {
    Start,
    End,
}

fn pre_tag(source: &str) -> Option<PreTag> {
    if parse_open_tag(source).as_deref() == Some("pre") {
        Some(PreTag::Start)
    } else if parse_close_tag(source).as_deref() == Some("pre") {
        Some(PreTag::End)
    } else {
        None
    }
}

/// Reads the model front to back and keeps its place in the note's text. The
/// model holds the source of a piece, not where it stood, so every piece kept
/// as source (code and comments too, which may hold the text of a picture) is
/// looked up from the end of the one before it.
struct Finder<'t> {
    text: &'t str,
    at: usize,
    end: usize,
    /// Where the current block holds what links lead to, front to back. A
    /// target or a title is no piece of the model, whatever it says.
    tails: Vec<Range<usize>>,
    /// The line of the byte `counted`.
    line: usize,
    counted: usize,
    pre: Pre,
    nest: Nest,
    images: Vec<NoteImage>,
}

impl Finder<'_> {
    /// The text of a footnote, which is read as a note of its own.
    fn definition(&mut self, content: &[Block]) {
        let nest = self.nest.definition().unwrap_or(self.nest);
        let parts = self.within(nest, blocks(content.iter().cloned()));
        self.read(parts.into_iter().rev().collect());
    }

    /// Reads `parts`, the last one first.
    fn read(&mut self, mut parts: Vec<Part>) {
        while let Some(part) = parts.pop() {
            let inside = match part {
                Part::Block(block) => self.block(block),
                Part::Inline(inline) => self.inline(inline),
                Part::Pre(pre) => {
                    self.pre = pre;
                    continue;
                }
                Part::Nest(nest) => {
                    self.nest = nest;
                    continue;
                }
            };
            parts.extend(inside.into_iter().rev());
        }
    }

    /// `parts`, which stand as deep as `nest`; what follows them does not.
    fn within(&mut self, nest: Nest, mut parts: Vec<Part>) -> Vec<Part> {
        parts.push(Part::Nest(std::mem::replace(&mut self.nest, nest)));
        parts
    }

    fn block(&mut self, block: Block) -> Vec<Part> {
        match block {
            Block::Paragraph(content) | Block::Heading { content, .. } => line(content),
            Block::List { items, .. } => blocks(items.into_iter().flat_map(|item| item.blocks)),
            Block::Details { children, .. } => blocks(children),
            Block::Quote(children) => self.within(self.nest.quote().unwrap_or(self.nest), blocks(children)),
            Block::Columns(columns) => self.within(
                self.nest.column().unwrap_or(self.nest),
                blocks(columns.into_iter().flat_map(|column| column.blocks)),
            ),
            Block::MathDisplay { tex } => {
                self.place(&tex);
                Vec::new()
            }
            Block::Raw { source, kind, .. } => self.raw(&source, kind),
        }
    }

    /// What stands deeper than the note is read stays source, with no picture.
    fn raw(&mut self, source: &str, kind: RawKind) -> Vec<Part> {
        match kind {
            RawKind::Html => {
                if let Some(columns) = columns::parse(source) {
                    if let Some(nest) = self.nest.column() {
                        return self.within(nest, blocks(columns.iter().flat_map(columns::blocks)));
                    }
                } else {
                    let start = self.place(source);
                    self.html(source, start);
                    return Vec::new();
                }
            }
            RawKind::Table => {
                if let RawView::Table(table) = rawview::parse(kind, source) {
                    return table.header.into_iter().chain(table.rows.into_iter().flatten()).flat_map(line).collect();
                }
            }
            RawKind::Quote => {
                if let Some(nest) = self.nest.quote()
                    && let RawView::Quote(children) = rawview::parse(kind, source)
                {
                    return self.within(nest, blocks(children));
                }
            }
            RawKind::Other | RawKind::FrontMatter | RawKind::Code | RawKind::Rule | RawKind::IndexRun => {}
        }
        self.place(source);
        Vec::new()
    }

    fn inline(&mut self, inline: Inline) -> Vec<Part> {
        match inline {
            Inline::Html { mark, children } if mark.tag == "code" => {
                self.pass(&children);
                Vec::new()
            }
            Inline::Link { children, .. } | Inline::Html { children, .. } => inlines(children),
            Inline::Raw { source } => {
                let start = self.place(&source);
                if let Some(tag) = pre_tag(&source) {
                    if self.pre.paired.pop() == Some(true) {
                        match tag {
                            PreTag::Start => self.pre.open += 1,
                            PreTag::End => self.pre.open -= 1,
                        }
                    }
                } else if self.pre.open > 0 {
                    // Shown as code: a picture or a footnote in it is text.
                } else if let Some(image) = parse_inline_image(&source) {
                    let line = self.line_of(start);
                    self.push(line, image);
                } else if let Some(body) = parse_inline_footnote(&source) {
                    self.at = start;
                    let mut parts = blocks(parse_blocks(body));
                    parts.push(Part::Pre(std::mem::take(&mut self.pre)));
                    return parts;
                } else {
                    self.html(&source, start);
                }
                Vec::new()
            }
            Inline::Code { text, .. } | Inline::Math { tex: text, .. } => {
                self.place(&text);
                Vec::new()
            }
            Inline::Text { .. } | Inline::SoftBreak | Inline::HardBreak => Vec::new(),
        }
    }

    /// Moves the place behind `inlines`, so that nothing in them is taken for
    /// what follows them.
    fn pass(&mut self, inlines: &[Inline]) {
        let mut parts: Vec<&Inline> = inlines.iter().rev().collect();
        while let Some(inline) = parts.pop() {
            match inline {
                Inline::Link { children, .. } | Inline::Html { children, .. } => parts.extend(children.iter().rev()),
                Inline::Raw { source: text } | Inline::Code { text, .. } | Inline::Math { tex: text, .. } => {
                    self.place(text);
                }
                Inline::Text { .. } | Inline::SoftBreak | Inline::HardBreak => {}
            }
        }
    }

    /// The pictures of HTML whose first tag stands at the byte `start`.
    fn html(&mut self, source: &str, start: usize) {
        let images = html_images(source);
        if images.is_empty() {
            return;
        }
        let first = self.line_of(start);
        let lead = source.len() - source.trim_start().len();
        for (offset, image) in images {
            self.push(first + line_breaks(&source[lead..offset]), image);
        }
    }

    fn push(&mut self, line: usize, image: ImageSpec) {
        self.images.push(NoteImage { line, src: image.src, alt: image.alt });
    }

    fn line_of(&mut self, at: usize) -> usize {
        self.line += line_breaks(&self.text[self.counted..at]);
        self.counted = at;
        self.line
    }

    /// Where `source` stands in the current block, moving the place behind
    /// it. The place itself when the text does not hold it as the model does.
    fn place(&mut self, source: &str) -> usize {
        let source = source.trim().as_bytes();
        let text = self.text.as_bytes();
        let found = (self.at..self.end).filter(|_| !source.is_empty()).find_map(|from| {
            let end = match_end(text, from, source)?;
            (!crate::backlinks::is_escaped(text, from) && !self.in_tail(from)).then_some((from, end))
        });
        match found {
            Some((start, end)) => {
                self.at = end;
                start
            }
            None => self.at,
        }
    }

    /// Whether the byte `at` is in what a link has behind its text.
    fn in_tail(&self, at: usize) -> bool {
        let next = self.tails.partition_point(|tail| tail.start <= at);
        self.tails[..next].last().is_some_and(|tail| at < tail.end)
    }
}

fn line_breaks(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
}

/// The end of `source` when it stands at `at`, allowing for what the model
/// leaves out: the indent and `>` a list or quote puts before every line, and
/// the backslash before a `|` in a table. A `>` that `source` has itself at the
/// start of a line is the last there.
fn match_end(text: &[u8], mut at: usize, source: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < source.len() {
        if source[i].is_ascii_whitespace() {
            if !text.get(at)?.is_ascii_whitespace() {
                return None;
            }
            let mut lines = 0;
            while source[i].is_ascii_whitespace() {
                lines += usize::from(source[i] == b'\n');
                i += 1; // `source` does not end in whitespace
            }
            let own = quote_marks(&source[i..]);
            while let Some(&b) = text.get(at) {
                let before_the_line = b == b'>' && (lines > 0 || quote_marks(&text[at..]) > own);
                if !before_the_line && !b.is_ascii_whitespace() {
                    break;
                }
                lines = lines.saturating_sub(usize::from(b == b'\n'));
                at += 1;
            }
        } else if text.get(at) == Some(&source[i]) {
            at += 1;
            i += 1;
        } else if source[i] == b'|' && text.get(at..at + 2) == Some(br"\|".as_slice()) {
            at += 2;
            i += 1;
        } else {
            return None;
        }
    }
    Some(at)
}

/// How many `>` the line `text` starts with has in front.
fn quote_marks(text: &[u8]) -> usize {
    text.iter().take_while(|&&b| matches!(b, b' ' | b'\t' | b'>')).filter(|&&b| b == b'>').count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(usize, String, String)> {
        note_images(text).into_iter().map(|i| (i.line, i.src.to_string(), i.alt)).collect()
    }

    fn image(line: usize, src: &str, alt: &str) -> (usize, String, String) {
        (line, src.into(), alt.into())
    }

    #[test]
    fn finds_every_way_of_writing_a_picture_with_its_line() {
        let text = "\
# ![Head](head.png)

One ![first *plot*](a%20b.png \"Title\") and [![linked](c.png)](https://example.com)
then ![by name][plot], ![plot] and <img src='d.png' alt=\"HTML &amp; one\" width=300>.

[plot]: e.png

| Left | Right |
|---|---|
| x | ![cell](f.png) |
| ![a\\|b](g.png) | <img src=\"h.png\"> |

> quoted
> > ![deep
> > alt](i.png)

- item
  - ![nested](j.png)

<details><summary>![sum](k.png)</summary>

![folded](l.png)

</details>

<div class=\"columns\">
<div class=\"column\">

![left](m.png)

</div>
<div class=\"column\">

right ![right](n.png)

</div>
</div>

<div align=\"center\">
  <a href=\"x\">
  <img alt=\"block\"
    src=\"o.png\"></a>
</div>

Note[^1] and more^[inline ![side](q.png)].

[^1]: Text
    ![foot](p.png)
";
        assert_eq!(found(text), [
            image(1, "head.png", "Head"),
            image(3, "a%20b.png", "first plot"),
            image(3, "c.png", "linked"),
            image(4, "e.png", "by name"),
            image(4, "e.png", "plot"),
            image(4, "d.png", "HTML & one"),
            image(10, "f.png", "cell"),
            image(11, "g.png", "a|b"),
            image(11, "h.png", ""),
            image(14, "i.png", "deep alt"),
            image(18, "j.png", "nested"),
            image(20, "k.png", "sum"),
            image(22, "l.png", "folded"),
            image(29, "m.png", "left"),
            image(34, "n.png", "right"),
            image(41, "o.png", "block"),
            image(45, "q.png", "side"),
            image(48, "p.png", "foot"),
        ]);
    }

    #[test]
    fn a_picture_inside_code_a_comment_or_a_formula_is_none() {
        let text = "\
---
cover: ![x](a.png)
---

`![x](a.png)` and \\![x](a.png)

```md
![x](a.png)
```

    ![x](a.png)

<!-- ![x](a.png) <img src=\"a.png\"> -->

$![x](a.png)$

![x][missing]
";
        assert!(found(text).is_empty());
        // Nor does one shift the line of the real one behind it.
        assert_eq!(found(&format!("{text}\n![x](a.png)\n")), [image(19, "a.png", "x")]);
    }

    #[test]
    fn a_picture_in_html_code_is_text_and_takes_no_number() {
        assert!(found("<pre><code><img src='a.png'></code></pre>\n").is_empty());
        assert_eq!(
            found("<div><code><img src='a.png'></code> <tt><img src='a.png'></tt> <img src='b.png'></div>\n\n![c](c.png)\n"),
            [image(1, "b.png", ""), image(3, "c.png", "c")]
        );
        // An end tag ends only the element it names.
        assert!(found("<pre></code><img src='a.png'></pre>\n").is_empty());
        assert!(found("<div><code></tt><img src='a.png'></code></div>\n").is_empty());
        assert_eq!(found("<div></code><img src='a.png'></div>\n"), [image(1, "a.png", "")]);
        // In a paragraph too, and the same picture behind it has its own line.
        assert_eq!(
            found("Text <code>**<img src=\"a.png\">** ![x](a.png)</code>\nthen <img src=\"a.png\"> ![x](a.png)\n"),
            [image(2, "a.png", ""), image(2, "a.png", "x")]
        );
    }

    #[test]
    fn a_picture_in_pre_inside_a_line_of_text_is_text_and_takes_no_number() {
        assert_eq!(
            found("Text <pre>![x](a.png) **<img src=\"a.png\">** ^[n ![x](a.png)]</pre> then\n<img src=\"a.png\"> ![x](a.png)\n"),
            [image(2, "a.png", ""), image(2, "a.png", "x")]
        );
        assert!(found("# Head <PRE class=\"x\">[![x](a.png)](b.md)</PRE>\n").is_empty());
        // The inner end tag ends the inner one; a stray one ends nothing.
        assert!(found("Text <pre><pre></pre>![x](a.png)</pre>\n").is_empty());
        assert_eq!(found("Text </pre>![x](a.png) <pre>![y](b.png)</pre>\n"), [image(1, "a.png", "x")]);
        // One that is not closed in its line of text hides nothing.
        assert_eq!(found("Text <pre>![x](a.png)\n\n</pre>\n"), [image(1, "a.png", "x")]);
        assert_eq!(
            found("| a | b |\n|---|---|\n| <pre>![x](a.png) | </pre> |\n| <pre>![y](b.png)</pre> | ![z](c.png) |\n"),
            [image(3, "a.png", "x"), image(4, "c.png", "z")]
        );
        // What a footnote in the line holds does not end the `<pre>` around it.
        assert_eq!(
            found("Text <pre>a</pre>^[note </pre> ![n](n.png)] <pre>![x](a.png)</pre> ![y](b.png)\n"),
            [image(1, "n.png", "n"), image(1, "b.png", "y")]
        );
    }

    #[test]
    fn only_a_pre_with_its_own_end_tag_holds_anything() {
        // The end tag is that of the inner one; the outer one is not closed.
        assert_eq!(found("Text <pre>![x](a.png)<pre>![y](b.png)</pre>\n"), [image(1, "a.png", "x")]);
        assert_eq!(
            found("Text <pre>![x](a.png)<pre>![y](b.png)</pre> ![z](c.png)\n![y](b.png)\n"),
            [image(1, "a.png", "x"), image(1, "c.png", "z"), image(2, "b.png", "y")]
        );
        assert!(found("Text <pre>![x](a.png) <pre>b</pre> **![y](b.png)** <pre>c</pre></pre>\n").is_empty());
        // The start tags of one line of text end with it.
        assert_eq!(found("Text <pre>a\n\nMore ![x](a.png)</pre>\n"), [image(3, "a.png", "x")]);
    }

    #[test]
    fn what_a_link_has_behind_its_text_is_no_picture() {
        // The end tag and the picture in the title are text.
        assert_eq!(
            found("Text <pre>[a](u \"</pre> ![x](a.png)\")</pre>\n![x](a.png)\n"),
            [image(2, "a.png", "x")]
        );
        assert!(found("[a](u \"![x](a.png)\") then\n> quote\n").is_empty());
        assert_eq!(found("[a](u \"![x](a.png)\") then\n![x](a.png)\n"), [image(2, "a.png", "x")]);
        // In a quote, a cell, an inline footnote and the summary of a fold too.
        assert_eq!(found("> - [a](u \"![x](a.png)\")\n>   ![x](a.png)\n"), [image(2, "a.png", "x")]);
        assert_eq!(
            found("| a |\n|---|\n| [a](u \"![x](a.png)\") |\n| ![x](a.png) |\n"),
            [image(4, "a.png", "x")]
        );
        assert_eq!(found("Text^[[a](u \"![x](a.png)\")\n![x](a.png)]\n"), [image(2, "a.png", "x")]);
        assert_eq!(
            found("<details><summary>[a](u \"![x](a.png)\")</summary>\n\n![x](a.png)\n\n</details>\n"),
            [image(3, "a.png", "x")]
        );
        // In a column, with or without a blank line behind its tag, however
        // the container is held.
        let link = "[词](u \"![甲](a.png)\")\n![甲](a.png)\n";
        let columns = |first: &str, second: &str| {
            format!("<div class=\"columns\">\n<div class=\"column\">\n{first}</div>\n<div class=\"column\">\n{second}</div>\n</div>\n")
        };
        assert_eq!(
            found(&format!("<div class=\"columns\">\n<div class=\"column\">\n{link}</div>\n</div>\n")),
            [image(4, "a.png", "甲")]
        );
        assert_eq!(found(&columns(link, link)), [image(4, "a.png", "甲"), image(8, "a.png", "甲")]);
        assert_eq!(
            found(&columns(&format!("\n{link}\n"), link)),
            [image(5, "a.png", "甲"), image(10, "a.png", "甲")]
        );
        assert_eq!(
            found(&columns(&columns(link, "b\n"), link)),
            [image(6, "a.png", "甲"), image(15, "a.png", "甲")]
        );
        let lines = |first: &str, next: &str| -> String {
            columns(link, link).lines().enumerate().map(|(n, line)| format!("{}{line}\n", if n == 0 { first } else { next })).collect()
        };
        for held in [lines("> ", "> "), lines("- ", "  "), lines("- > ", "  > "), lines("> - ", ">   "), lines(">", ">")] {
            assert_eq!(found(&held), [image(4, "a.png", "甲"), image(8, "a.png", "甲")], "{held}");
        }
        let windows = columns(link, link).replace('\n', "\r\n");
        assert_eq!(found(&windows), [image(4, "a.png", "甲"), image(8, "a.png", "甲")]);
        // In a footnote definition, whose lines are indented.
        let noted = |body: &str| -> String {
            let lines: String = columns(body, body).lines().map(|line| format!("    {line}\n")).collect();
            format!("Text[^1]\n\n[^1]: Note\n\n{lines}")
        };
        for note in [noted(link), noted(link).replace('\n', "\r\n")] {
            assert_eq!(found(&note), [image(8, "a.png", "甲"), image(12, "a.png", "甲")], "{note}");
        }
        // The title of a definition is no picture either.
        let defined = "[词]: u \"![甲](a.png)\"\n![甲](a.png)\n";
        for (note, first) in [
            (defined.to_owned(), 2),
            (format!("<div class=\"columns\">\n<div class=\"column\">\n{defined}</div>\n</div>\n"), 4),
            (format!("> <div class=\"columns\">\n> <div class=\"column\">\n> {}\n> </div>\n> </div>\n", defined.trim_end().replace('\n', "\n> ")), 4),
        ] {
            assert_eq!(found(&note), [image(first, "a.png", "甲")], "{note}");
            assert_eq!(found(&note.replace('\n', "\r\n")), [image(first, "a.png", "甲")], "{note}");
        }
        for note in [noted(defined), noted(defined).replace('\n', "\r\n")] {
            assert_eq!(found(&note), [image(8, "a.png", "甲"), image(12, "a.png", "甲")], "{note}");
        }
        // A picture that is the text of a link is one.
        assert_eq!(
            found("[![x](a.png)](u \"![x](a.png)\")\n![x](a.png)\n"),
            [image(1, "a.png", "x"), image(2, "a.png", "x")]
        );
    }

    #[test]
    fn columns_and_quotes_are_read_as_deep_as_the_note_reads_them() {
        let link = "[词](u \"![甲](a.png)\")\n![甲](a.png)\n";
        let within = |depth: usize, body: String| {
            (0..depth).fold(body, |body, _| {
                format!("<div class=\"columns\">\n<div class=\"column\">\n{body}</div>\n</div>\n")
            })
        };
        let columns = |depth: usize| within(depth, link.to_owned());
        let quotes = |depth: usize| -> String {
            columns(1).lines().map(|line| format!("{}{line}\n", "> ".repeat(depth))).collect()
        };
        let (most_columns, most_quotes) = (crate::columns::MAX_COL_DEPTH, crate::quote::MAX_QUOTE_DEPTH);
        assert_eq!(found(&columns(most_columns)), [image(2 * most_columns + 2, "a.png", "甲")]);
        assert_eq!(found(&quotes(most_quotes)), [image(4, "a.png", "甲")]);
        // A footnote definition is read as a note of its own.
        let noted = |body: String| -> String {
            let lines: String = body.lines().map(|line| format!("    {line}\n")).collect();
            format!("Text[^1]\n\n[^1]: Note\n\n{lines}")
        };
        assert_eq!(found(&noted(quotes(most_quotes))), [image(8, "a.png", "甲")]);
        // One in a column is no footnote; what follows it has its own line.
        let inside = within(1, noted(columns(1)));
        assert_eq!(
            found(&format!("{inside}\n![甲](a.png)\n")),
            [image(inside.lines().count() + 2, "a.png", "甲")]
        );
        // One deeper stays source, and what follows it has its own line.
        for deeper in [columns(most_columns + 1), quotes(most_quotes + 1), columns(200), quotes(200)] {
            let line = deeper.lines().count() + 2;
            assert_eq!(found(&format!("{deeper}\n![乙](b.png)\n")), [image(line, "b.png", "乙")]);
        }
    }

    #[test]
    fn only_a_footnote_that_is_shown_has_pictures() {
        assert!(found("Text\n\n[^a]: ![x](a.png)\n").is_empty());
        // The first of two with one name is the one shown, and one that only
        // a shown one leads to is shown too.
        assert_eq!(
            found("Text[^a]\n\n[^c]: ![z](c.png)\n\n[^a]: ![x](a.png)[^b]\n\n[^a]: ![y](a.png)\n\n[^b]: ![w](a.png)\n"),
            [image(5, "a.png", "x"), image(9, "a.png", "w")]
        );
    }

    #[test]
    fn a_line_that_starts_with_a_quote_mark_of_its_own_is_found() {
        // The definition is no footnote in a quote; its code starts with `>`.
        assert_eq!(found("> [^a]: ![x](a.png)\n>     >q\n>\n> ![x](a.png)\n"), [image(4, "a.png", "x")]);
        assert_eq!(
            found("> ```\n> ![x](a.png)\n>\n> > q\n> ```\n>\n> ![x](a.png)\n"),
            [image(7, "a.png", "x")]
        );
    }

    #[test]
    fn a_note_without_pictures_has_none() {
        assert!(found("").is_empty());
        assert!(found("# Plan\n\nText with [a link](a.png).\n").is_empty());
    }
}
