//! A caret in the cells of a note's tables, as the Electron editor moves it
//! (`src/rich/editor.js`): a click puts it at the character clicked; Left
//! and Right run on through the cells in reading order; Up and Down go to
//! the cell above or below at the same offset, and out of the table from
//! its first or last row (`cellVert`); Tab and Shift+Tab select the next or
//! previous cell's text (`goToNextCell`); Enter goes to the cell below, a
//! new row after the last (`cellBelow`). A text selection stays in one
//! cell; across cells it is a cell selection, as `prosemirror-tables` makes
//! one (`tableEditing`): a drag from one cell into another, Shift+click in
//! another cell, Shift+arrows past a cell's edge, a triple click. It is
//! drawn as `.selectedCell` (the accent at 16% over each cell); Backspace
//! and Delete empty its cells (`deleteCellSelection`), typing empties them
//! and types into its head cell (`insertText` over it), copying gives its
//! cells as a Markdown table, cutting empties them, pasting fills them
//! (`handlePaste`). The text itself is edited through the tree
//! (`marklore_core::cell`).

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, MouseButton, MouseDownEvent, Pixels, TextAlign, Window, div, point, px};
use marklore_core::cell::CellRect;
use marklore_core::edit::{Caret, TextPath};
use marklore_core::table::TableEdit;

use crate::editor::Editor;
use crate::rawdraw::{CaretCells, NoteTable};
use crate::tablesort::RowOrder;
use crate::textblock::{TextBlock, TextStyle};

/// Draws one cell's text.
pub(crate) type CellBox = Box<dyn Fn(usize, usize, &TextStyle, TextAlign, (Pixels, Pixels, Pixels)) -> AnyElement>;

#[derive(IntoElement)]
struct InlinePopCell {
    editor: Entity<Editor>,
    path: TextPath,
}

impl RenderOnce for InlinePopCell {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.editor
            .read(cx)
            .inline_pop_element(&self.path)
            .unwrap_or_else(|| div().into_any_element())
    }
}

/// The cell selection, and the cell a press went down in.
#[derive(Default)]
pub(crate) struct CellState {
    /// The cells selected (`CellSelection`), if that is the selection.
    pub sel: Option<CellRect>,
    /// The cell the left button went down in: a drag from it into another
    /// cell of its table selects cells (`handleMouseDown`).
    pub press: Option<TextPath>,
}

/// The table holding a cell path.
fn table_of(p: &TextPath) -> TextPath {
    TextPath { cell: None, ..p.clone() }
}

fn in_cell(p: &TextPath, row: usize, col: usize) -> TextPath {
    TextPath { cell: Some((row, col)), ..table_of(p) }
}

/// The byte offset of the `n`-th character of `text` (its end past it).
fn byte_of_char(text: &str, n: usize) -> usize {
    text.char_indices().nth(n).map_or(text.len(), |(i, _)| i)
}

fn char_offset_clamped(text: &str, byte_at: usize) -> usize {
    text[..text.floor_char_boundary(byte_at.min(text.len()))].chars().count()
}

pub(crate) fn cell_rect_is_valid(rect: &CellRect, dims: Option<(usize, usize)>) -> bool {
    let Some((rows, cols)) = dims else {
        return false;
    };
    rows > 0
        && cols > 0
        && rect.anchor.0 < rows
        && rect.head.0 < rows
        && rect.anchor.1 < cols
        && rect.head.1 < cols
}

fn post_sorted_edit_selection(
    sel: CellRect,
    was_sorted: bool,
    still_sorted: bool,
) -> Option<CellRect> {
    (!(was_sorted && !still_sorted)).then_some(sel)
}

fn is_multi_row_paste(parsed_cells: Option<&[Vec<marklore_core::cell::PastedCell>]>) -> bool {
    parsed_cells.is_some_and(|rows| rows.len() > 1)
}

fn apply_sorted_selection_paste(
    doc: &mut marklore_core::Document,
    sel: &CellRect,
    order: &RowOrder,
    cells: &[Vec<marklore_core::cell::PastedCell>],
) -> bool {
    let Some(first_row) = cells.first().filter(|r| !r.is_empty()) else {
        return false;
    };
    let mut edits = Vec::new();
    for r in selected_written_rows(sel, Some(order)) {
        for (ci, c) in sel.cols().enumerate() {
            edits.push(((r, c), first_row[ci % first_row.len()].0.clone()));
        }
    }
    doc.set_cells(&sel.table, edits)
}

/// Whether `(row, col)` (in written coordinates) lies inside `rect` in the
/// displayed order (`order`, or written order when `None`).
pub(crate) fn cell_rect_contains(
    rect: &CellRect,
    order: Option<&RowOrder>,
    row: usize,
    col: usize,
) -> bool {
    if !rect.cols().contains(&col) {
        return false;
    }
    match order {
        Some(ord) => {
            let a = crate::tablesort::shown_row(ord, rect.anchor.0);
            let h = crate::tablesort::shown_row(ord, rect.head.0);
            let r = crate::tablesort::shown_row(ord, row);
            (a.min(h)..=a.max(h)).contains(&r)
        }
        None => rect.rows().contains(&row),
    }
}

/// The written row indices selected by `rect`, in displayed order.
pub(crate) fn selected_written_rows(rect: &CellRect, order: Option<&RowOrder>) -> Vec<usize> {
    match order {
        Some(ord) => {
            let a = crate::tablesort::shown_row(ord, rect.anchor.0);
            let h = crate::tablesort::shown_row(ord, rect.head.0);
            (a.min(h)..=a.max(h))
                .map(|sr| crate::tablesort::written_row(ord, sr))
                .collect()
        }
        None => rect.rows().collect(),
    }
}

impl Editor {
    /// Returns the active cell selection only if its table and bounds still exist.
    pub(crate) fn valid_cell_sel(&mut self) -> Option<CellRect> {
        let sel = self.live_cell_sel().cloned();
        if sel.is_none() {
            self.cells.sel = None;
        }
        sel
    }

    /// `valid_cell_sel`, leaving one that is no longer valid where it is.
    pub(crate) fn live_cell_sel(&self) -> Option<&CellRect> {
        self.cells.sel.as_ref().filter(|sel| cell_rect_is_valid(sel, self.doc.table_cells(&sel.table)))
    }

    /// Every cell `sel` holds, in the order shown.
    pub(crate) fn cell_places(&self, sel: &CellRect) -> Vec<TextPath> {
        let order = self.sorted_order(&sel.table);
        selected_written_rows(sel, order.as_deref())
            .into_iter()
            .flat_map(|r| sel.cols().map(move |c| (r, c)))
            .map(|rc| sel.cell(rc))
            .collect()
    }

    /// The table at `table` as this version of the note has it, for the
    /// frames that draw it: its text, its cells and how it is sorted are
    /// looked up once for a version, not once for a frame.
    pub(crate) fn note_table(&self, table: &TextPath) -> Option<Rc<NoteTable>> {
        let source = crate::tablesort::source_of(&self.doc, table)?;
        let version = crate::rawdraw::NoteVersion {
            doc_rev: self.doc_rev(),
            edit_rev: self.doc.edit_rev(),
            table_writes: self.doc.table_writes(),
            sorts: self.table_sorts.version(),
            cjk_emphasis: marklore_core::read::cjk_emphasis(),
        };
        Some(crate::rawdraw::note_table(&self.table_hits, table, version, || {
            let (ref_defs, footnotes) = (self.doc.ref_defs_arc().clone(), self.footnotes.clone());
            crate::rawdraw::with_doc_ctx(Some(ref_defs), Some(footnotes), self.modes.is_read(), || {
                let cells = self.doc.table_cells(table).zip(self.doc.cell_texts(table));
                let cells = cells.map(|((rows, cols), texts)| CaretCells { rows, cols, texts: Rc::new(texts) });
                NoteTable::new(source, cells, self.sorted_rows(table))
            })
        }))
    }

    /// The cells of the table at `table` drawn as text blocks taking a caret,
    /// when its cells read as markdown-it reads them.
    pub(crate) fn cell_renderer(&self, this: &Entity<Editor>, table: &TextPath) -> Option<CellBox> {
        let note = self.note_table(table)?;
        let CaretCells { rows, cols, texts } = note.cells.clone()?;
        let selected = self.cells.sel.clone().filter(|s| s.table == *table);
        // A header and body rows: the header cells carry the sort button.
        let sortable = rows > 1;
        let caret_in_header = self.caret.path.cell.is_some_and(|(r, _)| r == 0) && table_of(&self.caret.path) == *table;
        let header_texts: Vec<String> = (0..cols)
            .map(|c| texts.flat(0, c).map(|f| f.text).unwrap_or_default())
            .collect();
        let hint = shows_blank_header_hint(
            self.modes.is_read(),
            caret_in_header,
            Some(header_texts.iter().map(String::as_str)),
        );
        let sorted = note.sorted.as_ref().map(|s| (s.column, s.direction));
        let sort_order = note.sorted.as_ref().map(|s| Rc::clone(&s.order));
        let paint_rev = self.doc_rev();
        let (editor, table) = (this.clone(), table.clone());
        let pop_target = self.math_pop.as_ref().and_then(|pop| match &pop.target {
            crate::mathpop::PopTarget::Inline { path, .. } if path.block == table.block && path.steps == table.steps => {
                path.cell
            }
            _ => None,
        });
        Some(Box::new(move |row, col, style, align, (pad_x, pad_y, pad_end)| {
            let path = in_cell(&table, row, col);
            let mut text = TextBlock::new(editor.clone(), path.clone(), style.clone()).aligned(align);
            if let Some(flat) = texts.flat(row, col) {
                text = text.with_flat(flat);
            }
            let ed = editor.clone();
            let click_path = path.clone();
            // The cell's padding takes a click too (the wrapper reaches over
            // it): the caret at the nearest character.
            let mut cell = div()
                .relative()
                .ml(px(-f32::from(pad_x)))
                .mr(px(-f32::from(pad_end)))
                .my(px(-f32::from(pad_y)))
                .pl(pad_x)
                .pr(pad_end)
                .py(pad_y)
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ed.update(cx, |e, cx| {
                        if !e.preview_hit_is_stale(paint_rev) {
                            e.click_cell_padding(&click_path, ev, window, cx);
                        }
                    });
                })
                .child(text);
            if hint && row == 0 && col == 0 {
                cell = cell.child(blank_header_hint(style, (pad_x, pad_y)));
            }
            if pop_target == Some((row, col)) {
                cell = cell.child(InlinePopCell { editor: editor.clone(), path });
            }
            // `.selectedCell::after`: the accent at 16% over the whole cell.
            if selected.as_ref().is_some_and(|s| cell_rect_contains(s, sort_order.as_deref(), row, col)) {
                cell = cell.child(div().absolute().top_0().left_0().size_full().bg(gpui::Hsla { a: 0.16, ..style.caret }));
                #[cfg(all(windows, feature = "shot"))]
                if let Some(rect) = &selected && rect.head == (row, col) {
                    let owner = editor.entity_id();
                    let head = rect.cell(rect.head);
                    cell = cell.child(gpui::canvas(|_, _, _| {}, move |bounds, _, _, _| {
                        crate::script::latency::painted_head(owner, || (
                            crate::script::latency::Head::Cells(head.clone()), bounds, true,
                        ));
                    }).absolute().inset_0());
                }
            }
            if row == 0 && sortable {
                let direction = sorted.filter(|s| s.0 == col).map_or(Default::default(), |s| s.1);
                cell = cell
                    .group(crate::tablesort::cell_group(&table, col))
                    .child(crate::tablesort::sort_button(
                        editor.clone(),
                        table.clone(),
                        col,
                        direction,
                        paint_rev,
                        style,
                    ));
            }
            cell.into_any_element()
        }))
    }

    fn click_cell_padding(&mut self, path: &TextPath, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_cached_hit_positions();
        let Some((bounds, lay)) = self.painted.get(path) else { return };
        // On the text itself the text block took the click.
        if bounds.contains(&ev.position) {
            return;
        }
        let local = ev.position - bounds.origin;
        let y = local.y.max(px(0.0)).min((bounds.size.height - px(1.0)).max(px(0.0)));
        let at = lay.index_for(point(local.x, y));
        self.click(Caret { path: path.clone(), at }, ev.modifiers.shift, ev.click_count, None, window, cx);
    }

    /// The painted text blocks the pointer at `pos` may act on: all but the
    /// cells of a table scrolled sideways or unwrapped code blocks whose frame
    /// does not show `pos`. Every lookup of a block from the pointer uses it, or
    /// `painted_beside` for the block nearest to it.
    pub(crate) fn painted_for(&self, pos: gpui::Point<Pixels>) -> impl Iterator<Item = (&TextPath, &(gpui::Bounds<Pixels>, std::rc::Rc<crate::textblock::BlockLayout>))> {
        self.painted.iter().filter(move |(p, _)| !self.table_hides(p, pos) && !self.code_hides(p, pos))
    }

    /// Whether `pos` is beside the shown part of the table, scrolled sideways,
    /// that the text at `path` is in.
    pub(crate) fn table_hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        self.cell_path_cached(path).is_some_and(|cell| self.table_hits.hides(&cell, pos))
    }

    pub(crate) fn may_select_between(&self, from: &TextPath, to: &TextPath) -> bool {
        fn column_scope(p: &TextPath) -> Option<(usize, &[marklore_core::edit::Step], usize)> {
            let k = p.steps.iter().rposition(|s| matches!(s, marklore_core::edit::Step::Column(..)))?;
            let marklore_core::edit::Step::Column(c, _) = p.steps[k] else { return None };
            Some((p.block, &p.steps[..k], c))
        }
        if column_scope(from) != column_scope(to) {
            return false;
        }
        let isolated = |p: &TextPath| {
            p.cell.is_some()
                || self.doc.is_frontmatter(p)
                || self.is_math_open(p)
                || self.is_raw_block_open(p)
                || self.is_diagram_open(p)
        };
        (!isolated(from) && !isolated(to)) || from == to
    }

    /// Whether the selection may reach `to`: a selection stays within one
    /// cell, frontmatter, display math, or footnote definition block, while
    /// prose selections may cross into and out of code blocks (Item 15).
    pub(crate) fn may_select_to(&self, to: &TextPath) -> bool {
        let from = &self.anchor.as_ref().unwrap_or(&self.caret).path;
        self.may_select_between(from, to)
    }

    /// The place for the caret before or after the caret's, cells and code blocks included.
    pub(crate) fn place_beside(&self, forward: bool) -> Option<TextPath> {
        let here = &self.caret.path;
        let in_block = self.shown_places_in(here.block);
        let pos = in_block.iter().position(|p| p == here)?;
        if forward {
            in_block.get(pos + 1).cloned().or_else(|| (here.block + 1..self.doc.blocks.len()).find_map(|b| self.shown_places_in(b).into_iter().next()))
        } else {
            pos.checked_sub(1)
                .and_then(|i| in_block.get(i).cloned())
                .or_else(|| (0..here.block).rev().find_map(|b| self.shown_places_in(b).into_iter().last()))
        }
    }

    fn selectable_neighbour(&self, forward: bool) -> Option<TextPath> {
        let here = &self.caret.path;
        let in_block = self.shown_places_in(here.block);
        if let Some(pos) = in_block.iter().position(|p| p == here) {
            if forward {
                if let Some(p) = in_block[pos + 1..].iter().find(|p| self.may_select_to(p)) {
                    return Some(p.clone());
                }
            } else if let Some(p) = in_block[..pos].iter().rev().find(|p| self.may_select_to(p)) {
                return Some(p.clone());
            }
        }
        if forward {
            (here.block + 1..self.doc.blocks.len())
                .flat_map(|b| self.shown_places_in(b))
                .find(|p| self.may_select_to(p))
        } else {
            (0..here.block)
                .rev()
                .flat_map(|b| self.shown_places_in(b).into_iter().rev())
                .find(|p| self.may_select_to(p))
        }
    }

    /// Left or Right past the edge of the caret's text block: the next
    /// place in reading order, through the cells of tables (as Chromium
    /// moves the caret, Electron leaving it the arrows there). A selection
    /// stops at an isolated block's edge and steps over tables/atoms.
    pub(crate) fn step_place(&self, forward: bool, select: bool) -> Option<TextPath> {
        let isolated = self.caret.path.cell.is_some()
            || self.doc.is_frontmatter(&self.caret.path)
            || self.doc.is_math_display(&self.caret.path)
            || self.is_local_raw_block_cached(&self.caret.path);
        match (select, isolated) {
            (true, true) => None,
            (true, false) => self.selectable_neighbour(forward),
            (false, _) => self.place_beside(forward),
        }
    }

    /// Up or Down from the caret's first or last line when a table is
    /// involved (`None`: as between text blocks). From a cell: the cell
    /// above or below at the same offset, else out of the table to the end
    /// of the text before it or the start of the text after it (`cellVert`);
    /// a selection goes to the cell's start or end. Into a table from the
    /// text above or below: the cell under the caret (Chromium's caret).
    /// Out of the last (first) row a gap cursor after (before) the table
    /// comes first where one may stand (`leave_table`).
    pub(crate) fn table_vertical(&self, down: bool, select: bool) -> Option<Caret> {
        let here = self.caret.path.clone();
        let len_of = |p: &TextPath| self.flat_cached(p).map_or(0, |f| f.text.len());
        if let Some((r, c)) = here.cell {
            if select {
                return Some(Caret { at: if down { len_of(&here) } else { 0 }, path: here });
            }
            let (rows, _) = self.doc.table_cells(&table_of(&here))?;
            // The row above or below as shown (`tablesort.rs`).
            let order = self.sorted_order(&table_of(&here)).unwrap_or_default();
            let shown = crate::tablesort::shown_row(&order, r);
            let target = if down { shown + 1 } else { shown.wrapping_sub(1) };
            if target < rows {
                let p = in_cell(&here, crate::tablesort::written_row(&order, target), c);
                let text = self.flat_cached(&here).map(|f| f.text).unwrap_or_default();
                let chars = char_offset_clamped(&text, self.caret.at);
                let to = self.flat_cached(&p).map(|f| f.text).unwrap_or_default();
                return Some(Caret { at: byte_of_char(&to, chars), path: p });
            }
            // Out of the table: past its first or last cell.
            let places: Vec<TextPath> = (0..self.doc.blocks.len()).flat_map(|b| self.doc.places_in(b)).collect();
            let table = table_of(&here);
            let out = if down {
                places.iter().find(|p| table_of(p) != table && **p > table).cloned()
            } else {
                places.iter().rev().find(|p| table_of(p) != table && **p < table).cloned()
            };
            return Some(match out {
                Some(p) => Caret { at: if down { 0 } else { len_of(&p) }, path: p },
                None => Caret { at: if down { len_of(&here) } else { 0 }, path: here },
            });
        }
        if select {
            return None;
        }
        let next = self.place_beside(down)?;
        next.cell?;
        let table = table_of(&next);
        let (rows, cols) = self.doc.table_cells(&table)?;
        let row = if down { 0 } else { crate::tablesort::written_row(&self.sorted_order(&table).unwrap_or_default(), rows - 1) };
        // The column under the caret, where the table was last drawn.
        let x = self.active.as_ref().map(|(b, lay)| b.origin.x + lay.caret_rect(self.caret.at, self.upstream).origin.x);
        let boxes = self.table_hits.tables().into_iter().find(|(p, _)| *p == table).map(|(_, b)| b);
        let col = match (x, &boxes) {
            (Some(x), Some(b)) => b.row_bounds_written(row).and_then(|rb| b.cell_at(point(x, rb.center().y))).map_or(0, |(_, c)| c),
            _ => 0,
        }
        .min(cols - 1);
        let p = in_cell(&table, row, col);
        let at = match (x, self.painted.get(&p)) {
            (Some(x), Some((b, lay))) => lay.index_for(point(x - b.origin.x, px(1.0))),
            _ if down => 0,
            _ => len_of(&p),
        };
        Some(Caret { path: p, at })
    }

    /// Tab, Shift+Tab in a cell: the next or previous cell's text selected
    /// (`goToNextCell`); nothing past the last or first cell.
    pub(crate) fn next_cell(&mut self, forward: bool, cx: &mut Context<Self>) {
        let here = self.caret.path.clone();
        let (Some((r, c)), Some((rows, cols))) = (here.cell, self.doc.table_cells(&table_of(&here))) else { return };
        let order = self.sorted_order(&table_of(&here)).unwrap_or_default();
        let k = crate::tablesort::shown_row(&order, r) * cols + c;
        let k = if forward { k + 1 } else { match k.checked_sub(1) { Some(k) => k, None => return } };
        if k >= rows * cols {
            return;
        }
        let p = in_cell(&here, crate::tablesort::written_row(&order, k / cols), k % cols);
        let len = self.flat_cached(&p).map_or(0, |f| f.text.len());
        self.move_to(Caret { path: p.clone(), at: 0 }, false, cx);
        if len > 0 {
            self.move_to(Caret { path: p, at: len }, true, cx);
        }
    }

    /// Enter in a cell: the start of the cell below; in the last row a row
    /// is added after it first (`cellBelow`, `addRowAfter`): in a sorted
    /// table, after the last row as written, not after the row shown last.
    pub(crate) fn cell_below(&mut self, cx: &mut Context<Self>) {
        let here = self.caret.path.clone();
        let table = table_of(&here);
        let (Some((r, c)), Some((rows, _))) = (here.cell, self.doc.table_cells(&table)) else { return };
        let order = self.sorted_order(&table).unwrap_or_default();
        let below = crate::tablesort::shown_row(&order, r) + 1;
        if below < rows {
            return self.move_to(Caret { path: in_cell(&here, crate::tablesort::written_row(&order, below), c), at: 0 }, false, cx);
        }
        if !self.editable {
            return;
        }
        self.checkpoint_isolated();
        if self.doc.mutate_if(|d| d.edit_table(&table, rows - 1, c, TableEdit::AddRowAfter)) {
            self.anchor = None;
            self.caret = Caret { path: in_cell(&here, rows, c), at: 0 };
            self.edited(here.block, cx);
        }
    }
}

/// A direction from a cell: across (`horiz`) or up and down.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Axis {
    Horiz,
    Vert,
}

impl Editor {
    /// Selects the cells from `anchor` to `head` of a table (the caret,
    /// hidden, in the head cell).
    pub(crate) fn select_cells(&mut self, rect: CellRect, cx: &mut Context<Self>) {
        self.select_cells_with_reveal(rect, true, cx);
    }

    pub(crate) fn select_cells_with_reveal(&mut self, rect: CellRect, reveal: bool, cx: &mut Context<Self>) {
        let head = rect.cell(rect.head);
        self.move_to_opts(Caret { path: head, at: 0 }, false, false, reveal, cx);
        self.cells.sel = Some(rect);
        cx.notify();
    }

    /// Selects all cells of `table` when it is entered as a structural node
    /// (`normalizeSelection` in `prosemirror-tables`).
    pub(crate) fn select_whole_table(&mut self, table: &TextPath, cx: &mut Context<Self>) -> bool {
        let Some((rows, cols)) = self.doc.table_cells(table) else { return false };
        if rows == 0 || cols == 0 {
            return false;
        }
        self.select_cells(
            CellRect { table: table.clone(), anchor: (0, 0), head: (rows - 1, cols - 1) },
            cx,
        );
        true
    }

    /// A left-button press, before `click` handles it as a caret: Shift+click
    /// in another cell than the selection's (or with cells selected) selects
    /// cells; a triple click in a cell (not on a formula) selects that cell
    /// (`handleTripleClick`). Else a single press in a cell is remembered
    /// for a drag into other cells. `true` when it was handled here.
    pub(crate) fn press_cells(&mut self, caret: &Caret, shift: bool, count: usize, formula: Option<usize>, cx: &mut Context<Self>) -> bool {
        self.clear_pointer_competing_scroll();
        self.cells.press = None;
        if shift && count == 1 && let Some(sel) = self.cells.sel.clone() {
            if caret.path.cell.is_none() || table_of(&caret.path) != sel.table {
                self.select_cells(CellRect { table: sel.table, anchor: sel.anchor, head: sel.anchor }, cx);
                self.dragging = false;
                return true;
            }
        }
        let Some(cell) = caret.path.cell else { return false };
        let table = table_of(&caret.path);
        if shift && count == 1 {
            let anchor = match &self.cells.sel {
                Some(s) if s.table == table => Some(s.anchor),
                Some(_) => None,
                None => {
                    let from = &self.anchor.as_ref().unwrap_or(&self.caret).path;
                    from.cell.filter(|&c| table_of(from) == table && c != cell)
                }
            };
            if let Some(anchor) = anchor {
                self.select_cells(CellRect { table, anchor, head: cell }, cx);
                self.dragging = false;
                return true;
            }
        }
        if count == 3 && formula.is_none() && !shift {
            self.select_cells(CellRect { table, anchor: cell, head: cell }, cx);
            self.dragging = false;
            return true;
        }
        if count == 1 && !shift {
            self.cells.press = Some(caret.path.clone());
        }
        false
    }

    /// Only a hit in the pressed table can start a rectangle.
    pub(crate) fn drag_cell_at(&self, press: &TextPath, pos: gpui::Point<Pixels>) -> Option<TextPath> {
        let (table, r, c) = self.table_hits.cell_at(pos)?;
        (table.block == press.block && table.steps == press.steps).then(|| in_cell(&table, r, c))
    }

    /// The pointer over cell `path` with the button down: from the cell the
    /// press went down in, the cells between selected (back over that cell,
    /// that cell alone).
    pub(crate) fn drag_over_cell(&mut self, path: &TextPath, cx: &mut Context<Self>) {
        let (Some(press), Some(head)) = (self.cells.press.clone(), path.cell) else { return };
        if !self.dragging || table_of(&press) != table_of(path) {
            return;
        }
        let anchor = press.cell.unwrap_or(head);
        // The caller has already distinguished text drags from cell drags,
        // including a return to the anchor before the first frame.
        if self.cells.sel.as_ref().is_some_and(|s| s.anchor == anchor && s.head == head) {
            return;
        }
        // Not a text selection: the press's formula, if any, is let go.
        self.pressed = None;
        self.select_cells_with_reveal(CellRect { table: table_of(path), anchor, head }, false, cx);
        self.dragging = true;
    }

    pub(crate) fn nearest_cell_in(&self, table: &TextPath, pos: gpui::Point<Pixels>) -> Option<TextPath> {
        let (_, b) = self.table_hits.tables().into_iter().find(|(p, _)| p == table)?;
        let (shown_r, rb) = b.nearest_row_at_y(pos.y)?;
        let mut right = rb.left();
        let mut col = b.cols.len().checked_sub(1)?;
        for (c, w) in b.cols.iter().enumerate() {
            right += *w;
            if pos.x < right {
                col = c;
                break;
            }
        }
        Some(in_cell(table, b.written_row(shown_r), col))
    }

    /// The next cell from `cell` going `axis`, `dir` (`nextCell`).
    fn next_cell_from(&self, table: &TextPath, (r, c): (usize, usize), axis: Axis, forward: bool) -> Option<(usize, usize)> {
        let (rows, cols) = self.doc.table_cells(table)?;
        let order = self.sorted_order(table);
        let shown_r = order.as_deref().map_or(r, |o| crate::tablesort::shown_row(o, r));
        let (next_sr, next_c) = match (axis, forward) {
            (Axis::Horiz, true) => (shown_r, c + 1),
            (Axis::Horiz, false) => (shown_r, c.checked_sub(1)?),
            (Axis::Vert, true) => (shown_r + 1, c),
            (Axis::Vert, false) => (shown_r.checked_sub(1)?, c),
        };
        if next_sr >= rows || next_c >= cols {
            return None;
        }
        let next_r = order.as_deref().map_or(next_sr, |o| crate::tablesort::written_row(o, next_sr));
        Some((next_r, next_c))
    }

    /// Whether the caret is at its cell's edge going that way
    /// (`atEndOfCell`): its start or end across, its first or last line up
    /// or down.
    fn at_cell_edge(&self, axis: Axis, forward: bool) -> bool {
        let len = self.flat_cached(&self.caret.path).map_or(0, |f| f.text.len());
        match axis {
            Axis::Horiz => self.caret.at == if forward { len } else { 0 },
            Axis::Vert => match self.active_layout() {
                Some((_, lay)) => lay.vertical(self.caret.at, forward, self.upstream, None).is_none(),
                None => true,
            },
        }
    }

    /// An arrow with cells selected, or Shift+arrow at a cell's edge, as
    /// `prosemirror-tables` takes them (`arrow`, `shiftArrow`): Shift moves
    /// the selection's head cell (from a caret at its cell's edge: that cell
    /// and the next selected); without Shift the cells are let go, the caret
    /// at the start of the head cell going right or down, else at the end of
    /// the text before it. `true` when handled here.
    pub(crate) fn arrow_cells(&mut self, axis: Axis, forward: bool, select: bool, cx: &mut Context<Self>) -> bool {
        if let Some(sel) = self.valid_cell_sel() {
            if select {
                if let Some(head) = self.next_cell_from(&sel.table, sel.head, axis, forward) {
                    self.select_cells(CellRect { head, ..sel }, cx);
                }
                return true;
            }
            let head = sel.cell(sel.head);
            if forward {
                self.move_to(Caret { path: head, at: 0 }, false, cx);
            } else {
                let places: Vec<TextPath> = (0..=head.block).flat_map(|b| self.shown_places_in(b)).collect();
                let before = places.iter().position(|p| *p == head).and_then(|i| i.checked_sub(1)).map(|i| places[i].clone());
                let to = match before {
                    Some(p) => Caret { at: self.flat_cached(&p).map_or(0, |f| f.text.len()), path: p },
                    None => Caret { path: head, at: 0 },
                };
                self.move_to(to, false, cx);
            }
            return true;
        }
        let Some(cell) = self.caret.path.cell.filter(|_| select && self.marked.is_none()) else { return false };
        if !self.at_cell_edge(axis, forward) {
            return false;
        }
        let table = table_of(&self.caret.path);
        let Some(head) = self.next_cell_from(&table, cell, axis, forward) else { return false };
        self.select_cells(CellRect { table, anchor: cell, head }, cx);
        true
    }

    fn clear_selected_cells(&mut self, sel: &CellRect) -> bool {
        if let Some(order) = self.sorted_order(&sel.table) {
            let mut edits = Vec::new();
            for r in selected_written_rows(sel, Some(&order)) {
                for c in sel.cols() {
                    edits.push(((r, c), Vec::new()));
                }
            }
            self.doc.mutate_if(|d| d.set_cells(&sel.table, edits))
        } else {
            self.doc.mutate_if(|d| d.clear_cells(sel))
        }
    }

    /// Backspace or Delete (Ctrl too) with cells selected: they are emptied,
    /// still selected (`deleteCellSelection`).
    pub(crate) fn delete_cells(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(sel) = self.valid_cell_sel() else { return false };
        if !self.editable || self.marked.is_some() {
            return true;
        }
        let block = sel.table.block;
        let was_sorted = self.sorted_order(&sel.table).is_some();
        self.checkpoint_isolated();
        if self.clear_selected_cells(&sel) {
            self.edited(block, cx);
            let still_sorted = self.sorted_order(&sel.table).is_some();
            self.cells.sel = post_sorted_edit_selection(sel, was_sorted, still_sorted);
        }
        true
    }

    /// Bold, italic, strike or code with cells selected: toggled over the
    /// whole text of every selected cell in one undo step, on when any of it
    /// lacks the mark and off when all of it has it; the cells stay
    /// selected. `false` when no cells are selected.
    pub(crate) fn toggle_format_in_cells(&mut self, kind: marklore_core::rules::FormatMark, cx: &mut Context<Self>) -> bool {
        let Some(sel) = self.valid_cell_sel() else { return false };
        let was_sorted = self.sorted_order(&sel.table).is_some();
        let places = self.cell_places(&sel);
        let snap = self.snapshot();
        if self.doc.mutate_if(|d| marklore_core::rules::toggle_format_places(d, &places, kind)) {
            self.undo.isolated(snap);
            self.stored_marks = None;
            self.edited(sel.table.block, cx);
            let still_sorted = self.sorted_order(&sel.table).is_some();
            self.cells.sel = post_sorted_edit_selection(sel, was_sorted, still_sorted);
        }
        true
    }

    /// Up or Down out of a table's first or last row as shown: a gap cursor
    /// before or after it when no paragraph, heading or code is there
    /// (`cellVert`, `GapCursor.valid`); typing there starts a paragraph.
    pub(crate) fn leave_table(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let Some((r, _)) = self.caret.path.cell else { return false };
        let table = table_of(&self.caret.path);
        let Some((rows, _)) = self.doc.table_cells(&table) else { return false };
        let shown = crate::tablesort::shown_row(&self.sorted_order(&table).unwrap_or_default(), r);
        if (if down { shown + 1 < rows } else { shown > 0 }) || !self.has_valid_block_gap(&table, down) || self.source_beside(&table, down) {
            return false;
        }
        self.caret = Caret { path: table.clone(), at: 0 };
        self.active = None;
        self.block_gap = Some((table, down));
        self.anchor = None;
        self.stored_marks = None;
        self.request_reveal();
        cx.notify();
        true
    }

    /// Text typed (or composed) with cells selected: they are emptied, the
    /// caret at the start of the head cell, taking the marks the head cell
    /// started with (`insertText` over a `CellSelection`). The typing then
    /// goes on as in any cell, in the same undo step: the caller records
    /// the step before and reports the edit after.
    pub(crate) fn type_over_cells(&mut self) {
        let Some(sel) = self.cells.sel.take() else { return };
        let marks = self.doc.typing_marks_over(&sel);
        self.clear_selected_cells(&sel);
        self.anchor = None;
        self.caret = Caret { path: sel.cell(sel.head), at: 0 };
        self.active = None;
        self.stored_marks = (marks != Default::default()).then_some(marks);
    }

    /// Cutting cells: copied, then emptied, the caret in the head cell (at
    /// its end: `CellSelection.replace`).
    pub(crate) fn cut_cells(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.enter_edit(crate::editor::EditGate::Editable, cx) {
            return self.cells.sel.is_some();
        }
        let Some(sel) = self.valid_cell_sel() else { return false };
        self.checkpoint_isolated();
        self.clear_selected_cells(&sel);
        self.cells.sel = None;
        self.anchor = None;
        let head = sel.cell(sel.head);
        let at = self.flat_cached(&head).map_or(0, |f| f.text.len());
        self.caret = Caret { path: head, at };
        self.active = None;
        self.edited(sel.table.block, cx);
        true
    }

    /// Pasting with cells selected or in a cell, as Electron's paste there
    /// (`handlePaste`, then `clipboardTextParser`): a table pasted fills the
    /// cells from the selected or caret's cell on (the table grown to take
    /// it), the result selected; other text over selected cells fills each
    /// of them; in a cell, `paste_in_cell`. `true` when handled here.
    pub(crate) fn paste_cells_with(&mut self, text: &str, markdown: bool, html: Option<&str>, cx: &mut Context<Self>) -> bool {
        self.paste_cells_with_prepared(text, markdown, html, &mut None, cx)
    }

    pub(crate) fn paste_cells_with_prepared(
        &mut self,
        text: &str,
        markdown: bool,
        html: Option<&str>,
        prepared: &mut Option<crate::tablemenu::PreparedTablePaste>,
        cx: &mut Context<Self>,
    ) -> bool {
        let sel = self.valid_cell_sel();
        if sel.is_none() && self.caret.path.cell.is_none() {
            return false;
        }
        if !self.editable || self.marked.is_some() {
            return true;
        }
        let table = sel
            .as_ref()
            .map(|s| s.table.clone())
            .unwrap_or_else(|| table_of(&self.caret.path));
        let order = self.sorted_order(&table);
        let html_blocks = html.and_then(marklore_core::rawview::parse_clipboard_html);
        let parsed_cells = if let Some([marklore_core::Block::Raw { kind: marklore_core::RawKind::Table, source, .. }]) = html_blocks.as_deref() {
            marklore_core::Document::pasted_cells(source)
        } else if html_blocks.is_none() {
            markdown.then(|| marklore_core::Document::pasted_cells(text)).flatten()
        } else {
            None
        };
        if order.is_some() && is_multi_row_paste(parsed_cells.as_deref()) {
            self.show_toast(marklore_core::i18n::t("表格正在排序，先恢复原始顺序再粘贴多行"), cx);
            return true;
        }
        self.checkpoint_isolated();
        let block = self.caret.path.block;
        let span = if parsed_cells.is_none() { self.take_selection() } else { None };
        if let Some(sel) = sel {
            let cells = parsed_cells.unwrap_or_else(|| {
                let inl = if let Some(blocks) = &html_blocks {
                    marklore_core::cell::inlines_from_blocks(blocks)
                } else if markdown {
                    marklore_core::cell::clipboard_inlines(text)
                } else {
                    let plain = text.replace("\r\n", "\n").replace(['\r', '\n'], " ");
                    vec![marklore_core::Inline::Text { text: plain, marks: Default::default() }]
                };
                vec![vec![(inl, marklore_core::table::Align::None, false)]]
            });
            if let Some(order) = order {
                if self.doc.mutate_if(|d| apply_sorted_selection_paste(d, &sel, &order, &cells)) {
                    self.edited(block, cx);
                    let still_sorted = self.sorted_order(&sel.table).is_some();
                    self.cells.sel = post_sorted_edit_selection(sel, true, still_sorted);
                }
                return true;
            }
            let top_left = (*sel.rows().start(), *sel.cols().start());
            let size = (sel.cols().count(), sel.rows().count());
            if let Some(rect) = self.doc.mutate_opt(|d| d.paste_cells(&sel.table, top_left, Some(size), cells)) {
                self.edited(block, cx);
                self.select_cells(rect, cx);
            }
            return true;
        }
        let cur = self.caret.clone();
        let rect = if let Some(html_str) = html {
            let (caret, rect) = self.doc.mutate(|d| d.paste_html(&cur, html_str, text, markdown));
            self.caret = caret;
            rect
        } else if markdown && parsed_cells.is_none() {
            if !self.commit_prepared_table_paste(prepared) {
                self.caret = self.doc.mutate(|d| d.paste(&cur, text));
            }
            None
        } else {
            let (caret, rect) = self.doc.mutate(|d| d.paste_into_cell_with(&cur, text, markdown));
            self.caret = caret;
            rect
        };
        let (lo, hi) = span.unwrap_or((block, block + 1));
        self.edited_span(lo, hi, cx);
        if let Some(rect) = rect {
            self.select_cells(rect, cx);
        }
        true
    }

    /// Enter or Tab with cells selected, as `cellBelow` and `goToNextCell`
    /// take a cell selection: from its top left cell, or from the later of
    /// its anchor and head cells.
    pub(crate) fn leave_cells_for(&mut self, tab: bool) {
        if self.valid_cell_sel().is_none() {
            return;
        }
        let Some(sel) = self.cells.sel.take() else { return };
        let order = self.sorted_order(&sel.table);
        let from = match order.as_deref() {
            Some(ord) => {
                let sa = (crate::tablesort::shown_row(ord, sel.anchor.0), sel.anchor.1);
                let sh = (crate::tablesort::shown_row(ord, sel.head.0), sel.head.1);
                let sr = if tab { sa.max(sh).0 } else { sa.0.min(sh.0) };
                let c = if tab { sa.max(sh).1 } else { *sel.cols().start() };
                (crate::tablesort::written_row(ord, sr), c)
            }
            None => {
                if tab { sel.anchor.max(sel.head) } else { (*sel.rows().start(), *sel.cols().start()) }
            }
        };
        self.anchor = None;
        self.caret = Caret { path: sel.cell(from), at: 0 };
        self.active = None;
    }

    pub(crate) fn rendered_cells(&self, rect: &CellRect) -> Option<marklore_core::clipboard::RenderedCopy> {
        let Some(order) = self.sorted_order(&rect.table) else {
            return self.doc.copy_cells_rendered(rect);
        };
        let rows = selected_written_rows(rect, Some(&order));
        let (c0, c1) = (*rect.cols().start(), *rect.cols().end());
        let mut thead = String::new();
        let mut tbody_rows = Vec::new();
        let mut texts = Vec::with_capacity(rows.len());
        for (pos, r) in rows.into_iter().enumerate() {
            let row_rect = CellRect {
                table: rect.table.clone(),
                anchor: (r, c0),
                head: (r, c1),
            };
            let rc = self.doc.copy_cells_rendered(&row_rect)?;
            let inner = rc.html.strip_prefix("<table>").and_then(|s| s.strip_suffix("</table>")).unwrap_or(&rc.html);
            // A blank header row is left out (`Table::header_is_blank`).
            if inner.is_empty() {
                continue;
            }
            texts.push(rc.text);
            if pos == 0 && r == 0 && inner.starts_with("<thead>") {
                thead = inner.to_string();
            } else {
                let body_inner = inner.strip_prefix("<tbody>").and_then(|s| s.strip_suffix("</tbody>")).unwrap_or(inner);
                tbody_rows.push(body_inner.to_string());
            }
        }
        let tbody = if tbody_rows.is_empty() {
            String::new()
        } else {
            format!("<tbody>{}</tbody>", tbody_rows.concat())
        };
        Some(marklore_core::clipboard::RenderedCopy {
            html: format!("<table>{thead}{tbody}</table>"),
            text: texts.join("\n"),
        })
    }
}

/// How a table's header row and first column are drawn
/// (`Table::header_is_blank`, `Table::first_column_is_row_header`): a blank
/// header is hidden when reading and a dashed placeholder row when editing;
/// a column of wholly bold first cells takes the header row's background.
pub(crate) struct HeadLook {
    hide: bool,
    placeholder: bool,
    row_header: bool,
    style: crate::settings::TableStyle,
    /// The radius of a corner that meets one of the frame's.
    corner: Pixels,
}

impl HeadLook {
    pub(crate) fn from_flags(
        header_is_blank: bool,
        row_header: bool,
        is_read: bool,
        style: crate::settings::TableStyle,
        corner: Pixels,
    ) -> HeadLook {
        HeadLook {
            hide: header_is_blank && is_read,
            placeholder: header_is_blank && !is_read,
            row_header,
            style,
            corner,
        }
    }

    #[cfg(test)]
    pub(crate) fn of(source: &str, is_read: bool, style: crate::settings::TableStyle) -> HeadLook {
        let shape = marklore_core::table::Table::parse(source);
        Self::from_flags(
            shape.as_ref().is_some_and(|t| t.header_is_blank()),
            shape.as_ref().is_some_and(|t| t.first_column_is_row_header()),
            is_read,
            style,
            px(0.0),
        )
    }

    pub(crate) fn hides_header(&self) -> bool {
        self.hide
    }

    /// The header row's frame: the header background and its bottom rule,
    /// none of it for a hidden header, a dashed muted rule for a placeholder.
    pub(crate) fn header_row(&self, row: gpui::Div, has_body: bool, divider: gpui::Hsla) -> gpui::Div {
        use crate::settings::TableStyle;
        if self.hide {
            return row.h(px(0.0)).overflow_hidden();
        }
        let p = crate::theme::palette();
        let mut row = row;
        if !self.placeholder && !matches!(self.style, TableStyle::Plain) {
            row = row.bg(p.table_header_bg);
        }
        if matches!(self.style, TableStyle::Soft) {
            row = row.rounded_t(self.corner);
            if !has_body {
                row = row.rounded_b(self.corner);
            }
        }
        match (has_body, self.placeholder) {
            (_, true) => row.border_b_1().border_dashed().border_color(p.muted),
            (true, false) => row.border_b_1().border_color(divider),
            (false, false) => row,
        }
    }

    /// A body cell (`row` as written, 0 the header) of a row drawn as row
    /// `place.0` of `place.1` (the header included): a row-header cell takes
    /// the header background, rounded where it meets the frame's corners.
    pub(crate) fn body_cell(&self, cell: gpui::Div, row: usize, col: usize, place: Option<(usize, usize)>) -> gpui::Div {
        use crate::settings::TableStyle;
        if row == 0 || col != 0 || !self.row_header || matches!(self.style, TableStyle::Plain) {
            return cell;
        }
        let mut cell = cell.bg(crate::theme::palette().table_header_bg);
        if matches!(self.style, TableStyle::Soft) {
            if self.hide && place.is_some_and(|(shown, _)| shown == 1) {
                cell = cell.rounded_tl(self.corner);
            }
            if place.is_some_and(|(shown, rows)| shown + 1 == rows) {
                cell = cell.rounded_bl(self.corner);
            }
        }
        cell
    }
}

/// Whether the first cell of the header row (its cells' text, `None`
/// without one) shows `blank_header_hint`: a blank header while editing,
/// also on a table of the header row alone, unless the caret is in that row.
fn shows_blank_header_hint<'a>(is_read: bool, caret_in_header: bool, header: Option<impl Iterator<Item = &'a str>>) -> bool {
    !is_read && !caret_in_header && header.is_some_and(|mut h| h.all(|t| t.trim().is_empty()))
}

/// The hint in the first cell of a blank header row while editing, unless
/// the caret is in that row.
fn blank_header_hint(style: &TextStyle, pad: (Pixels, Pixels)) -> gpui::Div {
    div()
        .absolute()
        .left(pad.0)
        .top(pad.1)
        .text_size(style.size)
        .line_height(gpui::relative(style.line_height))
        .text_color(style.muted)
        .whitespace_nowrap()
        .child(marklore_core::i18n::t("空表头 · 阅读时隐藏"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_cell_rect_maps_non_contiguous_written_rows_in_display_order() {
        // Displayed order of body rows: written body 1 (row 2), written body 2 (row 3), written body 0 (row 1).
        let order = RowOrder::new(vec![1, 2, 0]);
        let rect = CellRect {
            table: TextPath::top(1),
            anchor: (2, 0), // shown row 1 (Alice)
            head: (3, 1),   // shown row 2 (Bob)
        };
        assert_eq!(selected_written_rows(&rect, Some(&order)), vec![2, 3]);
        assert!(cell_rect_contains(&rect, Some(&order), 2, 0));
        assert!(cell_rect_contains(&rect, Some(&order), 3, 1));
        assert!(!cell_rect_contains(&rect, Some(&order), 1, 0));

        // Drag from shown row 1 (written 2) to shown row 3 (written 1) covers written 2, 3, 1 in display order
        // (and when dragged up from shown 3 to shown 1, still outputs 2, 3, 1).
        let span = CellRect {
            table: TextPath::top(1),
            anchor: (1, 0), // shown row 3 (Charlie)
            head: (2, 1),   // shown row 1 (Alice)
        };
        assert_eq!(selected_written_rows(&span, Some(&order)), vec![2, 3, 1]);
        assert!(cell_rect_contains(&span, Some(&order), 3, 0));

        // Selection spanning shown 2 (written 3) to shown 3 (written 1) must NOT include shown 1 (written 2),
        // even though written 2 lies numerically between 1 and 3!
        let non_contig = CellRect {
            table: TextPath::top(1),
            anchor: (3, 0), // shown row 2
            head: (1, 1),   // shown row 3
        };
        assert_eq!(selected_written_rows(&non_contig, Some(&order)), vec![3, 1]);
        assert!(!cell_rect_contains(&non_contig, Some(&order), 2, 0));
    }

    #[test]
    fn blank_header_rule_holds_for_a_header_only_table() {
        use crate::settings::TableStyle;
        let only_head = "|   |   |\n| --- | --- |";
        assert!(HeadLook::of(only_head, true, TableStyle::Soft).hides_header());
        let editing = HeadLook::of(only_head, false, TableStyle::Soft);
        assert!(!editing.hides_header() && editing.placeholder);
        assert!(shows_blank_header_hint(false, false, Some(["", " "].into_iter())));
        assert!(!shows_blank_header_hint(true, false, Some(["", ""].into_iter())));
        assert!(!shows_blank_header_hint(false, true, Some(["", ""].into_iter())));
        assert!(!shows_blank_header_hint(false, false, Some(["A", ""].into_iter())));
        let named = HeadLook::of("| A | B |\n| --- | --- |", true, TableStyle::Soft);
        assert!(!named.hides_header() && !named.placeholder);
        // With body rows, as before.
        assert!(HeadLook::of("|   |   |\n| --- | --- |\n| a | b |", true, TableStyle::Grid).hides_header());
    }

    #[test]
    fn sorted_delete_clears_selection_when_sort_drops() {
        let non_contig = CellRect {
            table: TextPath::top(0),
            anchor: (3, 0),
            head: (1, 1),
        };
        assert_eq!(post_sorted_edit_selection(non_contig.clone(), true, false), None);
        assert_eq!(
            post_sorted_edit_selection(non_contig.clone(), true, true),
            Some(non_contig.clone())
        );
        assert_eq!(
            post_sorted_edit_selection(non_contig.clone(), false, false),
            Some(non_contig)
        );
    }

    #[test]
    fn sorted_paste_refuses_multi_row_and_fills_only_selected_rows() {
        let multi = marklore_core::Document::pasted_cells("| A | B |\n| --- | --- |\n| 1 | 2 |\n");
        assert!(is_multi_row_paste(multi.as_deref()));
        let single = marklore_core::Document::pasted_cells("| A | B |\n| --- | --- |\n");
        assert!(!is_multi_row_paste(single.as_deref()));
        assert!(!is_multi_row_paste(None));

        let mut doc = marklore_core::Document::open(
            "| Name | Score |\n| --- | --- |\n| Charlie | 3 |\n| Alice | 1 |\n| Bob | 2 |\n",
        );
        let order = RowOrder::new(vec![1, 2, 0]); // shown: row 2 (Alice), row 3 (Bob), row 1 (Charlie)
        let non_contig = CellRect {
            table: TextPath::top(0),
            anchor: (3, 0), // Bob
            head: (1, 1),   // Charlie
        };
        let fill = vec![vec![(
            vec![marklore_core::Inline::Text {
                text: "X".into(),
                marks: Default::default(),
            }],
            marklore_core::table::Align::None,
            false,
        )]];
        assert!(apply_sorted_selection_paste(&mut doc, &non_contig, &order, &fill));
        let texts = doc.cell_texts(&TextPath::top(0)).unwrap();
        let text = |r, c| texts.flat(r, c).unwrap().text;
        assert_eq!([text(1, 0), text(1, 1)], ["X", "X"]);
        assert_eq!([text(2, 0), text(2, 1)], ["Alice", "1"]);
        assert_eq!([text(3, 0), text(3, 1)], ["X", "X"]);
    }

    #[test]
    #[cfg(feature = "shot")]
    fn several_rows_pasted_into_a_sorted_table_say_why_they_stay_out() {
        let source = "| N | M |\n| --- | --- |\n| 3 | c |\n| 1 | a |\n| 2 | b |\n";
        let rows = "| A | B |\n| --- | --- |\n| x | y |\n";
        let mut cx = gpui::TestAppContext::single();
        for sorted in [true, false] {
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        if sorted {
                            e.sort_table(&TextPath::top(0), 0, cx);
                        }
                        e.caret = Caret { path: TextPath { cell: Some((1, 0)), ..TextPath::top(0) }, at: 0 };
                        e.paste_text(rows, cx);
                        assert_eq!(e.img_insert.toast.is_some(), sorted);
                        assert_eq!(e.doc.save() == source, sorted, "sorted: {sorted}");
                    });
                })
                .unwrap();
        }
    }

    /// Sorted by its first column the table shows 1, 2, 3, so the row shown
    /// last is the first one written.
    #[test]
    #[cfg(feature = "shot")]
    fn enter_in_the_last_shown_row_adds_a_row_at_the_end_as_written() {
        let source = "| N | M |\n| --- | --- |\n| 3 | c |\n| 1 | a |\n| 2 | b |\n";
        let mut cx = gpui::TestAppContext::single();
        for (sorted, last_shown) in [(true, 1), (false, 3)] {
            let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
            let window = cx.windows().last().copied().unwrap();
            window
                .update(&mut cx, |_, w, cx| {
                    ed.update(cx, |e, cx| {
                        e.set_mode(crate::modes::Mode::Edit, w, cx);
                        if sorted {
                            e.sort_table(&TextPath::top(0), 0, cx);
                            assert_eq!(e.sorted_order(&TextPath::top(0)).as_deref(), Some(&RowOrder::new(vec![1, 2, 0])));
                        }
                        e.caret = Caret { path: TextPath { cell: Some((last_shown, 1)), ..TextPath::top(0) }, at: 0 };
                        e.cell_below(cx);
                        assert_eq!(e.doc.save(), format!("{source}|   |   |\n"), "sorted: {sorted}");
                        assert_eq!(e.caret.path.cell, Some((4, 1)), "sorted: {sorted}");
                    });
                })
                .unwrap();
        }
    }

    /// Bold goes on when one selected cell lacks it and off when all have it;
    /// code likewise; each is one undo step and the cells stay selected.
    #[test]
    #[cfg(feature = "shot")]
    fn formats_toggle_over_the_whole_text_of_the_selected_cells() {
        use marklore_core::rules::FormatMark;
        let source = "| A | B |\n| --- | --- |\n| **x** | y |\n| z | w |\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    let rect = CellRect { table: TextPath::top(0), anchor: (1, 0), head: (1, 1) };
                    // Whether every letter of the cell has the mark.
                    let all = |e: &Editor, row: usize, col: usize, kind: FormatMark| {
                        let f = e.doc.flat(&in_cell(&TextPath::top(0), row, col)).unwrap();
                        !f.text.is_empty()
                            && (1..=f.text.len()).all(|at| {
                                let m = f.marks_at(at);
                                match kind {
                                    FormatMark::Strong => m.strong,
                                    FormatMark::Code => m.code,
                                    _ => unreachable!(),
                                }
                            })
                    };
                    e.select_cells(rect.clone(), cx);
                    e.toggle_format(FormatMark::Strong, cx);
                    assert!(all(e, 1, 0, FormatMark::Strong) && all(e, 1, 1, FormatMark::Strong));
                    assert!(!all(e, 2, 0, FormatMark::Strong));
                    assert_eq!(e.cells.sel, Some(rect.clone()));
                    e.toggle_format(FormatMark::Strong, cx);
                    assert!(!all(e, 1, 0, FormatMark::Strong) && !all(e, 1, 1, FormatMark::Strong));
                    assert_eq!(e.cells.sel, Some(rect.clone()));
                    e.toggle_code(cx);
                    assert!(all(e, 1, 0, FormatMark::Code) && all(e, 1, 1, FormatMark::Code));
                    assert_eq!(e.cells.sel, Some(rect.clone()));
                    e.undo(&crate::editor::Undo, w, cx);
                    assert!(!all(e, 1, 0, FormatMark::Code) && !all(e, 1, 1, FormatMark::Code));
                    e.undo(&crate::editor::Undo, w, cx);
                    e.undo(&crate::editor::Undo, w, cx);
                    assert_eq!(e.doc.save(), source);
                    assert_eq!(e.cells.sel, Some(rect));
                });
            })
            .unwrap();
    }

    /// Cells copied from Excel, whose HTML begins after the `<table>` tag,
    /// go cell by cell into the selected cells.
    #[test]
    #[cfg(feature = "shot")]
    fn cells_copied_from_excel_fill_the_selected_cells() {
        let source = "| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n";
        let html = "\r\n <col width=64 span=2>\r\n <tr height=20>\r\n  <td height=20>x</td>\r\n  <td>y</td>\r\n </tr>\r\n <tr height=20>\r\n  <td height=20>&nbsp;</td>\r\n  <td>z</td>\r\n </tr>\r\n";
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), source, &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    let rect = CellRect { table: TextPath::top(0), anchor: (1, 0), head: (2, 1) };
                    e.select_cells(rect.clone(), cx);
                    e.paste_html_or_text(Some(html), Some("x\ty\r\n\tz\r\n"), cx);
                    assert_eq!(e.doc.table_cells(&TextPath::top(0)), Some((3, 2)));
                    let texts = e.doc.cell_texts(&TextPath::top(0)).unwrap();
                    let rows = [0, 1, 2].map(|r| [0, 1].map(|c| texts.flat(r, c).unwrap().text));
                    assert_eq!(rows, [["A", "B"], ["x", "y"], ["", "z"]]);
                    assert_eq!(e.cells.sel, Some(rect));
                });
            })
            .unwrap();
    }

    #[test]
    fn char_offset_clamped_handles_cjk_mid_char_offset() {
        let text = "中文";
        assert_eq!(char_offset_clamped(text, 0), 0);
        assert_eq!(char_offset_clamped(text, 1), 0);
        assert_eq!(char_offset_clamped(text, 2), 0);
        assert_eq!(char_offset_clamped(text, 3), 1);
        assert_eq!(char_offset_clamped(text, 99), 2);
    }

    #[test]
    fn cell_rect_is_valid_checks_table_existence_and_bounds() {
        let rect = CellRect { table: TextPath::top(0), anchor: (1, 0), head: (2, 2) };
        assert!(!cell_rect_is_valid(&rect, None));
        assert!(!cell_rect_is_valid(&rect, Some((2, 3))));
        assert!(!cell_rect_is_valid(&rect, Some((3, 2))));
        assert!(cell_rect_is_valid(&rect, Some((3, 3))));
    }
}
