use std::ops::Range;

use crate::columns;
use crate::doc::{Document, Entry};
use crate::edit::{Step, block_at, block_at_mut};
pub use crate::edit::TextPath as ImageLine;
use crate::model::{Block, BlockId, ColumnBlock, Inline, RawKind};
use crate::{read, write};

use super::{Line, LineImage, line_of, percent};

fn column(line: &ImageLine) -> Option<(usize, usize)> {
    match line.steps.as_slice() {
        [Step::Column(col, index)] => Some((*col, *index)),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImagePlace {
    pub line: ImageLine,
    pub index: usize,
}

impl ImagePlace {
    /// Row and column moves splice top-level entries, never a nested container.
    pub fn can_move(&self) -> bool {
        self.line.steps.is_empty() || column(&self.line).is_some()
    }

    /// An image in a fold's body can be dragged to a gap too, never beside a block.
    pub fn can_drag(&self) -> bool {
        self.can_move()
            || (self.line.cell.is_none() && self.line.steps.iter().all(|step| matches!(step, Step::Details(1..))))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideTarget {
    Image(ImagePlace),
    Column { block: usize, column: usize },
    Block(usize),
}

/// One atomic edit. Unchanged entries retain their original source slots.
pub struct LayoutEdit {
    pub range: Range<usize>,
    pub entries: Vec<Entry>,
    pub selected: Option<ImagePlace>,
}

impl LayoutEdit {
    pub fn apply(self, doc: &mut Document) {
        doc.blocks.splice(self.range, self.entries);
    }
}

fn entry(block: Block) -> Entry {
    Entry::new(block, None)
}

/// A column held as live tree blocks so untouched blocks keep their `BlockId`s.
struct LiveColumn {
    width: Option<f32>,
    raw_width: Option<String>,
    blocks: Vec<Block>,
}

impl LiveColumn {
    fn from_block(col: &ColumnBlock) -> Self {
        Self { width: col.width_share(), raw_width: col.width.clone(), blocks: col.blocks.clone() }
    }

    fn into_block(self) -> ColumnBlock {
        ColumnBlock {
            width: self.raw_width.or_else(|| self.width.map(percent)),
            blocks: self.blocks,
        }
    }
}

fn keep_raw_id(old: &Block, new: &mut Block) {
    if let (Block::Raw { id: old_id, kind: ok, .. }, Block::Raw { id: new_id, kind: nk, .. }) = (old, new)
        && ok == nk
    {
        *new_id = *old_id;
    }
}

fn live_columns_in(doc: &Document, top: usize) -> Option<Vec<LiveColumn>> {
    match &doc.blocks.get(top)?.block {
        Block::Columns(cols) => Some(cols.iter().map(LiveColumn::from_block).collect()),
        Block::Raw { kind: RawKind::Html, source, .. } => crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            Some(
                columns::parse(source)?
                    .into_iter()
                    .map(|c| {
                        let mut blocks = columns::blocks(&c);
                        if blocks.is_empty() {
                            blocks.push(Block::empty_paragraph());
                        }
                        LiveColumn {
                            raw_width: c.width.map(percent),
                            width: c.width,
                            blocks,
                        }
                    })
                    .collect(),
            )
        }),
        _ => None,
    }
}

fn live_columns_to_block(columns: Vec<LiveColumn>) -> Block {
    Block::Columns(columns.into_iter().map(LiveColumn::into_block).collect())
}

pub fn document_line(doc: &Document, at: &ImageLine) -> Option<Line> {
    document_line_with(doc, at, true)
}

/// Returns the un-normalized `(src, alt)` of image `at` for editing in the image box.
pub fn document_image_raw_attrs(doc: &Document, at: &ImagePlace) -> Option<(String, String, String)> {
    let line = document_line_with(doc, &at.line, false)?;
    let image = line.images.get(at.index)?;
    Some((image.src.clone(), image.alt.clone(), image.title.clone().unwrap_or_default()))
}

/// What tells an image from another one that came to its place: its attributes (a reference's
/// address, the alignment around the line), its source as written, and how many images its line
/// has, so that a twin moving up beside it is noticed. Twins on lines of their own look alike.
pub type ImageIdentity = (LineImage, String, usize);

pub fn image_identity(doc: &Document, at: &ImagePlace) -> Option<ImageIdentity> {
    with_line_block(doc, &at.line, |block| {
        let images = super::raw_line_of(block)?.images;
        let source = match block {
            Block::Paragraph(inlines) => inlines
                .iter()
                .filter_map(|inline| match inline {
                    Inline::Raw { source } => Some(source.clone()),
                    _ => None,
                })
                .nth(at.index)?,
            Block::Raw { source, .. } => source[super::line_image_span(source, at.index)?].to_owned(),
            _ => return None,
        };
        let count = images.len();
        Some((images.into_iter().nth(at.index)?, source, count))
    })
}

fn document_line_with(doc: &Document, at: &ImageLine, normalize: bool) -> Option<Line> {
    let parse_line = if normalize { line_of } else { super::raw_line_of };
    with_line_block(doc, at, parse_line)
}

/// `f` on the block at `at`, unless no line of images can be edited there.
fn with_line_block<T>(doc: &Document, at: &ImageLine, f: impl FnOnce(&Block) -> Option<T>) -> Option<T> {
    if at.cell.is_some() || doc.is_folded_away(at) || crate::details::is_details_summary(doc, at) {
        return None;
    }
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        if let Some(block) = doc.node(at) {
            return f(block);
        }
        let (col, index) = column(at)?;
        let Block::Raw { kind: RawKind::Html, source, .. } = &doc.blocks.get(at.block)?.block else { return None };
        let inner = columns::parse(source)?.get(col).and_then(|c| columns::blocks(c).into_iter().nth(index))?;
        f(&inner)
    })
}

fn place(block: usize, inside: Option<(usize, usize)>, index: usize) -> ImagePlace {
    let mut line = ImageLine::top(block);
    if let Some((col, item)) = inside {
        line.steps.push(Step::Column(col, item));
    }
    ImagePlace { line, index }
}

fn in_one(range: Range<usize>, entries: Vec<Entry>, selected: ImagePlace) -> LayoutEdit {
    LayoutEdit { range, entries, selected: Some(selected) }
}

fn loose(mut image: LineImage) -> LineImage {
    image.width = None;
    image.align = None;
    image
}

fn share(image: &LineImage) -> Option<f32> {
    let width = image.width.as_deref()?.strip_suffix('%')?.parse::<f32>().ok()?;
    width.is_finite().then_some(width)
}

fn spread(weights: &[f32], total: f32) -> Vec<f32> {
    let sum: f32 = weights.iter().sum();
    let mut shares: Vec<_> = weights.iter().map(|w| {
        let ratio = if sum > 0.0 { *w / sum } else { 1.0 / weights.len() as f32 };
        (ratio * total * 10.0).round() / 10.0
    }).collect();
    let drift = total - shares.iter().sum::<f32>();
    if let Some(last) = shares.last_mut() {
        *last += drift;
    }
    shares
}

fn line_from(mut images: Vec<LineImage>) -> Line {
    let count = images.len();
    if let [image] = images.as_mut_slice() {
        image.width = None;
        image.align = None;
    } else if count > 1 {
        let even = 100.0 / count as f32;
        let total = (100.0 - 2.0 * (count - 1) as f32).max(0.0);
        let weights: Vec<_> = images.iter().map(|i| share(i).unwrap_or(even)).collect();
        for (image, width) in images.iter_mut().zip(spread(&weights, total)) {
            image.width = Some(percent(width.max(0.0)));
            image.align = None;
        }
    }
    Line { images, seps: vec![" ".into(); count.saturating_sub(1)] }
}

pub(super) fn line_entry(images: Vec<LineImage>) -> Option<Entry> {
    Some(entry(super::as_block(&line_from(images))?))
}

fn image_live_column(image: LineImage, count: usize) -> Option<LiveColumn> {
    let w = 100.0 / count as f32;
    Some(LiveColumn {
        width: Some(w),
        raw_width: None,
        blocks: vec![super::as_block(&line_from(vec![loose(image)]))?],
    })
}

fn insert_live_column(columns: &mut Vec<LiveColumn>, index: usize, image: LineImage) -> Option<()> {
    let n = columns.len();
    let even = 100.0 / n as f32;
    let column = image_live_column(image, n + 1)?;
    let scale = 1.0 - column.width.unwrap_or_default() / 100.0;
    for c in columns.iter_mut() {
        c.width = Some(c.width.unwrap_or(even) * scale);
        c.raw_width = None;
    }
    columns.insert(index, column);
    Some(())
}

/// Finish a changed container, mapping an image selection through a collapse
/// while moving untouched blocks directly.
fn finish_live_columns(
    doc: &Document,
    columns: Vec<LiveColumn>,
    top: usize,
    keep_entry: Option<(BlockId, Option<usize>)>,
    selected: Option<(usize, usize, usize)>,
) -> Option<(Vec<Entry>, Option<ImagePlace>)> {
    crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        if columns.len() < 2 {
            let mut entries = Vec::new();
            if let Some(only) = columns.into_iter().next()
                && only.blocks != [Block::empty_paragraph()]
            {
                entries.extend(only.blocks.into_iter().map(entry));
            }
            return Some((entries, selected.map(|(_, line, image)| place(top + line, None, image))));
        }
        let even = 100.0 / columns.len() as f32;
        let weights: Vec<_> = columns.iter().map(|c| c.width.unwrap_or(even)).collect();
        let widths = spread(&weights, 100.0);
        let singles: Option<Vec<_>> = columns.iter().zip(&widths).map(|(col, width)| {
            let mut line = match col.blocks.as_slice() {
                [block] => line_of(block)?,
                _ => return None,
            };
            if line.images.len() != 1 {
                return None;
            }
            let mut image = line.images.pop()?;
            image.width = Some(percent(*width));
            Some(image)
        }).collect();
        if let Some(images) = singles {
            let mut e = line_entry(images)?;
            if let Some((id, origin)) = keep_entry {
                e.id = id;
                e.origin = origin;
            }
            return Some((vec![e], selected.map(|(col, _, _)| place(top, None, col))));
        }
        let cols: Vec<_> = columns.into_iter().zip(widths).map(|(c, width)| {
            ColumnBlock { width: Some(percent(width)), blocks: c.blocks }
        }).collect();
        let out = match keep_entry {
            Some((id, origin)) => Entry::with_id(id, Block::Columns(cols), origin),
            None => entry(Block::Columns(cols)),
        };
        Some((vec![out], selected.map(|(col, line, image)| place(top, Some((col, line)), image))))
    })
}

fn block_text(doc: &Document, index: usize) -> Option<String> {
    Some(entry_text(doc, doc.blocks.get(index)?))
}

fn entry_text(doc: &Document, e: &Entry) -> String {
    match e.origin.and_then(|k| doc.slots().get(k)).and_then(|s| Some((s.text.as_deref()?, &s.node))) {
        Some((source, origin)) if origin == &e.block => source.to_owned(),
        Some((source, origin)) => crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            crate::merge::merge(source, origin, &e.block)
        }),
        None => write::write_block(&e.block),
    }
}

fn beside_block(doc: &Document, top: usize, image: LineImage, right: bool) -> Option<(Vec<Entry>, ImagePlace)> {
    let entry_ref = doc.blocks.get(top)?;
    let block = &entry_ref.block;
    if matches!(block, Block::Raw { kind: RawKind::FrontMatter, .. }) {
        return None;
    }
    if let Some(line) = document_line(doc, &ImageLine::top(top)) {
        let mut images = line.images;
        let index = if right { images.len() } else { 0 };
        images.insert(index, image);
        let mut next = line_entry(images)?;
        next.id = entry_ref.id;
        keep_raw_id(block, &mut next.block);
        return Some((vec![next], place(top, None, index)));
    }
    let (columns, col, keep_entry) = if let Some(mut columns) = live_columns_in(doc, top) {
        let col = if right { columns.len() } else { 0 };
        insert_live_column(&mut columns, col, image)?;
        (columns, col, Some((entry_ref.id, None)))
    } else {
        let content = LiveColumn { width: Some(50.0), raw_width: None, blocks: vec![block.clone()] };
        let img_col = image_live_column(image, 2)?;
        let cols = if right { vec![content, img_col] } else { vec![img_col, content] };
        (cols, usize::from(right), None)
    };
    let (entries, selected) = finish_live_columns(doc, columns, top, keep_entry, Some((col, 0, 0)))?;
    Some((entries, selected?))
}

pub fn beside_before(doc: &Document, at: ImagePlace) -> Option<LayoutEdit> {
    if !at.can_move() { return None; }
    let line = document_line(doc, &at.line)?;
    let [image] = line.images.try_into().ok()?;
    if at.index != 0 {
        return None;
    }
    let top = at.line.block;
    if let Some((col, index)) = column(&at.line) {
        let mut columns = live_columns_in(doc, top)?;
        let prev = index.checked_sub(1)?;
        let mut images = document_line(doc, &place(top, Some((col, prev)), 0).line)?.images;
        let column = columns.get_mut(col)?;
        if index >= column.blocks.len() {
            return None;
        }
        let selected = place(top, Some((col, prev)), images.len());
        images.push(image);
        let mut merged = super::as_block(&line_from(images))?;
        keep_raw_id(&column.blocks[prev], &mut merged);
        column.blocks[prev] = merged;
        column.blocks.remove(index);
        let entry_ref = doc.blocks.get(top)?;
        return Some(in_one(
            top..top + 1,
            vec![Entry::with_id(entry_ref.id, live_columns_to_block(columns), None)],
            selected,
        ));
    }
    let prev = top.checked_sub(1)?;
    let (entries, selected) = beside_block(doc, prev, image, true)?;
    Some(in_one(prev..top + 1, entries, selected))
}

fn replace_live_line(
    columns: &mut Vec<LiveColumn>,
    col: usize,
    index: usize,
    images: Vec<LineImage>,
) -> Option<bool> {
    let column = columns.get_mut(col)?;
    if index >= column.blocks.len() {
        return None;
    }
    if images.is_empty() {
        column.blocks.remove(index);
    } else {
        let mut next = super::as_block(&line_from(images))?;
        keep_raw_id(&column.blocks[index], &mut next);
        column.blocks[index] = next;
    }
    let empty = column.blocks.is_empty() || column.blocks == [Block::empty_paragraph()];
    if empty {
        columns.remove(col);
    }
    Some(empty)
}

/// Whether the block at `path` is all its list item or quote holds, or stands before the item's
/// sublist: without it the item or quote would go with its image, or the sublist run into the
/// marker. Below a task's box a sublist stands by itself.
fn holds_its_container(doc: &Document, path: &ImageLine) -> bool {
    let mut next = path.clone();
    let item = match next.steps.last_mut() {
        Some(Step::List(item, child)) if *child == 0 => {
            *child = 1;
            Some(*item)
        }
        Some(Step::Quote(child)) if *child == 0 => {
            *child = 1;
            None
        }
        _ => return false,
    };
    let Some(below) = doc.node(&next) else { return true };
    let (Some(item), Block::List { .. }) = (item, below) else { return false };
    next.steps.pop();
    !matches!(doc.node(&next), Some(Block::List { items, .. }) if items[item].task.is_some())
}

/// `now`, the top-level block without the only image `at` of a list item or quote, if the note
/// can hold it: the note is saved with it and opened again by `open`, and nothing but the image
/// may be gone. `None` otherwise: beside a task's box a quote is the task's text, a lone `-` under
/// text makes it a heading, and a block written anew respells its other items.
/// The blank line between the image and what follows it in its item may be all that made the list
/// loose, so a list that does not save loose is tried as a tight one.
fn saved_without_image(
    doc: &Document,
    at: &ImageLine,
    mut now: Entry,
    open: impl Fn(&str) -> Document,
) -> Option<Entry> {
    let image = doc.node(at)?;
    let image_text = write::write_block(image);
    let beside = has_beside(doc, at)?;
    let cuts = |before: &str, after: &str| cuts_only(before, after, |piece| shows_same(piece, &image_text), beside);
    let (before, ranges) = doc.save_with_ranges();
    let old = ranges.get(at.block)?.clone();
    // Copying and opening a long note is slow: only what the block's own text allows gets there.
    let (mut edited, mut opened): (Option<Document>, Option<Document>) = (None, None);
    let mut saves = |now: &mut Entry| {
        // Where an equal block of the file lends its text, the block's own says nothing.
        let borrowed = doc.slots().iter().any(|slot| slot.node == now.block);
        if !borrowed && !cuts(&before[old.clone()], &entry_text(doc, now)) {
            return false;
        }
        let edited = edited.get_or_insert_with(|| doc.clone());
        edited.blocks[at.block] = now.clone();
        let (after, ranges) = edited.save_with_ranges();
        let new = ranges[at.block].clone();
        // What stands around the block stays, the blank lines next to it included.
        if before[..old.start] != after[..new.start]
            || before[old.end..] != after[new.end..]
            || !cuts(&before[old.clone()], &after[new])
        {
            return false;
        }
        let reopened = open(&after);
        // A note without edits is already what its text opens as, unless it was renamed to or
        // from a folder's index.
        let changed = is_as_opened(doc).then(|| lacks_only(doc, &reopened, at, image)).flatten()
            .or_else(|| lacks_only(opened.get_or_insert_with(|| open(&before)), &reopened, at, image));
        let Some(block) = changed else { return false };
        // The next Enter uses the live list's spacing. Changing it can also
        // change which source slot the writer reuses, so check the bytes again.
        if let Some((Step::List(..), holder)) = at.steps.split_last()
            && let Some(Block::List { tight, .. }) = block_at_mut(&mut now.block, holder)
            && let Some(Block::List { tight: saved, .. }) = block_at(&reopened.blocks[block].block, holder)
            && *tight != *saved
        {
            *tight = *saved;
            edited.blocks[at.block] = now.clone();
            return edited.saves_as(&after);
        }
        true
    };
    if saves(&mut now) {
        return Some(now);
    }
    let (_, list) = at.steps.split_last()?;
    match block_at_mut(&mut now.block, list)? {
        Block::List { tight, .. } if !*tight => *tight = true,
        _ => return None,
    }
    saves(&mut now).then_some(now)
}

/// `now`, the top-level block without image `at` of a list item or quote, whose line keeps other
/// images, if the note opens again without that image alone and nothing else of its text changed:
/// a list left equal to one further down is saved with that one's text, and what else stood in its
/// own (a link definition, `_b_` for `*b*`) would be gone.
fn saved_without_row_image(
    doc: &Document,
    at: &ImagePlace,
    now: Entry,
    open: impl Fn(&str) -> Document,
) -> Option<Entry> {
    let top = at.line.block;
    let row = write::write_block(doc.node(&at.line)?);
    let span = |text: &str, index| {
        read::with_ref_defs_arc(doc.ref_defs_arc(), || super::line_image_span(text, index))
    };
    let image = &row[span(&row, at.index)?];
    // The image may be spelled another way in the note than in `row`.
    let is_image = |piece: &str| shows_same(piece, image) || span(piece, 0) == Some(0..piece.len());
    let beside = (at.index > 0, span(&row, at.index + 1).is_some());
    let (before, ranges) = doc.save_with_ranges();
    let old = ranges.get(top)?.clone();
    let mut edited = doc.clone();
    edited.blocks[top] = now.clone();
    let (after, ranges) = edited.save_with_ranges();
    let new = ranges.get(top)?.clone();
    if before[..old.start] != after[..new.start]
        || before[old.end..] != after[new.end..]
        || !cuts_only(&before[old], &after[new], is_image, beside)
    {
        return None;
    }
    let after = open(&after);
    let lacks = |was: &Document| {
        let Some(block) = only_changed_block(was, &after) else { return false };
        let line = ImageLine { block, ..at.line.clone() };
        let Some(row) = patch_row(was, &line, [(at.index, String::new())]) else { return false };
        let mut want = Document::from_blocks(vec![was.blocks[block].block.clone()]);
        let Some(node) = want.node_mut(&ImageLine { block: 0, ..line }) else { return false };
        *node = row;
        want.blocks[0].block == after.blocks[block].block
    };
    // A note without edits is already what its text opens as.
    (is_as_opened(doc) && lacks(doc) || lacks(&open(&before))).then_some(now)
}

/// The only block two opened notes differ in, their link definitions being the same.
fn only_changed_block(was: &Document, now: &Document) -> Option<usize> {
    if was.blocks.len() != now.blocks.len() || was.ref_defs() != now.ref_defs() {
        return None;
    }
    let mut changed = (0..was.blocks.len()).filter(|&i| was.blocks[i].block != now.blocks[i].block);
    let block = changed.next()?;
    changed.next().is_none().then_some(block)
}

fn is_as_opened(doc: &Document) -> bool {
    doc.editable()
        && doc.blocks.len() == doc.slots().len()
        && doc.blocks.iter().zip(doc.slots()).enumerate().all(|(i, (e, slot))| e.origin == Some(i) && e.block == slot.node)
}

/// Whether the list item or quote holding the block at `at` has something before it, and after
/// it. An empty paragraph is not saved, so it does not count.
fn has_beside(doc: &Document, at: &ImageLine) -> Option<(bool, bool)> {
    let (&last, holder) = at.steps.split_last()?;
    let (blocks, child) = match (block_at(&doc.blocks.get(at.block)?.block, holder)?, last) {
        (Block::List { items, .. }, Step::List(item, child)) => (&items.get(item)?.blocks, child),
        (Block::Quote(children), Step::Quote(child)) => (children, child),
        _ => return None,
    };
    let saved = |block: &Block| *block != Block::empty_paragraph();
    Some((blocks.get(..child)?.iter().any(saved), blocks.get(child + 1..)?.iter().any(saved)))
}

/// Whether a byte is neither blank nor a quote mark.
fn shown(b: &u8) -> bool {
    !matches!(*b, b' ' | b'\t' | b'\r' | b'\n' | b'>')
}

fn shows_same(a: &str, b: &str) -> bool {
    a.bytes().filter(shown).eq(b.bytes().filter(shown))
}

/// Whether `after` is `before` with one piece cut out: the image (`is_image`), and beside it only
/// indent, quote marks and line breaks. A line break goes only on a side where the image's own
/// item, quote or row has something (`beside`: before, after); elsewhere it parts what stays,
/// such as two items.
fn cuts_only(before: &str, after: &str, is_image: impl Fn(&str) -> bool, beside: (bool, bool)) -> bool {
    let text = before;
    let (before, after) = (before.as_bytes(), after.as_bytes());
    let Some(cut) = before.len().checked_sub(after.len()) else { return false };
    let start = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let end = before.iter().rev().zip(after.iter().rev()).take_while(|(a, b)| a == b).count();
    // Where the text around the cut repeats, the same cut can be made at several places.
    (after.len() - end..=start).any(|from| {
        let piece = &before[from..from + cut];
        let (Some(first), Some(last)) = (piece.iter().position(shown), piece.iter().rposition(shown)) else {
            return false;
        };
        // A position inside a character is no cut; the end of a tag is `>`.
        text.get(from..from + cut).is_some_and(|piece| is_image(piece.trim()))
            && (beside.0 || !piece[..first].contains(&b'\n'))
            && (beside.1 || !piece[last..].contains(&b'\n'))
    })
}

/// The changed block if the opened note `now` is `was` without `image`, the only one of the list item or
/// quote at `at`: the same link definitions and blocks, but for how tight the list around the
/// image is. An item or quote left empty has an empty paragraph.
/// `was` is the note as saved before, not the one being edited, whose other blocks need not read
/// back as they are (a space typed at a line's end). A top-level block may stand at another
/// index there.
fn lacks_only(was: &Document, now: &Document, at: &ImageLine, image: &Block) -> Option<usize> {
    let block = only_changed_block(was, now)?;
    if was.node(&ImageLine { block, ..at.clone() }) != Some(image) {
        return None;
    }
    let (mut want, now) = (was.blocks[block].block.clone(), &now.blocks[block].block);
    let (&last, holder) = at.steps.split_last()?;
    match (last, block_at_mut(&mut want, holder), block_at(now, holder)) {
        (Step::List(item, child), Some(Block::List { items, tight, .. }), Some(Block::List { tight: tight_now, .. })) => {
            let blocks = &mut items[item].blocks;
            blocks.remove(child);
            if blocks.is_empty() {
                blocks.push(Block::empty_paragraph());
            }
            *tight = *tight_now;
        }
        (Step::Quote(child), Some(Block::Quote(children)), _) => {
            children.remove(child);
            if children.is_empty() {
                children.push(Block::empty_paragraph());
            }
        }
        _ => return None,
    }
    (want == *now).then_some(block)
}

fn remove(doc: &Document, at: &ImagePlace, mut line: Line) -> Option<Vec<Entry>> {
    line.images.get(at.index)?;
    line.images.remove(at.index);
    if let Some((col, index)) = column(&at.line) {
        let mut columns = live_columns_in(doc, at.line.block)?;
        replace_live_line(&mut columns, col, index, line.images)?;
        let keep_entry = doc.blocks.get(at.line.block).map(|e| (e.id, None));
        return Some(finish_live_columns(doc, columns, at.line.block, keep_entry, None)?.0);
    }
    if !at.line.steps.is_empty() {
        let root = doc.blocks.get(at.line.block)?;
        let mut subtree = Document::from_blocks(vec![root.block.clone()]);
        subtree.blocks[0].id = root.id;
        subtree.blocks[0].origin = root.origin;
        let path = ImageLine { block: 0, ..at.line.clone() };
        if line.images.is_empty() && holds_its_container(&subtree, &path) {
            *subtree.node_mut(&path)? = Block::empty_paragraph();
        } else if line.images.is_empty() {
            subtree.remove_text_block(&path);
        } else {
            let mut next = patch_row(doc, &at.line, [(at.index, String::new())])?;
            let slot = subtree.node_mut(&path)?;
            keep_raw_id(slot, &mut next);
            *slot = next;
        }
        return Some(subtree.blocks);
    }
    if line.images.is_empty() {
        Some(Vec::new())
    } else {
        let mut next = line_entry(line.images)?;
        if let Some(old) = doc.blocks.get(at.line.block) {
            next.id = old.id;
            keep_raw_id(&old.block, &mut next.block);
        }
        Some(vec![next])
    }
}

pub fn take_out(doc: &Document, at: ImagePlace) -> Option<LayoutEdit> {
    if !at.can_move() { return None; }
    let mut line = document_line(doc, &at.line)?;
    let image = line.images.get(at.index)?.clone();
    let top = at.line.block;
    let mut entries = if let Some((col, index)) = column(&at.line).filter(|_| line.images.len() > 1) {
        let mut columns = live_columns_in(doc, top)?;
        line.images.remove(at.index);
        let mut rest = super::as_block(&line_from(line.images))?;
        let own = super::as_block(&line_from(vec![image]))?;
        let col_blocks = &mut columns.get_mut(col)?.blocks;
        if index >= col_blocks.len() {
            return None;
        }
        keep_raw_id(&col_blocks[index], &mut rest);
        col_blocks[index] = rest;
        col_blocks.insert(index + 1, own);
        let entry_ref = doc.blocks.get(top)?;
        return Some(in_one(
            top..top + 1,
            vec![Entry::with_id(entry_ref.id, live_columns_to_block(columns), None)],
            place(top, Some((col, index + 1)), 0),
        ));
    } else if column(&at.line).is_some() || line.images.len() > 1 {
        remove(doc, &at, line)?
    } else {
        return None;
    };
    let selected = place(top + entries.len(), None, 0);
    entries.push(line_entry(vec![image])?);
    Some(in_one(top..top + 1, entries, selected))
}

/// The adjacent pair after a divider has transferred `delta` percentage points.
pub fn divider_shares([left, right]: [f32; 2], delta: f32) -> Option<[f32; 2]> {
    let total = left + right;
    if !total.is_finite() || !delta.is_finite() || total < 16.0 || delta == 0.0 {
        return None;
    }
    let new_left = ((left + delta) * 10.0).round() / 10.0;
    let new_left = new_left.clamp(8.0, total - 8.0);
    Some([new_left, total - new_left])
}

pub fn set_column_shares(doc: &Document, block: usize, left: usize, shares: [f32; 2]) -> Option<LayoutEdit> {
    if !valid_shares(shares) {
        return None;
    }
    let e = doc.blocks.get(block)?;
    match &e.block {
        Block::Columns(cols) => {
            let mut next = cols.clone();
            let [s0, s1] = shares.map(percent);
            if next.get(left)?.width.as_deref() == Some(s0.as_str())
                && next.get(left + 1)?.width.as_deref() == Some(s1.as_str())
            {
                return None;
            }
            next[left].width = Some(s0);
            next[left + 1].width = Some(s1);
            Some(LayoutEdit {
                range: block..block + 1,
                entries: vec![Entry::with_id(e.id, Block::Columns(next), e.origin)],
                selected: None,
            })
        }
        Block::Raw { kind: RawKind::Html, source, .. } => {
            let mut next = e.block.clone();
            let Block::Raw { source: dst, inner, kind, .. } = &mut next else { return None };
            for (range, text) in columns::share_edits(source, left, shares)? {
                crate::edit::replace_source(dst, Some(range), &text, Some((*kind, &mut *inner)));
            }
            if source.as_str() == dst.as_str() {
                return None;
            }
            Some(LayoutEdit {
                range: block..block + 1,
                entries: vec![Entry::with_id(e.id, next, None)],
                selected: None,
            })
        }
        _ => None,
    }
}

fn valid_shares(shares: [f32; 2]) -> bool {
    shares.into_iter().all(|share| (0.0..=100.0).contains(&share))
}

pub fn set_row_shares(doc: &Document, at: ImageLine, left: usize, shares: [f32; 2]) -> Option<LayoutEdit> {
    if !valid_shares(shares) {
        return None;
    }
    let mut line = document_line(doc, &at)?;
    let pair = line.images.get_mut(left..)?.get_mut(..2)?;
    if pair.iter().zip(shares).all(|(i, share)| i.width.as_deref() == Some(percent(share).as_str())) {
        return None;
    }
    for (image, width) in pair.iter_mut().zip(shares) {
        image.width = Some(percent(width));
    }
    replace_document_line(doc, at, line, None)
}

fn patched_block(doc: &Document, patched: String) -> Option<Block> {
    let mut blocks = read::with_ref_defs_arc(doc.ref_defs_arc(), || read::parse_blocks(&patched));
    if blocks.len() != 1 {
        return None;
    }
    let mut block = blocks.pop()?;
    if let Block::Raw { kind: RawKind::Html, source, .. } = &mut block {
        *source = patched;
    }
    Some(block)
}

/// Apply replacements right to left so earlier image offsets stay valid.
pub(super) fn patch_row(doc: &Document, path: &ImageLine, changes: impl IntoIterator<Item = (usize, String)>) -> Option<Block> {
    let mut source = write::write_block(doc.node(path)?);
    read::with_ref_defs_arc(doc.ref_defs_arc(), || {
        for (index, replacement) in changes {
            let mut span = super::line_image_span(&source, index)?;
            if replacement.is_empty() {
                // The gap after a removed image goes too: at the start of the line it would indent the rest.
                let rest = &source[span.end..];
                span.end += rest.len() - rest.trim_start().len();
            }
            source.replace_range(span, &replacement);
        }
        Some(())
    })?;
    patched_block(doc, source)
}

/// Updates `src`, `alt` and/or `title` of image `at`, changing only the modified attribute
/// bytes in the note source. A value as `document_image_raw_attrs` gives it is unchanged, even
/// one this would clean. Returns `None` if nothing changed or `src` is empty.
pub fn edit_image_attrs(doc: &Document, at: ImagePlace, src: &str, alt: &str, title: &str) -> Option<LayoutEdit> {
    let (cur_src, cur_alt, cur_title) = document_image_raw_attrs(doc, &at)?;
    let trimmed_src = src.trim();
    let clean_title = super::single_line_title(title);
    let src_change = (src != cur_src && !trimmed_src.is_empty() && trimmed_src != cur_src).then_some(trimmed_src);
    let alt_change = (alt != cur_alt).then_some(alt);
    let title_change = (title != cur_title && clean_title != cur_title).then_some(clean_title.as_str());
    if src_change.is_none() && alt_change.is_none() && title_change.is_none() {
        return None;
    }
    let top = at.line.block;
    let entry_ref = doc.blocks.get(top)?;
    let (id, origin) = (entry_ref.id, entry_ref.origin);
    let block = if let Some((col, index)) = column(&at.line) {
        let mut columns = live_columns_in(doc, top)?;
        let leaf_orig = columns.get(col)?.blocks.get(index)?;
        let src = entry_text(doc, entry_ref);
        let orig = crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            let parsed = columns::parse(&src)?;
            let column = parsed.get(col)?;
            let leaves = columns::blocks_with_spans(column);
            let (parsed_leaf, range) = leaves.get(index)?;
            if parsed_leaf != leaf_orig {
                return None;
            }
            let range = range.as_ref()?;
            Some(column.body[range.clone()].to_owned())
        })?;
        let patched = crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            super::patch_line_image_source(&orig, at.index, src_change, alt_change, title_change)
        })?;
        let mut new_leaf = patched_block(doc, patched)?;
        let slot = columns.get_mut(col)?.blocks.get_mut(index)?;
        keep_raw_id(slot, &mut new_leaf);
        *slot = new_leaf;
        live_columns_to_block(columns)
    } else {
        let orig = if at.line.steps.is_empty() {
            block_text(doc, top)?
        } else {
            write::write_block(doc.node(&at.line)?)
        };
        let patched = crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            super::patch_line_image_source(&orig, at.index, src_change, alt_change, title_change)
        })?;
        let mut new_leaf = patched_block(doc, patched)?;
        if let Some(old_leaf) = doc.node(&at.line) {
            keep_raw_id(old_leaf, &mut new_leaf);
        }
        replace_leaf(doc, &at.line, new_leaf)?
    };
    Some(LayoutEdit {
        range: top..top + 1,
        entries: vec![Entry::with_id(id, block, origin)],
        selected: Some(at),
    })
}

/// Removes image `at` from its line/block (collapsing columns or keeping an
/// empty paragraph if it was the sole block of the document). `None` when the
/// note could not be saved without an image of a list item or quote
/// (`saved_without_image`, `saved_without_row_image`); `open` reads a text the way this note is
/// opened, as a folder's index or not.
pub fn remove_image(doc: &Document, at: ImagePlace, open: impl Fn(&str) -> Document) -> Option<LayoutEdit> {
    let line = document_line(doc, &at.line)?;
    let top = at.line.block;
    let only = line.images.len() == 1;
    let mut entries = remove(doc, &at, line)?;
    if matches!(at.line.steps.last(), Some(Step::List(..) | Step::Quote(_))) {
        let now = entries.pop()?;
        entries = vec![if only {
            saved_without_image(doc, &at.line, now, open)?
        } else {
            saved_without_row_image(doc, &at, now, open)?
        }];
    }
    if entries.is_empty() && doc.blocks.len() == 1 {
        entries.push(entry(Block::empty_paragraph()));
    }
    Some(LayoutEdit {
        range: top..top + 1,
        entries,
        selected: None,
    })
}

fn replace_leaf(doc: &Document, at: &ImageLine, leaf: Block) -> Option<Block> {
    if at.steps.is_empty() {
        return Some(leaf);
    }
    let mut root = doc.blocks.get(at.block)?.block.clone();
    *block_at_mut(&mut root, &at.steps)? = leaf;
    Some(root)
}

/// A line edit, including a size or alignment change within a column.
pub fn replace_document_line(doc: &Document, at: ImageLine, line: Line, index: Option<usize>) -> Option<LayoutEdit> {
    let top = at.block;
    let entry_ref = doc.blocks.get(top)?;
    let block = if let Some((col, index)) = column(&at) {
        let mut columns = live_columns_in(doc, top)?;
        let mut next = super::as_block(&line)?;
        let slot = columns.get_mut(col)?.blocks.get_mut(index)?;
        keep_raw_id(slot, &mut next);
        *slot = next;
        live_columns_to_block(columns)
    } else {
        let mut leaf = if !at.steps.is_empty() && line.images.len() > 1 {
            let old = document_line(doc, &at)?;
            let changes = line.images.iter().enumerate().rev()
                .filter(|(i, image)| old.images.get(*i) != Some(*image))
                .map(|(i, image)| (i, super::write_image(image)));
            patch_row(doc, &at, changes)?
        } else {
            super::as_block(&line)?
        };
        if let Some(old_leaf) = doc.node(&at) {
            keep_raw_id(old_leaf, &mut leaf);
        }
        replace_leaf(doc, &at, leaf)?
    };
    Some(LayoutEdit {
        range: top..top + 1,
        entries: vec![Entry::with_id(entry_ref.id, block, entry_ref.origin)],
        selected: index.map(|index| ImagePlace { line: at, index }),
    })
}

/// Combine two disjoint replacements, leaving the entries between them intact.
fn two(
    doc: &Document,
    from: usize,
    removed: Vec<Entry>,
    to: usize,
    replace_target: bool,
    target: Vec<Entry>,
    mut selected: ImagePlace,
) -> LayoutEdit {
    let target_end = to + usize::from(replace_target);
    if from < to {
        selected.line.block = selected.line.block + removed.len() - 1;
        let mut entries = removed;
        entries.extend_from_slice(&doc.blocks[from + 1..to]);
        entries.extend(target);
        in_one(from..target_end, entries, selected)
    } else {
        let mut entries = target;
        entries.extend_from_slice(&doc.blocks[target_end..from]);
        entries.extend(removed);
        in_one(to..from + 1, entries, selected)
    }
}

/// Moves an image of a row or of columns to a gap of the note.
pub(super) fn move_out_to_gap(doc: &Document, from: ImagePlace, gap: usize) -> Option<LayoutEdit> {
    if !from.can_move() { return None; }
    if gap > doc.blocks.len() || (gap == 0 && matches!(doc.blocks.first()?.block, Block::Raw { kind: RawKind::FrontMatter, .. })) {
        return None;
    }
    let line = document_line(doc, &from.line)?;
    let image = line.images.get(from.index)?.clone();
    if column(&from.line).is_none() && line.images.len() < 2 {
        return None;
    }
    let removed = remove(doc, &from, line)?;
    Some(two(doc, from.line.block, removed, gap, false, vec![line_entry(vec![image])?], place(gap, None, 0)))
}

pub fn move_beside(doc: &Document, from: ImagePlace, target: SideTarget, right: bool) -> Option<LayoutEdit> {
    if !from.can_move() { return None; }
    let mut source = document_line(doc, &from.line)?;
    let image = source.images.get(from.index)?.clone();
    let top = from.line.block;
    let to = match &target {
        SideTarget::Image(at) => {
            if !at.can_move() || &from == at { return None; }
            if from.line == at.line {
                let index = at.index.checked_sub(usize::from(from.index < at.index))? + usize::from(right);
                if at.index >= source.images.len() || index == from.index { return None; }
                source.images.remove(from.index);
                source.images.insert(index, image);
                return replace_document_line(doc, from.line, line_from(source.images), Some(index));
            }
            at.line.block
        }
        SideTarget::Column { block, .. } | SideTarget::Block(block) => {
            if *block == top { return None; }
            *block
        }
    };
    let (entries, selected) = match target {
        SideTarget::Image(at) => {
            let mut line = document_line(doc, &at.line)?;
            line.images.get(at.index)?;
            let index = at.index + usize::from(right);
            line.images.insert(index, loose(image));
            if let Some((mut c, mut b)) = column(&at.line) {
                let mut columns = live_columns_in(doc, to)?;
                let entry_ref = doc.blocks.get(to)?;
                if to == top {
                    let (src_col, src_block) = column(&from.line)?;
                    source.images.remove(from.index);
                    let no_line = source.images.is_empty();
                    let no_col = replace_live_line(&mut columns, src_col, src_block, source.images)?;
                    if no_col && src_col < c { c -= 1; }
                    if no_line && src_col == column(&at.line)?.0 && src_block < b { b -= 1; }
                    replace_live_line(&mut columns, c, b, line.images)?;
                    let (entries, selected) = finish_live_columns(doc, columns, to, Some((entry_ref.id, None)), Some((c, b, index)))?;
                    return Some(in_one(to..to + 1, entries, selected?));
                }
                replace_live_line(&mut columns, c, b, line.images)?;
                (vec![Entry::with_id(entry_ref.id, live_columns_to_block(columns), None)], place(to, Some((c, b)), index))
            } else {
                (vec![line_entry(line.images)?], place(to, None, index))
            }
        }
        SideTarget::Column { column, .. } => {
            let mut columns = live_columns_in(doc, to)?;
            columns.get(column)?;
            let col = column + usize::from(right);
            insert_live_column(&mut columns, col, image)?;
            let keep_entry = doc.blocks.get(to).map(|e| (e.id, None));
            let (entries, selected) = finish_live_columns(doc, columns, to, keep_entry, Some((col, 0, 0)))?;
            (entries, selected?)
        }
        SideTarget::Block(_) => beside_block(doc, to, loose(image), right)?,
    };
    let removed = remove(doc, &from, source)?;
    Some(two(doc, top, removed, to, true, entries, selected))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imglayout::{Gap, move_to_gap};

    fn check(src: &str, expected: &str, make: impl FnOnce(&Document) -> Option<LayoutEdit>) {
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);
        let before = doc.blocks.clone();
        let edit = make(&doc).expect("layout edit");
        let selected = edit.selected.clone();
        edit.apply(&mut doc);
        assert_eq!(doc.save(), expected);
        if let Some(p) = selected {
            assert!(document_line(&doc, &p.line).unwrap().images.get(p.index).is_some());
        }
        doc.blocks = before;
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn nested_image_edits_preserve_the_container_and_refuse_places_beside_a_block() {
        let src = "Before  \n\n<details open>\n<summary>S</summary>\n\nKeep *this*.\n\n![A](a.png)\n\n</details>\n\nAfter  \n";
        let line = ImageLine { block: 1, steps: vec![Step::Details(2)], cell: None };
        let at = ImagePlace { line: line.clone(), index: 0 };
        check(src, &src.replace("![A](a.png)", "![B](b.png \"Cap\")"), |doc| {
            edit_image_attrs(doc, at.clone(), "b.png", "B", "Cap")
        });
        let aligned = "<p align=\"left\"><img src=\"a.png\" alt=\"A\" width=\"50%\"></p>";
        check(src, &src.replace("![A](a.png)", aligned), |doc| {
            let mut updated = document_line(doc, &line)?;
            updated.images[0].align = Some("left".into());
            updated.images[0].width = Some("50%".into());
            replace_document_line(doc, line.clone(), updated, Some(0))
        });
        check(src, &src.replace("![A](a.png)\n\n", ""), |doc| remove_image(doc, at.clone(), Document::open));
        let moved = format!("![A](a.png)\n\n{}", src.replace("![A](a.png)\n\n", ""));
        check(src, &moved, |doc| move_to_gap(doc, at.clone(), &Gap::in_note(0), Document::open));
        let mut doc = Document::open(src);
        assert!(move_beside(&doc, at, SideTarget::Block(0), true).is_none());
        assert!(doc.set_folded(&ImageLine::top(1), true));
        assert!(document_line(&doc, &line).is_none());
        for (prefix, steps) in [
            ("> ", vec![Step::Quote(0)]),
            ("- ", vec![Step::List(0, 0)]),
            ("> - ", vec![Step::Quote(0), Step::List(0, 0)]),
        ] {
            let src = format!("{prefix}![A](a.png)\n");
            let line = ImageLine { block: 0, steps, cell: None };
            check(&src, &src.replace("[A]", "[B]"), |doc| {
                edit_image_attrs(doc, ImagePlace { line, index: 0 }, "a.png", "B", "")
            });
        }
    }

    #[test]
    fn splitting_after_image_removal_keeps_the_other_items_in_a_fold() {
        for eol in ["\n", "\r\n"] {
            let head = "<details open>\n<summary>S</summary>\n\n";
            let tail = "- [ref]: /url\n  _b_\n- last\n\n</details>\n\n[go][ref]\n";
            let src = format!("{head}- ![A](a.png)\n\n  xy\n{tail}").replace('\n', eol);
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            let line = ImageLine { block: 0, steps: vec![Step::Details(1), Step::List(0, 0)], cell: None };
            let at = ImagePlace { line: line.clone(), index: 0 };
            remove_image(&doc, at, Document::open).expect("removal").apply(&mut doc);
            assert_eq!(doc.save(), format!("{head}- xy\n{tail}").replace('\n', eol));
            assert_eq!(doc.blocks[0].block, Document::open(&doc.save()).blocks[0].block);
            doc.enter(&crate::edit::Caret { path: line, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, format!("{head}- x\n- y\n{tail}").replace('\n', eol));
            let back = Document::open(&saved);
            assert_eq!(back.flat(&ImageLine::top(1)).unwrap().link_ranges()[0].1.dest, "/url");

            // The splice now crosses the item holding the definition.
            let path = ImageLine { block: 0, steps: vec![Step::Details(1), Step::List(3, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path, at: 2 });
            let crossed = doc.save();
            assert_eq!(crossed, saved.replace("last", &format!("la{eol}- st")));
            let back = Document::open(&crossed);
            assert_eq!(back.flat(&ImageLine::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn deleting_one_item_and_splitting_another_after_image_removal_keeps_the_list_tight() {
        for eol in ["\n", "\r\n"] {
            let src = "- ![A](a.png)\n\n  xy\n- [ref]: /url\n  _b_\n- last\n\n[go][ref]\n".replace('\n', eol);
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            let line = ImageLine { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            let at = ImagePlace { line: line.clone(), index: 0 };
            remove_image(&doc, at, Document::open).expect("removal").apply(&mut doc);
            let last = ImageLine { block: 0, steps: vec![Step::List(2, 0)], cell: None };
            let caret = doc.delete_range(&last, 0, "last".len());
            let caret = doc.join_backward(&caret).expect("join deleted item into previous");
            doc.join_backward(&caret).expect("remove empty paragraph");
            doc.enter(&crate::edit::Caret { path: line, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, "- x\n- y\n- [ref]: /url\n  _b_\n\n[go][ref]\n".replace('\n', eol));
            let back = Document::open(&saved);
            assert!(matches!(back.blocks[0].block, Block::List { tight: true, .. }), "{saved:?}");
            assert_eq!(back.blocks[0].block, doc.blocks[0].block);
            assert_eq!(back.flat(&ImageLine::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn splitting_a_sibling_after_removing_a_task_image_keeps_the_list_tight() {
        for eol in ["\n", "\r\n"] {
            let src = "- [x] ![A](a.png)\n\n  - Sub\n- ab\n".replace('\n', eol);
            let mut doc = Document::open(&src);
            assert_eq!(doc.save(), src);
            let line = ImageLine { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).unwrap().apply(&mut doc);
            assert_eq!(doc.save(), "- [x] \n  - Sub\n- ab\n".replace('\n', eol));
            assert_eq!(doc.blocks[0].block, Document::open(&doc.save()).blocks[0].block);
            let path = ImageLine { block: 0, steps: vec![Step::List(1, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path, at: 1 });
            assert_eq!(doc.save(), "- [x] \n  - Sub\n- a\n- b\n".replace('\n', eol));
        }
    }

    #[test]
    fn removing_the_only_image_keeps_the_task_and_the_quote() {
        let removed = |src: &str, step: Step| {
            let mut doc = Document::open(src);
            let line = ImageLine { block: 0, steps: vec![step], cell: None };
            remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).expect("removal").apply(&mut doc);
            doc
        };
        let task = removed("- [x] ![A](a.png)\n- [ ] Next\n", Step::List(0, 0));
        assert_eq!(task.save(), "- [x] \n- [ ] Next\n");
        let parent = removed("- [x] ![A](a.png)\n  - Sub\n", Step::List(0, 0));
        assert_eq!(parent.save(), "- [x] \n  - Sub\n");
        assert_eq!(parent.blocks[0].block, Document::open("- [x] \n  - Sub\n").blocks[0].block);
        let quote = removed("> ![A](a.png)\n", Step::Quote(0));
        assert!(matches!(&quote.blocks[0].block, Block::Quote(children) if children.len() == 1));
    }

    #[test]
    fn removing_the_only_image_leaves_the_block_under_it_below_the_box() {
        let first = [Step::List(0, 0)];
        let quoted = [Step::Quote(0), Step::List(0, 0)];
        let folded = [Step::Details(1), Step::List(0, 0)];
        let fold = "<details open>\n<summary>S</summary>\n\n- ";
        for (marker, indent, steps, next, gaps) in [
            ("- ", "  ", &first[..], "- [ ] Next _b_\n", &[true, false][..]),
            ("- ", "  ", &first[..], "\n- [ ] Next _b_\n", &[false][..]),
            ("> - ", ">   ", &quoted[..], "> - Next _b_\n", &[true, false][..]),
            (fold, "  ", &folded[..], "- Next _b_\n\n</details>\n", &[true, false][..]),
        ] {
            for body in ["> Quote", "> Quote _b_", "```rs\nlet x = 1;\n```", "## Sub", "- Sub", "- Sub _b_\n- Two"] {
                let body: String = body.lines().map(|line| format!("{indent}{line}\n")).collect();
                for &blank in gaps {
                    let sep = if blank { format!("{}\n", indent.trim_end()) } else { String::new() };
                    let src = format!("{marker}[x] ![A](a.png)\n{sep}{body}{next}");
                    let want = format!("{marker}[x] \n{body}{next}");
                    for (src, want) in [(src.replace('\n', "\r\n"), want.replace('\n', "\r\n")), (src, want)] {
                        let mut doc = Document::open(&src);
                        let line = ImageLine { block: 0, steps: steps.to_vec(), cell: None };
                        let removed = remove_image(&doc, ImagePlace { line, index: 0 }, Document::open);
                        removed.unwrap_or_else(|| panic!("refused in {src:?}")).apply(&mut doc);
                        assert_eq!(doc.save(), want);
                    }
                }
            }
        }
    }

    #[test]
    fn an_only_image_stays_where_the_rest_could_not_be_saved() {
        let refused_in = |block: usize, src: &str, steps: &[Step]| {
            for src in [src.to_owned(), src.replace('\n', "\r\n")] {
                let doc = Document::open(&src);
                let line = ImageLine { block, steps: steps.to_vec(), cell: None };
                assert!(document_line(&doc, &line).is_some(), "no image in {src:?}");
                assert!(remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).is_none(), "removed from {src:?}");
                assert_eq!(doc.save(), src);
            }
        };
        let refused = |src: &str, steps: &[Step]| refused_in(0, src, steps);
        let first = [Step::List(0, 0)];
        let nested = [Step::List(0, 1), Step::List(0, 0)];
        // `a` over a lone `-` is a heading.
        refused("- a\n  - ![A](a.png)\n", &nested);
        refused_in(1, "Text\n- ![A](a.png)\n", &first);
        // What is left is the block further down, and would be saved with that one's spelling.
        refused("> ![A](a.png)\n>\n> keep _b_\n\n> keep *b*\n", &[Step::Quote(0)]);
        // What is left is the quote further down, which has fewer blank lines after it.
        refused("> keep\n>\n> ![A](a.png)\n\n\n# H\n\n> keep\n\n# Z\n", &[Step::Quote(1)]);
    }

    #[test]
    fn one_image_of_a_row_in_a_list_or_quote_goes_alone_or_not_at_all() {
        let place = |step, index| ImagePlace { line: ImageLine { block: 0, steps: vec![step], cell: None }, index };
        // Without A the first list equals the second. One that holds a link's address, also one
        // that another definition overrides, is still saved with its own text; one that only
        // spells the emphasis another way would be saved with the other's.
        for (def, line, goes) in [
            ("", "\n  [r]: /url\n", true),
            ("[r]: /url\n\n", "\n  [r]: /backup\n", true),
            ("", "", false),
        ] {
            let src = format!("{def}- keep _b_\n{line}\n- ![A](a.png) ![B](b.png)\n\n# H\n\n- keep *b*\n\n- ![B](b.png)\n\n[go][r]\n");
            for src in [src.replace('\n', "\r\n"), src] {
                let mut doc = Document::open(&src);
                let block = doc.blocks.iter().position(|e| matches!(e.block, Block::List { .. })).unwrap();
                let line = ImageLine { block, steps: vec![Step::List(1, 0)], cell: None };
                assert!(document_line(&doc, &line).is_some(), "{src:?}");
                let removed = remove_image(&doc, ImagePlace { line, index: 0 }, Document::open);
                assert_eq!(removed.is_some(), goes, "{src:?}");
                if let Some(edit) = removed {
                    edit.apply(&mut doc);
                    assert_eq!(doc.save(), src.replacen("![A](a.png) ", "", 1));
                }
            }
        }
        for (src, step, index, want) in [
            ("- _k_ x\n- ![A](<a.png>)  ![B](b.png) ![C](c.png)\n", Step::List(1, 0), 0, "- _k_ x\n- ![B](b.png) ![C](c.png)\n"),
            ("> ![A](a.png) ![B](b.png)\r\n", Step::Quote(0), 0, "> ![B](b.png)\r\n"),
            ("- ![A](a.png) ![B](b.png)\n- b\n", Step::List(0, 0), 0, "- ![B](b.png)\n- b\n"),
            ("- ![A](a.png) ![B](b.png)\n- b\n", Step::List(0, 0), 1, "- ![A](a.png)\n- b\n"),
            ("> Text\n>\n> ![A](a.png) ![B](b.png)\n", Step::Quote(1), 0, "> Text\n>\n> ![B](b.png)\n"),
        ] {
            let mut doc = Document::open(src);
            remove_image(&doc, place(step, index), Document::open).unwrap_or_else(|| panic!("refused in {src:?}")).apply(&mut doc);
            assert_eq!(doc.save(), want);
        }
    }

    #[test]
    fn a_removal_is_checked_the_way_the_note_opens() {
        let removed = |src: &str, block: usize, step: Step, opened: fn(&str) -> Document, open: fn(&str) -> Document| {
            let mut doc = opened(src);
            let line = ImageLine { block, steps: vec![step], cell: None };
            remove_image(&doc, ImagePlace { line, index: 0 }, open)?.apply(&mut doc);
            Some(doc.save())
        };
        // Without the image the text of the item is an entry of the index.
        let src = "- ![A](a.png)\n\n  [Text](page.md)\n";
        assert_eq!(removed(src, 0, Step::List(0, 0), Document::open_index, Document::open_index), None);
        assert_eq!(removed(src, 0, Step::List(0, 0), Document::open, Document::open).as_deref(), Some("- [Text](page.md)\n"));
        let src = "- [Page](page.md)\n\n> ![A](a.png)\n>\n> Body\n";
        // The second was renamed to an index while it was open.
        for opened in [Document::open_index as fn(&str) -> Document, Document::open] {
            let saved = removed(src, 1, Step::Quote(0), opened, Document::open_index);
            assert_eq!(saved.as_deref(), Some("- [Page](page.md)\n\n> Body\n"));
        }
    }

    #[test]
    fn a_list_left_equal_to_one_further_down_keeps_its_link_address() {
        let list = "- keep\n\n  [r]: /url\n\n- b\n- c\n";
        let rest = "\n# H\n\n- keep\n- b\n\n- c\n\n[go][r]\n";
        for eol in ["\n", "\r\n"] {
            let mut doc = Document::open(&format!("{list}\n  ![A](a.png)\n{rest}").replace('\n', eol));
            let line = ImageLine { block: 0, steps: vec![Step::List(2, 1)], cell: None };
            remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).expect("removal").apply(&mut doc);
            assert_eq!(doc.save(), format!("{list}{rest}").replace('\n', eol));
            let back = Document::open(&doc.save());
            assert_eq!(doc.blocks[0].block, doc.blocks[2].block);
            assert_eq!(doc.blocks[0].block, back.blocks[0].block);
            assert_eq!(back.flat(&ImageLine::top(3)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn a_removal_opens_the_whole_note_no_more_than_it_needs() {
        let opened = |src: &str, step: Step, edited: bool| {
            let mut doc = Document::open(src);
            if edited {
                doc.insert_text(&crate::edit::Caret { path: ImageLine::top(1), at: 3 }, "!");
            }
            let count = std::cell::Cell::new(0);
            let line = ImageLine { block: 0, steps: vec![step], cell: None };
            let edit = remove_image(&doc, ImagePlace { line, index: 0 }, |text| {
                count.set(count.get() + 1);
                Document::open(text)
            });
            (edit.is_some(), count.get())
        };
        let respelled = "> ![A](a.png)\n>\n> keep _b_\n\nEnd\n\n> keep *b*\n";
        assert_eq!(opened(respelled, Step::Quote(0), false), (false, 0));
        assert_eq!(opened(respelled, Step::Quote(0), true), (false, 0));
        let plain = "> ![A](a.png)\n>\n> Body\n\nEnd\n";
        assert_eq!(opened(plain, Step::Quote(0), false), (true, 1));
        assert_eq!(opened(plain, Step::Quote(0), true), (true, 2));
    }

    #[test]
    fn a_note_without_its_only_image_reads_back_as_it_was_left() {
        let first = [Step::List(0, 0)];
        let quoted = [Step::Quote(0), Step::List(0, 0)];
        for (src, steps, saved) in [
            ("- [x] ![A](a.png)\n", &first[..], "- [x] \n"),
            // The other items keep their spelling and the blank lines between them.
            ("- [x] ![A](a.png)\n- [ ] Next _b_\n", &first[..], "- [x] \n- [ ] Next _b_\n"),
            ("- [x] \n  ## H\n- ![A](a.png)\n- b\n\n- c\n", &[Step::List(1, 0)][..], "- [x] \n  ## H\n- \n- b\n\n- c\n"),
            ("- b\n- ![A](a.png)\n\n- b\n", &[Step::List(1, 0)][..], "- b\n- \n\n- b\n"),
            ("- ![A](a.png)\n\n- ![B](b.png)\n", &first[..], "- \n\n- ![B](b.png)\n"),
            ("- [x] ![A](a.png)\n\n  Body\n", &first[..], "- [x] Body\n"),
            ("- [x] ![A](a.png)\n\n  Body a_b\n\n- [ ] Next _b_\n", &first[..], "- [x] Body a_b\n\n- [ ] Next _b_\n"),
            ("- [x] ![A](a.png)\n\n  - Sub\n", &first[..], "- [x] \n  - Sub\n"),
            ("- ![A](a.png)\n\n  > Quote\n", &first[..], "- > Quote\n"),
            ("> ![A](a.png)\n", &[Step::Quote(0)][..], "> \n"),
            ("> ![A](a.png)\n>\n> Body\n", &[Step::Quote(0)][..], "> Body\n"),
            ("> - [x] ![A](a.png)\n> - Next _b_\n", &quoted[..], "> - [x] \n> - Next _b_\n"),
            // The blank lines before the image go with it, those between the items stay.
            ("- a\n\n  ![A](a.png)\n\n\n- b\n", &[Step::List(0, 1)][..], "- a\n\n\n- b\n"),
        ] {
            let mut doc = Document::open(src);
            let line = ImageLine { block: 0, steps: steps.to_vec(), cell: None };
            remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).unwrap_or_else(|| panic!("refused in {src:?}")).apply(&mut doc);
            assert_eq!(doc.save(), saved);
            // Opened again: the blocks there were, without the image.
            let reopened = Document::open(saved);
            assert_eq!(reopened.save(), saved, "a second save changes nothing");
            assert_eq!(reopened.blocks.len(), 1, "{saved:?}");
            let mut want = Document::open(src).blocks.remove(0).block;
            let (last, holder) = steps.split_last().unwrap();
            match (last, block_at_mut(&mut want, holder), block_at(&reopened.blocks[0].block, holder)) {
                (Step::List(item, child), Some(Block::List { items, tight, .. }), Some(Block::List { tight: now, .. })) => {
                    items[*item].blocks.remove(*child);
                    if items[*item].blocks.is_empty() {
                        items[*item].blocks.push(Block::empty_paragraph());
                    }
                    *tight = *now;
                }
                (Step::Quote(_), Some(Block::Quote(children)), _) if children.len() == 1 => {
                    children[0] = Block::empty_paragraph();
                }
                (Step::Quote(child), Some(Block::Quote(children)), _) => drop(children.remove(*child)),
                (_, _, back) => panic!("{saved:?} reads back as {back:?}"),
            }
            assert_eq!(reopened.blocks[0].block, want, "{saved:?}");
        }
    }

    #[test]
    fn removing_the_only_image_of_a_task_keeps_a_following_quote_code_or_heading() {
        let first = [Step::List(0, 0)];
        let nested = [Step::List(0, 1), Step::List(0, 0)];
        let quoted = [Step::Quote(0), Step::List(0, 0)];
        for (marker, indent, steps, next, gaps) in [
            ("- ", "  ", &first[..], "", &[true, false][..]),
            ("* ", "  ", &first[..], "", &[true, false][..]),
            ("1. ", "   ", &first[..], "", &[true, false][..]),
            ("- a\n  - ", "    ", &nested[..], "", &[true, false][..]),
            ("> - ", ">   ", &quoted[..], "", &[true, false][..]),
            // Neighbouring items keep `_b_`, `_c_`, and mixed blank lines when separated by a blank line.
            ("- ", "  ", &first[..], "\n- [ ] Next _b_\n", &[true][..]),
            ("- ", "  ", &first[..], "\n- [ ] Next _b_\n- [ ] Third _c_\n", &[true][..]),
            ("> - ", ">   ", &quoted[..], ">\n> - Next _b_\n", &[true][..]),
        ] {
            for body in ["> Quote", "```rs\nfn f() {\n    g();\n}\n```", "## Sub"] {
                let body: String = body.lines().map(|line| format!("{indent}{line}\n")).collect();
                for &blank in gaps {
                    let sep = if blank { format!("{}\n", indent.trim_end()) } else { String::new() };
                    let lf_src = format!("{marker}[x] ![A](a.png)\n{sep}{body}{next}");
                    let lf_want = format!("{marker}[x] \n{body}{next}");
                    for (src, want) in [
                        (lf_src.clone(), lf_want.clone()),
                        (lf_src.replace('\n', "\r\n"), lf_want.replace('\n', "\r\n")),
                    ] {
                        let mut doc = Document::open(&src);
                        let before = doc.blocks.clone();
                        let line = ImageLine { block: 0, steps: steps.to_vec(), cell: None };
                        remove_image(&doc, ImagePlace { line, index: 0 }, Document::open)
                            .unwrap_or_else(|| panic!("refused in {src:?}"))
                            .apply(&mut doc);
                        let saved = doc.save();
                        assert_eq!(saved, want, "from {src:?}");
                        let reopened = Document::open(&saved);
                        assert_eq!(reopened.blocks.len(), 1, "{saved:?}");
                        assert_eq!(reopened.save(), saved, "a second save changes nothing in {saved:?}");
                        let mut expected = Document::open(&src).blocks.remove(0).block;
                        let (last, holder) = steps.split_last().unwrap();
                        match (last, block_at_mut(&mut expected, holder), block_at(&reopened.blocks[0].block, holder)) {
                            (Step::List(item, child), Some(Block::List { items, tight, .. }), Some(Block::List { tight: now, .. })) => {
                                items[*item].blocks.remove(*child);
                                *tight = *now;
                            }
                            (_, _, back) => panic!("{saved:?} reads back as {back:?}"),
                        }
                        assert_eq!(reopened.blocks[0].block, expected, "{saved:?}");
                        doc.blocks = before;
                        assert_eq!(doc.save(), src, "undo restores {src:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn removing_an_only_image_does_not_depend_on_unsaved_spaces_elsewhere() {
        // The space typed after `Text` is not read back, nor is the empty paragraph.
        let mut doc = Document::open("Text\n\n- ![A](a.png)\n- b\n\nEnd\n");
        doc.insert_text(&crate::edit::Caret { path: ImageLine::top(0), at: 4 }, " ");
        doc.blocks.insert(1, entry(Block::empty_paragraph()));
        let line = ImageLine { block: 2, steps: vec![Step::List(0, 0)], cell: None };
        let before = doc.save();
        remove_image(&doc, ImagePlace { line, index: 0 }, Document::open).expect("removal").apply(&mut doc);
        assert_eq!(doc.save(), before.replace("![A](a.png)", ""));
    }

    #[test]
    fn removing_the_first_image_takes_the_gap_that_would_indent_the_rest() {
        for gap in ["    ", "\n", "\n   "] {
            let src = format!("<details open>\n<summary>S</summary>\n\n![A](a.png){gap}![B](b.png)\n\n</details>\n");
            let mut doc = Document::open(&src);
            let line = ImageLine { block: 0, steps: vec![Step::Details(1)], cell: None };
            remove_image(&doc, ImagePlace { line: line.clone(), index: 0 }, Document::open).expect("removal").apply(&mut doc);
            let left = document_line(&doc, &line).expect("still a line of images");
            assert_eq!(left.images.iter().map(|i| i.src.as_str()).collect::<Vec<_>>(), ["b.png"]);
        }
    }

    #[test]
    fn editing_one_nested_image_keeps_the_other_tag_verbatim() {
        let other = r#"<img width="31%" alt="Keep" src="b.png"/>"#;
        let first = r#"<img src="a.png" alt="A" width="49%">"#;
        let src = format!("<details open>\n<summary>S</summary>\n\n{first}  {other}\n\n</details>\n");
        let path = ImageLine { block: 0, steps: vec![Step::Details(1)], cell: None };
        check(&src, &src.replace("49%", "55%"), |doc| {
            let mut line = document_line(doc, &path)?;
            line.images[0].width = Some("55%".into());
            replace_document_line(doc, path.clone(), line, Some(0))
        });
        check(&src, &src.replace(&format!("{first}  "), ""), |doc| {
            remove_image(doc, ImagePlace { line: path, index: 0 }, Document::open)
        });
    }

    const ROW: &str = "<img src=\"a.png\" alt=\"A\" width=\"49%\"> <img src=\"b.png\" alt=\"B\" width=\"49%\">";
    const COLS: &str = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n**Text**\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\n![B](b.png)\n\n</div>\n</div>";

    #[test]
    fn joins_preceding_images_and_keeps_unrelated_source() {
        let src = "##   Keep  \r\n\r\n![A](a.png)\n\n![B](b.png)\n\n*Tail*  \n";
        check(src, &format!("##   Keep  \r\n\r\n{ROW}\n\n*Tail*  \n"), |doc| {
            beside_before(doc, place(2, None, 0))
        });
        let src = format!("{ROW}\n\n![C](c.png)\n");
        let expected = "<img src=\"a.png\" alt=\"A\" width=\"35.8%\"> <img src=\"b.png\" alt=\"B\" width=\"35.8%\"> <img src=\"c.png\" alt=\"C\" width=\"24.4%\">\n";
        check(&src, expected, |doc| beside_before(doc, place(1, None, 0)));
    }

    #[test]
    fn wraps_the_preceding_block_and_adds_to_columns() {
        check("**Text**\n\n![B](b.png)\n", &format!("{COLS}\n"), |doc| beside_before(doc, place(1, None, 0)));
        let extended = COLS.trim_end_matches("</div>").replace("50%", "33.3%")
            + "<div class=\"column\" data-width=\"33.4%\">\n\n![C](c.png)\n\n</div>\n</div>";
        check(&format!("{COLS}\n\n![C](c.png)"), &extended, |doc| beside_before(doc, place(1, None, 0)));
    }

    #[test]
    fn takes_out_images_at_original_size_and_collapses_columns() {
        check(ROW, "![A](a.png)\n\n![B](b.png)", |doc| take_out(doc, place(0, None, 1)));
        check(COLS, "**Text**\n\n![B](b.png)", |doc| take_out(doc, place(0, Some((1, 0)), 0)));
        let three = COLS.replace("**Text**", "![A](a.png)").trim_end_matches("</div>").to_owned()
            + "<div class=\"column\" data-width=\"30%\">\n\n![C](c.png)\n\n</div>\n</div>";
        check(&three, &format!("{ROW}\n\n![C](c.png)"), |doc| take_out(doc, place(0, Some((2, 0)), 0)));
    }

    #[test]
    fn writes_only_the_adjusted_pair() {
        let shares = divider_shares([49.0, 49.0], 10.25).unwrap();
        let expected = ROW.replacen("49%", "59.3%", 1).replace("49%", "38.7%");
        check(ROW, &expected, |doc| set_row_shares(doc, ImageLine::top(0), 0, shares));
        let src = COLS.replace('\n', "\r\n").replace("**Text**", "__Text__  ");
        let expected = src.replacen("50%", "65%", 1).replacen("50%", "35%", 1);
        check(&src, &expected, |doc| set_column_shares(doc, 0, 0, [65.0, 35.0]));
        assert_eq!(divider_shares([49.0, 49.0], 100.0), Some([90.0, 8.0]));
    }

    #[test]
    fn moves_beside_images_a_column_and_a_block() {
        let flipped = "<img src=\"b.png\" alt=\"B\" width=\"49%\"> <img src=\"a.png\" alt=\"A\" width=\"49%\">";
        check(ROW, flipped, |doc| move_beside(doc, place(0, None, 0), SideTarget::Image(place(0, None, 1)), true));
        check("![A](a.png)\n\n---\n\n![B](b.png)", &format!("---\n\n{ROW}"), |doc| {
            move_beside(doc, place(0, None, 0), SideTarget::Image(place(2, None, 0)), false)
        });
        check("![B](b.png)\n\n**Text**", COLS, |doc| move_beside(doc, place(0, None, 0), SideTarget::Block(1), true));
        let expected = COLS.replace("50%", "33.3%").replace(
            "<div class=\"column\" data-width=\"33.3%\">\n\n![B]",
            "<div class=\"column\" data-width=\"33.3%\">\n\n![A](a.png)\n\n</div>\n<div class=\"column\" data-width=\"33.4%\">\n\n![B]",
        );
        check(&format!("{COLS}\n\n![A](a.png)"), &expected, |doc| {
            move_beside(doc, place(1, None, 0), SideTarget::Column { block: 0, column: 0 }, true)
        });
    }

    #[test]
    fn moves_out_to_gaps_on_either_side_of_the_source() {
        let src = format!("Start\n\n{ROW}\n\nEnd");
        check(&src, "![A](a.png)\n\nStart\n\n![B](b.png)\n\nEnd", |doc| move_out_to_gap(doc, place(1, None, 0), 0));
        check(&src, "Start\n\n![B](b.png)\n\nEnd\n\n![A](a.png)", |doc| move_out_to_gap(doc, place(1, None, 0), 3));
        check(&format!("{COLS}\n\nEnd"), "**Text**\n\nEnd\n\n![B](b.png)", |doc| {
            move_out_to_gap(doc, place(0, Some((1, 0)), 0), 2)
        });
    }

    #[test]
    fn joins_preceding_reference_image_into_row() {
        let src = "![Plot][p]\n\n![B](b.png)\n\n[p]: plot.png\n";
        let expected = "<img src=\"plot.png\" alt=\"Plot\" width=\"49%\"> <img src=\"b.png\" alt=\"B\" width=\"49%\">\n\n[p]: plot.png\n";
        check(src, expected, |doc| beside_before(doc, place(1, None, 0)));
        check(src, expected, |doc| move_beside(doc, place(1, None, 0), SideTarget::Block(0), true));
    }

    #[test]
    fn an_image_identity_tells_apart_what_only_the_source_does() {
        let of = |src: &str, at: ImagePlace| image_identity(&Document::open(src), &at).unwrap_or_else(|| panic!("no image in {src:?}"));
        let first = || place(0, None, 0);
        for (a, b) in [
            ("<img src=\"a.png\" alt=\"A\" width=\"30%\">\n", "<img src=\"a.png\" alt=\"A\" width=\"80%\">\n"),
            ("<p align=\"left\"><img src=\"a.png\" alt=\"A\"></p>\n", "<p align=\"right\"><img src=\"a.png\" alt=\"A\"></p>\n"),
            ("![A](<a b.png>)\n", "![A](a%20b.png)\n"),
            ("<img src=\"a.png\" alt=\"A\" title=\"\">\n", "<img src=\"a.png\" alt=\"A\">\n"),
            ("![A][r]\n\n[r]: a.png\n", "![A][r]\n\n[r]: b.png\n"),
            ("![A](a.png) ![A](a.png)\n", "![A](a.png)\n"),
        ] {
            assert_ne!(of(a, first()), of(b, first()), "{a:?} {b:?}");
            assert_eq!(of(a, first()), of(&format!("{a}\nMore.\n"), first()), "{a:?}");
        }
        assert_eq!(of(COLS, place(0, Some((1, 0)), 0)), of("![B](b.png)\n", first()));
    }

    #[test]
    fn edit_image_attrs_writes_byte_for_byte_except_changed_attribute() {
        // Markdown image with un-normalized src and title: changing alt leaves src/title verbatim.
        let src = "Intro  keep.\r\n\r\n![Old](<图 1.png> 'My Title')\r\n\r\nTail.\r\n";
        check(
            src,
            "Intro  keep.\r\n\r\n![New](<图 1.png> 'My Title')\r\n\r\nTail.\r\n",
            |doc| edit_image_attrs(doc, place(1, None, 0), "图 1.png", "New", "My Title"),
        );
        check(
            src,
            "Intro  keep.\r\n\r\n![Old](b.png 'My Title')\r\n\r\nTail.\r\n",
            |doc| edit_image_attrs(doc, place(1, None, 0), "b.png", "Old", "My Title"),
        );
        assert!(edit_image_attrs(&Document::open(src), place(1, None, 0), "图 1.png", "Old", "My Title").is_none());

        // Markdown title add, edit (with quotes/backslash/CRLF), and clear.
        check(
            "![Alt](a.png)\n",
            "![Alt](a.png \"图 \\\"一\\\"\")\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "Alt", "图 \"一\""),
        );
        check(
            src,
            "Intro  keep.\r\n\r\n![Old](<图 1.png> \"新图注\")\r\n\r\nTail.\r\n",
            |doc| edit_image_attrs(doc, place(1, None, 0), "图 1.png", "Old", "新图注"),
        );
        check(
            src,
            "Intro  keep.\r\n\r\n![Old](<图 1.png>)\r\n\r\nTail.\r\n",
            |doc| edit_image_attrs(doc, place(1, None, 0), "图 1.png", "Old", ""),
        );

        // HTML image: attribute order, width, title, self-closing slash stay verbatim.
        let html_src = "<img width=\"60%\" alt=\"Old\" src=\"a.png\" title=\"T\"/>\n";
        check(
            html_src,
            "<img width=\"60%\" alt=\"New\" src=\"a.png\" title=\"T\"/>\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "New", "T"),
        );
        check(
            html_src,
            "<img width=\"60%\" alt=\"Old\" src=\"b.png\" title=\"T\"/>\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "b.png", "Old", "T"),
        );
        check(
            html_src,
            "<img width=\"60%\" alt=\"Old\" src=\"a.png\" title=\"U\"/>\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "Old", "U"),
        );
        check(
            html_src,
            "<img width=\"60%\" alt=\"Old\" src=\"a.png\"/>\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "Old", ""),
        );

        // Values a rewrite would clean stay as written when they are given back unchanged.
        let odd = "<img src=\" a.png\" alt=\"A&#10;B\" title=\"x&#10;y\">\n";
        assert!(edit_image_attrs(&Document::open(odd), place(0, None, 0), " a.png", "A\nB", "x\ny").is_none());
        check(
            odd,
            "<img src=\" a.png\" alt=\"New\" title=\"x&#10;y\">\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), " a.png", "New", "x\ny"),
        );

        // Missing alt / title on HTML <img> inserts cleanly.
        check(
            "<img src=\"a.png\" width=\"50%\">\n",
            "<img src=\"a.png\" width=\"50%\" alt=\"Desc\">\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "Desc", ""),
        );
        check(
            "<img src=\"a.png\" width=\"50%\">\n",
            "<img src=\"a.png\" width=\"50%\" title=\"Cap\">\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "", "Cap"),
        );

        // Aligned <p align="right">, 2-image row, and reference image preserve siblings/defs.
        check(
            "<p align=\"right\"><img src=\"a.png\" alt=\"A\" width=\"40%\"></p>\n",
            "<p align=\"right\"><img src=\"a.png\" alt=\"B\" width=\"40%\" title=\"R\"></p>\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "B", "R"),
        );
        check(
            ROW,
            "<img src=\"a.png\" alt=\"A\" width=\"49%\"> <img src=\"c.png\" alt=\"B\" width=\"49%\" title=\"Two\">",
            |doc| edit_image_attrs(doc, place(0, None, 1), "c.png", "B", "Two"),
        );
        check(
            "![R][r]\n\n[r]: a.png \"Ref\"\n",
            "![R](a.png \"Inline\")\n\n[r]: a.png \"Ref\"\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), "a.png", "R", "Inline"),
        );

        // Inside columns: only that image changes.
        check(
            COLS,
            &COLS.replace("![B](b.png)", "![B2](b.png \"Col\")"),
            |doc| edit_image_attrs(doc, place(0, Some((1, 0)), 0), "b.png", "B2", "Col"),
        );

        // treeops::rewrite_links keeps title when updating image destination on move.
        let moved = crate::treeops::rewrite_links(
            "![Alt](old/a.png \"Keep\")\n\n<img src=\"old/b.png\" title=\"KeepHtml\">\n",
            "/vault/sub/note.md",
            "/vault/sub/note.md",
            &[
                ("/vault/sub/old/a.png".into(), "/vault/sub/new/a.png".into()),
                ("/vault/sub/old/b.png".into(), "/vault/sub/new/b.png".into()),
            ],
            &crate::treeops::CaseTwins::read(["/vault/sub/old/a.png", "/vault/sub/old/b.png"]),
            &[],
        );
        assert!(moved.text.contains("![Alt](new/a.png \"Keep\")"), "moved={}", moved.text);
        assert!(moved.text.contains("<img src=\"new/b.png\" title=\"KeepHtml\">"), "moved={}", moved.text);
    }

    #[test]
    fn image_addresses_ending_in_backslash_round_trip_in_markdown_and_html() {
        for addr in [r"a\", r"dir\sub\", r"a b\", r"a(1)\"] {
            // Markdown single image.
            let mut doc = Document::open("![A](a.png)\n");
            let edit = edit_image_attrs(&doc, place(0, None, 0), addr, "A", "").expect("md edit");
            edit.apply(&mut doc);
            let saved = doc.save();
            let reopened = Document::open(&saved);
            assert_eq!(reopened.blocks.len(), 1, "{addr:?}: {saved:?}");
            assert_eq!(
                document_image_raw_attrs(&reopened, &place(0, None, 0)),
                Some((addr.to_string(), "A".to_string(), String::new())),
                "{addr:?}: {saved:?}"
            );

            // HTML image and aligned HTML image.
            for (src, html_addr) in [
                ("<img src=\"a.png\" alt=\"A\" width=\"60%\">\n", addr),
                ("<p align=\"right\"><img src=\"a.png\" alt=\"A\" width=\"40%\"></p>\n", addr),
            ] {
                let mut hdoc = Document::open(src);
                let hedit = edit_image_attrs(&hdoc, place(0, None, 0), html_addr, "A", "").expect("html edit");
                hedit.apply(&mut hdoc);
                let hsaved = hdoc.save();
                let hreopened = Document::open(&hsaved);
                assert_eq!(hreopened.blocks.len(), 1, "{html_addr:?}: {hsaved:?}");
                assert_eq!(
                    document_image_raw_attrs(&hreopened, &place(0, None, 0)),
                    Some((html_addr.to_string(), "A".to_string(), String::new())),
                    "{html_addr:?}: {hsaved:?}"
                );
            }

            // Direct write_image round-trip for both Markdown and HTML forms.
            for width in [None, Some("50%".to_string())] {
                let written = crate::imglayout::write_image(&LineImage {
                    src: addr.to_string(),
                    alt: "A".to_string(),
                    title: None,
                    width,
                    align: None,
                });
                let mut blocks = read::parse_blocks(&written);
                assert_eq!(blocks.len(), 1, "{addr:?}: {written:?}");
                let line = crate::imglayout::raw_line_of(&blocks.pop().unwrap()).expect("image line");
                assert_eq!(line.images[0].src, addr, "{written:?}");
            }
        }

        // Markdown multi-image line preserves the sibling image.
        check(
            "![A](a.png) ![B](b.png)\n",
            "![A](a\\\\) ![B](b.png)\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), r"a\", "A", ""),
        );

        // Markdown image with title keeps both the escaped address and title across a subsequent alt edit.
        let mut tdoc = Document::open("![A](a.png \"Cap\")\n");
        edit_image_attrs(&tdoc, place(0, None, 0), r"a\", "A", "Cap").unwrap().apply(&mut tdoc);
        assert_eq!(tdoc.save(), "![A](a\\\\ \"Cap\")\n");
        let mut tdoc = Document::open(&tdoc.save());
        assert_eq!(
            document_image_raw_attrs(&tdoc, &place(0, None, 0)),
            Some((r"a\".to_string(), "A".to_string(), "Cap".to_string()))
        );
        edit_image_attrs(&tdoc, place(0, None, 0), r"a\", "B", "Cap").unwrap().apply(&mut tdoc);
        assert_eq!(tdoc.save(), "![B](a\\\\ \"Cap\")\n");
        assert_eq!(
            document_image_raw_attrs(&Document::open(&tdoc.save()), &place(0, None, 0)),
            Some((r"a\".to_string(), "B".to_string(), "Cap".to_string()))
        );

        // Reference image rewritten inline escapes the trailing backslash.
        check(
            "![A][r]\n\n[r]: a.png\n",
            "![A](a\\\\)\n\n[r]: a.png\n",
            |doc| edit_image_attrs(doc, place(0, None, 0), r"a\", "A", ""),
        );
    }

    #[test]
    fn remove_image_handles_single_multi_row_and_columns() {
        check("![A](a.png)\n", "\n", |doc| remove_image(doc, place(0, None, 0), Document::open));
        check("Keep\n\n![A](a.png)\n\nTail\n", "Keep\n\nTail\n", |doc| {
            remove_image(doc, place(1, None, 0), Document::open)
        });
        check(ROW, "![B](b.png)", |doc| remove_image(doc, place(0, None, 0), Document::open));
        check(COLS, "**Text**", |doc| remove_image(doc, place(0, Some((1, 0)), 0), Document::open));
    }

    #[test]
    fn editing_moving_and_collapsing_columns_keep_untouched_block_ids() {
        let rich_cols = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n![A](a.png)\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\n```rust\nfn keep() {}\n```\n\n| T |\n| - |\n| 1 |\n\n<details>\n<summary>S</summary>\n\nBody\n\n</details>\n\n</div>\n</div>\n";
        let right = |i| ImageLine { block: 0, steps: vec![Step::Column(1, i)], cell: None };
        let ids_of = |doc: &Document, base: &[ImageLine]| {
            base.iter().map(|p| doc.node(p).and_then(Block::id)).collect::<Vec<_>>()
        };

        // 1. Editing image attrs in column 0 keeps column 1's code, table, and details IDs.
        let mut doc = Document::open(rich_cols);
        let right_paths = [right(0), right(1), right(2)];
        let before = ids_of(&doc, &right_paths);
        assert!(before.iter().all(Option::is_some));
        edit_image_attrs(&doc, place(0, Some((0, 0)), 0), "a.png", "New", "Cap")
            .unwrap()
            .apply(&mut doc);
        assert_eq!(ids_of(&doc, &right_paths), before);
        assert_eq!(doc.duplicate_block_id(), None);

        // 2. Resizing the image in column 0 keeps column 1's IDs.
        let mut line = document_line(&doc, &place(0, Some((0, 0)), 0).line).unwrap();
        line.images[0].width = Some("60%".into());
        replace_document_line(&doc, place(0, Some((0, 0)), 0).line, line, Some(0))
            .unwrap()
            .apply(&mut doc);
        assert_eq!(ids_of(&doc, &right_paths), before);
        assert_eq!(doc.duplicate_block_id(), None);

        // 3. Removing/taking out the sole image in column 0 collapses columns and keeps column 1's IDs.
        take_out(&doc, place(0, Some((0, 0)), 0)).unwrap().apply(&mut doc);
        let collapsed_paths = [ImageLine::top(0), ImageLine::top(1), ImageLine::top(2)];
        assert_eq!(ids_of(&doc, &collapsed_paths), before);
        assert_eq!(doc.duplicate_block_id(), None);

        // 4. Moving an image beside a code block wraps the original block without changing its ID.
        let mut doc = Document::open("![A](a.png)\n\n```rust\nfn keep() {}\n```\n");
        let code_id = doc.node(&ImageLine::top(1)).and_then(Block::id);
        assert!(code_id.is_some());
        move_beside(&doc, place(0, None, 0), SideTarget::Block(1), false)
            .unwrap()
            .apply(&mut doc);
        assert_eq!(doc.node(&right(0)).and_then(Block::id), code_id);
        assert_eq!(doc.duplicate_block_id(), None);

        // 5. Adding an image as a new column keeps the existing column's IDs.
        let mut doc = Document::open(&format!("{rich_cols}\n![B](b.png)\n"));
        let before = ids_of(&doc, &right_paths);
        beside_before(&doc, place(1, None, 0)).unwrap().apply(&mut doc);
        assert_eq!(ids_of(&doc, &right_paths), before);
        assert_eq!(doc.duplicate_block_id(), None);
    }

    #[test]
    fn edit_image_attrs_in_column_uses_leaf_source_range_and_refuses_unmapped_leaf() {
        // Review example: a link definition before two pictures in a column.
        let before_def = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n[r]: /url\n\n![A](a.png)\n\n![B](b.png)\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\nRight\n\n</div>\n</div>\n";
        check(
            before_def,
            &before_def.replace("![B](b.png)", "![B2](b.png)"),
            |doc| edit_image_attrs(doc, place(0, Some((0, 1)), 0), "b.png", "B2", ""),
        );

        // Link definition between two pictures in a column.
        let between_def = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n![A](a.png)\n\n[r]: /url\n\n![B](b.png)\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\nRight\n\n</div>\n</div>\n";
        check(
            between_def,
            &between_def.replace("![B](b.png)", "![B2](b.png)"),
            |doc| edit_image_attrs(doc, place(0, Some((0, 1)), 0), "b.png", "B2", ""),
        );
        check(
            between_def,
            &between_def.replace("![A](a.png)", "![A2](a.png)"),
            |doc| edit_image_attrs(doc, place(0, Some((0, 0)), 0), "a.png", "A2", ""),
        );

        // Leaf with no range of its own: a non-breaking space before `$$x$$` keeps `read::split`
        // to one span while `parse_blocks` splits it into `Paragraph("\u{00a0}")`, `MathDisplay("x")`,
        // and `Paragraph("![A](a.png)")`.
        let shared_span = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n\u{00a0}$$x$$\n![A](a.png)\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\nRight\n\n</div>\n</div>\n";
        let doc = Document::open(shared_span);
        let unmapped = place(0, Some((0, 2)), 0);
        assert_eq!(
            document_image_raw_attrs(&doc, &unmapped),
            Some(("a.png".into(), "A".into(), String::new()))
        );
        assert!(edit_image_attrs(&doc, unmapped, "a.png", "A2", "").is_none());
        assert_eq!(doc.save(), shared_span);
    }
}
