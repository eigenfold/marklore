//! Sorting a table's rows for viewing, as Electron's reading view does
//! (`src/table-sort.js`, `src/table-sort.css`): each header cell of a table
//! with a header row and body rows carries a `↕` button at its end; a click
//! on it shows the body rows ordered by that column (`↑`), a second the
//! other way (`↓`), a third in their own order again (`↕`). Only the button
//! sorts: the header text keeps its caret.
//!
//! Only the view changes. The Markdown is not rewritten and nothing enters
//! the undo history; the cells keep their own rows, so typing in a cell of a
//! sorted table edits that row. A table whose text changes is drawn again in
//! its own order, as Electron draws a changed table anew. While a table is
//! shown sorted, the arrows, Tab and Enter go through its rows in the order
//! shown, and cells can be selected across displayed rows and copied in the
//! displayed order.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, MouseButton, SharedString, div, px};
use marklore_core::edit::TextPath;
use marklore_core::tablesort::{Direction, SortedRows, cell_text, click};
use marklore_core::{Block, Document, RawKind};

use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::shell_style::space;
use crate::textblock::TextStyle;

/// A table's body rows in the order shown, and the place of each in it
/// (0: the first under the header). Read as a slice it is the order shown.
#[derive(Debug, Default, PartialEq)]
pub struct RowOrder {
    shown: Vec<usize>,
    place: Vec<usize>,
}

impl RowOrder {
    /// `shown` holds each of the rows `0..shown.len()` once.
    pub(crate) fn new(shown: Vec<usize>) -> Self {
        let mut place = vec![0; shown.len()];
        for (i, &row) in shown.iter().enumerate() {
            place[row] = i;
        }
        Self { shown, place }
    }

    /// `rows` body rows in the order written.
    pub(crate) fn written(rows: usize) -> Self {
        Self::new((0..rows).collect())
    }
}

impl std::ops::Deref for RowOrder {
    type Target = [usize];

    fn deref(&self) -> &[usize] {
        &self.shown
    }
}

/// How a table is shown sorted.
pub(crate) struct SortedTable {
    pub column: usize,
    pub direction: Direction,
    pub order: Rc<RowOrder>,
}

/// The tables shown sorted, by where they are, with the text they had when
/// sorted.
#[derive(Default)]
pub(crate) struct TableSorts {
    sorted: RefCell<HashMap<TextPath, (String, Rc<SortedTable>)>>,
    clicks: Cell<u64>,
}

impl TableSorts {
    /// Another number after each click on a sort button.
    pub(crate) fn clicks(&self) -> u64 {
        self.clicks.get()
    }
}

pub(crate) fn source_of<'a>(doc: &'a Document, table: &TextPath) -> Option<&'a str> {
    match doc.node(table) {
        Some(Block::Raw { kind: RawKind::Table, source }) => Some(source),
        _ => None,
    }
}

/// The row as written (0: the header) shown as row `shown`, the body rows
/// shown in `order`.
pub(crate) fn written_row(order: &RowOrder, shown: usize) -> usize {
    match shown.checked_sub(1) {
        Some(i) => order.get(i).map_or(shown, |r| r + 1),
        None => 0,
    }
}

/// Where row `row` as written (0: the header) is shown.
pub(crate) fn shown_row(order: &RowOrder, row: usize) -> usize {
    match row.checked_sub(1) {
        Some(r) => order.place.get(r).map_or(row, |i| i + 1),
        None => 0,
    }
}

fn cell_hash(table: &TextPath, column: usize) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    table.hash(&mut h);
    column.hash(&mut h);
    h.finish() as usize
}

pub(crate) fn cell_group(table: &TextPath, column: usize) -> SharedString {
    format!("table-header-cell-{}", cell_hash(table, column)).into()
}

impl Editor {
    /// How the table at `table` is shown sorted, if it is: when its text is
    /// still what was sorted, where it is or where it was before blocks
    /// before it came or went.
    pub(crate) fn sorted_rows(&self, table: &TextPath) -> Option<Rc<SortedTable>> {
        let mut sorts = self.table_sorts.sorted.borrow_mut();
        if sorts.is_empty() {
            return None;
        }
        let source = source_of(&self.doc, table)?;
        if let Some((s, rows)) = sorts.get(table) {
            if s == source {
                return Some(rows.clone());
            }
        }
        let moved = sorts
            .iter()
            .find(|(p, (s, _))| s == source && source_of(&self.doc, p) != Some(s.as_str()))
            .map(|(_, (_, rows))| rows.clone());
        if moved.is_none() {
            // Its text changed: from now on it is shown in its own order, an
            // undo back to the sorted text included (Electron draws it anew).
            sorts.remove(table);
        }
        moved
    }

    /// The body rows of the table at `table` in the order shown, if sorted.
    pub(crate) fn sorted_order(&self, table: &TextPath) -> Option<Rc<RowOrder>> {
        self.sorted_rows(table).map(|s| Rc::clone(&s.order))
    }

    /// A click on the sort button of column `column` of the table at
    /// `table` (`sortTable`).
    pub(crate) fn sort_table(&mut self, table: &TextPath, column: usize, cx: &mut Context<Self>) {
        let Some(source) = source_of(&self.doc, table).map(str::to_string) else { return };
        let Some(grid) = marklore_core::cell::grid(&source) else { return };
        if grid.cells.len() < 2 || column >= grid.table.width() {
            return;
        }
        let body: Vec<Vec<String>> = grid.cells[1..].iter().map(|row| row.iter().map(|c| cell_text(c)).collect()).collect();
        let now = self.sorted_rows(table).map(|s| (s.column, s.direction));
        // Tables changed since they were sorted are shown in their own order
        // again; this one is kept at its place now.
        let doc = &self.doc;
        self.table_sorts.sorted.borrow_mut().retain(|p, (s, _)| p != table && source_of(doc, p) == Some(s.as_str()));
        if let Some(SortedRows { column, direction, order }) = click(&body, now, column) {
            let sorted = SortedTable { column, direction, order: Rc::new(RowOrder::new(order)) };
            self.table_sorts.sorted.borrow_mut().insert(table.clone(), (source, Rc::new(sorted)));
        }
        self.table_sorts.clicks.set(self.table_sorts.clicks.get() + 1);
        // Cells selected across rows would no longer be one block of cells.
        if self.cells.sel.as_ref().is_some_and(|s| s.table == *table) {
            self.cells.sel = None;
        }
        cx.notify();
    }
}

/// The sort button at the end of header cell `column` of the table at
/// `table` (`.table-sort`), shown `direction`.
pub(crate) fn sort_button(
    editor: Entity<Editor>,
    table: TextPath,
    column: usize,
    direction: Direction,
    paint_rev: u64,
    _style: &TextStyle,
) -> AnyElement {
    let p = crate::theme::palette();
    let id = cell_hash(&table, column);
    let group = cell_group(&table, column);
    let sort_icon = match direction {
        Direction::None => Icon::SortNeutral,
        Direction::Ascending => Icon::SortAsc,
        Direction::Descending => Icon::SortDesc,
    };
    let icon_color = if direction == Direction::None { p.muted } else { p.accent };
    let mut button = icons::compact_icon_box(("table-sort", id), sort_icon, icon_color)
        .tab_index(0)
        .cursor_pointer()
        .tooltip(crate::tooltip::Tooltip::text(marklore_core::i18n::t("点击切换：升序 → 降序 → 原始顺序")))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            // Not a caret in the header text.
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, _, cx| {
            editor.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(paint_rev) {
                    e.sort_table(&table, column, cx);
                }
            });
        });

    button = if direction == Direction::None {
        button
            .opacity(0.0)
            .group_hover(group, |s| s.opacity(1.0))
            .focus(|s| s.opacity(1.0))
            .hover(move |s| s.bg(p.hover).opacity(1.0))
    } else {
        button.bg(p.accent_soft).hover(move |s| s.bg(p.accent_soft))
    };

    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(space::INSET_HAIR))
        .flex()
        .items_center()
        .child(button)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_map_between_written_and_shown() {
        let order = RowOrder::new(vec![2, 0, 1]);
        assert_eq!(written_row(&order, 0), 0);
        assert_eq!(written_row(&order, 1), 3);
        assert_eq!(written_row(&order, 3), 2);
        assert_eq!(shown_row(&order, 3), 1);
        assert_eq!(shown_row(&order, 1), 2);
        assert_eq!(shown_row(&RowOrder::default(), 2), 2);
    }

    /// Both ways are one lookup, whatever the number of rows.
    #[test]
    fn a_long_order_reads_the_same_both_ways() {
        let order = RowOrder::new((0..1000).rev().collect());
        assert_eq!(&order[..3], &[999, 998, 997]);
        for shown in 0..=1000 {
            assert_eq!(shown_row(&order, written_row(&order, shown)), shown);
        }
        assert_eq!(shown_row(&RowOrder::written(3), 2), 2);
    }
}
