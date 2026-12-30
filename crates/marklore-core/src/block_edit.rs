//! Explicit block commands used by the editing toolbar.

use std::ops::Range;

use crate::edit::{Caret, Step, TextPath};
use crate::{Block, Document, Entry, ListItem, RawKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Structure {
    Bullet,
    Ordered,
    Task,
    Quote,
}

impl Document {
    pub fn set_heading(&mut self, a: &TextPath, b: &TextPath, level: u8) -> bool {
        if level > 6 || a.cell.is_some() || b.cell.is_some() {
            return false;
        }
        let level = match self.node(a) {
            Some(Block::Heading { level: now, .. }) if *now == level => 0,
            _ => level,
        };
        let paths: Vec<_> = (a.block..=b.block)
            .flat_map(|i| self.text_paths_in(i))
            .filter(|p| a <= p && p <= b)
            .collect();
        let mut changed = false;
        for path in paths {
            if level > 0 && matches!(path.steps.last(), Some(Step::List(_, 0) | Step::Details(0))) {
                continue;
            }
            let Some(block) = self.node_mut(&path) else {
                continue;
            };
            let (current, inlines) = match block {
                Block::Paragraph(content) => (0, content),
                Block::Heading { level, content } => (*level, content),
                _ => continue,
            };
            if current != level {
                let content = std::mem::take(inlines);
                *block = if level == 0 {
                    Block::Paragraph(content)
                } else {
                    Block::Heading { level, content }
                };
                changed = true;
            }
        }
        changed
    }

    /// Whether both ends stand in text a list or quote can go round.
    fn takes_structure(&self, a: &Caret, b: &Caret) -> bool {
        [a, b].into_iter().all(|c| {
            c.path.cell.is_none()
                && matches!(
                    self.node(&c.path),
                    Some(Block::Paragraph(_) | Block::Heading { .. })
                )
        })
    }

    /// Whether `toggle_structure` takes `kind` off `a..b`.
    pub fn has_structure(&self, a: &Caret, b: &Caret, kind: Structure) -> bool {
        let (a, b) = crate::select::ordered(a, b);
        self.takes_structure(a, b)
            && enclosing(&a.path, &b.path, kind).is_some_and(|(container, start, end)| {
                self.node(&container)
                    .is_some_and(|block| holds(block, start..end + 1, kind))
            })
    }

    /// Wraps the selected siblings, or lifts the selected children of the
    /// nearest matching container. Text leaves keep their order and offsets.
    pub fn toggle_structure(
        &mut self,
        a: &Caret,
        b: &Caret,
        kind: Structure,
    ) -> Option<(Caret, Caret)> {
        let (a, b) = crate::select::ordered(a, b);
        if !self.takes_structure(a, b) {
            return None;
        }
        let lo = a.path.block;
        let hi = b.path.block + 1;
        let leaves = |doc: &Self, hi| {
            (lo..hi)
                .flat_map(|i| doc.text_paths_in(i))
                .collect::<Vec<_>>()
        };
        let before = leaves(self, hi);
        let from = before.iter().position(|p| *p == a.path)?;
        let to = before.iter().position(|p| *p == b.path)?;
        let old_len = self.blocks.len();

        if let Some((container, start, end)) = enclosing(&a.path, &b.path, kind) {
            let end = end + 1;
            let block = self.node_mut(&container)?;
            let held = holds(block, start..end, kind);
            match block {
                Block::Quote(children) => {
                    let after = children.split_off(end);
                    let middle = children.split_off(start);
                    let mut replacement = Vec::new();
                    if !children.is_empty() {
                        replacement.push(Block::Quote(std::mem::take(children)));
                    }
                    replacement.extend(middle);
                    if !after.is_empty() {
                        replacement.push(Block::Quote(after));
                    }
                    self.replace_block_with(&container, replacement);
                }
                Block::List {
                    start: number,
                    marker,
                    tight,
                    items,
                } => {
                    if kind == Structure::Task {
                        for item in &mut items[start..end] {
                            if held || item.task.is_none() {
                                item.task_gap_removed = false;
                            }
                            item.task = if held {
                                None
                            } else {
                                item.task.or(Some(false))
                            };
                        }
                    } else if !held {
                        *number = (kind == Structure::Ordered).then_some(1);
                        *marker = if number.is_some() { '.' } else { '-' };
                    } else {
                        let after = items.split_off(end);
                        let middle = items.split_off(start);
                        let mut replacement = Vec::new();
                        if !items.is_empty() {
                            replacement.push(Block::List {
                                start: *number,
                                marker: *marker,
                                tight: *tight,
                                items: std::mem::take(items),
                            });
                        }
                        replacement.extend(middle.into_iter().flat_map(|item| item.blocks));
                        if !after.is_empty() {
                            replacement.push(Block::List {
                                start: number.map(|n| n.saturating_add(end as u64)),
                                marker: *marker,
                                tight: *tight,
                                items: after,
                            });
                        }
                        self.replace_block_with(&container, replacement);
                    }
                }
                _ => return None,
            }
        } else if lo != b.path.block || a.path.steps.is_empty() {
            // A selection crossing containers wraps them as whole blocks.
            let blocks = &self.blocks[lo..hi];
            if blocks.iter().any(|e| !wrappable(&e.block, kind)) {
                return None;
            }
            let mut origins: Vec<usize> = Vec::new();
            for i in lo..hi {
                if let Some(k) = self.hidden_defs_origin(i) && !origins.contains(&k) {
                    origins.push(k);
                }
            }
            let wrapped = wrap(self.blocks.drain(lo..hi).map(|e| e.block).collect(), kind);
            let origin = (lo + 1 == hi && origins.len() == 1).then(|| origins[0]);
            self.blocks.insert(lo, Entry::new(wrapped, origin));
            if origin.is_none() {
                for orig in origins.into_iter().rev() {
                    self.rescue_hidden_defs(Some(orig), lo);
                }
            }
        } else {
            let common = a
                .path
                .steps
                .iter()
                .zip(&b.path.steps)
                .take_while(|(a, b)| a == b)
                .count();
            let depth = common
                .min(a.path.steps.len() - 1)
                .min(b.path.steps.len().checked_sub(1)?);
            let parent = TextPath {
                block: lo,
                steps: a.path.steps[..depth].to_vec(),
                cell: None,
            };
            let first = a.path.steps[depth];
            let last = b.path.steps[depth];
            let (children, range) = siblings(self.node_mut(&parent)?, first, last)?;
            if children[range.clone()]
                .iter()
                .any(|block| !wrappable(block, kind))
            {
                return None;
            }
            let at = range.start;
            let wrapped = wrap(children.drain(range).collect(), kind);
            children.insert(at, wrapped);
        }

        let new_hi = hi + self.blocks.len() - old_len;
        let after = leaves(self, new_hi);
        Some((
            Caret {
                path: after[from].clone(),
                at: a.at,
            },
            Caret {
                path: after[to].clone(),
                at: b.at,
            },
        ))
    }

    /// Places an inserted block in the current text container. Code and
    /// display math at a bare caret go next to the paragraph. Other inserts
    /// can split it at the caret.
    pub fn place_toolbar_block(
        &mut self,
        caret: &Caret,
        mut block: Block,
        split: bool,
    ) -> Option<TextPath> {
        let path = &caret.path;
        if path.cell.is_some() {
            return None;
        }
        let level = match self.node(path)? {
            Block::Paragraph(_) => None,
            Block::Heading { level, .. } => Some(*level),
            _ => return None,
        };
        let mut left = self.flat(path)?;
        self.match_container_crlf(path, &mut block);
        let original = matches!(block, Block::Raw { kind: RawKind::Table, .. }).then(|| self.clone());
        let mut carried = None;
        let placed = if level.is_none()
            && left.text.is_empty()
            && !matches!(path.steps.last(), Some(Step::List(_, 0) | Step::Details(0)))
        {
            self.replace_block_with(path, vec![block]);
            path.clone()
        } else if caret.at == 0 && !matches!(path.steps.last(), Some(Step::List(_, 0) | Step::Details(0)))
        {
            // List items and details must retain their leading paragraph.
            self.insert_blocks_at(path, true, vec![block])
        } else if split && caret.at < left.text.len() {
            let right = left.split_off(caret.at).to_inlines();
            self.set_flat(path, &left);
            let right = match level {
                Some(level) => Block::Heading {
                    level,
                    content: right,
                },
                None => Block::Paragraph(right),
            };
            self.insert_after_block(path, vec![block, right]);
            if let Some(before) = &original {
                let mut candidate = self.clone();
                if candidate.carry_paragraph_suffix(before, path, &Self::sibling_after(path, 2)) {
                    if level.is_some() && let Some(origin) = before.crlf_text_origin(path) {
                        candidate.blocks[path.block + 2].origin = Some(origin);
                    }
                    carried = Some(candidate);
                }
            }
            Self::sibling_after(path, 1)
        } else {
            self.insert_blocks_at(path, false, vec![block])
        };
        self.finish_table_placement(placed, original, carried)
    }

    /// Puts `block`, made from their text, in the place of the top-level
    /// `blocks`. Refuses, changing nothing, when that text leaves out
    /// something there (a picture, raw HTML, a quote kept as source) or would
    /// not read back as the one formula made from it.
    pub fn place_over_blocks(&mut self, blocks: Range<usize>, block: Block) -> Option<TextPath> {
        let left_out = self.leaf_paths().iter().any(|p| {
            blocks.contains(&p.block)
                && matches!(self.node(p), Some(Block::Raw { kind: RawKind::Html | RawKind::Quote, .. }))
        }) || blocks
            .clone()
            .any(|i| self.copy_node_rendered(Some(&TextPath::top(i)), &|_| None).html.contains("<img "));
        let broken = matches!(&block, Block::MathDisplay { tex } if !tex.is_empty())
            && !crate::write::reads_as(&crate::write::write_block(&block), &block);
        if left_out || broken {
            return None;
        }
        let first = blocks.start;
        let lost = blocks.clone().filter_map(|i| Some((self.blocks[i].origin?, first + 1))).collect();
        self.blocks.splice(blocks, [Entry::new(block, None)]);
        self.restore_used_defs(lost, first);
        Some(TextPath::top(first))
    }

    /// Places `block` right after the block at `path` (a table's own block
    /// for a path in one of its cells), in that block's own container,
    /// replacing nothing. Refuses missing paths and insertions that cannot
    /// round-trip or that would change a fenced code body.
    pub fn place_block_after(&mut self, path: &TextPath, mut block: Block) -> Option<TextPath> {
        let path = TextPath { cell: None, ..path.clone() };
        if matches!(self.node(&path)?, Block::Raw { source, kind: RawKind::Code, .. }
            if crate::codeblock::fence_markup(source).is_some())
        {
            return self.place_after_fence(&path, block);
        }
        self.match_container_crlf(&path, &mut block);
        let original = matches!(block, Block::Raw { kind: RawKind::Table, .. }).then(|| self.clone());
        let placed = self.insert_blocks_at(&path, false, vec![block]);
        self.finish_table_placement(placed, original, None)
    }

    /// A table inside a container reads back with the note's line ends: gives
    /// a new one going in beside `path` the same.
    fn match_container_crlf(&self, path: &TextPath, block: &mut Block) {
        if path.steps.is_empty() {
            return;
        }
        let next = match &*block {
            Block::Raw { source, kind: RawKind::Table, .. } => self.blocks[path.block]
                .origin
                .and_then(|origin| self.slots().get(origin))
                .map(|slot| crate::match_crlf(slot.text.as_deref().unwrap_or_default(), source)),
            _ => None,
        };
        if let Some(next) = next {
            block.replace_raw_source(None, &next);
        }
    }

    fn finish_table_placement(
        &mut self, placed: TextPath, original: Option<Self>, carried: Option<Self>,
    ) -> Option<TextPath> {
        let Some(original) = original else { return Some(placed) };
        if self.finish_table_edit(&original, carried) {
            return Some(placed);
        }
        self.blocks = original.blocks;
        None
    }

    /// Give a detached paragraph its old slot so the writer can take the
    /// tail directly from source. Check that the available slot can supply
    /// the suffix of the *current* paragraph, including any earlier edits.
    pub(crate) fn carry_paragraph_suffix(&mut self, before: &Self, from: &TextPath, to: &TextPath) -> bool {
        let Some(old @ Block::Paragraph(_)) = before.node(from) else { return true };
        let Some(tail) = self.node(to) else { return false };
        let (source, ranges) = before.save_with_ranges();
        let source = &source[ranges[from.block].clone()];
        let write_tail = |source: &str, old: &Block| crate::read::with_ref_defs_arc(before.ref_defs_arc(), || {
            crate::merge::paragraph_suffix(source, old, tail)
        });
        if !from.steps.is_empty() {
            // An existing paragraph can move intact within its container.
            // A detached child has no independent slot to carry its bytes.
            return old == tail || (source == crate::write::write_block(&before.blocks[from.block].block)
                && write_tail(&crate::write::write_block(old), old)
                    .is_some_and(|slice| slice == crate::write::write_block(tail)));
        }
        let Some(slice) = write_tail(source, old) else { return false };
        if let Some(slot) = self.matching_slot(to.block) {
            // The writer reuses the next exact model match before consulting
            // the origin. A duplicate paragraph can have different source.
            return slot.text.as_deref() == Some(slice.as_str());
        }
        if let Some(origin) = before.blocks[from.block].origin
            && let Some(slot) = before.slots().get(origin)
            && let Some(text) = slot.text.as_deref()
            && crate::read::with_ref_defs_arc(before.ref_defs_arc(), || {
                crate::merge::merge(text, &slot.node, tail)
            }) == slice
        {
            self.blocks[to.block].origin = Some(origin);
            return true;
        }
        slice == crate::write::write_block(tail)
    }

    /// Let a detached text fragment use its original CRLF source as a writer template.
    pub(crate) fn crlf_text_origin(&self, path: &TextPath) -> Option<usize> {
        if !path.steps.is_empty() {
            return None;
        }
        let origin = self.blocks.get(path.block)?.origin?;
        self.slots().get(origin)?.text.as_ref()?.contains("\r\n").then_some(origin)
    }

    /// Prefer the carried source. `self` holds the ordinary edit before
    /// any source-carrying adjustments and uses the same reopen check.
    pub(crate) fn finish_table_edit(&mut self, before: &Self, carried: Option<Self>) -> bool {
        if let Some(carried) = carried && carried.table_insert_round_trips(before) {
            *self = carried;
            return true;
        }
        self.table_insert_round_trips(before)
    }

    /// The edited blocks must reopen as intended. The surrounding blocks
    /// must keep their bytes and read as they did before the insertion.
    pub fn table_insert_round_trips(&self, before: &Self) -> bool {
        let (source, ranges) = self.save_with_ranges();
        let reopened = Self::open(&source);
        self.table_edit_matches(before, (&source, &ranges, &reopened))
    }

    fn table_edit_matches(&self, before: &Self, saved: (&str, &[Range<usize>], &Self)) -> bool {
        let (new_source, new_ranges, new) = saved;
        let same_cell_trees = before.cell_trees == self.cell_trees;
        let same_entry = |(a, b): (&Entry, &Entry)| {
            a.origin == b.origin && a.block == b.block && (same_cell_trees
                || crate::merge::same_table_edit_with(&a.block, &b.block, &|a, b| {
                    before.cell_trees.get(a) == self.cell_trees.get(b)
                }))
        };
        let prefix = before.blocks.iter().zip(&self.blocks)
            .take_while(|pair| same_entry(*pair))
            .count();
        let suffix = before.blocks[prefix..].iter().rev()
            .zip(self.blocks[prefix..].iter().rev())
            .take_while(|pair| same_entry(*pair))
            .count();
        let (old_source, old_ranges) = before.save_with_ranges();
        let Some((old_span, new_span)) = table_edit_spans(
            (&old_source, &old_ranges), (new_source, new_ranges), prefix, suffix,
        ) else { return false };

        // An unrelated, already edited block may have no exact saved form.
        // Compare the surrounding source's meaning before and after this edit.
        let old = Self::open(&old_source);
        let old_edit = reopened_edit_range(&old, &old_span);
        let new_edit = reopened_edit_range(new, &new_span);
        if !same_reopened_slots((&old, 0..old_edit.start, 0), (new, 0..new_edit.start, 0))
            || !same_reopened_slots(
                (&old, old_edit.end..old.slots().len(), old_span.end),
                (new, new_edit.end..new.slots().len(), new_span.end),
            )
        {
            return false;
        }

        let edited = prefix..self.blocks.len() - suffix;
        for i in edited.clone() {
            if let Some(origin) = self.blocks[i].origin
                && let Some(slot) = self.slots().get(origin)
                && let Some(slot_src) = slot.text.as_deref()
                && crate::read::with_ref_defs_arc(self.ref_defs_arc(), || {
                    crate::merge::is_lossy_table_rewrite(
                        slot_src,
                        &slot.node,
                        &self.blocks[i].block,
                    )
                })
            {
                return false;
            }
        }
        let mut expected = self.blocks[edited.clone()].iter().zip(&new_ranges[edited]).filter(|(entry, range)| {
            !matches!(&entry.block, Block::Paragraph(inlines) if inlines.is_empty() && range.is_empty())
        });
        let parsed = &new.slots()[new_edit];
        parsed.iter().all(|slot| {
            slot.span.start >= new_span.start && slot.span.end <= new_span.end
                && expected.next().is_some_and(|(entry, _)| {
                    self.same_reopened_block(&entry.block, new, &slot.node)
                })
        }) && expected.next().is_none()
    }

    fn same_reopened_block(&self, expected: &Block, reopened: &Self, parsed: &Block) -> bool {
        crate::merge::same_table_edit_with(expected, parsed, &|a, b| {
            let a_grid = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || crate::cell::grid(a));
            let b_grid = crate::read::with_ref_defs_arc(reopened.ref_defs_arc(), || crate::cell::grid(b));
            let live_cells = self.cell_trees.get(a);
            let (Some(a_grid), Some(b_grid)) = (a_grid, b_grid) else {
                return a == b && live_cells.is_none();
            };
            // The source represents column alignment and header rows. The
            // live inline tree can differ from what that same source parses as.
            a_grid.editable == b_grid.editable
                && a_grid.table.padded == b_grid.table.padded
                && live_cells.unwrap_or(&a_grid.cells) == &b_grid.cells
                && a_grid.table.rows.iter().flatten().map(|cell| (cell.align, cell.header))
                    .eq(b_grid.table.rows.iter().flatten().map(|cell| (cell.align, cell.header)))
        })
    }

    fn place_after_fence(&mut self, path: &TextPath, mut block: Block) -> Option<TextPath> {
        use crate::codeblock::fence_source;

        let Block::Raw { source, .. } = self.node(path)? else {
            return None;
        };
        let top_level = path.steps.is_empty();
        let table = matches!(block, Block::Raw { kind: RawKind::Table, .. });
        let before_edit = table.then(|| self.clone());
        let quote_depth = path.steps.iter().filter(|step| matches!(step, Step::Quote(_))).count();
        let fence_range = |markdown: &str, slot: &Range<usize>| {
            if !top_level
                && let Some(range) = crate::merge::sibling_fence_range(&markdown[slot.clone()], &path.steps)
            {
                return slot.start + range.start..slot.start + range.end;
            }
            slot.clone()
        };
        let (before, ranges) = self.save_with_ranges();
        let original_range = &ranges[path.block];
        let fence = fence_source(&before, &fence_range(&before, original_range), source, quote_depth)?;
        if !top_level && fence.closer.is_none() {
            return None;
        }

        let original = self.blocks[path.block].clone();
        let eol = if fence.opener_eol.is_empty() { "\n" } else { fence.opener_eol };
        let mut before_closer = fence.before_closer.to_owned();
        if fence.closer.is_none() && !before_closer.ends_with('\n') {
            before_closer.push_str(eol);
        }
        if top_level {
            let mut code = before_closer.clone();
            code.push_str(fence.closer.map_or(fence.markup, |(line, _)| line));
            self.blocks[path.block].block.replace_raw_source(None, &code);
        } else {
            // The closer's final line break can be outside the block's save range.
            let next = match &block {
                Block::Raw { source, kind: RawKind::Table, .. } => {
                    match fence.closer.map(|(_, ending)| ending).filter(|ending| !ending.is_empty()) {
                        Some("\r\n") => Some(crate::match_crlf("\r\n", source)),
                        Some("\n") if source.contains("\r\n") => Some(source.replace("\r\n", "\n")),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(next) = next {
                block.replace_raw_source(None, &next);
            }
        }
        let placed = self.insert_blocks_at(path, false, vec![block]);
        let (saved, new_ranges) = self.save_with_ranges();
        let new_range = &new_ranges[path.block];
        let reopened = Self::open(&saved);
        // Earlier edits can change the index of this block on reopen.
        let back = reopened.slots().partition_point(|slot| slot.span.start < new_range.start);
        let back_path = TextPath { block: back, ..path.clone() };
        let back_placed = TextPath { block: back + usize::from(top_level), ..placed.clone() };
        let anchored = reopened.slots().get(back).is_some_and(|slot| slot.span.start < new_range.end);
        // The raw code node excludes the line ending after the closer and
        // cannot tell whether closing an open fence lost any EOF blank lines.
        let preserved = anchored && match reopened.node(&back_path) {
            Some(Block::Raw { source, kind: RawKind::Code, .. }) => {
                fence_source(&saved, &fence_range(&saved, new_range), source, quote_depth).is_some_and(|back| {
                    before[original_range.start..fence.start] == saved[new_range.start..back.start]
                        && back.before_closer == before_closer.as_str()
                        && back.text == fence.text
                        && back.closer.is_some_and(|(line, ending)| match fence.closer {
                            Some((old_line, old_ending)) => {
                                line == old_line && (old_ending.is_empty() || ending == old_ending)
                            }
                            None => ending == eol,
                        })
                })
            }
            _ => false,
        };
        let matches = match &before_edit {
            Some(before) => self.table_edit_matches(before, (&saved, &new_ranges, &reopened)),
            None => self.node(&placed) == reopened.node(&back_placed),
        };
        if preserved && matches {
            return Some(placed);
        }
        if top_level {
            self.blocks.remove(placed.block);
        }
        self.blocks[path.block] = original;
        None
    }
}

fn table_edit_spans(
    old: (&str, &[Range<usize>]), new: (&str, &[Range<usize>]), prefix: usize, suffix: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    // Separators immediately around the edit can change with the blocks.
    let span = |source: &str, ranges: &[Range<usize>]| {
        let start = ranges[..prefix].last().map_or(0, |r| r.end);
        let end = ranges.get(ranges.len() - suffix).map_or(source.len(), |r| r.start);
        start..end
    };
    let old_span = span(old.0, old.1);
    let new_span = span(new.0, new.1);
    (old.0[..old_span.start] == new.0[..new_span.start] && old.0[old_span.end..] == new.0[new_span.end..])
        .then_some((old_span, new_span))
}

fn reopened_edit_range(doc: &Document, span: &Range<usize>) -> Range<usize> {
    let slots = doc.slots();
    let start = slots.partition_point(|slot| slot.span.start < span.start && slot.span.end <= span.start);
    // The placeholder returned on opening a blank note has no source bytes.
    let end = slots.partition_point(|slot| slot.span.start < span.end || slot.span.is_empty());
    start..end
}

fn same_reopened_slots(
    (old, old_range, old_base): (&Document, Range<usize>, usize),
    (new, new_range, new_base): (&Document, Range<usize>, usize),
) -> bool {
    let old_slots = &old.slots()[old_range];
    let new_slots = &new.slots()[new_range];
    old_slots.len() == new_slots.len() && old_slots.iter().zip(new_slots).all(|(a, b)| {
        a.span.start - old_base == b.span.start - new_base
            && a.span.len() == b.span.len() && old.same_reopened_block(&a.node, new, &b.node)
    })
}

fn enclosing(a: &TextPath, b: &TextPath, kind: Structure) -> Option<(TextPath, usize, usize)> {
    if a.block != b.block {
        return None;
    }
    let mut parent = TextPath::top(a.block);
    let mut nearest = None;
    for (first, last) in a.steps.iter().copied().zip(b.steps.iter().copied()) {
        let indices = match (kind, first, last) {
            (Structure::Quote, Step::Quote(i), Step::Quote(j)) => Some((i, j)),
            (
                Structure::Bullet | Structure::Ordered | Structure::Task,
                Step::List(i, _),
                Step::List(j, _),
            ) => Some((i, j)),
            _ => None,
        };
        if let Some((i, j)) = indices {
            nearest = Some((parent.clone(), i, j));
        }
        if first != last {
            break;
        }
        parent.steps.push(first);
    }
    nearest
}

/// Whether the `picked` children of `block`, as `enclosing` finds them, are in a
/// `kind` already: a bullet list is not yet a numbered one, nor its items tasks.
fn holds(block: &Block, picked: Range<usize>, kind: Structure) -> bool {
    match (block, kind) {
        (Block::Quote(_), Structure::Quote) => true,
        (Block::List { items, .. }, Structure::Task) => {
            items[picked].iter().all(|item| item.task.is_some())
        }
        (Block::List { start, .. }, Structure::Bullet | Structure::Ordered) => {
            start.is_some() == (kind == Structure::Ordered)
        }
        _ => false,
    }
}

fn siblings(block: &mut Block, first: Step, last: Step) -> Option<(&mut Vec<Block>, Range<usize>)> {
    match (block, first, last) {
        (Block::Quote(children), Step::Quote(i), Step::Quote(j)) => Some((children, i..j + 1)),
        (Block::Details { children, .. }, Step::Details(i), Step::Details(j)) if i > 0 => {
            Some((children, i..j + 1))
        }
        (Block::List { items, .. }, Step::List(i, c), Step::List(j, d)) if i == j && c > 0 => {
            Some((&mut items[i].blocks, c..d + 1))
        }
        (Block::Columns(cols), Step::Column(c, i), Step::Column(d, j)) if c == d => {
            Some((&mut cols[c].blocks, i..j + 1))
        }
        _ => None,
    }
}

fn wrappable(block: &Block, kind: Structure) -> bool {
    if kind == Structure::Quote {
        !matches!(
            block,
            Block::Raw {
                kind: crate::RawKind::FrontMatter,
                ..
            }
        )
    } else {
        matches!(block, Block::Paragraph(_))
    }
}

fn wrap(blocks: Vec<Block>, kind: Structure) -> Block {
    if kind == Structure::Quote {
        return Block::Quote(blocks);
    }
    let ordered = kind == Structure::Ordered;
    let task = (kind == Structure::Task).then_some(false);
    Block::List {
        start: ordered.then_some(1),
        marker: if ordered { '.' } else { '-' },
        tight: true,
        items: blocks
            .into_iter()
            .map(|block| ListItem::new(task, vec![block]))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_keep_inline_marks_and_untouched_blocks() {
        let mut doc = Document::open("pre  \n\n**keep**\n\npost  \n");
        let path = TextPath::top(1);
        assert!(doc.set_heading(&path, &path, 3));
        assert_eq!(doc.save(), "pre  \n\n### **keep**\n\npost  \n");
        assert!(doc.set_heading(&path, &path, 3));
        assert_eq!(doc.save(), "pre  \n\n**keep**\n\npost  \n");
    }

    #[test]
    fn a_structure_is_on_exactly_when_toggling_takes_it_off() {
        const KINDS: [Structure; 4] = [
            Structure::Bullet,
            Structure::Ordered,
            Structure::Task,
            Structure::Quote,
        ];
        // Bullet, numbered, task, quote at the text `here`.
        let on = |md: &str| {
            KINDS.map(|kind| {
                let mut doc = Document::open(md);
                let at_here = |doc: &Document| {
                    let path = doc
                        .text_paths()
                        .into_iter()
                        .find(|p| doc.flat(p).is_some_and(|f| f.text == "here"))
                        .unwrap();
                    Caret { path, at: 0 }
                };
                let c = at_here(&doc);
                let on = doc.has_structure(&c, &c, kind);
                // The first paragraph of a list item takes no quote of its own.
                let toggled = doc.toggle_structure(&c, &c, kind).is_some();
                assert!(toggled || !on, "{md:?} is on but not taken off");
                let c = at_here(&doc);
                assert_eq!(doc.has_structure(&c, &c, kind), on != toggled, "{md:?} after the toggle");
                on
            })
        };
        assert_eq!(on("here\n"), [false; 4]);
        assert_eq!(on("- here\n"), [true, false, false, false]);
        assert_eq!(on("1. here\n"), [false, true, false, false]);
        assert_eq!(on("- [x] here\n"), [true, false, true, false]);
        assert_eq!(on("> here\n"), [false, false, false, true]);
    }

    #[test]
    fn structure_toggles_retarget_carets_and_leave_other_items() {
        let mut doc = Document::open("first\n\nsecond\n\nlast\n");
        let a = Caret {
            path: TextPath::top(0),
            at: 1,
        };
        let b = Caret {
            path: TextPath::top(1),
            at: 3,
        };
        let (a, b) = doc.toggle_structure(&a, &b, Structure::Bullet).unwrap();
        assert_eq!(a.path.steps, [Step::List(0, 0)]);
        assert_eq!(b.path.steps, [Step::List(1, 0)]);
        assert_eq!(doc.save(), "- first\n- second\n\nlast\n");
        let (a, b) = doc.toggle_structure(&a, &b, Structure::Ordered).unwrap();
        assert_eq!(doc.save(), "1. first\n2. second\n\nlast\n");
        let (a, b) = doc.toggle_structure(&a, &b, Structure::Task).unwrap();
        assert_eq!(doc.save(), "1. [ ] first\n2. [ ] second\n\nlast\n");
        let (a, b) = doc.toggle_structure(&a, &b, Structure::Task).unwrap();
        let (b, _) = doc.toggle_structure(&b, &b, Structure::Ordered).unwrap();
        assert_eq!(b.at, 3);
        assert_eq!(doc.save(), "1. first\n\nsecond\n\nlast\n");
        let (b, _) = doc.toggle_structure(&b, &b, Structure::Quote).unwrap();
        assert_eq!(doc.save(), "1. first\n\n> second\n\nlast\n");
        assert!(doc.toggle_structure(&b, &b, Structure::Quote).is_some());
        assert_eq!(doc.flat(&a.path).unwrap().text, "first");
        assert_eq!(doc.save(), "1. first\n\nsecond\n\nlast\n");
    }

    #[test]
    fn insertion_can_split_prose_and_preserves_the_other_blocks() {
        let mut doc = Document::open("## one two\n\nlast  \n");
        let path = TextPath::top(0);
        let caret = Caret { path, at: 4 };
        let rule = Block::raw("---", RawKind::Rule);
        let inserted = doc.place_toolbar_block(&caret, rule, true).unwrap();
        assert_eq!(inserted, TextPath::top(1));
        assert_eq!(doc.save(), "## one \n\n---\n\n## two\n\nlast  \n");
    }

    #[test]
    fn a_block_over_several_blocks_stands_alone_in_their_place() {
        let formula = |tex: &str| Block::MathDisplay { tex: tex.into() };
        let mut doc = Document::open("keep  \n\n# A\n\n- b\n\nkeep *too*\n");
        assert_eq!(doc.place_over_blocks(1..3, formula("A\nb")), Some(TextPath::top(1)));
        assert_eq!(doc.save(), "keep  \n\n$$\nA\nb\n$$\n\nkeep *too*\n");
        // What the text leaves out may not go: a picture anywhere, raw HTML.
        for source in ["a ![p](a.png)\n", "- a\n- ![p](a.png)\n", "| ![p](a.png) |\n| --- |\n", "<div>a</div>\n"] {
            let mut doc = Document::open(source);
            assert_eq!(doc.place_over_blocks(0..1, formula("a")), None, "{source}");
            assert_eq!(doc.save(), source);
        }
        // Nor may a formula go in that a blank line would end.
        let mut doc = Document::open("a\n\nb\n");
        assert_eq!(doc.place_over_blocks(0..2, formula("a\n\nb")), None);
        assert_eq!(doc.save(), "a\n\nb\n");
    }

    #[test]
    fn toolbar_table_insertion_splits_a_setext_heading() {
        let mut doc = Document::open("AlphaBeta\n=========");
        let caret = Caret { path: TextPath::top(0), at: "Alpha".len() };

        assert_eq!(doc.place_toolbar_block(&caret, new_table(), true), Some(TextPath::top(1)));
        assert_eq!(doc.save(), format!("Alpha\n=========\n\n{}\n\n# Beta", crate::table::NEW_TABLE));
    }

    #[test]
    fn table_paste_and_toolbar_keep_the_split_paragraph_link_destination() {
        let source = "left/right[](agenda.md) tail";
        let table = crate::table::NEW_TABLE;
        let caret = Caret { path: TextPath::top(0), at: "left/".len() };
        let suffix = TextPath::top(2);
        let expected = format!("left/\n\n{table}\n\nright[](agenda.md) tail");
        let mut pasted = Document::open(source);
        assert!(pasted.clone().table_paste_round_trips(&pasted, &caret, table));
        assert_eq!(pasted.paste(&caret, table), Caret { path: suffix.clone(), at: 0 });
        assert_eq!(pasted.save(), expected);

        let mut toolbar = Document::open(source);
        assert_eq!(toolbar.place_toolbar_block(&caret, new_table(), true), Some(TextPath::top(1)));
        assert_eq!(toolbar.save(), expected);
        let reopened = Document::open(&expected);
        assert_eq!(reopened.node(&suffix), toolbar.node(&suffix));
    }

    #[test]
    fn toolbar_table_goes_into_an_edited_list_with_either_line_ends() {
        for eol in ["\n", "\r\n"] {
            for split in [false, true] {
                let mut doc = Document::open(&"- A\n\n  B\n\n- see [](/u) here\n\n- C\n".replace('\n', eol));
                let path = TextPath { steps: vec![Step::List(0, 0)], ..TextPath::top(0) };
                let caret = doc.insert_text(&Caret { path, at: 1 }, "!");
                let table = Block::raw("| H |\n| --- |", RawKind::Table);
                let placed = doc.place_toolbar_block(&caret, table, split);
                assert_eq!(placed, Some(TextPath { steps: vec![Step::List(0, 1)], ..TextPath::top(0) }));
                let want = "- A!\n\n  | H |\n  | --- |\n\n  B\n\n- see [](/u) here\n\n- C\n";
                assert_eq!(doc.save(), want.replace('\n', eol));
            }
        }
    }

    #[test]
    fn table_paste_and_toolbar_split_underscore_emphasis() {
        let source = "left/_AlphaBeta_";
        let caret = Caret { path: TextPath::top(0), at: "left/Alpha".len() };
        let suffix = TextPath::top(2);
        let table = crate::table::NEW_TABLE;

        let mut pasted = Document::open(source);
        assert!(pasted.clone().table_paste_round_trips(&pasted, &caret, table));
        assert_eq!(pasted.paste(&caret, table), Caret { path: suffix.clone(), at: 0 });

        let mut toolbar = Document::open(source);
        assert_eq!(toolbar.place_toolbar_block(&caret, new_table(), true), Some(TextPath::top(1)));

        for doc in [pasted, toolbar] {
            let saved = doc.save();
            assert!(saved.ends_with("\n\n*Beta*"), "{saved:?}");
            let reopened = Document::open(&saved);
            assert!(reopened.table_at(&TextPath::top(1)).is_some());
            let left = reopened.flat(&caret.path).unwrap();
            assert_eq!(left.text, "left/Alpha");
            assert!(left.marks_at("left/A".len()).em);
            let right = reopened.flat(&suffix).unwrap();
            assert_eq!(right.text, "Beta");
            assert!(right.marks_at(1).em);
        }
    }

    fn assert_table_paste_and_toolbar_reopen_split(source: &str, at: usize, written_suffix: &str) {
        let original = Document::open(source);
        let caret = Caret { path: TextPath::top(0), at };
        let table = TextPath::top(1);
        let suffix = TextPath::top(2);
        let end = Caret { path: suffix.clone(), at: 0 };
        let mut left = original.flat(&caret.path).unwrap();
        let right = left.split_off(at);

        let (trial, trial_end) = original.clone()
            .prepare_table_paste(&original, &caret, crate::table::NEW_TABLE).unwrap();
        assert_eq!(trial_end, end);
        let mut pasted = original.clone();
        assert_eq!(pasted.paste(&caret, crate::table::NEW_TABLE), end);
        assert_eq!(pasted.save(), trial.save());
        let mut toolbar = original.clone();
        assert_eq!(toolbar.place_toolbar_block(&caret, new_table(), true), Some(table.clone()));

        for doc in [pasted, toolbar] {
            let (saved, ranges) = doc.save_with_ranges();
            assert_eq!(&saved[ranges[suffix.block].clone()], written_suffix);
            let reopened = Document::open(&saved);
            assert_eq!(reopened.blocks.len(), original.blocks.len() + 2);
            assert_eq!(reopened.table_at(&table).unwrap(), doc.table_at(&table).unwrap());
            assert_eq!(reopened.flat(&caret.path).as_ref(), Some(&left));
            assert_eq!(reopened.flat(&suffix).as_ref(), Some(&right));
            for i in 1..original.blocks.len() {
                assert_eq!(reopened.node(&TextPath::top(i + 2)), original.node(&TextPath::top(i)));
            }
        }
    }

    #[test]
    fn table_paste_and_toolbar_accept_a_suffix_matching_a_later_paragraph() {
        assert_table_paste_and_toolbar_reopen_split("left/*world*\n\n_world_\n", "left/".len(), "_world_");
    }

    #[test]
    fn table_paste_and_toolbar_keep_later_duplicate_paragraphs_source_slots() {
        let source = "Draft/Next _step_.\n\nNext _step_.\n\nNext *step*.\n";
        let at = "Draft/".len();
        assert_table_paste_and_toolbar_reopen_split(source, at, "Next _step_.");

        let caret = Caret { path: TextPath::top(0), at };
        let mut pasted = Document::open(source);
        assert_eq!(pasted.paste(&caret, crate::table::NEW_TABLE), Caret { path: TextPath::top(2), at: 0 });
        let mut toolbar = Document::open(source);
        assert_eq!(toolbar.place_toolbar_block(&caret, new_table(), true), Some(TextPath::top(1)));
        for doc in [pasted, toolbar] {
            let (saved, ranges) = doc.save_with_ranges();
            assert_eq!(&saved[ranges[3].clone()], "Next _step_.");
            assert_eq!(&saved[ranges[4].clone()], "Next *step*.");
            assert_eq!(saved, format!("Draft/\n\n{}\n\nNext _step_.\n\nNext _step_.\n\nNext *step*.\n", crate::table::NEW_TABLE));
        }
    }

    #[test]
    fn table_paste_and_toolbar_split_emphasis_inside_strong() {
        assert_table_paste_and_toolbar_reopen_split("left/**_AlphaBeta_**", "left/Alpha".len(), "***Beta***");
    }

    #[test]
    fn table_paste_and_toolbar_split_strong_inside_emphasis() {
        assert_table_paste_and_toolbar_reopen_split("left/_**AlphaBeta**_", "left/Alpha".len(), "***Beta***");
    }

    #[test]
    fn block_after_a_path_goes_after_it_in_its_own_container() {
        let table = || Block::raw(crate::table::NEW_TABLE, RawKind::Table);
        let t = crate::table::NEW_TABLE;
        // After the whole paragraph, wherever the caret was in it.
        let mut doc = Document::open("first\n\nlast\n");
        assert_eq!(doc.place_block_after(&TextPath::top(0), table()), Some(TextPath::top(1)));
        assert_eq!(doc.save(), format!("first\n\n{t}\n\nlast\n"));
        // In a quote and in a list item: inside, after that block, before
        // the next one.
        for src in ["> one\n>\n> two\n", "- one\n\n  two\n", "<details>\n<summary>Sum</summary>\n\none\n\ntwo\n\n</details>\n"] {
            let mut doc = Document::open(src);
            let one = doc.text_paths().into_iter().find(|p| doc.flat(p).unwrap().text == "one").unwrap();
            let placed = doc.place_block_after(&one, table()).unwrap();
            assert_eq!(placed, Document::sibling_after(&one, 1), "{src:?}");
            assert!(doc.table_cells(&placed).is_some(), "{src:?}");
            assert_eq!(doc.flat(&one).unwrap().text, "one", "{src:?}");
            let two = Document::sibling_after(&one, 2);
            assert_eq!(doc.flat(&two).unwrap().text, "two", "{src:?}");
        }
        // A path in a table's cell: after the table. A path gone: nothing.
        let mut doc = Document::open(&format!("{t}\n\nlast\n"));
        let cell = TextPath { cell: Some((1, 0)), ..TextPath::top(0) };
        assert_eq!(doc.place_block_after(&cell, table()), Some(TextPath::top(1)));
        assert!(doc.place_block_after(&TextPath::top(9), table()).is_none());
    }

    #[test]
    fn table_placement_uses_written_positions_after_an_empty_paragraph() {
        for (source, steps) in [
            ("- Item\n", vec![Step::List(0, 0)]),
            ("```text\nsample\n```\n", vec![]),
            ("> ```text\n> sample\n> ```\n", vec![Step::Quote(0)]),
        ] {
            let mut doc = Document::open(&format!("Before.\n\n{source}"));
            doc.insert_paragraph_beside_block(&TextPath::top(0), true);
            let target = TextPath { steps, ..TextPath::top(2) };
            let placed = doc.place_block_after(&target, new_table()).unwrap_or_else(|| panic!("{source:?}"));
            assert_eq!(placed, Document::sibling_after(&target, 1));
            let saved = doc.save();
            let reopened = Document::open(&saved);
            let back = TextPath { block: placed.block - 1, ..placed.clone() };
            assert!(reopened.table_at(&back).is_some(), "{saved:?}");
            assert_eq!(reopened.table_at(&back), doc.table_at(&placed));
        }
    }

    #[test]
    fn a_table_after_a_fence_keeps_neighbouring_paragraph_source_slots() {
        let table = crate::table::NEW_TABLE;
        let source = format!("```text\nsample\n```\n\nSame _word_.\n\n{table}\n\nSame *word*.\n");
        let mut doc = Document::open(&source);
        doc.insert_paragraph_beside_block(&TextPath::top(0), false);
        let fence = TextPath::top(1);
        let saved = doc.save();
        assert!(saved.ends_with(&format!("Same _word_.\n\n{table}\n\nSame *word*.\n")));
        let placed = doc.place_block_after(&fence, new_table()).unwrap();
        assert_eq!(placed, TextPath::top(2));
        let expected = format!("\n\n```text\nsample\n```\n\n{table}\n\nSame _word_.\n\n{table}\n\nSame *word*.\n");
        assert_eq!(doc.save(), expected);
        assert_eq!(doc.blocks.len(), 6);
        assert!(doc.is_code(&fence));
        assert!(doc.table_at(&placed).is_some());
        assert!(doc.table_at(&TextPath::top(4)).is_some());
    }

    #[test]
    fn a_block_after_an_unclosed_fence_stays_out_of_the_code() {
        for (src, code) in [
            ("```text\nsample\n", TextPath::top(0)),
            ("~~~~\nsample\n", TextPath::top(0)),
            ("```text\nsample\n```\n", TextPath::top(0)),
        ] {
            let mut doc = Document::open(src);
            let Some(Block::Raw { source: was, kind: RawKind::Code, .. }) = doc.node(&code).cloned() else { panic!("{src:?}: no code") };
            let placed = doc.place_block_after(&code, new_table()).unwrap();
            assert_eq!(placed, Document::sibling_after(&code, 1), "{src:?}");
            // The saved note reads back as the same code, then the table,
            // with one closing fence.
            let saved = doc.save();
            let back = Document::open(&saved);
            let Some(Block::Raw { source: now, kind: RawKind::Code, .. }) = back.node(&code) else { panic!("{src:?} -> {saved:?}: no code") };
            assert!(now.strip_prefix(&was).is_some_and(|rest| rest.trim().chars().all(|c| c == '`' || c == '~')), "{src:?} -> {saved:?}");
            assert!(back.table_cells(&placed).is_some(), "{src:?} -> {saved:?}");
            let fences = saved.lines().filter(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")).count();
            assert_eq!(fences, 2, "{src:?} -> {saved:?}");
        }
    }

    #[test]
    fn a_closed_fence_is_detected_in_its_source() {
        for (prefix, closed) in [
            ("- Item\n\n  ", "```text\n  sample\n  ```"),
            ("- Item\n\n  ", "```text\n    sample\n    ```"),
            ("", "~~~\n```\n~~~"),
        ] {
            let markdown = format!("{prefix}{closed}");
            let fence = crate::codeblock::fence_source(&markdown, &(0..markdown.len()), closed, 0).unwrap();
            assert!(fence.closer.is_some(), "{closed:?}");
        }
    }

    fn assert_refuses_table_after_fence(doc: &mut Document, src: &str, code: &TextPath) {
        let bodies: Vec<_> = doc
            .leaf_paths()
            .into_iter()
            .filter_map(|path| {
                let text = doc.code_at(&path)?.text;
                Some((path, text))
            })
            .collect();
        assert!(bodies.iter().any(|(path, _)| path == code), "{src:?}");
        let original = doc.blocks[code.block].block.clone();

        // The editor returns on this preflight result before checkpointing undo.
        assert_eq!(doc.place_block_after(code, new_table()), None, "{src:?}");
        assert_eq!(doc.blocks[code.block].block, original, "{src:?}");
        for (path, text) in bodies {
            assert_eq!(doc.code_at(&path).unwrap().text, text, "{src:?} at {path:?}");
        }
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn an_unclosed_list_fence_refuses_insertion_and_keeps_its_live_body() {
        let src = "- Item\n\n  ```text\n  sample\n";
        let code = TextPath { steps: vec![Step::List(0, 1)], ..TextPath::top(0) };
        let mut doc = Document::open(src);
        assert_eq!(doc.code_at(&code).unwrap().text, "sample");
        assert_refuses_table_after_fence(&mut doc, src, &code);
    }

    #[test]
    fn refusing_after_an_unclosed_list_fence_keeps_a_later_code_body() {
        let src = "- Item\n\n  ```text\n  sample\n- Other\n\n  ~~~text\n  next\n  ~~~\n";
        let code = TextPath { steps: vec![Step::List(0, 1)], ..TextPath::top(0) };
        let later = TextPath { steps: vec![Step::List(1, 1)], ..TextPath::top(0) };
        let mut doc = Document::open(src);
        assert_eq!(doc.code_at(&code).unwrap().text, "sample");
        assert_eq!(doc.code_at(&later).unwrap().text, "next");
        assert_refuses_table_after_fence(&mut doc, src, &code);
    }

    #[test]
    fn unclosed_fences_in_containers_refuse_insertion() {
        for (src, steps) in [
            ("1. Item\n\n   ~~~\n   sample\n\n     more\n", vec![Step::List(0, 1)]),
            ("123. Item\n\n     ```text\n     sample\n", vec![Step::List(0, 1)]),
            ("- a\n  - b\n\n    ```text\n    sample\n", vec![Step::List(0, 1), Step::List(0, 1)]),
            ("> ```text\n> sample\n", vec![Step::Quote(0)]),
            ("> > ```text\n> > sample\n", vec![Step::Quote(0), Step::Quote(0)]),
        ] {
            let code = TextPath { steps, ..TextPath::top(0) };
            assert_refuses_table_after_fence(&mut Document::open(src), src, &code);
        }
    }

    #[test]
    fn a_block_can_follow_a_closed_fence_inside_a_container() {
        for (src, step) in [
            ("- Item\n\n  ```text\n  sample\n  ```\n", Step::List(0, 1)),
            ("> ```text\n> sample\n> ```\n", Step::Quote(0)),
        ] {
            let code = TextPath { steps: vec![step], ..TextPath::top(0) };
            let mut doc = Document::open(src);
            let original = doc.node(&code).cloned();
            let placed = doc.place_block_after(&code, new_table()).unwrap();
            assert_eq!(placed, Document::sibling_after(&code, 1), "{src:?}");
            assert_eq!(doc.node(&code), original.as_ref(), "{src:?}");
            let saved = doc.save();
            assert!(saved.starts_with(src), "{saved:?}");
            assert!(Document::open(&saved).table_cells(&placed).is_some(), "{saved:?}");
        }
    }

    #[test]
    fn a_table_after_a_nested_closed_fence_keeps_the_original_source() {
        for (src, steps) in [
            ("- outer\n  - inner\n\n    ~~~  text \n      sample \t\n    ~~~~~\n", vec![Step::List(0, 1), Step::List(0, 1)]),
            ("> 123. Item\r\n>\r\n>      ```text\r\n>        sample  \r\n>      ```\n", vec![Step::Quote(0), Step::List(0, 1)]),
            ("-   Item\n\n    >~~~  text\n    >sample\n    >~~~~\n", vec![Step::List(0, 1), Step::Quote(0)]),
            ("> > ```text\n> > sample\n> > ```\n", vec![Step::Quote(0), Step::Quote(0)]),
        ] {
            let code = TextPath { steps, ..TextPath::top(0) };
            let mut doc = Document::open(src);
            let original = doc.node(&code).cloned().unwrap();
            let placed = doc.place_block_after(&code, new_table()).unwrap_or_else(|| panic!("{src:?}"));
            assert_eq!(placed, Document::sibling_after(&code, 1));
            let saved = doc.save();
            assert!(saved.starts_with(src), "{saved:?}");
            let reopened = Document::open(&saved);
            assert_eq!(reopened.node(&code), Some(&original), "{saved:?}");
            assert_eq!(reopened.table_at(&placed), doc.table_at(&placed), "{saved:?}");
        }
    }

    #[test]
    fn a_table_after_a_closed_fence_does_not_absorb_following_prose() {
        let prefix = "- Item\n  ```text\n  sample\n  ```\n";
        let suffix = "  trailing paragraph\n";
        let mut doc = Document::open(&format!("{prefix}{suffix}"));
        let code = TextPath { steps: vec![Step::List(0, 1)], ..TextPath::top(0) };
        let placed = doc.place_block_after(&code, new_table()).unwrap();
        let saved = doc.save();
        assert!(saved.starts_with(prefix) && saved.ends_with(suffix), "{saved:?}");
        let reopened = Document::open(&saved);
        assert_eq!(reopened.table_at(&placed), doc.table_at(&placed));
        let prose = Document::sibling_after(&placed, 1);
        assert_eq!(reopened.flat(&prose).unwrap().text, "trailing paragraph");
    }

    #[test]
    fn inserting_an_earlier_table_keeps_both_tables_and_the_list_fence() {
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let fence = "     ~~~text\n     sample\n     ~~~\n";
        for (item, code, reopen) in [
            ("123. Item\n", 1, false),
            ("123. Item\n\n     More prose\n", 2, false),
            ("123. Item\n", 1, true),
        ] {
            let mut doc = Document::open(&format!("{item}{fence}"));
            let original = doc.node(&child(code)).cloned().unwrap();
            doc.place_block_after(&child(code), new_table()).unwrap();
            if reopen {
                doc = Document::open(&doc.save());
            }
            let earlier = Block::raw("| Earlier |\n| --- |", RawKind::Table);
            assert_eq!(doc.place_block_after(&child(0), earlier), Some(child(1)));

            let saved = doc.save();
            let prefix = "123. Item\n";
            let prose = item.strip_prefix(prefix).unwrap();
            let prose = prose.strip_prefix('\n').unwrap_or(prose);
            let later = crate::table::NEW_TABLE.lines()
                .map(|line| format!("     {line}\n")).collect::<String>();
            assert_eq!(saved, format!("{prefix}\n     | Earlier |\n     | --- |\n\n{prose}{fence}{later}"));
            let reopened = Document::open(&saved);
            assert!(saved.contains(fence), "{saved:?}");
            assert_eq!(reopened.node(&child(code + 1)), Some(&original), "{saved:?}");
            for table in [child(1), child(code + 2)] {
                assert!(reopened.table_cells(&table).is_some(), "{saved:?}");
                assert_eq!(reopened.table_at(&table), doc.table_at(&table));
            }
        }
    }

    #[test]
    fn pasting_after_an_existing_table_keeps_the_run_and_fence() {
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let prefix = "123. Item\n\n     ```text\n     sample\n     ```\n\n     | Existing |\n     | --- |\n";
        let suffix = "\n     After\n";
        let mut doc = Document::open(&format!("{prefix}{suffix}"));
        let code = doc.node(&child(1)).cloned().unwrap();
        let existing = doc.node(&child(2)).cloned().unwrap();
        doc.paste(&Caret { path: child(3), at: 0 }, "| Appended |\n| --- |");

        let saved = doc.save();
        assert_eq!(saved, format!("{prefix}\n     | Appended |\n     | --- |\n{suffix}"));
        let reopened = Document::open(&saved);
        assert_eq!(reopened.node(&child(1)), Some(&code));
        assert_eq!(reopened.node(&child(2)), Some(&existing));
        assert_eq!(reopened.table_at(&child(3)).unwrap().rows[0][0].text, "Appended");
    }

    #[test]
    fn pasting_after_a_fence_aligns_across_a_deleted_paragraph() {
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let head = "123. Item\n\n";
        let fence = "     ```text\n     sample\n     ```\n";
        let tail = "\n     After\n";
        let mut doc = Document::open(&format!("{head}     Extra paragraph\n\n{fence}{tail}"));
        let code = doc.node(&child(2)).cloned().unwrap();
        doc.delete_node(&child(1)).unwrap();
        doc.paste(&Caret { path: child(2), at: 0 }, "| Inserted |\n| --- |");

        let saved = doc.save();
        assert_eq!(saved, format!("{head}{fence}     | Inserted |\n     | --- |\n{tail}"));
        let reopened = Document::open(&saved);
        assert_eq!(reopened.node(&child(1)), Some(&code));
        assert_eq!(reopened.table_at(&child(2)).unwrap().rows[0][0].text, "Inserted");
    }

    #[test]
    fn pasting_between_identical_fences_uses_the_first_fence() {
        let child = |i| TextPath { steps: vec![Step::List(0, i)], ..TextPath::top(0) };
        let head = "123. Item\n\n";
        let fence = "     ```text\n     sample\n     ```\n";
        let between = "\n     Between\n\n";
        let mut doc = Document::open(&format!("{head}{fence}{between}{fence}"));
        let code = doc.node(&child(1)).cloned().unwrap();
        assert_eq!(doc.node(&child(3)), Some(&code));
        doc.paste(&Caret { path: child(2), at: 0 }, "| Inserted |\n| --- |");

        let saved = doc.save();
        assert_eq!(saved, format!("{head}{fence}     | Inserted |\n     | --- |\n{between}{fence}"));
        let reopened = Document::open(&saved);
        assert_eq!(reopened.node(&child(1)), Some(&code));
        assert_eq!(reopened.node(&child(4)), Some(&code));
        assert_eq!(reopened.table_at(&child(2)).unwrap().rows[0][0].text, "Inserted");
    }

    #[test]
    fn a_lossy_table_fallback_inside_details_is_refused() {
        let source = "<details open>\n<summary>Summary</summary>\n\n123.  Item\n\n      ```text\n      sample\n      ```\n\n      After\n\n</details>\n";
        let mut doc = Document::open(source);
        let code = TextPath { steps: vec![Step::Details(1), Step::List(0, 1)], ..TextPath::top(0) };
        let prose = Document::sibling_after(&code, 1);
        let original = doc.blocks[0].block.clone();
        assert!(doc.is_code(&code));
        assert_eq!(doc.flat(&prose).unwrap().text, "After");

        let caret = Caret { path: prose, at: 0 };
        let mut candidate = doc.clone();
        let table = candidate.insert_blocks_at(&caret.path, true, vec![new_table()]);
        assert!(candidate.table_at(&table).is_some());
        assert!(!candidate.table_insert_round_trips(&doc));
        assert!(candidate.save().contains("|   |   |"));

        assert_eq!(doc.place_toolbar_block(&caret, new_table(), true), None);
        assert_eq!(doc.blocks[0].block, original);
        assert_eq!(doc.save(), source);
    }

    #[test]
    fn deleting_a_table_before_a_fence_does_not_bypass_the_insertion_guard() {
        let source = "<details open>\n<summary>Summary</summary>\n\n123.  Item\n\n      | Existing |\n      | --- |\n\n      ```text\n      sample\n      ```\n\n      After\n\n</details>\n";
        let child = |i| TextPath { steps: vec![Step::Details(1), Step::List(0, i)], ..TextPath::top(0) };
        let mut doc = Document::open(source);
        assert!(doc.delete_table(&child(1)).is_some());
        assert!(doc.is_code(&child(1)));
        assert_eq!(doc.flat(&child(2)).unwrap().text, "After");

        let caret = Caret { path: child(2), at: 0 };
        let clip = "| Replacement |\n| --- |";
        let mut ordinary = doc.clone();
        crate::clipboard::paste_blocks_impl(&mut ordinary, &caret, crate::read::parse_blocks(clip));
        assert_eq!(ordinary.table_at(&child(2)).unwrap().rows[0][0].text, "Replacement");
        assert!(!ordinary.table_insert_round_trips(&doc));
        assert!(ordinary.save().contains("| Replacement |"));

        let before = doc.save();
        assert_eq!(doc.paste(&caret, clip), caret);
        assert!(doc.is_code(&child(1)));
        assert_eq!(doc.flat(&child(2)).unwrap().text, "After");
        assert_eq!(doc.save(), before);
    }

    #[test]
    fn bulk_table_paste_after_a_quote_fence_fits_on_a_small_stack() {
        // Only container nesting should consume stack. The old merge kept a
        // stack frame and a clone of the remaining quote for each table.
        std::thread::Builder::new().stack_size(256 * 1024).spawn(|| {
            let child = |i| TextPath { steps: vec![Step::Quote(i)], ..TextPath::top(0) };
            let fence = ">~~~text\n>sample\n>~~~\n";
            let mut doc = Document::open(&format!("{fence}>\n>after\n"));
            let original = doc.node(&child(0)).cloned().unwrap();
            let count = 512;
            let paste = (0..count).map(|i| format!("| Table {i} |\n| --- |")).collect::<Vec<_>>().join("\n\n");
            doc.paste(&Caret { path: child(1), at: 0 }, &paste);

            let saved = doc.save();
            let reopened = Document::open(&saved);
            assert!(saved.starts_with(fence));
            assert_eq!(reopened.node(&child(0)), Some(&original));
            for i in 1..=count {
                let path = child(i);
                let table = reopened.table_at(&path).unwrap_or_else(|| panic!("missing table {i}"));
                assert_eq!(table.rows[0][0].text, format!("Table {}", i - 1));
                assert_eq!(Some(table), doc.table_at(&path));
            }
            assert_eq!(reopened.flat(&child(count + 1)).unwrap().text, "after");
        }).unwrap().join().unwrap();
    }

    fn new_table() -> Block {
        Block::raw(crate::table::NEW_TABLE, RawKind::Table)
    }

    fn assert_table_after_fence(src: &str, closed: &str) {
        let mut doc = Document::open(src);
        let code = TextPath::top(0);
        let placed = doc.place_block_after(&code, new_table()).unwrap();
        assert_eq!(placed, TextPath::top(1));
        let saved = doc.save();
        assert!(saved.starts_with(closed), "{saved:?}");
        let reopened = Document::open(&saved);
        assert!(reopened.is_code(&code), "{saved:?}");
        assert!(reopened.table_cells(&placed).is_some(), "{saved:?}");
    }

    #[test]
    fn four_space_fence_like_line_stays_in_top_level_code() {
        assert_table_after_fence("```text\n    ```\n", "```text\n    ```\n```\n");
    }

    #[test]
    fn a_tab_across_the_list_prefix_refuses_insertion_without_editing() {
        let src = "- Item\n\n  ```text\n  sample\n\tmore\n";
        let code = TextPath { steps: vec![Step::List(0, 1)], ..TextPath::top(0) };
        let mut doc = Document::open(src);
        let original = doc.node(&code).cloned();
        assert!(doc.is_code(&code));
        assert_eq!(doc.place_block_after(&code, new_table()), None);
        assert_eq!(doc.node(&code), original.as_ref());
        assert!(doc.node(&Document::sibling_after(&code, 1)).is_none());
        assert_eq!(doc.save(), src);
    }

    #[test]
    fn trailing_eof_blank_lines_stay_in_the_code_body() {
        assert_table_after_fence("```text\nsample\n\n\n", "```text\nsample\n\n\n```\n");
    }

    #[test]
    fn mixed_code_line_endings_are_kept_and_the_closer_uses_the_openers_ending() {
        assert_table_after_fence("```text\r\nfirst\nsecond\r\n", "```text\r\nfirst\nsecond\r\n```\r\n");

        let src = "```text\r\nfirst\r\nsecond\n";
        let code = TextPath::top(0);
        let mut doc = Document::open(src);
        let original = doc.node(&code).cloned();
        assert_eq!(doc.place_block_after(&code, new_table()), None);
        assert_eq!(doc.node(&code), original.as_ref());
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.save(), src);
    }
}
