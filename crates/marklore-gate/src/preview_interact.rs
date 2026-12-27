//! Pure link-navigation, selection, and text-extraction helpers for the
//! floating link preview card (`linkpreview.rs`), kept UI-free from `Editor`
//! and `Shell` state ownership.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::{Bounds, Pixels, Point, px};
use marklore_core::edit::{ATOM, Flat, Step, TextPath};
use marklore_core::{Block, Document, RawKind};

use crate::textblock::BlockLayout;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NoteLink {
    pub path: TextPath,
    pub range: Range<usize>,
    pub dest: String,
}

fn push_flat_links(doc: &Document, path: &TextPath, out: &mut Vec<NoteLink>) {
    let Some(flat) = doc.flat(path) else { return };
    let mut at = 0usize;
    for (len, meta) in &flat.links {
        let end = at + len;
        if let Some(m) = meta {
            out.push(NoteLink {
                path: path.clone(),
                range: at..end,
                dest: m.dest.clone(),
            });
        }
        at = end;
    }
}

fn collect_block_links(
    doc: &Document,
    block: &Block,
    path: &TextPath,
    details_folded: &impl Fn(&TextPath, bool) -> bool,
    out: &mut Vec<NoteLink>,
) {
    match block {
        Block::Paragraph(_) | Block::Heading { .. } => push_flat_links(doc, path, out),
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, b) in item.blocks.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(Step::List(i, c));
                    collect_block_links(doc, b, &p, details_folded, out);
                }
            }
        }
        Block::Quote(children) => {
            for (ci, child) in children.iter().enumerate() {
                let mut p = path.clone();
                p.steps.push(Step::Quote(ci));
                collect_block_links(doc, child, &p, details_folded, out);
            }
        }
        Block::Details { fold, children } => {
            let Some(summary) = children.first() else { return };
            let mut sp = path.clone();
            sp.steps.push(Step::Details(0));
            collect_block_links(doc, summary, &sp, details_folded, out);
            if !details_folded(path, fold.folded) {
                for (ci, child) in children.iter().enumerate().skip(1) {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Details(ci));
                    collect_block_links(doc, child, &cp, details_folded, out);
                }
            }
        }
        Block::Columns(cols) => {
            for (ci, col) in cols.iter().enumerate() {
                for (bi, b) in col.blocks.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(Step::Column(ci, bi));
                    collect_block_links(doc, b, &p, details_folded, out);
                }
            }
        }
        Block::Raw { kind: RawKind::Table, .. } => {
            if let Some((rows, cols)) = doc.table_cells(path) {
                for r in 0..rows {
                    for c in 0..cols {
                        let cell = TextPath { cell: Some((r, c)), ..path.clone() };
                        push_flat_links(doc, &cell, out);
                    }
                }
            }
        }
        Block::Raw { kind: RawKind::Html, .. } if doc.is_html_image_line(path) => {
            push_flat_links(doc, path, out);
        }
        _ => {}
    }
}

pub(super) fn collect_note_links(
    doc: &Document,
    hidden_block: impl Fn(usize) -> bool,
    details_folded: impl Fn(&TextPath, bool) -> bool,
) -> Vec<NoteLink> {
    let mut out = Vec::new();
    for (ix, entry) in doc.blocks.iter().enumerate() {
        if hidden_block(ix) {
            continue;
        }
        collect_block_links(doc, &entry.block, &TextPath::top(ix), &details_folded, &mut out);
    }
    out
}

pub(super) fn step_link_index(current: Option<usize>, len: usize, backward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, backward) {
        (None, false) => 0,
        (None, true) => len - 1,
        (Some(i), false) => (i + 1) % len,
        (Some(i), true) => if i == 0 { len - 1 } else { i - 1 },
    })
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PreviewPoint {
    pub path: TextPath,
    pub at: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewSelection {
    pub anchor: PreviewPoint,
    pub head: PreviewPoint,
    pub dragging: bool,
}

impl PreviewSelection {
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn ordered(&self) -> (&PreviewPoint, &PreviewPoint) {
        if self.anchor <= self.head {
            (&self.anchor, &self.head)
        } else {
            (&self.head, &self.anchor)
        }
    }

    pub fn range_for(&self, path: &TextPath, len: usize) -> Option<Range<usize>> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.ordered();
        if *path < start.path || *path > end.path {
            return None;
        }
        let lo = if *path == start.path { start.at.min(len) } else { 0 };
        let hi = if *path == end.path { end.at.min(len) } else { len };
        (lo < hi).then_some(lo..hi)
    }
}

fn clamp_char_boundary(s: &str, mut ix: usize, ceil: bool) -> usize {
    ix = ix.min(s.len());
    while ix > 0 && ix < s.len() && !s.is_char_boundary(ix) {
        if ceil {
            ix += 1;
        } else {
            ix -= 1;
        }
    }
    ix
}

/// The texts of block `b` in reading order: those of its property card as far as it is
/// unfolded, each with whether it begins a line, and the places of the body.
fn block_texts(doc: &Document, b: usize, unfolded: bool, more_open: bool) -> Vec<(TextPath, bool)> {
    doc.frontmatter_card_slots(b, unfolded, more_open)
        .into_iter()
        .map(|s| (Document::frontmatter_card_path(b, s.slot), s.row_break))
        .chain(doc.places_in(b).into_iter().map(|p| (p, true)))
        .collect()
}

pub(super) fn extract_selected_text(
    doc: &Document,
    sel: &PreviewSelection,
    unfolded: bool,
    more_open: bool,
) -> String {
    if sel.is_empty() {
        return String::new();
    }
    let (start, end) = sel.ordered();
    let mut pieces: Vec<(TextPath, bool, String)> = Vec::new();
    for b in 0..doc.blocks.len() {
        if b < start.path.block || b > end.path.block {
            continue;
        }
        for (path, begins_line) in block_texts(doc, b, unfolded, more_open) {
            if path < start.path || path > end.path {
                continue;
            }
            let Some(flat) = doc.flat(&path) else { continue };
            let Some(r) = sel.range_for(&path, flat.text.len()) else { continue };
            let lo = clamp_char_boundary(&flat.text, r.start, false);
            let hi = clamp_char_boundary(&flat.text, r.end, true);
            if lo >= hi {
                continue;
            }
            let cleaned: String = flat.text[lo..hi].chars().filter(|&c| c != ATOM).collect();
            if !cleaned.is_empty() {
                pieces.push((path, begins_line, cleaned));
            }
        }
    }
    let mut out = String::new();
    for (i, (path, begins_line, text)) in pieces.iter().enumerate() {
        if i > 0 {
            let prev = &pieces[i - 1].0;
            let same_table = prev.block == path.block && prev.steps == path.steps;
            let same_card = prev.block == path.block && doc.frontmatter_card_slot(path).is_some();
            let sep = match (same_table, prev.cell, path.cell) {
                _ if same_card => if *begins_line { "\n" } else { " " },
                (true, Some((r0, _)), Some((r1, _))) if r0 == r1 => "\t",
                (true, Some(_), Some(_)) => "\n",
                _ => "\n\n",
            };
            out.push_str(sep);
        }
        out.push_str(text);
    }
    out
}

pub(super) fn full_doc_selection(doc: &Document, unfolded: bool, more_open: bool) -> Option<PreviewSelection> {
    let mut first: Option<PreviewPoint> = None;
    let mut last: Option<PreviewPoint> = None;
    for b in 0..doc.blocks.len() {
        for (path, _) in block_texts(doc, b, unfolded, more_open) {
            let Some(flat) = doc.flat(&path) else { continue };
            if first.is_none() {
                first = Some(PreviewPoint { path: path.clone(), at: 0 });
            }
            last = Some(PreviewPoint { path, at: flat.text.len() });
        }
    }
    let (anchor, head) = (first?, last?);
    Some(PreviewSelection { anchor, head, dragging: false })
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(super) fn word_range_in(text: &str, at: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut ix = clamp_char_boundary(text, at, false);
    if ix == text.len() {
        ix = text[..ix].char_indices().next_back().map_or(0, |(i, _)| i);
    }
    let ch = text[ix..].chars().next().unwrap_or(' ');
    let word = is_word_char(ch);
    let mut start = ix;
    for (i, c) in text[..ix].char_indices().rev() {
        if is_word_char(c) != word || c.is_whitespace() != ch.is_whitespace() {
            break;
        }
        start = i;
    }
    let mut end = ix + ch.len_utf8();
    for (rel, c) in text[end..].char_indices() {
        if is_word_char(c) != word || c.is_whitespace() != ch.is_whitespace() {
            break;
        }
        end = ix + ch.len_utf8() + rel + c.len_utf8();
    }
    start..end
}

/// A text of the card, where it is, its layout, and what it shows within (a
/// table or code box scrolled sideways, a folded code box).
pub(crate) type PaintedFlat = (TextPath, Bounds<Pixels>, Rc<BlockLayout>, Bounds<Pixels>);

/// The card's texts as painted, and where. A frame that only scrolled paints
/// just the rows that came into view (the others stay on the list's layer), so
/// what is recorded is kept from frame to frame and moved along.
#[derive(Default)]
pub(crate) struct PaintedFlats {
    pub(crate) rows: Vec<PaintedFlat>,
    /// The texts being placed, not painted yet: `wrap_preview_target` brings
    /// the card to the words in one of them.
    pub(super) laid: Vec<PaintedFlat>,
    /// The rows painted since the last `moved`: their older records are gone.
    fresh: HashSet<usize>,
    /// Another number whenever `rows` are others, or elsewhere.
    pub(super) rev: u64,
}

impl PaintedFlats {
    pub(crate) fn record(&mut self, flat: PaintedFlat) {
        let block = flat.0.block;
        if self.fresh.insert(block) {
            self.rows.retain(|(p, ..)| p.block != block);
        }
        self.rows.push(flat);
        self.rev += 1;
    }

    /// Drops the texts of the blocks that are not `held` any more.
    pub(super) fn keep(&mut self, held: impl Fn(usize) -> bool) {
        let before = self.rows.len();
        self.rows.retain(|(p, ..)| held(p.block));
        self.rev += u64::from(self.rows.len() != before);
    }

    /// The list scrolled down by `dy` (`None`: its rows are others now) and
    /// holds the rows `held`.
    pub(crate) fn moved(&mut self, dy: Option<Pixels>, held: Range<usize>) {
        self.fresh.clear();
        self.laid.clear();
        self.keep(|block| dy.is_some() && held.contains(&block));
        let Some(dy) = dy.filter(|dy| *dy != px(0.0)) else { return };
        for (_, bounds, _, shown) in &mut self.rows {
            bounds.origin.y -= dy;
            shown.origin.y -= dy;
        }
        self.rev += 1;
    }
}

pub(super) fn hit_painted_flat(
    flats: &[PaintedFlat],
    pos: Point<Pixels>,
) -> Option<(TextPath, usize, Option<String>)> {
    if flats.is_empty() {
        return None;
    }
    for (path, bounds, lay, _) in flats {
        if bounds.contains(&pos) {
            let local = pos - bounds.origin;
            let at = lay.index_for(local);
            let link = lay.link_at(local).map(|(_, m, _)| m.dest.clone());
            return Some((path.clone(), at, link));
        }
    }
    let mut best: Option<(f32, usize)> = None;
    for (i, (_, bounds, ..)) in flats.iter().enumerate() {
        let dy = if pos.y < bounds.top() {
            f32::from(bounds.top() - pos.y)
        } else if pos.y > bounds.bottom() {
            f32::from(pos.y - bounds.bottom())
        } else {
            0.0
        };
        let dx = if pos.x < bounds.left() {
            f32::from(bounds.left() - pos.x)
        } else if pos.x > bounds.right() {
            f32::from(pos.x - bounds.right())
        } else {
            0.0
        };
        let dist = dy * 1000.0 + dx;
        if best.is_none_or(|(b, _)| dist < b) {
            best = Some((dist, i));
        }
    }
    let (_, idx) = best?;
    let (path, bounds, lay, _) = &flats[idx];
    let at = if pos.y < bounds.top() {
        0
    } else if pos.y > bounds.bottom() {
        lay.len()
    } else {
        lay.index_for(pos - bounds.origin)
    };
    let _ = Flat::default();
    Some((path.clone(), at, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_visible_links_and_steps_both_directions() {
        let md = "Start [one](a.md) and [two](https://example.com)\n\n\
                  - item [three](b.md)\n\n\
                  <details>\n<summary>Fold [sum](s.md)</summary>\n\n\
                  Hidden [inside](h.md)\n\n\
                  </details>\n\n\
                  | H |\n| --- |\n| [cell](c.md) |\n";
        let doc = Document::open(md);
        let links = collect_note_links(&doc, |_| false, |_, def| def);
        let dests: Vec<&str> = links.iter().map(|l| l.dest.as_str()).collect();
        assert_eq!(dests, vec!["a.md", "https://example.com", "b.md", "s.md", "c.md"]);

        assert_eq!(step_link_index(None, 5, false), Some(0));
        assert_eq!(step_link_index(None, 5, true), Some(4));
        assert_eq!(step_link_index(Some(4), 5, false), Some(0));
        assert_eq!(step_link_index(Some(0), 5, true), Some(4));
        assert_eq!(step_link_index(None, 0, false), None);

        // Unfolding <details> exposes the nested link in order.
        let unfolded = collect_note_links(&doc, |_| false, |_, _| false);
        let dests2: Vec<&str> = unfolded.iter().map(|l| l.dest.as_str()).collect();
        assert_eq!(dests2, vec!["a.md", "https://example.com", "b.md", "s.md", "h.md", "c.md"]);
    }

    #[test]
    fn extracts_selected_text_across_blocks_code_and_tables() {
        let md = "Alpha beta\n\n```rust\nlet x = 1;\n```\n\n| A | B |\n| --- | --- |\n| c1 | c2 |\n";
        let doc = Document::open(md);
        let p0 = doc.places_in(0)[0].clone();
        let p1 = doc.places_in(1)[0].clone();
        let sel = PreviewSelection {
            anchor: PreviewPoint { path: p0, at: 6 },
            head: PreviewPoint { path: p1, at: 5 },
            dragging: false,
        };
        assert_eq!(extract_selected_text(&doc, &sel, false, false), "beta\n\nlet x");

        // Reverse drag yields identical text.
        let rev = PreviewSelection {
            anchor: sel.head.clone(),
            head: sel.anchor.clone(),
            dragging: false,
        };
        assert_eq!(extract_selected_text(&doc, &rev, false, false), "beta\n\nlet x");

        let all = full_doc_selection(&doc, false, false).unwrap();
        assert_eq!(
            extract_selected_text(&doc, &all, false, false),
            "Alpha beta\n\nlet x = 1;\n\nA\tB\nc1\tc2"
        );
    }

    /// A selection over the property card copies what the card shows, as it does in the editor.
    #[test]
    fn a_selection_over_the_property_card_copies_the_texts_it_shows() {
        let doc = Document::open("---\ntitle: Name\nuuid: u-1\nauthor: Ann\ntags: [x, y]\n---\n\nBody\n");
        let copy_all = |unfolded, more_open| {
            let all = full_doc_selection(&doc, unfolded, more_open).unwrap();
            extract_selected_text(&doc, &all, unfolded, more_open)
        };
        assert_eq!(copy_all(false, false), "Name\n\nBody");
        assert_eq!(copy_all(true, false), "Name\nAnn\nx y\n\nBody");
        assert_eq!(copy_all(true, true), "Name\nAnn\nx y\nu-1\n\nBody");

        let slot = |slot, at| PreviewPoint { path: Document::frontmatter_card_path(0, slot), at };
        let sel = PreviewSelection { anchor: slot(1, 1), head: slot(2, 1), dragging: false };
        assert_eq!(extract_selected_text(&doc, &sel, true, false), "nn\nx");
    }

    #[test]
    fn word_range_finds_word_boundaries() {
        let s = "hello world_two!";
        assert_eq!(&s[word_range_in(s, 1)], "hello");
        assert_eq!(&s[word_range_in(s, 8)], "world_two");
        assert_eq!(&s[word_range_in(s, 15)], "!");
    }
}
