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
//! its own order, as Electron draws a changed table anew; one that moves in
//! the note stays sorted (`TableSorts::follow`). While a table is
//! shown sorted, the arrows, Tab and Enter go through its rows in the order
//! shown, and cells can be selected across displayed rows and copied in the
//! displayed order.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, MouseButton, SharedString, div, px};
use marklore_core::edit::TextPath;
use marklore_core::slug::walk_blocks;
use marklore_core::tablesort::{Direction, SortedRows, cell_text, click};
use marklore_core::{Block, Document, RawKind};

use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::shell_style::space;
use crate::textblock::TextStyle;

/// Row numbers read one at a time, so that the tests count the ones read.
mod rows {
    #[derive(Debug, Default, PartialEq)]
    pub(super) struct Rows(Vec<usize>);

    #[cfg(test)]
    thread_local! {
        static READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn count() {
        #[cfg(test)]
        READ.set(READ.get() + 1);
    }

    /// The row numbers read since the last call.
    #[cfg(test)]
    pub(super) fn take_read() -> usize {
        READ.take()
    }

    impl Rows {
        pub(super) fn new(rows: Vec<usize>) -> Self {
            Self(rows)
        }

        pub(super) fn len(&self) -> usize {
            self.0.len()
        }

        pub(super) fn get(&self, at: usize) -> Option<usize> {
            count();
            self.0.get(at).copied()
        }

        pub(super) fn iter(&self) -> impl Iterator<Item = &usize> {
            self.0.iter().inspect(|_| count())
        }
    }
}

/// A table's body rows in the order shown, and the place of each in it
/// (0: the first under the header).
#[derive(Debug, Default, PartialEq)]
pub struct RowOrder {
    shown: rows::Rows,
    place: rows::Rows,
}

impl RowOrder {
    /// `shown` holds each of the rows `0..shown.len()` once.
    pub(crate) fn new(shown: Vec<usize>) -> Self {
        let mut place = vec![0; shown.len()];
        for (i, &row) in shown.iter().enumerate() {
            place[row] = i;
        }
        Self { shown: rows::Rows::new(shown), place: rows::Rows::new(place) }
    }

    /// `rows` body rows in the order written.
    pub(crate) fn written(rows: usize) -> Self {
        Self::new((0..rows).collect())
    }

    pub(crate) fn len(&self) -> usize {
        self.shown.len()
    }

    /// The rows in the order shown.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &usize> {
        self.shown.iter()
    }
}

/// How a table is shown sorted.
pub(crate) struct SortedTable {
    pub column: usize,
    pub direction: Direction,
    pub order: Rc<RowOrder>,
}

/// A table shown sorted, with the text it had when sorted, and which of the
/// tables of that text in the note it is, counted from 0, of how many.
struct Sort {
    text: String,
    nth: usize,
    of: usize,
    rows: Rc<SortedTable>,
}

/// The tables shown sorted, by where they are.
#[derive(Default)]
pub(crate) struct TableSorts {
    sorted: HashMap<TextPath, Sort>,
    version: u64,
}

impl TableSorts {
    /// Another number after each change of how a table is sorted.
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    /// Called with each new revision of the note (`Editor::bump_rev`): a sort
    /// stays with its table while that has the text that was sorted. As many
    /// tables of that text as before are the same ones, in the same order.
    /// With more or fewer nothing tells which of them was sorted, and their
    /// sorts end; an undo does not bring them back (Electron draws a changed
    /// table anew).
    pub(crate) fn follow(&mut self, doc: &Document) {
        if self.sorted.is_empty() {
            return;
        }
        let sorted: Vec<_> = std::mem::take(&mut self.sorted).into_iter().collect();
        let tables = tables_of(doc, sorted.iter().map(|(_, sort)| sort.text.as_str()));
        let mut changed = false;
        for ((path, sort), mut tables) in sorted.into_iter().zip(tables) {
            if tables.len() != sort.of {
                changed = true;
                continue;
            }
            let now = tables.swap_remove(sort.nth);
            changed |= now != path;
            self.sorted.insert(now, sort);
        }
        if changed {
            self.version += 1;
        }
    }

    /// Shows the table at `path`, whose text is `text`, sorted as `rows`, or
    /// in its own order.
    fn set(&mut self, doc: &Document, path: &TextPath, text: String, rows: Option<SortedTable>) {
        self.sorted.remove(path);
        if let Some(rows) = rows {
            let tables = tables_of(doc, [text.as_str()].into_iter()).remove(0);
            if let Some(nth) = tables.iter().position(|at| at == path) {
                self.sorted.insert(path.clone(), Sort { text, nth, of: tables.len(), rows: Rc::new(rows) });
            }
        }
        self.version += 1;
    }
}

#[cfg(test)]
thread_local! {
    /// The blocks `tables_of` looked at.
    static LOOKED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where the tables written as each of `texts` are, in the order of the note,
/// from going through it once.
fn tables_of<'a>(doc: &Document, texts: impl Iterator<Item = &'a str>) -> Vec<Vec<TextPath>> {
    let mut tables: Vec<_> = texts.map(|text| (text, Vec::new())).collect();
    walk_blocks(doc, |path, block, _| {
        #[cfg(test)]
        LOOKED_AT.set(LOOKED_AT.get() + 1);
        if let Block::Raw { kind: RawKind::Table, source } = block {
            for (_, at) in tables.iter_mut().filter(|(text, _)| source == text) {
                at.push(path.clone());
            }
        }
        None::<()>
    });
    tables.into_iter().map(|(_, at)| at).collect()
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
        Some(i) => order.shown.get(i).map_or(shown, |r| r + 1),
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
    /// How the table at `table` is shown sorted, if it is.
    pub(crate) fn sorted_rows(&self, table: &TextPath) -> Option<Rc<SortedTable>> {
        self.table_sorts.sorted.get(table).map(|sort| Rc::clone(&sort.rows))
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
        let sorted = click(&body, now, column).map(|SortedRows { column, direction, order }| SortedTable {
            column,
            direction,
            order: Rc::new(RowOrder::new(order)),
        });
        self.table_sorts.set(&self.doc, table, source, sorted);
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
        assert_eq!(order.iter().copied().take(3).collect::<Vec<_>>(), [999, 998, 997]);
        for shown in 0..=1000 {
            assert_eq!(shown_row(&order, written_row(&order, shown)), shown);
        }
        assert_eq!(shown_row(&RowOrder::written(3), 2), 2);
        for rows in [10, 1000] {
            let order = RowOrder::new((0..rows).rev().collect());
            for row in [1, rows / 2, rows] {
                rows::take_read();
                written_row(&order, row);
                assert_eq!(rows::take_read(), 1, "row shown {row} of {rows}");
                shown_row(&order, row);
                assert_eq!(rows::take_read(), 1, "row written {row} of {rows}");
            }
        }
    }

    const NAMES: &str = "| N |\n| --- |\n| c |\n| a |\n| b |\n";
    const OTHER: &str = "| M |\n| --- |\n| z |\n| x |\n| y |\n";

    /// Shows the table at block `at` sorted.
    fn sort_names(sorts: &mut TableSorts, doc: &Document, at: usize) {
        let path = TextPath::top(at);
        let text = source_of(doc, &path).expect("the table").to_string();
        let rows = SortedTable { column: 0, direction: Direction::Ascending, order: Rc::new(RowOrder::new(vec![1, 2, 0])) };
        sorts.set(doc, &path, text, Some(rows));
    }

    /// The tables shown sorted once the note is `doc`.
    fn sorted(doc: &Document, sorts: &mut TableSorts) -> Vec<TextPath> {
        sorts.follow(doc);
        let mut paths: Vec<_> = sorts.sorted.keys().cloned().collect();
        paths.sort();
        paths
    }

    /// A sort goes where its table goes, into another block too, and away
    /// with the text that was sorted.
    #[test]
    fn a_sort_follows_its_table() {
        let doc = Document::open(&format!("Text\n\n{NAMES}"));
        let mut sorts = TableSorts::default();
        sort_names(&mut sorts, &doc, 1);
        assert_eq!(sorted(&doc, &mut sorts), [TextPath::top(1)]);
        assert_eq!(sorts.version(), 1);
        // Another table at its old place, before and after its new one.
        assert_eq!(sorted(&Document::open(&format!("{NAMES}\n{OTHER}")), &mut sorts), [TextPath::top(0)]);
        assert_eq!(sorted(&Document::open(&format!("{OTHER}\n{NAMES}")), &mut sorts), [TextPath::top(1)]);
        assert_eq!(sorts.version(), 3);
        let quoted = Document::open(&format!("> {}\n", NAMES.trim_end().replace('\n', "\n> ")));
        let inside = TextPath { steps: vec![marklore_core::edit::Step::Quote(0)], ..TextPath::top(0) };
        assert_eq!(sorted(&quoted, &mut sorts), [inside]);
        assert!(sorted(&Document::open(OTHER), &mut sorts).is_empty());
        assert_eq!(sorts.version(), 5);
    }

    /// Of two tables with the same text, the one that was sorted is sorted.
    #[test]
    fn a_sort_does_not_go_to_a_table_of_the_same_text() {
        let both = Document::open(&format!("{NAMES}\n{NAMES}"));
        for at in [0, 1] {
            let mut sorts = TableSorts::default();
            sort_names(&mut sorts, &both, at);
            // With a paragraph before them both have another place.
            assert_eq!(sorted(&Document::open(&format!("Text\n\n{NAMES}\n{NAMES}")), &mut sorts), [TextPath::top(at + 1)]);
            assert_eq!(sorted(&both, &mut sorts), [TextPath::top(at)]);
            // A letter in either, either deleted or a copy pasted: which one
            // was sorted is not known then, and neither is, nor after an undo.
            for changed in [
                format!("{OTHER}\n{NAMES}"),
                format!("{NAMES}\n{OTHER}"),
                NAMES.to_string(),
                format!("{NAMES}\n{NAMES}\n{NAMES}"),
            ] {
                sort_names(&mut sorts, &both, at);
                assert_eq!(sorted(&both, &mut sorts), [TextPath::top(at)]);
                let version = sorts.version();
                assert!(sorted(&Document::open(&changed), &mut sorts).is_empty(), "{changed}");
                assert_eq!(sorts.version(), version + 1);
                assert!(sorted(&both, &mut sorts).is_empty(), "{changed}");
            }
        }
    }

    /// Two tables of one text both sorted, and one of another text: each
    /// keeps its own sort, and following them goes through the note once.
    #[test]
    fn all_sorts_follow_in_one_pass() {
        let mut sorts = TableSorts::default();
        LOOKED_AT.set(0);
        assert!(sorted(&Document::open(NAMES), &mut sorts).is_empty());
        assert_eq!(LOOKED_AT.get(), 0);
        let doc = Document::open(&format!("{NAMES}\n{NAMES}\n{OTHER}"));
        for at in 0..3 {
            sort_names(&mut sorts, &doc, at);
        }
        let moved = Document::open(&format!("Text\n\n{NAMES}\n{NAMES}\n{OTHER}"));
        LOOKED_AT.set(0);
        assert_eq!(sorted(&moved, &mut sorts), [1, 2, 3].map(TextPath::top));
        assert_eq!(LOOKED_AT.get(), moved.blocks.len());
    }

    /// A sorted table moves up and another takes its place: what is drawn is
    /// what the arrow keys and copying go by, for both tables.
    #[test]
    #[cfg(feature = "shot")]
    fn a_sorted_table_that_moved_is_drawn_and_read_in_one_order() {
        let mut cx = gpui::TestAppContext::single();
        let ed = crate::editor::state_tests::test_editor_in_window("a.md".into(), &format!("Text\n\n{NAMES}"), &mut cx, |_, _| {});
        let window = cx.windows().last().copied().unwrap();
        let draw = |cx: &mut gpui::TestAppContext| {
            window
                .update(cx, |_, w, cx| {
                    ed.update(cx, |_, cx| cx.notify());
                    w.refresh();
                    w.draw(cx).clear(cx);
                })
                .unwrap();
        };
        window
            .update(&mut cx, |_, w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.sort_table(&TextPath::top(1), 0, cx);
                });
            })
            .unwrap();
        draw(&mut cx);
        cx.update(|cx| ed.update(cx, |e, cx| e.apply_document_text(format!("{NAMES}\n{OTHER}"), true, cx)));
        draw(&mut cx);
        draw(&mut cx);
        cx.update(|cx| {
            ed.update(cx, |e, cx| {
                let drawn: HashMap<TextPath, Vec<usize>> =
                    e.table_hits.tables().into_iter().map(|(path, b)| (path, b.order.iter().copied().collect())).collect();
                assert_eq!(drawn.get(&TextPath::top(0)), Some(&vec![1, 2, 0]));
                assert_eq!(drawn.get(&TextPath::top(1)), Some(&vec![0, 1, 2]));
                assert_eq!(e.sorted_order(&TextPath::top(0)).as_deref(), Some(&RowOrder::new(vec![1, 2, 0])));
                assert!(e.sorted_order(&TextPath::top(1)).is_none());
                let rect = marklore_core::cell::CellRect { table: TextPath::top(0), anchor: (2, 0), head: (1, 0) };
                e.select_cells(rect, cx);
                let copied = e.copied_selection().expect("cells copied");
                let at = |name: &str| copied.find(name).unwrap_or_else(|| panic!("{name} in {copied:?}"));
                assert!(at("a") < at("b") && at("b") < at("c"), "{copied:?}");
            });
        });
    }
}
