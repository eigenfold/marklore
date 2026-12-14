//! Maps the gate's flat rich-text offsets to the Markdown anchors on disk.

use std::collections::HashMap;
use std::ops::Range;

use marklore_core::edit::{ATOM, Caret, Step, TextPath};
use marklore_core::rawview::{self, RawView};
use marklore_core::{Block, Document, RawKind};
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

pub(super) struct Positions {
    pub text: String,
    pub(super) blocks: Vec<Option<Range<usize>>>,
    mapped: HashMap<usize, Vec<Leaf>>,
    raw_mapped: HashMap<usize, Vec<RawLeaf>>,
}

struct Leaf {
    path: TextPath,
    glyphs: Vec<(Range<usize>, Range<usize>)>,
}

struct RawLeaf {
    path: TextPath,
    slot: usize,
    glyphs: Vec<(Range<usize>, Range<usize>)>,
}

impl Positions {
    pub fn new(doc: &Document) -> Self {
        let text = doc.save();
        // Re-read the saved Markdown for current slot offsets. The original
        // slots are deliberately retained by the editor to preserve bytes.
        let saved = Document::open(&text);
        let starts = crate::modes::slot_offsets(&saved, text.len());
        let blocks = doc.blocks.iter().enumerate().map(|(i, entry)| {
            let slot = saved.blocks.get(i)?.origin?;
            let saved = saved.slots().get(slot)?;
            let start = *starts.get(slot)?;
            let end = start + saved.text.as_ref()?.len();
            (entry.block == saved.node).then_some(start..end)
        }).collect();
        Self { text, blocks, mapped: HashMap::new(), raw_mapped: HashMap::new() }
    }

    fn leaves(&mut self, doc: &Document, block: usize) -> &[Leaf] {
        let Some(span) = self.blocks.get(block).and_then(Clone::clone) else { return &[] };
        let text = &self.text;
        self.mapped.entry(block).or_insert_with(|| {
            let paths = editable_paths_in(doc, block);
            if paths.is_empty() {
                return Vec::new();
            }
            if paths.iter().all(|p| p.cell.is_some()) {
                let cells = table_cell_glyphs(&text[span.clone()]);
                return paths.into_iter().filter_map(|path| {
                    let (r, c) = path.cell?;
                    let flat = doc.flat(&path)?;
                    let cell_glyphs = cells.get(r).and_then(|row| row.get(c))?;
                    let map = match_glyphs(&flat.text, cell_glyphs, span.start, 0).0;
                    Some(Leaf { path, glyphs: map })
                }).collect();
            }
            let glyphs = if matches!(
                doc.blocks.get(block).map(|e| &e.block),
                Some(Block::Columns(_))
            ) {
                columns_source_glyphs(&text[span.clone()])
            } else {
                source_glyphs(&text[span.clone()])
            };
            let mut next = 0;
            paths.into_iter().filter_map(|path| {
                let flat = doc.flat(&path)?;
                let (map, advanced) = match_glyphs(&flat.text, &glyphs, span.start, next);
                next = advanced;
                Some(Leaf { path, glyphs: map })
            }).collect()
        })
    }

    fn raw_leaves(&mut self, doc: &Document, block: usize) -> &[RawLeaf] {
        let Some(span) = self.blocks.get(block).and_then(Clone::clone) else { return &[] };
        let text = &self.text;
        self.raw_mapped.entry(block).or_insert_with(|| {
            let raws = raw_paths_in(doc, block);
            if raws.is_empty() {
                return Vec::new();
            }
            let mut out = Vec::new();
            let mut search_from = span.start;
            for (path, kind, source) in raws {
                let raw_start = if path.steps.is_empty() {
                    span.start
                } else if let Some(rel) = text[search_from..span.end].find(&source) {
                    let at = search_from + rel;
                    search_from = at + source.len();
                    at
                } else {
                    continue;
                };
                let raw_slice = if path.steps.is_empty() {
                    &text[span.clone()]
                } else {
                    &text[raw_start..raw_start + source.len()]
                };
                let glyphs = raw_block_glyphs(kind, raw_slice);
                let segments = crate::rawdraw::extract_raw_mark_segments(kind, &source);
                let mut next = 0;
                for (slot, seg_text) in segments {
                    if seg_text.is_empty() {
                        continue;
                    }
                    let (map, advanced) = align_segment(&seg_text, &glyphs, raw_start, next);
                    next = advanced;
                    if !map.is_empty() {
                        out.push(RawLeaf { path: path.clone(), slot, glyphs: map });
                    }
                }
            }
            out
        })
    }

    pub fn selected(&mut self, doc: &Document, a: &Caret, b: &Caret) -> Option<Range<usize>> {
        let first = self.leaves(doc, a.path.block).iter().find(|l| l.path == a.path)?;
        let start = first.glyphs.iter().find(|(r, _)| r.start >= a.at)
            .map(|(_, s)| s.start).or_else(|| first.glyphs.last().map(|(_, s)| s.end))?;
        let last = self.leaves(doc, b.path.block).iter().find(|l| l.path == b.path)?;
        let end = last.glyphs.iter().rev().find(|(r, _)| r.end <= b.at)
            .map(|(_, s)| s.end).or_else(|| last.glyphs.first().map(|(_, s)| s.start))?;
        (start < end).then_some(start..end)
    }

    pub fn rich(&mut self, doc: &Document, span: Range<usize>) -> Vec<(TextPath, Range<usize>)> {
        let blocks = self.blocks.iter().enumerate().filter_map(|(i, r)| {
            r.as_ref().filter(|r| r.start < span.end && span.start < r.end).map(|_| i)
        }).collect::<Vec<_>>();
        let mut found = Vec::new();
        for block in blocks {
            for leaf in self.leaves(doc, block) {
                let mut covered = leaf.glyphs.iter().filter(|(_, source)| {
                    source.start < span.end && span.start < source.end
                });
                if let Some((first, _)) = covered.next() {
                    let end = covered.next_back().map_or(first.end, |(last, _)| last.end);
                    found.push((leaf.path.clone(), first.start..end));
                }
            }
        }
        found
    }

    pub fn raw_rich(&mut self, doc: &Document, span: Range<usize>) -> Vec<(TextPath, usize, Range<usize>)> {
        let blocks = self.blocks.iter().enumerate().filter_map(|(i, r)| {
            r.as_ref().filter(|r| r.start < span.end && span.start < r.end).map(|_| i)
        }).collect::<Vec<_>>();
        let mut found = Vec::new();
        for block in blocks {
            for leaf in self.raw_leaves(doc, block) {
                let mut covered = leaf.glyphs.iter().filter(|(_, source)| {
                    source.start < span.end && span.start < source.end
                });
                if let Some((first, _)) = covered.next() {
                    let end = covered.next_back().map_or(first.end, |(last, _)| last.end);
                    found.push((leaf.path.clone(), leaf.slot, first.start..end));
                }
            }
        }
        found
    }
}

fn editable_paths_in(doc: &Document, block: usize) -> Vec<TextPath> {
    let mut out = Vec::new();
    if let Some(entry) = doc.blocks.get(block) {
        collect_editable(doc, &entry.block, &TextPath::top(block), &mut out);
    }
    out
}

fn collect_editable(doc: &Document, block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::Paragraph(_) | Block::Heading { .. } => out.push(base.clone()),
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    collect_editable(doc, child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                collect_editable(doc, child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                collect_editable(doc, child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_editable(doc, child, &p, out);
                }
            }
        }
        Block::Raw { kind: RawKind::Html, source } if marklore_core::imglayout::is_html_image_line(source) => {
            out.push(base.clone());
        }
        Block::Raw { kind: RawKind::Table, .. } => {
            if let Some((rows, cols)) = doc.table_cells(base) {
                for r in 0..rows {
                    for c in 0..cols {
                        out.push(TextPath { cell: Some((r, c)), ..base.clone() });
                    }
                }
            }
        }
        _ => {}
    }
}

fn raw_paths_in(doc: &Document, block: usize) -> Vec<(TextPath, RawKind, String)> {
    let mut out = Vec::new();
    if let Some(entry) = doc.blocks.get(block) {
        collect_raw(doc, &entry.block, &TextPath::top(block), &mut out);
    }
    out
}

fn collect_raw(
    doc: &Document,
    block: &Block,
    base: &TextPath,
    out: &mut Vec<(TextPath, RawKind, String)>,
) {
    match block {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    collect_raw(doc, child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                collect_raw(doc, child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                collect_raw(doc, child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_raw(doc, child, &p, out);
                }
            }
        }
        Block::Raw { kind, source } => {
            let skip = *kind == RawKind::FrontMatter
                || (*kind == RawKind::Table && doc.table_cells(base).is_some())
                || (*kind == RawKind::Code && doc.is_code(base))
                || (*kind == RawKind::Html && marklore_core::imglayout::is_html_image_line(source))
                || (*kind == RawKind::Other && doc.is_footnote_def(base));
            if !skip {
                out.push((base.clone(), *kind, source.clone()));
            }
        }
        _ => {}
    }
}

fn char_matches(g: char, c: char) -> bool {
    g == c || (c.is_whitespace() && g.is_whitespace())
}

fn match_glyphs(
    flat_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    mut next: usize,
) -> (Vec<(Range<usize>, Range<usize>)>, usize) {
    let mut map = Vec::new();
    for (at, c) in flat_text.char_indices() {
        let matched = glyphs[next..].iter().take(16).position(|(g, _)| char_matches(*g, c));
        if let Some(i) = matched {
            let range = &glyphs[next + i].1;
            map.push((at..at + c.len_utf8(), base + range.start..base + range.end));
            next += i + 1;
        }
    }
    (map, next)
}

fn try_align_exact(
    seg_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    start: usize,
) -> Option<(Vec<(Range<usize>, Range<usize>)>, usize)> {
    let mut map = Vec::new();
    let mut next = start;
    for (at, c) in seg_text.char_indices() {
        let i = glyphs[next..].iter().take(16).position(|(g, _)| char_matches(*g, c))?;
        let range = &glyphs[next + i].1;
        map.push((at..at + c.len_utf8(), base + range.start..base + range.end));
        next += i + 1;
    }
    Some((map, next))
}

fn align_segment(
    seg_text: &str,
    glyphs: &[(char, Range<usize>)],
    base: usize,
    next: usize,
) -> (Vec<(Range<usize>, Range<usize>)>, usize) {
    let Some(first) = seg_text.chars().next() else {
        return (Vec::new(), next);
    };
    for start in next..glyphs.len() {
        if char_matches(glyphs[start].0, first)
            && let Some(found) = try_align_exact(seg_text, glyphs, base, start)
        {
            return found;
        }
    }
    match_glyphs(seg_text, glyphs, base, next)
}

fn push_cmark_event_glyphs(
    text: &str,
    event: Event<'_>,
    range: Range<usize>,
    atom_end: &mut usize,
    out: &mut Vec<(char, Range<usize>)>,
) {
    if range.start < *atom_end {
        return;
    }
    match event {
        Event::Text(value) | Event::Code(value) => {
            let raw = &text[range.clone()];
            if raw.starts_with('&') && raw.ends_with(';') && raw != value.as_ref() {
                out.extend(value.chars().map(|c| (c, range.clone())));
                return;
            }
            let start = range.start + raw.find(value.as_ref()).unwrap_or(0);
            let exact = text.get(start..start + value.len()) == Some(value.as_ref());
            let mut from = start;
            for c in value.chars() {
                let at = if exact {
                    let at = from;
                    from += c.len_utf8();
                    at..from
                } else if let Some(i) = text[from..range.end].find(c) {
                    let at = from + i;
                    from = at + c.len_utf8();
                    at..from
                } else {
                    range.clone()
                };
                out.push((c, at));
            }
        }
        Event::SoftBreak => out.push((' ', range)),
        Event::Start(Tag::Image { .. } | Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
            *atom_end = range.end;
            out.push((ATOM, range));
        }
        Event::HardBreak | Event::InlineMath(_) | Event::DisplayMath(_) |
        Event::FootnoteReference(_) | Event::InlineHtml(_) => out.push((ATOM, range)),
        _ => {}
    }
}

fn source_glyphs(text: &str) -> Vec<(char, Range<usize>)> {
    let mut out = Vec::new();
    let mut atom_end = 0;
    for (event, range) in Parser::new_ext(text, marklore_core::read::options()).into_offset_iter() {
        push_cmark_event_glyphs(text, event, range, &mut atom_end, &mut out);
    }
    out
}

fn table_cell_glyphs(text: &str) -> Vec<Vec<Vec<(char, Range<usize>)>>> {
    let mut rows = Vec::new();
    let mut row: Vec<Vec<(char, Range<usize>)>> = Vec::new();
    let mut cell: Option<Vec<(char, Range<usize>)>> = None;
    let mut atom_end = 0;
    for (event, range) in Parser::new_ext(text, marklore_core::read::options()).into_offset_iter() {
        match event {
            Event::Start(Tag::TableHead | Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                rows.push(std::mem::take(&mut row));
            }
            Event::Start(Tag::TableCell) => {
                cell = Some(Vec::new());
                atom_end = 0;
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(c) = cell.take() {
                    row.push(c);
                }
            }
            other => {
                if let Some(c) = cell.as_mut() {
                    push_cmark_event_glyphs(text, other, range, &mut atom_end, c);
                }
            }
        }
    }
    rows
}

fn raw_block_glyphs(kind: RawKind, source: &str) -> Vec<(char, Range<usize>)> {
    match rawview::parse(kind, source) {
        RawView::Html(_) => html_source_glyphs(source),
        RawView::Table(_) if kind == RawKind::Html => html_source_glyphs(source),
        RawView::Columns(_) => columns_source_glyphs(source),
        RawView::Table(_) | RawView::Quote(_) => source_glyphs(source),
        RawView::Code { .. } | RawView::Rule | RawView::FrontMatter(_) | RawView::Fallback => {
            source.char_indices().map(|(i, c)| (c, i..i + c.len_utf8())).collect()
        }
    }
}

fn columns_source_glyphs(source: &str) -> Vec<(char, Range<usize>)> {
    let Some(cols) = marklore_core::columns::parse(source) else {
        return source_glyphs(source);
    };
    let mut out = Vec::new();
    let mut search = 0usize;
    for col in cols {
        if col.body.is_empty() {
            continue;
        }
        let Some(rel) = source[search..].find(&col.body) else { continue };
        let start = search + rel;
        search = start + col.body.len();
        for (ch, range) in source_glyphs(&col.body) {
            out.push((ch, start + range.start..start + range.end));
        }
    }
    out
}

fn html_source_glyphs(source: &str) -> Vec<(char, Range<usize>)> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if source[i..].starts_with("<!--")
                && let Some(end) = source[i + 4..].find("-->")
            {
                i += 4 + end + 3;
                continue;
            }
            if let Some(gt) = find_html_tag_end(source, i + 1) {
                let inner = source[i + 1..gt].trim();
                let name_end = inner
                    .bytes()
                    .position(|b| b.is_ascii_whitespace() || b == b'/')
                    .unwrap_or(inner.len());
                let name = inner[..name_end].to_ascii_lowercase();
                if name == "br" {
                    out.push(('\n', i..gt + 1));
                } else if name == "img" {
                    out.push((ATOM, i..gt + 1));
                }
                i = gt + 1;
                continue;
            }
        }
        let next_lt = source[i..].find('<').map_or(bytes.len(), |p| i + p);
        let mut prev_ws = false;
        let mut j = i;
        while j < next_lt {
            if bytes[j].is_ascii_whitespace() {
                let ws_start = j;
                while j < next_lt && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if !prev_ws {
                    out.push((' ', ws_start..j));
                    prev_ws = true;
                }
                continue;
            }
            if bytes[j] == b'&'
                && let Some(semi) = bytes[j + 1..next_lt].iter().position(|&b| b == b';').filter(|&p| p <= 16)
                && let Some(decoded) = decode_html_entity(&source[j + 1..j + 1 + semi])
            {
                let end = j + 1 + semi + 1;
                out.push((decoded, j..end));
                j = end;
                prev_ws = false;
                continue;
            }
            let ch = source[j..next_lt].chars().next().expect("valid utf8 boundary");
            let end = j + ch.len_utf8();
            out.push((ch, j..end));
            j = end;
            prev_ws = false;
        }
        i = next_lt;
    }
    out
}

fn find_html_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn decode_html_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{00A0}'),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            char::from_u32(u32::from_str_radix(&entity[2..], 16).ok()?)
        }
        _ if entity.starts_with('#') => char::from_u32(entity[1..].parse::<u32>().ok()?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_ranges_skip_markup_and_link_destinations() {
        let md = "# Header\n\n**repeat** [repeat](repeat) &amp; last\n";
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        let path = TextPath::top(1);
        let a = Caret { path: path.clone(), at: 7 };
        let b = Caret { path: path.clone(), at: 13 };
        let range = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[range.clone()], "repeat");
        assert_eq!(range.start, md.find("[repeat]").unwrap() + 1);
        assert_eq!(map.rich(&doc, range), vec![(path.clone(), 7..13)]);
        let amp = md.find("&amp;").unwrap();
        assert_eq!(map.rich(&doc, amp..amp + 5), vec![(path.clone(), 14..15)]);
        let a = Caret { path: path.clone(), at: 14 };
        let b = Caret { path, at: 15 };
        assert_eq!(map.selected(&doc, &a, &b), Some(amp..amp + 5));
    }

    #[test]
    fn table_cell_selection_and_cross_cell_boundary() {
        let md = "| Left | Center | Right |\n| :--- | :---: | ---: |\n| **Alpha** | `Beta` \\| x | Gamma |\n";
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);
        let c10 = TextPath { cell: Some((1, 0)), ..TextPath::top(0) };
        let c11 = TextPath { cell: Some((1, 1)), ..TextPath::top(0) };
        let c01 = TextPath { cell: Some((0, 1)), ..TextPath::top(0) };

        // Header cell round-trip
        let a = Caret { path: c01.clone(), at: 0 };
        let b = Caret { path: c01.clone(), at: 6 };
        let hrange = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[hrange.clone()], "Center");
        assert_eq!(map.rich(&doc, hrange), vec![(c01, 0..6)]);

        // Single body cell with escaped pipe
        let flat11 = doc.flat(&c11).unwrap();
        assert_eq!(flat11.text, "Beta | x");
        let a = Caret { path: c11.clone(), at: 0 };
        let b = Caret { path: c11.clone(), at: flat11.text.len() };
        let range11 = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[range11.clone()], "Beta` \\| x");
        assert_eq!(map.rich(&doc, range11), vec![(c11.clone(), 0..flat11.text.len())]);

        // Cross-cell span covers both cells
        let a = Caret { path: c10.clone(), at: 0 };
        let b = Caret { path: c11.clone(), at: 4 };
        let cross = map.selected(&doc, &a, &b).unwrap();
        assert_eq!(&map.text[cross.clone()], "Alpha** | `Beta");
        assert_eq!(map.rich(&doc, cross), vec![(c10, 0..5), (c11, 0..4)]);
    }

    #[test]
    fn raw_html_and_columns_map_to_slots() {
        let md = concat!(
            "<div align=\"center\"><b>Hello</b> &amp; <i>world</i></div>\n\n",
            "<details>\n<summary>Tap</summary>\nHidden body\n</details>\n\n",
            "<p>H<sub>2</sub>O</p>\n\n",
            "<table><thead><tr><th>Col</th></tr></thead><tbody><tr><td>Cell</td></tr></tbody></table>\n\n",
            "<div class=\"columns\">\n<div class=\"column\">\n\nLeft **bold**\n\n</div>\n<div class=\"column\">\n\nRight\n\n</div>\n</div>\n\n",
            "<fieldset>Unsupported raw</fieldset>\n\n",
            "<section>Kept raw</section>\n",
        );
        let doc = Document::open(md);
        let mut map = Positions::new(&doc);

        let w = md.find("<b>Hello</b> &amp; <i>world</i>").unwrap();
        let w_end = w + "<b>Hello</b> &amp; <i>world</i>".len();
        assert_eq!(map.raw_rich(&doc, w..w_end), vec![(TextPath::top(0), 0, 0.."Hello & world".len())]);

        let tap = md.find("Tap").unwrap();
        assert_eq!(map.raw_rich(&doc, tap..tap + 3), vec![(TextPath::top(1), 0, 0..3)]);
        let hidden = md.find("Hidden body").unwrap();
        assert!(map.raw_rich(&doc, hidden..hidden + 11).is_empty());

        let h2o = md.find("H<sub>2</sub>O").unwrap();
        assert_eq!(map.raw_rich(&doc, h2o..h2o + "H<sub>2</sub>O".len()), vec![(TextPath::top(2), 0, 0..3)]);

        let cell = md.find("Cell").unwrap();
        assert_eq!(map.raw_rich(&doc, cell..cell + 4), vec![(TextPath::top(3), 1, 0..4)]);

        let bold = md.find("bold").unwrap();
        assert_eq!(
            map.rich(&doc, bold..bold + 4),
            vec![(TextPath { block: 4, steps: vec![Step::Column(0, 0)], cell: None }, 5..9)]
        );

        let raw_text = md.find("Unsupported raw").unwrap();
        let start = raw_text - "<fieldset>".len();
        assert_eq!(
            map.raw_rich(&doc, raw_text..raw_text + "Unsupported raw".len()),
            vec![(TextPath::top(5), 0, (raw_text - start)..(raw_text - start + "Unsupported raw".len()))]
        );

        // A section the sanitizer keeps reads as its text, not its source.
        let kept = md.find("Kept raw").unwrap();
        let hits = map.raw_rich(&doc, kept..kept + 8);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].0.clone(), hits[0].2.clone()), (TextPath::top(6), 0..8));
    }
}
