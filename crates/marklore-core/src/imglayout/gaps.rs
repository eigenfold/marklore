//! Moving an image to a gap of the note or of an open fold, out of either.
//! The move is made on a copy of the note, which is saved and opened again:
//! unless that shows the image at its new place and all else as it was, there
//! is no move.

use std::ops::Range;

use crate::details::fold_text;
use crate::doc::{Document, Entry};
use crate::edit::Step;
use crate::model::{Block, RawKind};
use crate::read;

use super::structure::{
    ImageLine, ImagePlace, LayoutEdit, document_line, line_entry, move_out_to_gap, patch_row,
};

/// A place between blocks: before block `index` of the note, or of an open fold's body (0 is
/// right after its label).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Gap {
    pub fold: Option<ImageLine>,
    pub index: usize,
}

impl Gap {
    pub fn in_note(index: usize) -> Gap {
        Gap { fold: None, index }
    }

    /// The gap before the block at `line`, if the note or a fold's body holds it directly.
    fn before(line: &ImageLine) -> Option<Gap> {
        if line.cell.is_some() || !line.steps.iter().all(|step| matches!(step, Step::Details(1..))) {
            return None;
        }
        let Some((&Step::Details(child), fold)) = line.steps.split_last() else {
            return Some(Gap::in_note(line.block));
        };
        let fold = ImageLine { block: line.block, steps: fold.to_vec(), cell: None };
        Some(Gap { fold: Some(fold), index: child - 1 })
    }

    /// Where the block after this gap is.
    fn line(&self) -> ImageLine {
        let Some(fold) = &self.fold else { return ImageLine::top(self.index) };
        let mut line = fold.clone();
        line.steps.push(Step::Details(self.index + 1));
        line
    }

    /// How many blocks the note or the fold's body has; `None` where nothing can be dropped.
    fn siblings(&self, doc: &Document) -> Option<usize> {
        let Some(fold) = &self.fold else { return Some(doc.blocks.len()) };
        if Gap::before(fold).is_none() || doc.is_folded_away(fold) {
            return None;
        }
        match doc.node(fold)? {
            Block::Details { fold, children } if !fold.folded => children.len().checked_sub(1),
            _ => None,
        }
    }

    /// The index `line` has, or passes through, in this gap's container.
    fn index_of<'a>(&self, line: &'a mut ImageLine) -> Option<&'a mut usize> {
        let Some(fold) = &self.fold else { return Some(&mut line.block) };
        if line.block != fold.block || !line.steps.starts_with(&fold.steps) {
            return None;
        }
        match line.steps.get_mut(fold.steps.len())? {
            Step::Details(child) => Some(child),
            _ => None,
        }
    }

    /// `line` once a block stands in this gap.
    fn after_put(&self, mut line: ImageLine) -> ImageLine {
        let first = self.index + usize::from(self.fold.is_some());
        if let Some(index) = self.index_of(&mut line).filter(|index| **index >= first) {
            *index += 1;
        }
        line
    }

    /// `line` once the block after this gap is gone.
    fn after_take(&self, mut line: ImageLine) -> ImageLine {
        let gone = self.index + usize::from(self.fold.is_some());
        if let Some(index) = self.index_of(&mut line).filter(|index| **index > gone) {
            *index -= 1;
        }
        line
    }
}

fn body<'a>(doc: &'a mut Document, fold: &ImageLine) -> Option<&'a mut Vec<Block>> {
    match doc.node_mut(fold)? {
        Block::Details { children, .. } => Some(children),
        _ => None,
    }
}

fn put(doc: &mut Document, gap: &Gap, entry: Entry) -> Option<()> {
    match &gap.fold {
        None => doc.blocks.insert(gap.index, entry),
        Some(fold) => body(doc, fold)?.insert(gap.index + 1, entry.block),
    }
    Some(())
}

fn take(doc: &mut Document, gap: &Gap) -> Option<Entry> {
    match &gap.fold {
        None => (gap.index < doc.blocks.len()).then(|| doc.blocks.remove(gap.index)),
        Some(fold) => {
            let children = body(doc, fold)?;
            let block = (gap.index + 1 < children.len()).then(|| children.remove(gap.index + 1))?;
            Some(Entry::new(block, None))
        }
    }
}

/// Moves an image to `gap`. `None` where the image or the gap cannot take part, where the image
/// already stands there, and where the saved note would change by more than the move; `open` reads
/// a text the way this note is opened.
pub fn move_to_gap(
    doc: &Document,
    from: ImagePlace,
    gap: &Gap,
    open: impl Fn(&str) -> Document,
) -> Option<LayoutEdit> {
    let mut line = document_line(doc, &from.line)?;
    let image = line.images.get(from.index)?.clone();
    let alone = line.images.len() == 1;
    if from.can_move() && gap.fold.is_none() && !(alone && from.line.steps.is_empty()) {
        return move_out_to_gap(doc, from, gap.index);
    }
    let source = Gap::before(&from.line)?;
    if gap.index > gap.siblings(doc)? || (gap.fold.is_none() && gap.index == 0 && starts_with_front_matter(doc)) {
        return None;
    }
    if alone && source.fold == gap.fold && (gap.index == source.index || gap.index == source.index + 1) {
        return None;
    }
    let mut edited = doc.clone();
    let to = if alone {
        let mut moved = take(&mut edited, &source)?;
        if source.fold.is_none() && gap.fold.is_some() {
            moved.origin = None;
        }
        if let Some(fold) = &source.fold
            && let Some(children) = body(&mut edited, fold)
            && children.len() == 1
        {
            children.push(Block::empty_paragraph());
        }
        let target_gap = Gap::before(&source.after_take(gap.line()))?;
        put(&mut edited, &target_gap, moved)?;
        target_gap.line()
    } else {
        let rest = if from.line.steps.is_empty() {
            line.images.remove(from.index);
            line_entry(line.images)?.block
        } else {
            let mut rest = patch_row(doc, &from.line, [(from.index, String::new())])?;
            let trimmed = match &rest {
                Block::Raw { source, .. } => {
                    let end = source.trim_end().len();
                    (end < source.len()).then(|| source[..end].to_string())
                }
                _ => None,
            };
            if let Some(trimmed) = trimmed {
                rest.replace_raw_source(None, &trimmed);
            }
            rest
        };
        put(&mut edited, gap, line_entry(vec![image])?)?;
        let left = Gap::before(&gap.after_put(from.line.clone()))?;
        edited.node_mut(&left.line())?.replace_raw_or_set(rest);
        let to = gap.line();
        if !moves_only_the_image(doc, &edited, &from.line, Some(&left.line()), &to, open)? {
            return None;
        }
        let target = gap.fold.as_ref().map_or(gap.index..gap.index, |fold| fold.block..fold.block + 1);
        let range = target.start.min(from.line.block)..target.end.max(from.line.block + 1);
        let end = edited.blocks.len() - (doc.blocks.len() - range.end);
        let entries = edited.blocks.drain(range.start..end).collect();
        return Some(LayoutEdit { range, entries, selected: Some(ImagePlace { line: to, index: 0 }) });
    };
    if !moves_only_the_image(doc, &edited, &from.line, None, &to, open)? {
        return None;
    }

    let target = gap.fold.as_ref().map_or(gap.index..gap.index, |fold| fold.block..fold.block + 1);
    let range = target.start.min(from.line.block)..target.end.max(from.line.block + 1);
    let end = edited.blocks.len() - (doc.blocks.len() - range.end);
    let entries = edited.blocks.drain(range.start..end).collect();
    Some(LayoutEdit { range, entries, selected: Some(ImagePlace { line: to, index: 0 }) })
}

fn starts_with_front_matter(doc: &Document) -> bool {
    doc.blocks.first().is_some_and(|e| matches!(e.block, Block::Raw { kind: RawKind::FrontMatter, .. }))
}

const LINE_BREAKS: [char; 2] = ['\r', '\n'];

/// Whether the saved note reads as the note before with only the image moved: at `from` nothing,
/// or `rest` of its line, and the image at `to`; the text around these places is the same but for
/// the line breaks next to them.
fn moves_only_the_image(
    doc: &Document,
    edited: &Document,
    from: &ImageLine,
    rest: Option<&ImageLine>,
    to: &ImageLine,
    open: impl Fn(&str) -> Document,
) -> Option<bool> {
    let (before, after) = (doc.save(), edited.save());
    if before == after {
        return Some(false);
    }
    let (mut was, mut now) = (open(&before), open(&after));
    let (source, target) = (Gap::before(&as_opened(doc, from)?)?, Gap::before(&as_opened(edited, to)?)?);
    if was.ref_defs() != now.ref_defs()
        || was.node(&source.line()) != doc.node(from)
        || now.node(&target.line()) != edited.node(to)
    {
        return Some(false);
    }
    let old = text_range(&was, &source.line())?;
    let new = text_range(&now, &target.line())?;
    let (head, tail) = (&after[..new.start], &after[new.end..]);
    let (same_text, kept) = if let Some(rest) = rest {
        let kept = &after[text_range(&now, &as_opened(edited, rest)?)?];
        let without = format!("{}{kept}{}", &before[..old.start], &before[old.end..]);
        let gap = without
            .strip_prefix(head.trim_end_matches(LINE_BREAKS))
            .and_then(|text| text.strip_suffix(tail.trim_start_matches(LINE_BREAKS)));
        (gap.is_some_and(|gap| gap.trim_matches(LINE_BREAKS).is_empty()), kept)
    } else {
        let (old_head, old_tail) = (&before[..old.start], &before[old.end..]);
        let same = moved_down([old_head, old_tail], [head, tail]) || moved_down([head, tail], [old_head, old_tail]);
        (same, &after[new])
    };
    // A definition written on the image's own lines has no block to be missed by.
    if !same_text || (before[old.clone()].contains("]:") && !crate::refdefs::same_definitions(&before[old], kept)) {
        return Some(false);
    }
    take(&mut now, &target)?;
    if let Some(rest) = rest {
        *was.node_mut(&source.line())? = edited.node(rest)?.clone();
    } else {
        take(&mut was, &source)?;
    }
    Some(was.blocks.iter().map(|e| &e.block).eq(now.blocks.iter().map(|e| &e.block)))
}

/// Whether a piece between `before` and `after` further down makes the first text the second,
/// each given as what stands before the piece and after it.
fn moved_down([head, rest]: [&str; 2], [passed, tail]: [&str; 2]) -> bool {
    let above = passed.strip_prefix(head.trim_end_matches(LINE_BREAKS));
    let below = rest.strip_suffix(tail.trim_start_matches(LINE_BREAKS));
    above.zip(below).is_some_and(|(a, b)| a.trim_matches(LINE_BREAKS) == b.trim_matches(LINE_BREAKS))
}

/// Where the block at `line` is once the note is saved and opened again: empty paragraphs are not
/// written.
fn as_opened(doc: &Document, line: &ImageLine) -> Option<ImageLine> {
    let written = |blocks: &[Block]| blocks.iter().filter(|b| **b != Block::empty_paragraph()).count();
    let above = doc.blocks.get(..line.block)?;
    let mut node = &doc.blocks.get(line.block)?.block;
    let mut out = ImageLine::top(above.iter().filter(|e| e.block != Block::empty_paragraph()).count());
    for step in &line.steps {
        let (Step::Details(child @ 1..), Block::Details { children, .. }) = (*step, node) else { return None };
        out.steps.push(Step::Details(1 + written(children.get(1..child)?)));
        node = children.get(child)?;
    }
    Some(out)
}

/// The text of the block at `line` in the file `note` was just opened from.
fn text_range(note: &Document, line: &ImageLine) -> Option<Range<usize>> {
    let slot = note.slots().get(line.block)?;
    let (mut text, mut from, mut node) = (slot.text.as_deref()?, slot.span.start, &slot.node);
    read::with_ref_defs_arc(note.ref_defs_arc(), || {
        for step in &line.steps {
            let (Step::Details(child @ 1..), Block::Details { children, .. }) = (*step, node) else { return None };
            let span = fold_text(text, children)?.blocks.get(child - 1)?.clone();
            from += span.start;
            text = &text[span];
            node = children.get(child)?;
        }
        Some(from..from + text.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The image at `index` of the line at `block` and, in folds, `children` (1 is the first
    /// block after the label).
    fn image(block: usize, children: &[usize], index: usize) -> ImagePlace {
        let steps = children.iter().map(|&child| Step::Details(child)).collect();
        ImagePlace { line: ImageLine { block, steps, cell: None }, index }
    }

    fn in_fold(block: usize, children: &[usize], index: usize) -> Gap {
        Gap { fold: Some(image(block, children, 0).line), index }
    }

    fn moved(doc: &Document, from: &ImagePlace, gap: &Gap) -> Option<LayoutEdit> {
        move_to_gap(doc, from.clone(), gap, Document::open)
    }

    /// The move in a note with LF and in one with CRLF: the saved text, the same blocks when that
    /// is opened again, the image selected at its new place, and all as before once undone.
    fn check(src: &str, from: ImagePlace, gap: Gap, expected: &str) {
        for eol in ["\n", "\r\n"] {
            let (src, expected) = (src.replace('\n', eol), expected.replace('\n', eol));
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            let alt = |doc: &Document, at: &ImagePlace| {
                document_line(doc, &at.line).and_then(|line| Some(line.images.get(at.index)?.alt.clone()))
            };
            let name = alt(&doc, &from).expect("an image to move");
            let before = doc.blocks.clone();
            let edit = moved(&doc, &from, &gap).expect("a move");
            let selected = edit.selected.clone().expect("a selected image");
            edit.apply(&mut doc);
            assert_eq!(doc.save(), expected);
            assert_eq!(alt(&doc, &selected), Some(name));
            let back = Document::open(&expected);
            assert_eq!(back.save(), expected);
            let read: Vec<Block> = back.blocks.into_iter().map(|e| e.block).collect();
            let edited: Vec<Block> = doc.blocks.iter().map(|e| {
                let mut block = e.block.clone();
                crate::details::drop_empty_lines(&mut block);
                block
            }).collect();
            assert_eq!(edited, read);
            doc.blocks = before;
            assert_eq!(doc.save(), src);
        }
    }

    fn refused(src: &str, from: ImagePlace, gap: Gap) {
        assert!(moved(&Document::open(src), &from, &gap).is_none(), "{gap:?} in {src:?}");
    }

    const NOTE_AND_FOLD: &str = "Start  \n\n![A](a.png)\n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n</details>\n\n* End\n";

    #[test]
    fn an_image_goes_from_the_note_into_each_gap_of_a_fold() {
        check(NOTE_AND_FOLD, image(1, &[], 0), in_fold(2, &[], 0),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n_One_\n\n__Two__\n\n</details>\n\n* End\n");
        check(NOTE_AND_FOLD, image(1, &[], 0), in_fold(2, &[], 1),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n__Two__\n\n</details>\n\n* End\n");
        check(NOTE_AND_FOLD, image(1, &[], 0), in_fold(2, &[], 2),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n![A](a.png)\n\n</details>\n\n* End\n");
        check("<details open>\n<summary>S</summary>\n\n</details>\n\n![A](a.png)\n", image(1, &[], 0), in_fold(0, &[], 0),
            "<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n</details>\n");
    }

    const FOLD_WITH_IMAGE: &str = "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n__Two__\n\n</details>\n\n\n* End\n";

    #[test]
    fn an_image_goes_from_a_fold_to_the_note() {
        check(FOLD_WITH_IMAGE, image(1, &[2], 0), Gap::in_note(0),
            "![A](a.png)\n\nStart  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n</details>\n\n\n* End\n");
        check(FOLD_WITH_IMAGE, image(1, &[2], 0), Gap::in_note(1),
            "Start  \n\n![A](a.png)\n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n</details>\n\n\n* End\n");
        check(FOLD_WITH_IMAGE, image(1, &[2], 0), Gap::in_note(3),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n</details>\n\n\n* End\n\n![A](a.png)\n");
    }

    #[test]
    fn an_image_goes_up_and_down_inside_its_fold() {
        check(FOLD_WITH_IMAGE, image(1, &[2], 0), in_fold(1, &[], 0),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n_One_\n\n__Two__\n\n</details>\n\n\n* End\n");
        check(FOLD_WITH_IMAGE, image(1, &[2], 0), in_fold(1, &[], 3),
            "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__Two__\n\n![A](a.png)\n\n</details>\n\n\n* End\n");
    }

    #[test]
    fn an_image_alone_on_its_line_goes_to_another_gap_of_the_note() {
        let src = "Start  \n\n![A](a.png)\n\n_One_\n\n\n* End\n";
        check(src, image(1, &[], 0), Gap::in_note(0), "![A](a.png)\n\nStart  \n\n_One_\n\n\n* End\n");
        check(src, image(1, &[], 0), Gap::in_note(3), "Start  \n\n_One_\n\n\n![A](a.png)\n\n* End\n");
        check(src, image(1, &[], 0), Gap::in_note(4), "Start  \n\n_One_\n\n\n* End\n\n![A](a.png)\n");
    }

    #[test]
    fn an_image_goes_from_one_fold_to_another() {
        let src = "<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n</details>\n\nBetween  \n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n![B](b.png)\n\n</details>\n";
        check(src, image(0, &[2], 0), in_fold(2, &[], 1),
            "<details open>\n<summary>S</summary>\n\n_One_\n\n</details>\n\nBetween  \n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n![A](a.png)\n\n![B](b.png)\n\n</details>\n");
        check(src, image(2, &[2], 0), in_fold(0, &[], 0),
            "<details open>\n<summary>S</summary>\n\n![B](b.png)\n\n_One_\n\n![A](a.png)\n\n</details>\n\nBetween  \n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n</details>\n");
    }

    #[test]
    fn an_image_goes_in_and_out_of_a_fold_in_a_fold() {
        let src = "<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n![B](b.png)\n\n</details>\n\n_Three_\n\n</details>\n\nEnd\n";
        check(src, image(0, &[2], 0), in_fold(0, &[3], 1),
            "<details open>\n<summary>S</summary>\n\n_One_\n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n![A](a.png)\n\n![B](b.png)\n\n</details>\n\n_Three_\n\n</details>\n\nEnd\n");
        check(src, image(0, &[3, 2], 0), in_fold(0, &[], 0),
            "<details open>\n<summary>S</summary>\n\n![B](b.png)\n\n_One_\n\n![A](a.png)\n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n</details>\n\n_Three_\n\n</details>\n\nEnd\n");
        check(src, image(0, &[3, 2], 0), Gap::in_note(1),
            "<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n<details open>\n<summary>T</summary>\n\n__Two__\n\n</details>\n\n_Three_\n\n</details>\n\n![B](b.png)\n\nEnd\n");
    }

    #[test]
    fn a_fold_stays_when_its_only_block_leaves() {
        check("<details open>\n<summary>_S_</summary>\n\n![A](a.png)\n\n</details>\n\nEnd\n", image(0, &[1], 0), Gap::in_note(2),
            "<details open>\n<summary>_S_</summary>\n\n</details>\n\nEnd\n\n![A](a.png)\n");
    }

    #[test]
    fn a_hidden_definition_stays_in_its_fold() {
        let src = "<details open>\n<summary>S</summary>\n\n_One_ [x][r]\n\n![A](a.png)\n\n[r]: /u\n\n__Two__\n\n</details>\n\nEnd\n";
        check(src, image(0, &[2], 0), Gap::in_note(1),
            "<details open>\n<summary>S</summary>\n\n_One_ [x][r]\n\n[r]: /u\n\n__Two__\n\n</details>\n\n![A](a.png)\n\nEnd\n");
        check(src, image(0, &[2], 0), in_fold(0, &[], 0),
            "<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n_One_ [x][r]\n\n[r]: /u\n\n__Two__\n\n</details>\n\nEnd\n");
        check(src, image(0, &[2], 0), in_fold(0, &[], 3),
            "<details open>\n<summary>S</summary>\n\n_One_ [x][r]\n\n[r]: /u\n\n__Two__\n\n![A](a.png)\n\n</details>\n\nEnd\n");
        check("<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n[r]: /u\n\n</details>\n\n[x][r]\n", image(0, &[1], 0), Gap::in_note(1),
            "<details open>\n<summary>S</summary>\n\n[r]: /u\n\n</details>\n\n![A](a.png)\n\n[x][r]\n");
        // Below a heading and above the definition written right under it.
        check("<details open>\n<summary>S</summary>\n\n_One_ [x][r]\n\n![A](a.png)\n\n# H\n[r]: /u\n</details>\n", image(0, &[2], 0), in_fold(0, &[], 3),
            "<details open>\n<summary>S</summary>\n\n_One_ [x][r]\n\n# H\n\n![A](a.png)\n\n[r]: /u\n</details>\n");
    }

    #[test]
    fn one_image_of_a_row_leaves_the_other_in_place() {
        let row = "<img src=\"a.png\" alt=\"A\" width=\"49%\"> <img src=\"b.png\" alt=\"B\" width=\"49%\">";
        let fold = "<details open>\n<summary>S</summary>\n\n_One_\n\nROW\n\n</details>\n\n_End_\n".replace("ROW", row);
        check(&fold, image(0, &[2], 0), Gap::in_note(1),
            "<details open>\n<summary>S</summary>\n\n_One_\n\n<img src=\"b.png\" alt=\"B\" width=\"49%\">\n\n</details>\n\n![A](a.png)\n\n_End_\n");
        check(&fold, image(0, &[2], 1), in_fold(0, &[], 1),
            "<details open>\n<summary>S</summary>\n\n_One_\n\n![B](b.png)\n\n<img src=\"a.png\" alt=\"A\" width=\"49%\">\n\n</details>\n\n_End_\n");
        let note = "ROW\n\n\n<details open>\n<summary>S</summary>\n\n_One_\n\n</details>\n".replace("ROW", row);
        check(&note, image(0, &[], 0), in_fold(1, &[], 1),
            "![B](b.png)\n\n\n<details open>\n<summary>S</summary>\n\n_One_\n\n![A](a.png)\n\n</details>\n");
    }

    #[test]
    fn an_image_leaves_a_fold_past_text_edited_before() {
        for eol in ["\n", "\r\n"] {
            let src = FOLD_WITH_IMAGE.replace("\n\n\n* End", "\n\n* End").replace('\n', eol);
            let mut doc = Document::open(&src);
            let inside = crate::edit::Caret { path: image(1, &[3], 0).line, at: 1 };
            doc.insert_text(&inside, "-");
            moved(&doc, &image(1, &[2], 0), &Gap::in_note(2)).expect("a move").apply(&mut doc);
            let expected = "Start  \n\n<details open>\n<summary>S</summary>\n\n_One_\n\n__T-wo__\n\n</details>\n\n![A](a.png)\n\n* End\n";
            assert_eq!(doc.save(), expected.replace('\n', eol));
        }
    }

    #[test]
    fn earlier_edits_and_empty_lines_of_a_fold_stay_through_a_move() {
        let mut doc = Document::open(FOLD_WITH_IMAGE);
        let inside = crate::edit::Caret { path: image(1, &[3], 0).line, at: 1 };
        doc.insert_text(&inside, "-");
        body(&mut doc, &ImageLine::top(1)).unwrap().push(Block::empty_paragraph());
        moved(&doc, &image(1, &[2], 0), &in_fold(1, &[], 4)).expect("a move").apply(&mut doc);
        assert_eq!(doc.save(), FOLD_WITH_IMAGE.replace("![A](a.png)\n\n__Two__", "__T-wo__\n\n![A](a.png)"));
    }

    #[test]
    fn no_edit_where_the_image_stands_or_nothing_can_be_dropped() {
        for index in [1, 2] {
            refused(FOLD_WITH_IMAGE, image(1, &[2], 0), in_fold(1, &[], index));
            refused(NOTE_AND_FOLD, image(1, &[], 0), Gap::in_note(index));
        }
        refused(FOLD_WITH_IMAGE, image(1, &[2], 0), in_fold(1, &[], 4));
        refused(FOLD_WITH_IMAGE, image(1, &[2], 0), in_fold(0, &[], 0));
        refused(&NOTE_AND_FOLD.replace(" open", ""), image(1, &[], 0), in_fold(2, &[], 0));
        refused("---\na: b\n---\n\nText\n\n![A](a.png)\n", image(2, &[], 0), Gap::in_note(0));
        let quoted = Document::open("> ![A](a.png)\n\nText\n");
        let line = ImageLine { block: 0, steps: vec![Step::Quote(0)], cell: None };
        assert!(moved(&quoted, &ImagePlace { line, index: 0 }, &Gap::in_note(2)).is_none());
    }

    #[test]
    fn no_move_where_the_blocks_around_the_image_would_join() {
        for eol in ["\n", "\r\n"] {
            let src = "- a\n\n![A](a.png)\n\n- b\n\n<details open>\n<summary>S</summary>\n\n</details>\n".replace('\n', eol);
            refused(&src, image(1, &[], 0), in_fold(3, &[], 0));
        }
    }

    #[test]
    fn moving_html_image_out_of_fold_keeps_its_block_id() {
        let src = "<details open>\n<summary>S</summary>\n\n<img src=\"a.png\" width=\"50%\">\n\n</details>\n\nAfter\n";
        let mut doc = Document::open(src);
        let from = image(0, &[1], 0);
        let before_id = doc.node(&from.line).and_then(Block::id);
        assert!(before_id.is_some());
        let edit = moved(&doc, &from, &Gap::in_note(0)).expect("move out of fold");
        let selected = edit.selected.clone().expect("selected");
        edit.apply(&mut doc);
        assert_eq!(doc.node(&selected.line).and_then(Block::id), before_id);
        assert_eq!(doc.duplicate_block_id(), None);
    }
}
