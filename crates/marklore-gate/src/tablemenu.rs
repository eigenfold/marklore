//! The context menu's table entries, as the Electron editor's
//! (`src/rich/menu.js` `onMenu`): on a table, rows above or below, columns
//! left or right, the column's alignment, deleting the row, the column or the
//! table; elsewhere, inserting a table. The edits themselves and how the
//! table is written back are `marklore_core::table`.
//!
//! The gate draws a table read-only (`rawdraw.rs`) and has no caret inside
//! its cells, so the entries act on the cell under the right-click
//! (`rawdraw::TableHits`), and after an edit the caret goes next to the table
//! (the start of the text after it, else the end of the text before), where
//! Electron's stays in the cell. The view does not move for it.

use gpui::Context;
use marklore_core::cell::CellRect;
use marklore_core::edit::{Caret, Landing, TextPath};
use marklore_core::table::{Align, TableEdit};
use marklore_core::{Block, Entry};

use crate::ctxmenu::{CtxAction, MenuEntry};
use crate::editor::Editor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAction {
    RowAbove,
    RowBelow,
    ColumnLeft,
    ColumnRight,
    AlignLeft,
    AlignCenter,
    AlignRight,
    DeleteRow,
    DeleteColumn,
    DeleteTable,
    InsertTable,
}

impl TableAction {
    /// The entry's id, label, and its name in scripts.
    fn names(self) -> (&'static str, &'static str, &'static str) {
        use marklore_core::i18n::t;
        match self {
            TableAction::RowAbove => ("ctx-row-above", t("上方插入行"), "row-above"),
            TableAction::RowBelow => ("ctx-row-below", t("下方插入行"), "row-below"),
            TableAction::ColumnLeft => ("ctx-column-left", t("左侧插入列"), "column-left"),
            TableAction::ColumnRight => ("ctx-column-right", t("右侧插入列"), "column-right"),
            TableAction::AlignLeft => ("ctx-align-left", t("这一列左对齐"), "align-left"),
            TableAction::AlignCenter => ("ctx-align-center", t("这一列居中"), "align-center"),
            TableAction::AlignRight => ("ctx-align-right", t("这一列右对齐"), "align-right"),
            TableAction::DeleteRow => ("ctx-delete-row", t("删除这一行"), "delete-row"),
            TableAction::DeleteColumn => ("ctx-delete-column", t("删除这一列"), "delete-column"),
            TableAction::DeleteTable => ("ctx-delete-table", t("删除表格"), "delete-table"),
            TableAction::InsertTable => ("ctx-insert-table", t("插入表格"), "insert-table"),
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn alias(self) -> &'static str {
        self.names().2
    }

    fn edit(self) -> Option<TableEdit> {
        Some(match self {
            TableAction::RowAbove => TableEdit::AddRowBefore,
            TableAction::RowBelow => TableEdit::AddRowAfter,
            TableAction::ColumnLeft => TableEdit::AddColumnBefore,
            TableAction::ColumnRight => TableEdit::AddColumnAfter,
            TableAction::AlignLeft => TableEdit::AlignColumn(Align::Left),
            TableAction::AlignCenter => TableEdit::AlignColumn(Align::Center),
            TableAction::AlignRight => TableEdit::AlignColumn(Align::Right),
            TableAction::DeleteRow => TableEdit::DeleteRow,
            TableAction::DeleteColumn => TableEdit::DeleteColumn,
            TableAction::DeleteTable | TableAction::InsertTable => return None,
        })
    }
}

/// What the table entries act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableSpot {
    /// The cell right-clicked (row 0 is the header row).
    Cell { path: TextPath, row: usize, col: usize },
    /// A new table goes at/after the caret or selection path.
    After(TextPath),
}

/// Table context-menu entries grouped into compact submenus so the top-level
/// menu has at most 3 dividers, plus `插入表格` outside tables.
pub fn table_entries(in_table: bool, editable: bool, composing: bool) -> Vec<MenuEntry> {
    use TableAction::*;
    let item = |a: TableAction| {
        let (id, label, _) = a.names();
        MenuEntry::Item {
            id,
            label,
            shortcut: "",
            action: CtxAction::Table(a),
            disabled: !editable || composing,
        }
    };
    if !in_table {
        return vec![item(InsertTable)];
    }
    let disabled = !editable || composing;
    vec![
        MenuEntry::Submenu {
            id: "ctx-table-rows-cols",
            label: marklore_core::i18n::t("行与列"),
            items: vec![
                item(RowAbove),
                item(RowBelow),
                item(ColumnLeft),
                item(ColumnRight),
                MenuEntry::Separator,
                item(DeleteRow),
                item(DeleteColumn),
            ],
            disabled,
        },
        MenuEntry::Submenu {
            id: "ctx-table-align",
            label: marklore_core::i18n::t("列对齐"),
            items: vec![item(AlignLeft), item(AlignCenter), item(AlignRight)],
            disabled,
        },
        item(DeleteTable),
    ]
}

/// The menu with the table entries put after the link entries (Electron's
/// place) and before cut, copy, paste and select all, after a line.
pub fn with_table_entries(mut items: Vec<MenuEntry>, in_table: bool, editable: bool, composing: bool) -> Vec<MenuEntry> {
    let at = items
        .iter()
        .position(|e| matches!(e, MenuEntry::Item { action: CtxAction::Cut, .. }))
        .unwrap_or(items.len());
    let mut block = table_entries(in_table, editable, composing);
    block.push(MenuEntry::Separator);
    items.splice(at..at, block);
    items
}

/// Remaps cell selection, caret, and anchor after a `TableEdit` on `table`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn remap_after_table_edit(
    table: &TextPath,
    edit: TableEdit,
    row: usize,
    col: usize,
    new_rows: usize,
    new_cols: usize,
    prev_sel: Option<&CellRect>,
    prev_caret: &Caret,
    prev_anchor: Option<&Caret>,
    sort_dropped: bool,
    cell_len: impl Fn(usize, usize) -> usize,
) -> (Option<CellRect>, Caret, Option<Caret>) {
    let max_r = new_rows.saturating_sub(1);
    let max_c = new_cols.saturating_sub(1);
    let cell_path = |r: usize, c: usize| TextPath {
        cell: Some((r.min(max_r), c.min(max_c))),
        ..table.clone()
    };
    let same_table = |p: &TextPath| {
        p.cell.is_some() && p.block == table.block && p.steps == table.steps
    };
    let remap_coord = |(r, c): (usize, usize)| -> Option<(usize, usize)> {
        match edit {
            TableEdit::AlignColumn(_) => Some((r.min(max_r), c.min(max_c))),
            TableEdit::AddRowBefore => Some((if r >= row { (r + 1).min(max_r) } else { r }, c.min(max_c))),
            TableEdit::AddRowAfter => Some((if r > row { (r + 1).min(max_r) } else { r }, c.min(max_c))),
            TableEdit::AddColumnBefore => Some((r.min(max_r), if c >= col { (c + 1).min(max_c) } else { c })),
            TableEdit::AddColumnAfter => Some((r.min(max_r), if c > col { (c + 1).min(max_c) } else { c })),
            TableEdit::DeleteRow => {
                if r == row {
                    None
                } else {
                    Some((if r > row { r - 1 } else { r }.min(max_r), c.min(max_c)))
                }
            }
            TableEdit::DeleteColumn => {
                if c == col {
                    None
                } else {
                    Some((r.min(max_r), if c > col { c - 1 } else { c }.min(max_c)))
                }
            }
        }
    };
    let fallback_coord = match edit {
        TableEdit::AddRowBefore => ((row + 1).min(max_r), col.min(max_c)),
        TableEdit::AddColumnBefore => (row.min(max_r), (col + 1).min(max_c)),
        _ => (row.min(max_r), col.min(max_c)),
    };

    if let Some(sel) = prev_sel.filter(|s| s.table == *table) {
        let deleted_sel = match edit {
            TableEdit::DeleteRow => sel.rows().contains(&row),
            TableEdit::DeleteColumn => sel.cols().contains(&col),
            _ => false,
        };
        if deleted_sel || sort_dropped {
            return (None, Caret { path: cell_path(fallback_coord.0, fallback_coord.1), at: 0 }, None);
        }
        if let (Some(anchor), Some(head)) = (remap_coord(sel.anchor), remap_coord(sel.head)) {
            let next_sel = CellRect { table: table.clone(), anchor, head };
            let head_path = next_sel.cell(head);
            return (Some(next_sel), Caret { path: head_path, at: 0 }, None);
        }
    }

    if same_table(&prev_caret.path)
        && let Some((cr, cc)) = prev_caret.path.cell
    {
        if let Some((nr, nc)) = remap_coord((cr, cc)) {
            let len = cell_len(nr, nc);
            let next_path = cell_path(nr, nc);
            let next_caret = Caret { path: next_path.clone(), at: prev_caret.at.min(len) };
            let next_anchor = prev_anchor
                .filter(|a| a.path == prev_caret.path)
                .map(|a| Caret { path: next_path, at: a.at.min(len) });
            return (None, next_caret, next_anchor);
        }
        let target = match edit {
            TableEdit::DeleteRow => (row.min(max_r), cc.min(max_c)),
            TableEdit::DeleteColumn => (cr.min(max_r), col.min(max_c)),
            _ => fallback_coord,
        };
        return (None, Caret { path: cell_path(target.0, target.1), at: 0 }, None);
    }

    (None, Caret { path: cell_path(fallback_coord.0, fallback_coord.1), at: 0 }, None)
}

/// Validated table paste prepared during preflight, bound to the document
/// revision it was built from.
pub(crate) struct PreparedTablePaste {
    doc: marklore_core::Document,
    caret: Caret,
    doc_rev: u64,
}

/// Result of preflighting a Markdown table paste before mutating the editor.
pub(crate) enum TablePastePreflight {
    NotHandled,
    Prepared(PreparedTablePaste),
    Refused,
}

impl Editor {
    /// Validate a Markdown table paste before the editor changes the note
    /// or starts an undo step. Returns the prepared document and caret on
    /// acceptance so the shared paste path can commit them directly.
    pub(crate) fn preflight_table_paste(&mut self, text: &str, cx: &mut Context<Self>) -> TablePastePreflight {
        if !text.contains('|')
            || !marklore_core::read::parse_blocks(text).iter().any(marklore_core::merge::contains_table)
        {
            return TablePastePreflight::NotHandled;
        }
        let Some((trial, caret)) = self.table_paste_trial(text) else {
            return TablePastePreflight::NotHandled;
        };
        let doc_rev = self.doc_rev();
        if let Some((doc, caret)) = trial.prepare_table_paste(&self.doc, &caret, text) {
            return TablePastePreflight::Prepared(PreparedTablePaste { doc, caret, doc_rev });
        }
        self.show_toast(marklore_core::i18n::t("无法在此处粘贴表格。"), cx);
        TablePastePreflight::Refused
    }

    /// Commit a preflighted table paste if it was built from the live document
    /// revision, keeping the open raw block ID from the live document.
    pub(crate) fn commit_prepared_table_paste(&mut self, prepared: &mut Option<PreparedTablePaste>) -> bool {
        let Some(ready) = prepared.take().filter(|p| p.doc_rev == self.doc_rev()) else {
            return false;
        };
        let open = self.doc.open_raw_block_id();
        self.doc = ready.doc;
        self.doc.set_open_raw_block_id(open);
        self.caret = ready.caret;
        true
    }

    /// Resolve the same replacement or gap as the live paste, on a trial document.
    fn table_paste_trial(&self, text: &str) -> Option<(marklore_core::Document, Caret)> {
        let node = self.node_selection();
        let cell_paste = node.is_none() && self.caret.path.cell.is_some();
        if node.is_none()
            && (self.cells.sel.as_ref().is_some_and(|sel| {
                crate::tablecell::cell_rect_is_valid(sel, self.doc.table_cells(&sel.table))
            }) || cell_paste && marklore_core::Document::pasted_cells(text).is_some())
        {
            // These pastes fill cells in the existing table.
            return None;
        }

        let mut trial = self.doc.clone();
        let caret = match node {
            Some(Some(path)) => trial.clear_node(path),
            Some(None) => {
                trial.blocks = vec![Entry::new(Block::empty_paragraph(), None)];
                Caret { path: TextPath::top(0), at: 0 }
            }
            None => {
                if let Some((block, after)) = self.quote_gap.filter(|_| !cell_paste) {
                    trial.insert_paragraph_beside_quote(block, after)
                } else if let Some((path, after)) = self.block_gap.as_ref().filter(|(p, _)| !cell_paste && *p == self.caret.path) {
                    trial.insert_paragraph_beside_block(path, *after)
                } else if let Some(range) = self.selection_range() {
                    match trial.delete_selection(&range) {
                        Landing::Caret(caret) => caret,
                        Landing::Node(path) if trial.is_joinable_text(&path) => Caret { path, at: 0 },
                        Landing::Node(path) => trial.insert_paragraph_beside_block(&path, false),
                    }
                } else if !cell_paste && self.caret_in_closed_block() {
                    return None;
                } else {
                    self.caret.clone()
                }
            }
        };
        let path = &caret.path;
        if !cell_paste && (path.cell.is_some() || trial.is_code(path) || trial.is_frontmatter(path)
            || trial.is_math_display(path) || trial.is_local_raw_block(path))
        {
            return None;
        }
        Some((trial, caret))
    }

    /// The context menu with its table entries, and what they act on: the
    /// block the menu was opened on (`hit`, where the right-click landed,
    /// even inside a selection spanning other blocks), else the selection's
    /// or the caret's.
    pub(crate) fn with_table_entries(
        &self,
        items: Vec<MenuEntry>,
        cell: Option<(TextPath, usize, usize)>,
        hit: Option<&TextPath>,
    ) -> (Vec<MenuEntry>, Option<TableSpot>) {
        let items = with_table_entries(items, cell.is_some(), self.editable, self.marked.is_some());
        let spot = match cell {
            Some((path, row, col)) => TableSpot::Cell { path, row, col },
            None => TableSpot::After(hit.cloned().unwrap_or_else(|| {
                self.sel().map_or_else(|| self.caret.path.clone(), |(from, _)| from.path)
            })),
        };
        (items, Some(spot))
    }

    /// A new table written as `source` right after the menu's block
    /// (`spot_path`) in that block's own container, whatever the caret or
    /// the selection is now, replacing nothing; one undo step, the caret in
    /// its first cell. Returns the original path on refusal, so the
    /// size form's cell selection also does nothing.
    pub(crate) fn place_new_table(&mut self, source: String, spot_path: &TextPath, cx: &mut Context<Self>) -> TextPath {
        let block = marklore_core::Block::raw(source, marklore_core::RawKind::Table);
        let mut trial = self.doc.clone();
        let Some(path) = trial.place_block_after(spot_path, block) else {
            return spot_path.clone();
        };
        self.cells.sel = None;
        self.cells.press = None;
        self.anchor = None;
        let mut before = self.snapshot();
        // Settling an inline formula discards its source-edit history.
        before.inline_source = None;
        self.push_undo(before);
        self.doc.blocks = trial.blocks;
        self.caret = Caret { path: TextPath { cell: Some((0, 0)), ..path.clone() }, at: 0 };
        self.table_edited(spot_path.block, spot_path.block + 1, cx);
        path
    }

    /// The table picker of the context menu chose a shape (`None`:
    /// `自定义尺寸…`, which opens the size form).
    pub(crate) fn insert_table_from_ctx(
        &mut self,
        shape: Option<crate::editor::toolbar::markdown::TableShape>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let spot = self.ctx_menu.as_ref().and_then(|m| m.table_spot.clone());
        self.close_ctx_menu(true, window, cx);
        let Some(shape) = shape else {
            // The size form then inserts after the menu's block, like the grid,
            // and replaces no selection (a rule or display math under the caret too).
            if let Some(TableSpot::After(spot_path)) = spot {
                self.open_table_form_at(spot_path, window, cx);
            }
            return;
        };
        let (Some(TableSpot::After(spot_path)), Some(new)) = (spot, crate::editor::toolbar::markdown::table(shape, "\n")) else {
            return;
        };
        if !self.editable || self.marked.is_some() {
            return;
        }
        let path = self.place_new_table(new.markdown.clone(), &spot_path, cx);
        if path != spot_path {
            self.select_new_table(&path, &new);
            cx.notify();
        }
    }

    /// Runs a table entry: one undo step; `false` when nothing changed.
    pub(crate) fn run_table_action(&mut self, action: TableAction, spot: Option<TableSpot>, cx: &mut Context<Self>) -> bool {
        if !self.editable || self.marked.is_some() {
            return false;
        }
        match (action, spot) {
            (TableAction::InsertTable, Some(TableSpot::After(spot_path))) => {
                self.place_new_table(marklore_core::table::NEW_TABLE.to_string(), &spot_path, cx) != spot_path
            }
            (TableAction::DeleteTable, Some(TableSpot::Cell { path, .. })) => {
                if self.doc.table_at(&path).is_none() {
                    return false;
                }
                self.cells.sel = None;
                self.cells.press = None;
                self.anchor = None;
                self.checkpoint_isolated();
                let Some(caret) = self.doc.delete_table(&path) else { return false };
                self.caret = caret;
                self.table_edited(path.block, path.block + 2, cx);
                true
            }
            (a, Some(TableSpot::Cell { path, row, col })) => {
                let Some(edit) = a.edit() else { return false };
                // Nothing to change (the only row, an alignment it has): no
                // undo step.
                if !self.doc.table_at(&path).is_some_and(|mut t| t.apply(row, col, edit)) {
                    return false;
                }
                let was_sorted = self.sorted_order(&path).is_some();
                let prev_sel = self.cells.sel.clone();
                let prev_caret = self.caret.clone();
                let prev_anchor = self.anchor.clone();
                self.checkpoint_isolated();
                if !self.doc.edit_table(&path, row, col, edit) {
                    return false;
                }
                self.cells.press = None;
                if let Some((new_rows, new_cols)) = self.doc.table_cells(&path) {
                    let (next_sel, next_caret, next_anchor) = remap_after_table_edit(
                        &path,
                        edit,
                        row,
                        col,
                        new_rows,
                        new_cols,
                        prev_sel.as_ref(),
                        &prev_caret,
                        prev_anchor.as_ref(),
                        was_sorted,
                        |r, c| {
                            let cp = TextPath { cell: Some((r, c)), ..path.clone() };
                            self.doc.flat(&cp).map_or(0, |f| f.text.len())
                        },
                    );
                    self.cells.sel = next_sel;
                    self.caret = next_caret;
                    self.anchor = next_anchor;
                } else {
                    self.cells.sel = None;
                    self.anchor = None;
                    if let Some(c) = self.caret_next_to(&path) {
                        self.caret = c;
                    }
                }
                self.table_edited(path.block, path.block + 1, cx);
                true
            }
            _ => false,
        }
    }

    /// The start of the text block after `path`, else the end of the one
    /// before, skipping `path`'s own cells.
    pub(crate) fn caret_next_to(&self, path: &TextPath) -> Option<Caret> {
        let base = TextPath { cell: None, ..path.clone() };
        let same_node = |p: &TextPath| TextPath { cell: None, ..p.clone() } == base;
        let paths = self.doc.text_paths();
        if let Some(p) = paths.iter().find(|p| !same_node(p) && **p > base) {
            return Some(Caret { path: p.clone(), at: 0 });
        }
        let p = paths.iter().rev().find(|p| !same_node(p) && **p < base)?;
        Some(Caret { path: p.clone(), at: self.doc.flat(p).map_or(0, |f| f.text.len()) })
    }

    /// After a table edit: blocks `lo..old_hi` (as they were) measured again,
    /// as `edited` does, without scrolling to the caret (it may lie past a
    /// tall table; the table stays where it was clicked).
    fn table_edited(&mut self, lo: usize, old_hi: usize, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        self.bump_rev();
        self.mark_dirty();
        self.active = None;
        self.upstream = false;
        let (lo, old_hi, new_hi) = self.span_after_edit(lo, old_hi);
        self.blocks_edited(lo, old_hi, new_hi);
        self.settle();
        self.on_find_doc_edited(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctxmenu::{build_entries_with_link, find_entry_path};

    fn labels(entries: &[MenuEntry]) -> Vec<&'static str> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label,
                MenuEntry::Separator => "---",
            })
            .collect()
    }

    #[test]
    fn table_entries_in_electrons_order_before_the_edit_entries() {
        let base = build_entries_with_link(true, false, true, false, None, false);
        let in_table_menu = with_table_entries(base.clone(), true, true, false);
        assert_eq!(
            labels(&in_table_menu),
            ["行与列", "列对齐", "删除表格", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
        let divider_count = in_table_menu
            .iter()
            .filter(|e| matches!(e, MenuEntry::Separator))
            .count();
        assert!(divider_count <= 3, "expected <= 3 top-level dividers, got {divider_count}");

        assert_eq!(
            labels(&with_table_entries(base, false, true, false)),
            ["插入表格", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
        // After the link entries.
        let with_link = build_entries_with_link(true, true, true, false, None, true);
        assert_eq!(
            labels(&with_table_entries(with_link, false, true, false)),
            ["添加链接…", "---", "插入表格", "---", "剪切", "复制", "粘贴", "---", "全选"]
        );
        // A note opened read-only: shown, not usable.
        let off = table_entries(true, false, false);
        assert!(off.iter().all(|e| matches!(
            e,
            MenuEntry::Separator | MenuEntry::Item { disabled: true, .. } | MenuEntry::Submenu { disabled: true, .. }
        )));
    }

    #[test]
    fn every_table_action_is_reachable_via_submenu_or_top_level() {
        use TableAction::*;
        let base = build_entries_with_link(true, false, true, false, None, false);
        let menu = with_table_entries(base, true, true, false);
        for action in [RowAbove, RowBelow, ColumnLeft, ColumnRight, AlignLeft, AlignCenter, AlignRight, DeleteRow, DeleteColumn, DeleteTable] {
            assert!(
                find_entry_path(&menu, action.alias()).is_some(),
                "action {} should be reachable in table menu",
                action.alias()
            );
        }
    }

    #[test]
    fn every_table_action_has_its_own_script_name() {
        use TableAction::*;
        let all = [RowAbove, RowBelow, ColumnLeft, ColumnRight, AlignLeft, AlignCenter, AlignRight, DeleteRow, DeleteColumn, DeleteTable, InsertTable];
        let mut names: Vec<&str> = all.iter().map(|a| a.alias()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert!(all.iter().filter(|a| a.edit().is_none()).count() == 2);
    }

    #[test]
    fn remap_preserves_and_shifts_caret_and_cell_selection() {
        let tbl = TextPath::top(1);
        let c11 = TextPath { cell: Some((1, 1)), ..tbl.clone() };
        let caret = Caret { path: c11.clone(), at: 2 };
        let anchor = Caret { path: c11.clone(), at: 0 };

        // Insert row before (1, 1): caret and selection shift to row 2.
        let (sel, nc, na) = remap_after_table_edit(&tbl, TableEdit::AddRowBefore, 1, 0, 4, 3, None, &caret, Some(&anchor), false, |_, _| 5);
        assert!(sel.is_none());
        assert_eq!(nc, Caret { path: TextPath { cell: Some((2, 1)), ..tbl.clone() }, at: 2 });
        assert_eq!(na, Some(Caret { path: TextPath { cell: Some((2, 1)), ..tbl.clone() }, at: 0 }));

        // Insert column before (1, 1) on a wide 10-col table: caret shifts to col 2.
        let (_, nc, _) = remap_after_table_edit(&tbl, TableEdit::AddColumnBefore, 0, 1, 3, 10, None, &caret, None, false, |_, _| 5);
        assert_eq!(nc, Caret { path: TextPath { cell: Some((1, 2)), ..tbl.clone() }, at: 2 });

        // Align column keeps caret offset & text selection intact.
        let (_, nc, na) = remap_after_table_edit(&tbl, TableEdit::AlignColumn(Align::Right), 1, 1, 3, 3, None, &caret, Some(&anchor), false, |_, _| 5);
        assert_eq!(nc, caret);
        assert_eq!(na, Some(anchor.clone()));

        // Delete row covered by CellRect clears stale cells.sel.
        let rect = CellRect { table: tbl.clone(), anchor: (1, 0), head: (2, 1) };
        let (sel, nc, _) = remap_after_table_edit(&tbl, TableEdit::DeleteRow, 1, 0, 2, 3, Some(&rect), &Caret { path: rect.cell(rect.head), at: 0 }, None, false, |_, _| 4);
        assert!(sel.is_none());
        assert_eq!(nc, Caret { path: TextPath { cell: Some((1, 0)), ..tbl.clone() }, at: 0 });

        // Delete row outside CellRect remaps rect rows.
        let (sel, nc, _) = remap_after_table_edit(&tbl, TableEdit::DeleteRow, 0, 0, 3, 3, Some(&rect), &Caret { path: rect.cell(rect.head), at: 0 }, None, false, |_, _| 4);
        assert_eq!(sel, Some(CellRect { table: tbl.clone(), anchor: (0, 0), head: (1, 1) }));
        assert_eq!(nc, Caret { path: TextPath { cell: Some((1, 1)), ..tbl.clone() }, at: 0 });

        // Delete active caret row moves to clamped row in same column.
        let (sel, nc, na) = remap_after_table_edit(&tbl, TableEdit::DeleteRow, 1, 1, 2, 3, None, &caret, Some(&anchor), false, |_, _| 4);
        assert!(sel.is_none());
        assert_eq!(nc, Caret { path: TextPath { cell: Some((1, 1)), ..tbl.clone() }, at: 0 });
        assert!(na.is_none());
    }

    #[test]
    fn caret_next_to_table_skips_tables_own_cells() {
        let doc = marklore_core::Document::open("| A | B |\n| --- | --- |\n| 1 | 2 |\n\nAfter\n");
        let tbl = TextPath::top(0);
        let paths = doc.text_paths();
        let same_node = |p: &TextPath| TextPath { cell: None, ..p.clone() } == tbl;
        let next = paths.iter().find(|p| !same_node(p) && **p > tbl).cloned().unwrap();
        assert_eq!(next, TextPath::top(1));
    }

    #[test]
    fn insert_table_in_containers_stays_inside_container() {
        for src in [
            "<details>\n<summary>Sum</summary>\n\nInside\n\n</details>\n",
            "> Quote line\n",
            "- List item\n",
        ] {
            let mut doc = marklore_core::Document::open(src);
            let p = doc.text_paths().into_iter().last().unwrap();
            assert!(!p.steps.is_empty(), "expected nested path for {src:?}");
            let caret = Caret { path: p.clone(), at: doc.flat(&p).unwrap().text.len() };
            let block = marklore_core::Block::raw(
                marklore_core::table::NEW_TABLE,
                marklore_core::RawKind::Table,
            );
            let placed = doc.place_toolbar_block(&caret, block, false).unwrap();
            assert_eq!(placed.block, p.block, "escaped container for {src:?}");
            assert!(!placed.steps.is_empty(), "table escaped top-level for {src:?}");
            assert!(doc.table_cells(&placed).is_some());
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn commit_prepared_table_paste_keeps_open_raw_block_by_id_after_shift() {
        let mut cx = gpui::TestAppContext::single();
        let style = crate::editor::state_tests::test_style();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                "TablePaste.md".into(),
                "Top\n\n<div>raw</div>\n\n<div>raw</div>\n".into(),
                None,
                style,
                "test",
                18,
                std::path::PathBuf::new(),
                cx,
            )
        });
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                e.open_raw_block(TextPath::top(1), w, cx);
                let raw_id = e.doc.open_raw_block_id();
                assert!(raw_id.is_some());
                let mut shifted = e.doc.clone();
                let tbl = marklore_core::Block::raw(
                    marklore_core::table::NEW_TABLE,
                    marklore_core::RawKind::Table,
                );
                shifted.blocks.insert(0, Entry::new(tbl, None));
                let mut prepared = Some(PreparedTablePaste {
                    doc: shifted,
                    caret: Caret { path: TextPath { block: 0, steps: vec![], cell: Some((0, 0)) }, at: 0 },
                    doc_rev: e.doc_rev(),
                });
                assert!(e.commit_prepared_table_paste(&mut prepared));
                assert_eq!(e.doc.open_raw_block_id(), raw_id);
                assert_eq!(e.doc.open_raw_block(), Some(TextPath::top(2)));
            });
        });
    }
}
