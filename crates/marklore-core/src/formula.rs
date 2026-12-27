//! Inline formulas opened for editing (ARCHITECTURE.md L6), as the Electron editor
//! does it (`src/rich/math.js`): going into a formula turns it into its
//! source, text marked `src`, right where it was; once the caret has left
//! that text, it is a formula again, or stays text if it no longer reads as
//! exactly one formula.

use std::ops::Range;

use crate::doc::Document;
use crate::edit::{ATOM, Flat, TextPath};
use crate::model::{Block, Inline, Marks, MathDelim};
use crate::read::parse_blocks;

impl Flat {
    /// Puts `piece` in place of `from..to`.
    pub fn splice(&mut self, from: usize, to: usize, piece: &Flat) {
        let right = self.split_off(to);
        self.delete(from, self.text.len());
        self.append(piece);
        self.append(&right);
    }

    /// The byte ranges of text marked `src` (each formula open for editing).
    pub fn sources(&self) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        let mut pos = 0;
        for &(len, m) in &self.marks {
            if m.src {
                match out.last_mut() {
                    Some(r) if r.end == pos => r.end += len,
                    _ => out.push(pos..pos + len),
                }
            }
            pos += len;
        }
        out
    }

    /// The object at byte `at`, if one starts there.
    pub fn atom_at(&self, at: usize) -> Option<&Inline> {
        self.atom_index(at).and_then(|i| self.atoms.get(i))
    }
}

/// `$ x $` without the blanks next to its dollars, which keep it from being
/// read as a formula. A final `\ ` (a space in the formula) stays, with `{}`
/// after it. `None` if there is nothing to take away.
fn without_end_blanks(text: &str) -> Option<String> {
    let inner = text.strip_prefix('$')?.strip_suffix('$')?;
    let from_start = inner.trim_start();
    let kept = from_start.trim_end();
    if kept.len() == inner.len() || kept.is_empty() {
        return None;
    }
    let slashes = kept.len() - kept.trim_end_matches('\\').len();
    let spaced = slashes % 2 == 1 && kept.len() < from_start.len();
    Some(format!("${kept}{}$", if spaced { " {}" } else { "" }))
}

/// The source text, if it reads as a single inline formula or footnote ref.
fn inline_of(text: &str) -> Option<Inline> {
    let blocks = parse_blocks(text);
    match blocks.as_slice() {
        [Block::Paragraph(inl)] => match inl.as_slice() {
            [m @ Inline::Math { .. }] => Some(m.clone()),
            [r @ Inline::Raw { source }] if crate::footnotes::is_any_footnote_ref(source) => {
                Some(r.clone())
            }
            _ => None,
        },
        [Block::MathDisplay { tex }] => {
            let trimmed = text.trim();
            if trimmed.starts_with("$$") && trimmed.ends_with("$$") {
                Some(Inline::Math { tex: tex.clone(), delim: MathDelim::DoubleDollar })
            } else if trimmed.starts_with("\\[") && trimmed.ends_with("\\]") {
                Some(Inline::Math { tex: tex.clone(), delim: MathDelim::Bracket })
            } else if trimmed.starts_with("\\begin{") {
                Some(Inline::Math { tex: tex.clone(), delim: MathDelim::Env })
            } else {
                None
            }
        }
        _ => None,
    }
}

impl Document {
    /// Opens the inline formula at byte `at` of the text block `p`: its
    /// source in its place. Gives the source's range.
    pub fn open_formula(&mut self, p: &TextPath, at: usize) -> Option<Range<usize>> {
        let mut f = self.flat(p)?;
        let Some(Inline::Math { tex, delim }) = f.atom_at(at) else { return None };
        let link = f.link_at_byte(at).cloned();
        let html = f.html_marks_at_byte(at).to_vec();
        let source = delim.wrap(tex);
        f.splice(at, at + ATOM.len_utf8(), &Flat::text_piece(&source, Marks { src: true, ..Marks::default() }, link, html));
        self.set_flat(p, &f);
        Some(at..at + source.len())
    }

    /// Opens an inline raw atom (such as a footnote reference `[^label]`) at
    /// byte `at` of `p` into editable `src`-marked text, returning its byte range.
    pub fn open_raw_inline(&mut self, p: &TextPath, at: usize) -> Option<Range<usize>> {
        let mut f = self.flat(p)?;
        let Some(Inline::Raw { source }) = f.atom_at(at) else { return None };
        let source = source.clone();
        let link = f.link_at_byte(at).cloned();
        let html = f.html_marks_at_byte(at).to_vec();
        f.splice(at, at + ATOM.len_utf8(), &Flat::text_piece(&source, Marks { src: true, ..Marks::default() }, link, html));
        self.set_flat(p, &f);
        Some(at..at + source.len())
    }

    /// Puts `tex` in the inline formula at byte `at` of the text block `p`
    /// (the editor's formula popover committing): as if its source had been
    /// opened, retyped as `$tex$` and closed again, so a link or HTML around
    /// it stays and a source that no longer reads as one formula becomes
    /// text. An empty `tex` removes the formula. Gives the length of what
    /// now stands in its place.
    pub fn set_formula(&mut self, p: &TextPath, at: usize, tex: &str) -> Option<usize> {
        let delim = match self.flat(p)?.atom_at(at) {
            Some(Inline::Math { delim, .. }) => *delim,
            _ => return None,
        };
        let r = self.open_formula(p, at)?;
        let mut f = self.flat(p)?;
        if tex.is_empty() {
            f.delete(r.start, r.end);
            self.set_flat(p, &f);
            return Some(0);
        }
        let link = f.link_at_byte(r.start).cloned();
        let html = f.html_marks_at_byte(r.start).to_vec();
        let source = delim.wrap(tex);
        f.splice(r.start, r.end, &Flat::text_piece(&source, Marks { src: true, ..Marks::default() }, link, html));
        self.set_flat(p, &f);
        let changes = self.close_formulas(p, None);
        Some(changes.iter().find(|(c, _)| c.start == r.start).map_or(source.len(), |(_, len)| *len))
    }

    /// Closes the formulas open in the text block `p`, except one the
    /// selection `keep` lies in (its start strictly inside the source, its
    /// end not past it): each becomes a formula again, or plain text.
    /// Gives each change as (range before, length after), in order.
    pub fn close_formulas(&mut self, p: &TextPath, keep: Option<Range<usize>>) -> Vec<(Range<usize>, usize)> {
        let Some(mut f) = self.flat(p) else { return Vec::new() };
        let runs = f.sources();
        let mut changes = Vec::new();
        for r in runs.into_iter().rev() {
            if keep.as_ref().is_some_and(|k| k.start > r.start && k.start < r.end && k.end <= r.end) {
                continue;
            }
            let text = f.text[r.clone()].to_string();
            let read = || inline_of(&text).or_else(|| inline_of(&without_end_blanks(&text)?));
            let piece = match crate::read::with_ref_defs_arc(self.ref_defs_arc(), read) {
                Some(m) => {
                    let mut wrapped = m;
                    for hm in f.html_marks_at_byte(r.start).iter().rev() {
                        wrapped = Inline::Html { mark: hm.clone(), children: vec![wrapped] };
                    }
                    if let Some(link) = f.link_at_byte(r.start) {
                        let (dest, title) = if link.ref_label.is_some() {
                            (String::new(), String::new())
                        } else {
                            (link.dest.clone(), link.title.clone())
                        };
                        wrapped = Inline::Link {
                            dest,
                            title,
                            ref_label: link.ref_label.clone(),
                            children: vec![wrapped],
                        };
                    }
                    Flat::from_inlines(&[wrapped])
                }
                None => {
                    // Its own marks, less `src`.
                    let mut plain = f.clone();
                    plain.delete(r.end, plain.text.len());
                    plain.delete(0, r.start);
                    for (_, m) in plain.marks.iter_mut() {
                        m.src = false;
                    }
                    plain
                }
            };
            changes.push((r.clone(), piece.text.len()));
            f.splice(r.start, r.end, &piece);
        }
        if !changes.is_empty() {
            self.set_flat(p, &f);
        }
        changes.reverse();
        changes
    }
}

/// Whether a block holds a formula open for editing (cheap: no flat text).
pub fn has_source(b: &Block) -> bool {
    fn open_in_inline(i: &Inline) -> bool {
        match i {
            Inline::Text { marks, .. } => marks.src,
            Inline::Link { children, .. } | Inline::Html { children, .. } => children.iter().any(open_in_inline),
            _ => false,
        }
    }
    let open = |i: &[Inline]| i.iter().any(open_in_inline);
    match b {
        Block::Paragraph(i) | Block::Heading { content: i, .. } => open(i),
        Block::List { items, .. } => items.iter().any(|it| it.blocks.iter().any(has_source)),
        Block::Quote(children) => children.iter().any(has_source),
        _ => false,
    }
}

/// An object the first Backspace or Delete beside it selects whole (the
/// next removes it), as Electron's `grab`: a formula, inline HTML, a
/// footnote reference. Not an image, a link or an autolink.
pub fn picked(a: &Inline) -> bool {
    match a {
        Inline::Math { .. } => true,
        Inline::Raw { source } => {
            let autolink = source.starts_with('<')
                && source.ends_with('>')
                && !source.contains(char::is_whitespace)
                && (source.contains('@') || source[1..].split_once(':').is_some_and(|(s, _)| s.len() > 1 && s.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))));
            (source.starts_with('<') && !autolink && !crate::images::is_image_raw(source))
                || crate::footnotes::is_any_footnote_ref(source)
        }
        _ => false,
    }
}

/// Where byte `at` of a block is after `changes` (from `close_formulas`); a
/// place inside a changed range goes to the end of what replaced it.
pub fn map_offset(at: usize, changes: &[(Range<usize>, usize)]) -> usize {
    let mut shift: isize = 0;
    for (r, len) in changes {
        if at >= r.end {
            shift += *len as isize - r.len() as isize;
        } else if at > r.start {
            return (r.start as isize + shift) as usize + len;
        } else {
            break;
        }
    }
    (at as isize + shift) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(src: &str) -> Document {
        Document::open(src)
    }

    #[test]
    fn open_then_close_gives_the_formula_back() {
        let mut d = doc("a $x^2$ b\n");
        let p = TextPath::top(0);
        let r = d.open_formula(&p, 2).unwrap();
        assert_eq!(d.flat(&p).unwrap().text, "a $x^2$ b");
        assert_eq!(r, 2..7);
        // The caret inside: it stays open.
        assert!(d.close_formulas(&p, Some(4..4)).is_empty());
        // Saved while open: as written.
        assert_eq!(d.save(), "a $x^2$ b\n");
        let ch = d.close_formulas(&p, Some(8..8));
        assert_eq!(ch, vec![(2..7, ATOM.len_utf8())]);
        assert_eq!(map_offset(8, &ch), 2 + ATOM.len_utf8() + 1);
        assert_eq!(d.save(), "a $x^2$ b\n");
        assert!(d.flat(&p).unwrap().sources().is_empty());
    }

    #[test]
    fn open_raw_inline_handles_inline_footnotes() {
        let mut d = doc("Area^[Proof] here.\n");
        let p = TextPath::top(0);
        let at = d.flat(&p).unwrap().text.find(ATOM).unwrap();
        let r = d.open_raw_inline(&p, at).unwrap();
        assert_eq!(&d.flat(&p).unwrap().text[r.clone()], "^[Proof]");
        assert_eq!(d.save(), "Area^[Proof] here.\n");
        let ch = d.close_formulas(&p, None);
        assert_eq!(ch, vec![(r.start..r.end, ATOM.len_utf8())]);
        assert!(matches!(
            d.flat(&p).unwrap().atom_at(at),
            Some(Inline::Raw { source }) if source == "^[Proof]"
        ));
    }

    #[test]
    fn edited_source_closes_to_the_new_formula() {
        let mut d = doc("a $x$ b\n");
        let p = TextPath::top(0);
        d.open_formula(&p, 2).unwrap();
        let c = d.insert_text(&crate::edit::Caret { path: p.clone(), at: 4 }, "+y");
        assert_eq!(c.at, 6);
        assert_eq!(d.flat(&p).unwrap().text, "a $x+y$ b");
        d.close_formulas(&p, None);
        let f = d.flat(&p).unwrap();
        assert_eq!(f.atoms, vec![Inline::math("x+y")]);
        assert_eq!(d.save(), "a $x+y$ b\n");
    }

    #[test]
    fn a_source_that_is_no_formula_stays_text() {
        let mut d = doc("a $x$ b\n");
        let p = TextPath::top(0);
        d.open_formula(&p, 2).unwrap();
        // The closing `$` deleted.
        d.delete_range(&p, 4, 5);
        let ch = d.close_formulas(&p, Some(4..4));
        assert_eq!(ch, vec![(2..4, 2)]);
        let f = d.flat(&p).unwrap();
        assert!(f.atoms.is_empty());
        assert!(f.sources().is_empty());
        assert_eq!(f.text, "a $x b");
    }

    #[test]
    fn a_formula_opened_or_closed_in_a_cell_is_a_writing_of_its_table() {
        let mut d = doc("| a |\n| --- |\n| $x$ |\n");
        let cell = TextPath { cell: Some((1, 0)), ..TextPath::top(0) };
        let written = d.table_writes();
        let r = d.open_formula(&cell, 0).unwrap();
        let opened = d.table_writes();
        assert_ne!(opened, written);
        assert_eq!(d.close_formulas(&cell, None), vec![(r, ATOM.len_utf8())]);
        assert_ne!(d.table_writes(), opened);
    }

    #[test]
    fn set_formula_writes_as_the_source_path_did() {
        // The same edit through the opened source and through `set_formula`.
        let via_source = |src: &str, at: usize, tex: &str| {
            let mut d = doc(src);
            let p = TextPath::top(0);
            let r = d.open_formula(&p, at).unwrap();
            d.delete_range(&p, r.start + 1, r.end - 1);
            d.insert_text(&crate::edit::Caret { path: p.clone(), at: r.start + 1 }, tex);
            d.close_formulas(&p, None);
            d.save()
        };
        for (src, tex) in [
            ("a $x$ b\n", "x+y"),
            ("[see $x$](u) b\n", "\\alpha"),
            ("<u>$x$</u> b\n", "y^2"),
            ("a $x$ b\n", "a$b"),
            ("a $x$ b\n", " x"),
        ] {
            let at = Document::open(src).flat(&TextPath::top(0)).unwrap().text.find(ATOM).unwrap();
            let mut d = doc(src);
            let len = d.set_formula(&TextPath::top(0), at, tex).unwrap();
            assert_eq!(d.save(), via_source(src, at, tex), "{src:?} {tex:?}");
            assert!(len > 0);
        }
        let mut d = doc("a $x$ b\n");
        assert_eq!(d.set_formula(&TextPath::top(0), 2, ""), Some(0));
        assert_eq!(d.save(), "a  b\n");
        assert_eq!(d.set_formula(&TextPath::top(0), 0, "y"), None);
    }

    #[test]
    fn blanks_at_the_ends_of_a_formula_go_when_it_closes() {
        for (tex, saved) in [
            ("\\alpha ", "a $\\alpha$ b\n"),
            (" x+1 ", "a $x+1$ b\n"),
            ("x\\ ", "a $x\\ {}$ b\n"),
            ("x\\   ", "a $x\\ {}$ b\n"),
        ] {
            let p = TextPath::top(0);
            let mut d = doc("a $y$ b\n");
            assert_eq!(d.set_formula(&p, 2, tex), Some(ATOM.len_utf8()), "{tex:?}");
            assert_eq!(d.save(), saved);
            assert!(matches!(doc(saved).flat(&p).unwrap().atom_at(2), Some(Inline::Math { .. })), "{saved:?}");
            // The source edited in its place.
            let mut d = doc("a $y$ b\n");
            let r = d.open_formula(&p, 2).unwrap();
            d.delete_range(&p, r.start + 1, r.end - 1);
            d.insert_text(&crate::edit::Caret { path: p.clone(), at: r.start + 1 }, tex);
            d.close_formulas(&p, None);
            assert_eq!(d.save(), saved);
        }
        // `\\` is a line break, not a space.
        assert_eq!(without_end_blanks("$x\\\\ $").as_deref(), Some("$x\\\\$"));
        assert_eq!(without_end_blanks("$ $"), None);
        // These blanks the reader takes: the formula keeps its bytes.
        let src = "a \\( x \\) b\n";
        let mut d = doc(src);
        d.open_formula(&TextPath::top(0), 2);
        d.close_formulas(&TextPath::top(0), None);
        assert_eq!(d.save(), src);
    }

    #[test]
    fn offsets_inside_a_closed_source_go_to_its_end() {
        let ch = vec![(2..7, 3), (10..12, 3)];
        assert_eq!(map_offset(1, &ch), 1);
        assert_eq!(map_offset(2, &ch), 2);
        assert_eq!(map_offset(4, &ch), 5);
        assert_eq!(map_offset(7, &ch), 5);
        assert_eq!(map_offset(9, &ch), 7);
        assert_eq!(map_offset(11, &ch), 8 + 3);
        assert_eq!(map_offset(13, &ch), 12);
    }

    #[test]
    fn open_and_close_footnote_ref_roundtrips_and_edits() {
        let mut d = doc("See[^1] here.\n\n[^1]: Note one\n[^2]: Note two\n");
        let p = TextPath::top(0);
        let at = d.flat(&p).unwrap().text.find(ATOM).unwrap();
        let r = d.open_raw_inline(&p, at).unwrap();
        assert_eq!(d.flat(&p).unwrap().text, "See[^1] here.");
        assert_eq!(r, 3..7);
        // Edit [^1] -> [^2] while open.
        d.delete_range(&p, 5, 6);
        d.insert_text(&crate::edit::Caret { path: p.clone(), at: 5 }, "2");
        let ch = d.close_formulas(&p, Some(10..10));
        assert_eq!(ch, vec![(3..7, ATOM.len_utf8())]);
        assert_eq!(d.flat(&p).unwrap().atoms, vec![Inline::Raw { source: "[^2]".into() }]);
        assert_eq!(d.save(), "See[^2] here.\n\n[^1]: Note one\n[^2]: Note two\n");

        // Deleting closing `]` leaves plain text.
        let r2 = d.open_raw_inline(&p, at).unwrap();
        d.delete_range(&p, r2.end - 1, r2.end);
        d.close_formulas(&p, None);
        assert!(d.flat(&p).unwrap().atoms.is_empty());
        assert_eq!(d.flat(&p).unwrap().text, "See[^2 here.");
    }

    #[test]
    fn paren_and_mid_paragraph_double_dollar_preserve_delimiters_on_edit() {
        let mut d = doc("Area \\(x^2\\) and $$y^2$$ end\n");
        let p = TextPath::top(0);
        let at_paren = "Area ".len();
        let r = d.open_formula(&p, at_paren).unwrap();
        assert_eq!(&d.flat(&p).unwrap().text[r.clone()], "\\(x^2\\)");
        d.close_formulas(&p, None);
        assert_eq!(
            d.flat(&p).unwrap().atom_at(at_paren),
            Some(&Inline::Math { tex: "x^2".into(), delim: MathDelim::Paren })
        );
        d.set_formula(&p, at_paren, "x^3");
        assert_eq!(d.save(), "Area \\(x^3\\) and $$y^2$$ end\n");

        let at_dd = d.flat(&p).unwrap().text.rfind(ATOM).unwrap();
        d.set_formula(&p, at_dd, "z^2");
        assert_eq!(d.save(), "Area \\(x^3\\) and $$z^2$$ end\n");
    }
}
