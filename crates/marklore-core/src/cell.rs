//! Editing the text of table cells (`Block::Raw { kind: RawKind::Table }`)
//! as the Electron editor does. A cell's Markdown is its inline content
//! (markdown-it's table rule drops the backslash of an escaped pipe, then
//! reads the rest as inline Markdown); a caret in a cell is a `TextPath` with
//! `cell` set, edited as flat text like a paragraph's (`edit.rs`). An edited
//! table is written as Electron's `write` writes a touched block (`merge` in
//! `src/rich/markdown.js`): the change between two writings of the table
//! (`cellText` escaping pipes) carried onto its own text, first unescaped,
//! then escaped, when that reads back as the edited table; else the table
//! written whole.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::doc::Document;
use crate::edit::{Caret, Flat, Step, TextPath};
use crate::merge::splices;
use crate::model::{Block, Inline, Marks, RawKind, normalise_inlines};
use crate::rawview::{self, Align, RawView, TableView};
use crate::read::parse_blocks;
use crate::table::{Cell, Table};
use crate::write::write_cell;

/// A cell's Markdown (as `Table::parse` keeps it) as inline content.
pub fn cell_inlines(text: &str) -> Vec<Inline> {
    line_inlines(&unescape_pipes(text))
}

/// markdown-it's `escapedSplit`: a pipe after a backslash loses it.
pub(crate) fn unescape_pipes(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '|' && s.ends_with('\\') {
            s.pop();
        }
        s.push(c);
    }
    s
}

/// One line of Markdown as running text: a leading `#`, `-` or `1.` starts no block.
fn line_inlines(text: &str) -> Vec<Inline> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut blocks = parse_blocks(&format!("x {trimmed}"));
    let Some(Block::Paragraph(mut inlines)) = blocks.drain(..).next() else {
        return vec![Inline::Text { text: trimmed.to_string(), marks: Marks::default() }];
    };
    if let Some(Inline::Text { text, .. }) = inlines.first_mut() {
        if let Some(rest) = text.strip_prefix("x ") {
            *text = rest.to_string();
        }
        if text.is_empty() {
            inlines.remove(0);
        }
    }
    normalise_inlines(&mut inlines);
    inlines
}

/// A cell's written text (`write_cell`, its pipes escaped) with the spaces
/// around it kept: `clipboard_inlines` of the text the table row reads.
pub fn paste_inlines(text: &str) -> Vec<Inline> {
    clipboard_inlines(&unescape_pipes(text))
}

/// Pasted text that is one paragraph as a cell's inline content, as
/// Electron's `clipboardTextParser` reads it: inline Markdown, its line
/// breaks soft breaks, the spaces before and after it kept. A standalone
/// fragment, not a table row: its backslashes read as Markdown reads them.
pub fn clipboard_inlines(text: &str) -> Vec<Inline> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let pasted_defs = Arc::new(crate::refdefs::extract(&text));
    let body = text.trim_matches([' ', '\t']);
    let lead = &text[..text.len() - text.trim_start_matches([' ', '\t']).len()];
    let trail = &text[text.trim_end_matches([' ', '\t']).len()..];
    let mut inlines = Vec::new();
    if body.trim().is_empty() {
        if !text.contains('\n') {
            inlines.push(Inline::Text { text: text.clone(), marks: Marks::default() });
        }
        return inlines;
    }
    if !lead.is_empty() {
        inlines.push(Inline::Text { text: lead.to_string(), marks: Marks::default() });
    }
    if body.trim_end_matches('\n').contains('\n') {
        if let Some(Block::Paragraph(i)) =
            crate::read::with_ref_defs_arc(&pasted_defs, || parse_blocks(body)).into_iter().next()
        {
            inlines.extend(i);
        }
    } else {
        inlines.extend(crate::read::with_ref_defs_arc(&pasted_defs, || {
            line_inlines(body.trim_end_matches('\n'))
        }));
    }
    if !trail.is_empty() {
        inlines.push(Inline::Text { text: trail.to_string(), marks: Marks::default() });
    }
    crate::clipboard::inline_ref_links(&mut inlines, &pasted_defs);
    normalise_inlines(&mut inlines);
    inlines
}

/// Flattens blocks into single-line cell inlines for pasting into a cell range.
pub fn inlines_from_blocks(blocks: &[Block]) -> Vec<Inline> {
    fn collect(block: &Block, out: &mut Vec<Inline>) {
        let sep = |out: &mut Vec<Inline>| {
            if !out.is_empty() {
                out.push(Inline::Text { text: " ".into(), marks: Marks::default() });
            }
        };
        match block {
            Block::Paragraph(inl) | Block::Heading { content: inl, .. } => {
                sep(out);
                for i in inl {
                    match i {
                        Inline::SoftBreak | Inline::HardBreak => {
                            out.push(Inline::Text { text: " ".into(), marks: Marks::default() });
                        }
                        other => out.push(other.clone()),
                    }
                }
            }
            Block::Quote(children) | Block::Details { children, .. } => {
                for b in children {
                    collect(b, out);
                }
            }
            Block::Columns(cols) => {
                for c in cols {
                    for b in &c.blocks {
                        collect(b, out);
                    }
                }
            }
            Block::List { items, .. } => {
                for item in items {
                    for b in &item.blocks {
                        collect(b, out);
                    }
                }
            }
            Block::MathDisplay { tex } => {
                sep(out);
                out.push(Inline::Math { tex: tex.trim().to_string(), delim: crate::model::MathDelim::Dollar });
            }
            Block::Raw { source, .. } => {
                let t = source.trim();
                if !t.is_empty() {
                    sep(out);
                    out.push(Inline::Text { text: t.replace('\n', " "), marks: Marks::default() });
                }
            }
        }
    }
    let mut out = Vec::new();
    for b in blocks {
        collect(b, &mut out);
    }
    normalise_inlines(&mut out);
    out
}

/// A table's text read as a table, with each cell's inline content.
pub struct Grid {
    pub table: Table,
    pub cells: Vec<Vec<Vec<Inline>>>,
    /// The drawn table (`rawview`), when the text is drawn as one.
    pub view: Option<Rc<TableView>>,
    /// Whether the drawn table has the same rows and columns, so its cells
    /// can take a caret.
    pub editable: bool,
}

thread_local! {
    static GRIDS: RefCell<HashMap<(u64, bool, String), Option<Rc<Grid>>>> = RefCell::new(HashMap::new());
}

/// The table `source` reads as (cached by its text and active ref defs: a table is read once,
/// not once per cell).
pub fn grid(source: &str) -> Option<Rc<Grid>> {
    #[cfg(any(test, feature = "test-support"))]
    table_reads::count();
    let key = (crate::read::active_ref_defs_hash(), crate::read::cjk_emphasis(), source.to_string());
    if let Some(hit) = GRIDS.with(|g| g.borrow().get(&key).cloned()) {
        return hit;
    }
    let made = Table::parse(source).map(|table| {
        let cells = table.rows.iter().map(|r| r.iter().map(|c| cell_inlines(&c.text)).collect()).collect();
        let view = match rawview::parse(RawKind::Table, source) {
            RawView::Table(v) => Some(Rc::new(v)),
            _ => None,
        };
        let editable = view.as_ref().is_some_and(|v| v.align.len() == table.width() && v.rows.len() + 1 == table.height());
        Rc::new(Grid { table, cells, view, editable })
    });
    GRIDS.with(|g| {
        let mut map = g.borrow_mut();
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(key, made.clone());
    });
    made
}

/// For tests: how often a table was looked up by its text. Each look-up
/// hashes the whole of it.
#[cfg(any(test, feature = "test-support"))]
pub mod table_reads {
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn count() {
        COUNT.set(COUNT.get() + 1);
    }

    /// The look-ups on this thread since it was last asked.
    pub fn take() -> usize {
        COUNT.take()
    }
}

/// A table as Electron's tree holds it: each cell's inline content, its
/// alignment and whether it is a header cell.
#[derive(Debug, Clone, PartialEq)]
struct Tree {
    padded: bool,
    rows: Vec<Vec<(Vec<Inline>, Align, bool)>>,
}

impl Tree {
    fn new(table: &Table, cells: &[Vec<Vec<Inline>>]) -> Option<Tree> {
        if cells.len() != table.height() || cells.iter().any(|r| r.len() != table.width()) {
            return None;
        }
        let rows = table
            .rows
            .iter()
            .zip(cells)
            .map(|(r, inl)| r.iter().zip(inl).map(|(c, i)| (i.clone(), c.align, c.header)).collect())
            .collect();
        Some(Tree { padded: table.padded, rows })
    }

    fn width(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }

    /// Each cell's inline content.
    fn cells(&self) -> Vec<Vec<Vec<Inline>>> {
        self.rows.iter().map(|r| r.iter().map(|(i, _, _)| i.clone()).collect()).collect()
    }

    /// The table with each cell as `cellText` writes it.
    fn table(&self, escaping: bool) -> Table {
        let rows = self
            .rows
            .iter()
            .map(|r| r.iter().map(|(i, align, header)| Cell { text: write_cell(i, escaping), align: *align, header: *header }).collect())
            .collect();
        Table { padded: self.padded, rows }
    }

    /// Electron's table writer over `cellText`.
    fn text(&self, escaping: bool) -> String {
        self.table(escaping).to_markdown()
    }

    /// Electron's `written`: unescaped when that reads back as the table,
    /// else escaped.
    fn written(&self) -> String {
        let plain = self.text(false);
        if self.read_back(&plain) { plain } else { self.text(true) }
    }

    /// Electron's `readsAs`.
    fn read_back(&self, text: &str) -> bool {
        grid(text).and_then(|g| Tree::new(&g.table, &g.cells)).is_some_and(|t| t == *self)
    }
}

/// Resolves reference links/images in table `source` using `defs` into inline
/// links/images, returning `None` when nothing changed.
pub(crate) fn inline_table_ref_links(source: &str, defs: &Arc<crate::refdefs::RefDefs>) -> Option<String> {
    if defs.is_empty() {
        return None;
    }
    let g = crate::read::with_ref_defs_arc(defs, || grid(source))?;
    let origin = Tree::new(&g.table, &g.cells)?;
    let mut node = origin.clone();
    let mut changed = false;
    for row in &mut node.rows {
        for (inlines, _, _) in row {
            if crate::clipboard::inline_ref_links(inlines, defs) {
                changed = true;
            }
        }
    }
    if !changed {
        return None;
    }
    Some(crate::read::with_ref_defs(&crate::refdefs::RefDefs::default(), || {
        merge_tree(source, &origin, &node)
    }))
}

/// The edited table's text: Electron's `merge` for one touched block.
fn merge_tree(source: &str, origin: &Tree, node: &Tree) -> String {
    if origin == node {
        return source.to_string();
    }
    for plain in splices(source, &origin.text(false), &node.text(false)) {
        if node.read_back(&plain) {
            return plain;
        }
    }
    let after = node.written();
    for merged in splices(source, &origin.written(), &after) {
        if node.read_back(&merged) {
            return merged;
        }
    }
    crate::match_crlf(source, &after)
}

fn collect_places(block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::Paragraph(_) | Block::Heading { .. } => out.push(base.clone()),
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    collect_places(child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                collect_places(child, &p, out);
            }
        }
        Block::Raw { source, kind: RawKind::Table, .. } => {
            if let Some(g) = grid(source).filter(|g| g.editable) {
                for r in 0..g.table.height() {
                    for c in 0..g.table.width() {
                        out.push(TextPath { cell: Some((r, c)), ..base.clone() });
                    }
                }
            }
        }
        Block::Raw { source, kind: RawKind::Code, .. } if crate::codeblock::parse(source).is_some() => {
            out.push(base.clone());
        }
        Block::Raw { source, kind: RawKind::Html, .. } if crate::imglayout::is_html_image_line(source) => {
            out.push(base.clone());
        }
        Block::MathDisplay { .. } => out.push(base.clone()),
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                collect_places(child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_places(child, &p, out);
                }
            }
        }
        _ => {}
    }
}

/// Table cells by the text written for their table, as Electron's tree
/// holds them where that text reads otherwise (`Document::cell_trees`).
pub type CellTrees = HashMap<String, Vec<Vec<Vec<Inline>>>>;

/// A rectangle of a table's cells selected, as `prosemirror-tables`'
/// `CellSelection`: from the cell it started in (`anchor`) to the cell it
/// reaches (`head`), each as (row, column), row 0 the header row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellRect {
    pub table: TextPath,
    pub anchor: (usize, usize),
    pub head: (usize, usize),
}

impl CellRect {
    pub fn rows(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.0.min(self.head.0)..=self.anchor.0.max(self.head.0)
    }

    pub fn cols(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.1.min(self.head.1)..=self.anchor.1.max(self.head.1)
    }

    pub fn contains(&self, row: usize, col: usize) -> bool {
        self.rows().contains(&row) && self.cols().contains(&col)
    }

    /// The cells in it, in reading order.
    pub fn cells(&self) -> Vec<(usize, usize)> {
        self.rows().flat_map(|r| self.cols().map(move |c| (r, c))).collect()
    }

    /// The path of the cell `(row, col)` of its table.
    pub fn cell(&self, (row, col): (usize, usize)) -> TextPath {
        TextPath { cell: Some((row, col)), ..self.table.clone() }
    }
}

/// One pasted cell: its inline content, alignment and kind.
pub type PastedCell = (Vec<Inline>, Align, bool);

/// The cells of one table as the note holds them now (`Document::cell_texts`).
pub struct CellTexts {
    cells: LiveCells,
    ref_defs: Arc<crate::refdefs::RefDefs>,
}

enum LiveCells {
    Grid(Rc<Grid>),
    Tree(Vec<Vec<Vec<Inline>>>),
}

impl CellTexts {
    /// The cell at `row`, `col` as flat text.
    pub fn flat(&self, row: usize, col: usize) -> Option<Flat> {
        let cells = match &self.cells {
            LiveCells::Grid(grid) => &grid.cells,
            LiveCells::Tree(tree) => tree,
        };
        Some(Flat::from_inlines_with_refs(cells.get(row)?.get(col)?, &self.ref_defs))
    }

    /// The cells, when they read otherwise than the table's text.
    pub fn live(&self) -> Option<&[Vec<Vec<Inline>>]> {
        match &self.cells {
            LiveCells::Grid(_) => None,
            LiveCells::Tree(tree) => Some(tree),
        }
    }
}

impl Document {
    fn table_source(&self, p: &TextPath) -> Option<&str> {
        match self.node(p) {
            Some(Block::Raw { source, kind: RawKind::Table, .. }) => Some(source),
            _ => None,
        }
    }

    /// The cells kept for the table written as `source`, when that text
    /// reads otherwise.
    fn cell_tree(&self, source: &str) -> Option<&Vec<Vec<Vec<Inline>>>> {
        #[cfg(any(test, feature = "test-support"))]
        table_reads::count();
        self.cell_trees.get(source)
    }

    /// Rows and columns of the table at `p` (its `cell` aside) when its
    /// cells take a caret.
    pub fn table_cells(&self, p: &TextPath) -> Option<(usize, usize)> {
        let source = self.table_source(p)?;
        let g = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(source)).filter(|g| g.editable)?;
        Some((g.table.height(), g.table.width()))
    }

    /// Every place a caret can be in top-level block `block`: its text
    /// blocks and the cells of its tables, in reading order.
    pub fn places_in(&self, block: usize) -> Vec<TextPath> {
        let mut out = Vec::new();
        if let Some(e) = self.blocks.get(block) {
            collect_places(&e.block, &TextPath::top(block), &mut out);
        }
        out
    }

    /// The text of every place of `places_in(block)`, each table looked up once.
    pub fn texts_in(&self, block: usize) -> Vec<(TextPath, Flat)> {
        let mut table: Option<(TextPath, CellTexts)> = None;
        let mut out = Vec::new();
        for place in self.places_in(block) {
            let flat = match place.cell {
                None => self.flat(&place),
                Some((row, col)) => {
                    let of = table_of(&place);
                    if table.as_ref().is_none_or(|(read, _)| *read != of) {
                        table = self.cell_texts(&of).map(|cells| (of, cells));
                    }
                    table.as_ref().and_then(|(_, cells)| cells.flat(row, col))
                }
            };
            out.extend(flat.map(|flat| (place, flat)));
        }
        out
    }

    /// The cells of the table at `table` as Electron's tree holds them now.
    fn cells_now(&self, table: &TextPath) -> Option<Vec<Vec<Vec<Inline>>>> {
        let source = self.table_source(table)?;
        if let Some(t) = self.cell_tree(source) {
            return Some(t.clone());
        }
        let g = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(source)).filter(|g| g.editable)?;
        Some(g.cells.clone())
    }

    /// The table at `table` as Electron's tree holds it now.
    fn tree_now(&self, table: &TextPath) -> Option<Tree> {
        let source = self.table_source(table)?;
        crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(source)).filter(|g| g.editable)?;
        Tree::new(&self.table_at(table)?, &self.cells_now(table)?)
    }

    /// The texts of the table at `table`, to be read cell by cell: the table
    /// is looked up once, not once per cell.
    pub fn cell_texts(&self, table: &TextPath) -> Option<CellTexts> {
        let source = self.table_source(table)?;
        let cells = match self.cell_tree(source) {
            Some(tree) => LiveCells::Tree(tree.clone()),
            None => LiveCells::Grid(
                crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(source)).filter(|g| g.editable)?,
            ),
        };
        Some(CellTexts { cells, ref_defs: Arc::clone(self.ref_defs_arc()) })
    }

    /// The text of the cell at `p` as flat text.
    pub(crate) fn cell_flat(&self, p: &TextPath) -> Option<Flat> {
        let (r, c) = p.cell?;
        let source = self.table_source(&table_of(p))?;
        if let Some(t) = self.cell_tree(source) {
            return Some(Flat::from_inlines_with_refs(t.get(r)?.get(c)?, self.ref_defs()));
        }
        let g = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(source)).filter(|g| g.editable)?;
        Some(Flat::from_inlines_with_refs(g.cells.get(r)?.get(c)?, self.ref_defs()))
    }

    /// The cells of top-level block `block` holding a formula open for
    /// editing (they close as text blocks do once the caret leaves). Each
    /// table is looked up once.
    pub fn open_cells(&self, block: usize) -> Vec<TextPath> {
        // Only a retained tree can hold source marks. A caret move in an
        // ordinary note need not enumerate the places of each nearby table.
        if self.cell_trees.is_empty() || !self.blocks.get(block).is_some_and(|e| has_tables(&e.block)) {
            return Vec::new();
        }
        let places: Vec<TextPath> = self.places_in(block).into_iter().filter(|p| p.cell.is_some()).collect();
        places
            .chunk_by(|a, b| a.steps == b.steps)
            .filter_map(|table| Some((table, self.cell_tree(self.table_source(&table_of(table.first()?))?)?)))
            .flat_map(|(table, tree)| {
                table.iter().filter(move |p| {
                    p.cell
                        .and_then(|(r, c)| tree.get(r)?.get(c))
                        .is_some_and(|i| i.iter().any(|x| matches!(x, Inline::Text { marks, .. } if marks.src)))
                })
            })
            .cloned()
            .collect()
    }

    /// Writes the table at `table` as Electron's `write` writes it once its
    /// tree is `node`.
    fn write_tree(&mut self, table: &TextPath, node: &Tree) {
        let Some(now) = self.table_at(table) else { return };
        let origin_raw = self.table_origin(table, now);
        let refs = self.ref_defs_arc().clone();
        let text = crate::read::with_ref_defs_arc(&refs, || {
            let origin = origin_raw
                .and_then(|(text, t)| Some((Tree::new(&t, &grid(&text)?.cells)?, text)));
            match origin {
                Some((tree, source)) => merge_tree(&source, &tree, node),
                None => node.written(),
            }
        });
        self.remember_tree(&text, node);
        if let Some(block) = self.node_mut(table) {
            block.replace_raw_source(None, &text);
        }
        self.table_writes += 1;
    }

    /// Keeps what the tree holds that the text `text` written for it cannot
    /// show: the alignments and kinds of its cells, and cells reading
    /// otherwise.
    fn remember_tree(&mut self, text: &str, node: &Tree) {
        let back = crate::read::with_ref_defs_arc(self.ref_defs_arc(), || grid(text));
        let mut kept = node.table(false);
        if let Some(back) = back.as_ref().filter(|b| b.table.height() == kept.height() && b.table.width() == kept.width()) {
            for (row, back_row) in kept.rows.iter_mut().zip(&back.table.rows) {
                for (cell, b) in row.iter_mut().zip(back_row) {
                    cell.text = b.text.clone();
                }
            }
        }
        self.tables.insert(text.to_string(), kept);
        let cells = node.cells();
        if back.is_some_and(|b| b.cells == cells) {
            self.cell_trees.remove(text);
        } else {
            self.cell_trees.insert(text.to_string(), cells);
        }
    }

    /// Sets the inline content of the cell at `p` and writes its table as
    /// Electron does; `false` when nothing changes.
    pub fn set_cell(&mut self, p: &TextPath, inlines: Vec<Inline>) -> bool {
        let Some(cell) = p.cell else { return false };
        self.set_cells(&table_of(p), vec![(cell, inlines)])
    }

    /// Sets several cells of the table at `table` in one edit (one writing
    /// of the table); `false` when nothing changes.
    pub fn set_cells(&mut self, table: &TextPath, edits: Vec<((usize, usize), Vec<Inline>)>) -> bool {
        let Some(mut node) = self.tree_now(table) else { return false };
        let mut changed = false;
        for ((r, c), mut inlines) in edits {
            normalise_inlines(&mut inlines);
            let Some(slot) = node.rows.get_mut(r).and_then(|row| row.get_mut(c)) else { continue };
            if slot.0 != inlines {
                slot.0 = inlines;
                changed = true;
            }
        }
        if changed {
            self.write_tree(table, &node);
        }
        changed
    }

    /// The cells of `rect` emptied (`deleteCellSelection`: Backspace,
    /// Delete, cutting); `false` when they all were.
    pub fn clear_cells(&mut self, rect: &CellRect) -> bool {
        let edits = rect.cells().into_iter().map(|cell| (cell, Vec::new())).collect();
        self.set_cells(&rect.table, edits)
    }

    /// The marks text typed over `rect` takes (`replaceSelectionWith` with
    /// `marksAcross`): those of the head cell's first piece, less code and
    /// links.
    pub fn typing_marks_over(&self, rect: &CellRect) -> Marks {
        fn first(inlines: &[Inline]) -> Marks {
            match inlines.first() {
                Some(Inline::Text { marks, .. }) | Some(Inline::Code { marks, .. }) => Marks { src: false, ..*marks },
                Some(Inline::Link { children, .. }) | Some(Inline::Html { children, .. }) => first(children),
                _ => Marks::default(),
            }
        }
        self.cells_now(&rect.table)
            .and_then(|t| t.get(rect.head.0)?.get(rect.head.1).map(|i| first(i)))
            .unwrap_or_default()
    }

    /// The cells of `rect` as Markdown, for the clipboard: the table
    /// Electron's writer writes for the rows it copies (`CellSelection`
    /// `content`), the first of them its header row.
    pub fn copy_cells(&self, rect: &CellRect) -> Option<String> {
        let node = self.tree_now(&rect.table)?;
        let mut rows = rect
            .rows()
            .map(|r| rect.cols().map(|c| node.rows.get(r).and_then(|row| row.get(c)).cloned()).collect::<Option<Vec<_>>>())
            .collect::<Option<Vec<_>>>()?;
        let defs = self.ref_defs_arc();
        if !defs.is_empty() {
            for row in &mut rows {
                for (inlines, _, _) in row {
                    crate::clipboard::inline_ref_links(inlines, defs);
                }
            }
        }
        Some(crate::read::with_ref_defs(&crate::refdefs::RefDefs::default(), || {
            Tree { padded: node.padded, rows }.written()
        }))
    }

    /// The cells of a pasted text that is one table and nothing else, as
    /// `prosemirror-tables`' `pastedCells` takes them.
    pub fn pasted_cells(text: &str) -> Option<Vec<Vec<PastedCell>>> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let pasted_defs = Arc::new(crate::refdefs::extract(&text));
        let blocks = crate::read::with_ref_defs_arc(&pasted_defs, || parse_blocks(&text));
        let [Block::Raw { source, kind: RawKind::Table, .. }] = &blocks[..] else { return None };
        let g = crate::read::with_ref_defs_arc(&pasted_defs, || grid(source)).filter(|g| g.editable)?;
        Some(
            g.table
                .rows
                .iter()
                .zip(&g.cells)
                .map(|(row, inl)| {
                    row.iter()
                        .zip(inl)
                        .map(|(c, i)| {
                            let mut cell = i.clone();
                            crate::clipboard::inline_ref_links(&mut cell, &pasted_defs);
                            normalise_inlines(&mut cell);
                            (cell, c.align, c.header)
                        })
                        .collect()
                })
                .collect(),
        )
    }

    /// Pastes cells into the table at `table` as `prosemirror-tables`'
    /// `insertCells` does: from cell `at` on, the table grown to take them
    /// (`growTable`); over a cell selection `fit`, repeated or cut to fill
    /// it (`clipCells`). Gives the cells now holding them.
    pub fn paste_cells(&mut self, table: &TextPath, at: (usize, usize), fit: Option<(usize, usize)>, cells: Vec<Vec<PastedCell>>) -> Option<CellRect> {
        let mut node = self.tree_now(table)?;
        let mut cells = cells;
        if cells.is_empty() || cells[0].is_empty() {
            return None;
        }
        if let Some((width, height)) = fit {
            cells = (0..height)
                .map(|r| {
                    let row = &cells[r % cells.len()];
                    (0..width).map(|c| row[c % row.len()].clone()).collect()
                })
                .collect();
        }
        let (top, left) = at;
        let (bottom, right) = (top + cells.len(), left + cells[0].len());
        let (width, height) = (node.width(), node.rows.len());
        if right > width {
            for row in &mut node.rows {
                let header = row.last().is_some_and(|c| c.2);
                row.resize(right, (Vec::new(), Align::None, header));
            }
        }
        if bottom > height {
            let last: Vec<bool> = node.rows[height - 1].iter().map(|c| c.2).collect();
            for _ in height..bottom {
                let row = (0..right.max(width)).map(|i| (Vec::new(), Align::None, i < width && last[i])).collect();
                node.rows.push(row);
            }
        }
        for (r, row) in cells.into_iter().enumerate() {
            for (c, mut cell) in row.into_iter().enumerate() {
                normalise_inlines(&mut cell.0);
                node.rows[top + r][left + c] = cell;
            }
        }
        self.write_tree(table, &node);
        Some(CellRect { table: table.clone(), anchor: (top, left), head: (bottom - 1, right - 1) })
    }

    /// Pasting into a cell, as Electron's paste does there: one paragraph
    /// (its line breaks soft breaks, the spaces around it kept), read as
    /// inline Markdown; a table: its cells from this cell on (`insertCells`,
    /// the result a cell selection); several blocks: the table cut at the
    /// caret, the blocks between its two parts, the first joining the text
    /// before the caret, the last the text after it.
    pub(crate) fn paste_in_cell(&mut self, caret: &Caret, text: &str) -> Caret {
        self.paste_into_cell(caret, text).0
    }

    /// As `paste_in_cell`, also giving the cells a pasted table filled.
    pub fn paste_into_cell(&mut self, caret: &Caret, text: &str) -> (Caret, Option<CellRect>) {
        self.paste_into_cell_with(caret, text, true)
    }

    /// As `paste_into_cell`, parsing Markdown only when `markdown` is true.
    pub fn paste_into_cell_with(&mut self, caret: &Caret, text: &str, markdown: bool) -> (Caret, Option<CellRect>) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.flat(&caret.path).is_none() {
            return (caret.clone(), None);
        }
        if markdown && text.trim_end_matches('\n').contains('\n') {
            if let (Some(cells), Some(cell)) = (Document::pasted_cells(&text), caret.path.cell) {
                return self.paste_parsed_cells(&caret.path, cell, cells);
            }
            let pasted_defs = Arc::new(crate::refdefs::extract(&text));
            let mut blocks = crate::read::with_ref_defs_arc(&pasted_defs, || parse_blocks(&text));
            if !pasted_defs.is_empty() {
                for b in &mut blocks {
                    crate::clipboard::inline_ref_links_in_block(b, &pasted_defs);
                }
            }
            match &blocks[..] {
                [] => return (caret.clone(), None),
                [Block::Paragraph(_)] => {}
                _ => return (self.split_table_at(caret, blocks), None),
            }
        }
        let pasted = if markdown {
            clipboard_inlines(&text)
        } else {
            let plain = text.replace('\n', " ");
            vec![Inline::Text { text: plain, marks: Marks::default() }]
        };
        (self.paste_inlines_into_cell(caret, &pasted), None)
    }

    fn paste_parsed_cells(&mut self, path: &TextPath, cell: (usize, usize), cells: Vec<Vec<PastedCell>>) -> (Caret, Option<CellRect>) {
        let table = table_of(path);
        let rect = self.paste_cells(&table, cell, None, cells);
        let head_at = rect.as_ref().map(|r| r.cell(r.head));
        let path = head_at.unwrap_or_else(|| path.clone());
        let end = self.flat(&path).map_or(0, |f| f.text.len());
        (Caret { path, at: end }, rect)
    }

    fn paste_inlines_into_cell(&mut self, caret: &Caret, inlines: &[Inline]) -> Caret {
        let Some(mut head) = self.flat(&caret.path) else { return caret.clone() };
        let at = caret.at.min(head.text.len());
        let tail = head.split_off(at);
        head.append(&Flat::from_inlines(inlines));
        let end = head.text.len();
        head.append(&tail);
        self.set_flat(&caret.path, &head);
        Caret { path: caret.path.clone(), at: end }
    }

    /// Pastes parsed blocks into a table cell (shared by HTML clipboard paste).
    pub(crate) fn paste_blocks_into_cell(&mut self, caret: &Caret, blocks: Vec<Block>) -> (Caret, Option<CellRect>) {
        match blocks.as_slice() {
            [] => (caret.clone(), None),
            [Block::Raw { kind: RawKind::Table, source, .. }] => {
                if let (Some(cells), Some(cell)) = (Document::pasted_cells(source), caret.path.cell) {
                    return self.paste_parsed_cells(&caret.path, cell, cells);
                }
                (self.paste_inlines_into_cell(caret, &inlines_from_blocks(&blocks)), None)
            }
            [Block::Paragraph(inl)] => (self.paste_inlines_into_cell(caret, inl), None),
            _ => (self.split_table_at(caret, blocks), None),
        }
    }

    /// Several blocks pasted at a caret in a cell, as ProseMirror's
    /// `replaceSelection` fits them there: the table ends with the caret's
    /// row up to its cell (the first pasted paragraph joining the text before
    /// the caret), the other blocks follow (the last paragraph taking the
    /// text after the caret, else a paragraph of its own), then the rest of
    /// the table as a new one, its first row the rest of the caret's row
    /// (an empty cell in place of the caret's). `fixTables` fills short rows.
    fn split_table_at(&mut self, caret: &Caret, blocks: Vec<Block>) -> Caret {
        let table = table_of(&caret.path);
        let (Some((r, c)), Some(mut node)) = (caret.path.cell, self.tree_now(&table)) else { return caret.clone() };
        let Some(mut head) = self.flat(&caret.path) else { return caret.clone() };
        let original_source = self.table_source(&table).unwrap_or("").to_string();
        let tail = head.split_off(caret.at.min(head.text.len()));
        let width = node.width();
        let mut blocks = blocks.into_iter();
        let mut rest: Vec<Block> = Vec::new();
        match blocks.next() {
            Some(Block::Paragraph(inl)) => head.append(&Flat::from_inlines(&inl)),
            Some(b) => rest.push(b),
            None => {}
        }
        rest.extend(blocks);
        let (mut last, end) = match rest.last() {
            Some(Block::Paragraph(inl)) => {
                let f = Flat::from_inlines(inl);
                rest.pop();
                let end = f.text.len();
                (f, end)
            }
            _ => (Flat::from_inlines(&[]), 0),
        };
        last.append(&tail);
        rest.push(Block::Paragraph(last.to_inlines()));
        if original_source.contains("\r\n") {
            for b in &mut rest {
                match_block_crlf(&original_source, b);
            }
        }
        let caret_after = rest.len();
        // The second table: the caret's row after its cell, then the rows below.
        let mut after: Vec<Vec<(Vec<Inline>, Align, bool)>> = node.rows.split_off(r + 1);
        let row = &mut node.rows[r];
        let mut first: Vec<(Vec<Inline>, Align, bool)> = row.split_off(c + 1);
        let here = &mut row[c];
        // The cell the caret was in, emptied, of its kind (`createAndFill`:
        // no alignment).
        first.insert(0, (Vec::new(), Align::None, here.2));
        here.0 = head.to_inlines();
        // A row left with only the emptied cell goes.
        if first.len() > 1 {
            after.insert(0, first);
        }
        // `fixTables`: a short last row filled at its end; a short first
        // row (the only one short) at its start.
        if r > 0 {
            let kind = node.rows[r][0].2;
            node.rows[r].resize(width, (Vec::new(), Align::None, kind));
        }
        if let Some(short) = after.first_mut().filter(|row| row.len() < width) {
            let kind = short[0].2;
            let fill = vec![(Vec::new(), Align::None, kind); width - short.len()];
            short.splice(0..0, fill);
        }
        if !after.is_empty() {
            let second = Tree { padded: node.padded, rows: after };
            let text = crate::match_crlf(&original_source, &second.written());
            self.remember_tree(&text, &second);
            rest.push(Block::raw(text, RawKind::Table));
        }
        self.write_tree(&table, &node);
        self.insert_after_block(&table, rest);
        Caret { path: Self::sibling_after(&table, caret_after), at: end }
    }
}

fn match_block_crlf(template: &str, block: &mut Block) {
    if !template.contains("\r\n") {
        return;
    }
    let raw_next = match &*block {
        Block::Raw { source, kind: RawKind::Table | RawKind::Code | RawKind::Html | RawKind::Other, .. } => {
            Some(crate::match_crlf(template, source))
        }
        _ => None,
    };
    if let Some(next) = raw_next {
        block.replace_raw_source(None, &next);
        return;
    }
    match block {
        Block::List { items, .. } => {
            for item in items {
                for b in &mut item.blocks {
                    match_block_crlf(template, b);
                }
            }
        }
        Block::Details { children, .. } => {
            for b in children {
                match_block_crlf(template, b);
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for b in &mut col.blocks {
                    match_block_crlf(template, b);
                }
            }
        }
        _ => {}
    }
}

fn table_of(p: &TextPath) -> TextPath {
    TextPath { cell: None, ..p.clone() }
}

fn has_tables(b: &Block) -> bool {
    match b {
        Block::Raw { kind: RawKind::Table, .. } => true,
        Block::List { items, .. } => items.iter().any(|it| it.blocks.iter().any(has_tables)),
        Block::Quote(children) | Block::Details { children, .. } => children.iter().any(has_tables),
        Block::Columns(cols) => cols.iter().any(|c| c.blocks.iter().any(has_tables)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::TableEdit;

    // Expected notes are Electron's own output: the same keys typed in its
    // cells (ProseMirror `insertText`, `delete`), its `goToNextCell`,
    // `cellBelow` (`addRowAfter`) and `cellVert`, then its `write`, run with
    // Node on the same note.
    const NOTE: &str = "# Tables\n\nIntro paragraph.\n\n| Name | Qty | Note |\n| :--- | :-: | ---: |\n| apple | 3 | red |\n| pear | 10 | green |\n\nMiddle paragraph.\n\n| Mark     | Value  |\n| -------- | ------ |\n| **bold** | `a\\|b` |\n| *em* x   | c\\|d   |\n\nEnd paragraph.\n";

    /// The note with some of its lines written otherwise.
    fn note_with(lines: &[(&str, &str)]) -> String {
        let mut out = NOTE.to_string();
        for (from, to) in lines {
            assert!(out.contains(from), "{from}");
            out = out.replacen(&format!("{from}\n"), &format!("{to}\n"), 1);
        }
        out
    }

    /// Cell `(row, col)` of the `n`-th table among the top-level blocks.
    fn cell(doc: &Document, n: usize, row: usize, col: usize) -> TextPath {
        let block = doc
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e.block, Block::Raw { kind: RawKind::Table, .. }))
            .nth(n)
            .unwrap()
            .0;
        TextPath { block, steps: Vec::new(), cell: Some((row, col)) }
    }

    fn len(doc: &Document, p: &TextPath) -> usize {
        doc.flat(p).unwrap().text.len()
    }

    /// Types `text` at `at` (`None`: the end) in a cell of NOTE.
    fn typed(n: usize, row: usize, col: usize, at: Option<usize>, text: &str) -> String {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, n, row, col);
        let at = at.unwrap_or_else(|| len(&doc, &p));
        doc.insert_text(&Caret { path: p, at }, text);
        doc.save()
    }

    #[test]
    fn cells_read_as_inline_markdown() {
        let doc = Document::open(NOTE);
        let flat = |n, r, c| doc.flat(&cell(&doc, n, r, c)).unwrap();
        assert_eq!(flat(0, 1, 0).text, "apple");
        assert_eq!(flat(1, 1, 0).text, "bold");
        assert!(flat(1, 1, 0).marks_at(1).strong);
        assert_eq!(flat(1, 2, 1).text, "c|d");
        let code = flat(1, 1, 1);
        assert_eq!(code.text, "a|b");
        assert!(code.marks_at(1).code);
        assert_eq!(cell_inlines("1. x"), vec![Inline::Text { text: "1. x".into(), marks: Marks::default() }]);
        assert_eq!(cell_inlines("# x \\| y"), vec![Inline::Text { text: "# x | y".into(), marks: Marks::default() }]);
        assert_eq!(doc.table_cells(&TextPath::top(2)), Some((3, 3)));
        let places = doc.places_in(4);
        assert_eq!(places.len(), 6);
        assert_eq!(places[1], cell(&doc, 1, 0, 1));
        // A formula holding a pipe in the header row: a table, as Electron
        // reads it (`folio_math_tables`), its cells taking the caret.
        let odd = Document::open("| a | $p|q$ |\n| --- | --- |\n");
        assert_eq!(odd.table_cells(&TextPath::top(0)), Some((1, 2)));
        assert!(odd.places_in(0).iter().all(|p| p.cell.is_some()));
    }

    #[test]
    fn typing_in_cells_writes_as_electron() {
        assert_eq!(typed(0, 1, 0, None, "s"), note_with(&[("| apple | 3 | red |", "| apples | 3 | red |")]));
        assert_eq!(typed(0, 0, 0, Some(0), "x"), note_with(&[("| Name | Qty | Note |", "| xName | Qty | Note |")]));
        // A pipe typed in a cell is escaped (`escapePipes`).
        assert_eq!(typed(0, 2, 2, None, "|"), note_with(&[("| pear | 10 | green |", "| pear | 10 | green\\| |")]));
        // In a padded table a wider cell pads its whole column again.
        assert_eq!(
            typed(1, 1, 0, Some(2), "Z"),
            note_with(&[
                ("| Mark     | Value  |", "| Mark      | Value  |"),
                ("| -------- | ------ |", "| --------- | ------ |"),
                ("| **bold** | `a\\|b` |", "| **boZld** | `a\\|b` |"),
                ("| *em* x   | c\\|d   |", "| *em* x    | c\\|d   |"),
            ])
        );
        assert_eq!(typed(1, 2, 0, None, "!"), note_with(&[("| *em* x   | c\\|d   |", "| *em* x!  | c\\|d   |")]));
        assert_eq!(typed(1, 2, 1, None, "e"), note_with(&[("| *em* x   | c\\|d   |", "| *em* x   | c\\|de  |")]));
        assert_eq!(
            typed(1, 2, 0, None, "a|b"),
            note_with(&[
                ("| Mark     | Value  |", "| Mark       | Value  |"),
                ("| -------- | ------ |", "| ---------- | ------ |"),
                ("| **bold** | `a\\|b` |", "| **bold**   | `a\\|b` |"),
                ("| *em* x   | c\\|d   |", "| *em* xa\\|b | c\\|d   |"),
            ])
        );
        // Text that would read as emphasis is escaped.
        assert_eq!(typed(0, 1, 0, None, " *x*"), note_with(&[("| apple | 3 | red |", "| apple \\*x\\* | 3 | red |")]));
    }

    #[test]
    fn wide_characters_in_cells() {
        assert_eq!(typed(0, 1, 0, Some(0), "苹果"), note_with(&[("| apple | 3 | red |", "| 苹果apple | 3 | red |")]));
        assert_eq!(
            typed(1, 1, 0, None, "中"),
            note_with(&[
                ("| Mark     | Value  |", "| Mark       | Value  |"),
                ("| -------- | ------ |", "| ---------- | ------ |"),
                ("| **bold** | `a\\|b` |", "| **bold中** | `a\\|b` |"),
                ("| *em* x   | c\\|d   |", "| *em* x     | c\\|d   |"),
            ])
        );
    }

    #[test]
    fn deleting_in_cells_and_at_their_edges() {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 1, 2);
        let c = doc.delete_range(&p, 2, 3);
        assert_eq!(c.at, 2);
        assert_eq!(doc.save(), note_with(&[("| apple | 3 | red |", "| apple | 3 | re |")]));

        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 2, 0);
        doc.delete_range(&p, 0, 4);
        assert_eq!(doc.save(), note_with(&[("| pear | 10 | green |", "|   | 10 | green |")]));

        // Backspace at a cell's start and Enter join or split nothing.
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 1, 1);
        assert_eq!(doc.join_backward(&Caret { path: p.clone(), at: 0 }), None);
        assert_eq!(doc.enter(&Caret { path: p.clone(), at: 1 }), Caret { path: p, at: 1 });
        assert_eq!(doc.save(), NOTE);
    }

    #[test]
    fn typing_on_and_taking_it_back() {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 1, 2, 1);
        let mut c = Caret { path: p.clone(), at: len(&doc, &p) };
        let mut saved = Vec::new();
        for t in ["a", "b", "c"] {
            c = doc.insert_text(&c, t);
            saved.push(doc.save());
        }
        assert_eq!(saved[0], note_with(&[("| *em* x   | c\\|d   |", "| *em* x   | c\\|da  |")]));
        assert_eq!(saved[1], note_with(&[("| *em* x   | c\\|d   |", "| *em* x   | c\\|dab |")]));
        assert_eq!(
            saved[2],
            note_with(&[
                ("| Mark     | Value  |", "| Mark     | Value   |"),
                ("| -------- | ------ |", "| -------- | ------- |"),
                ("| **bold** | `a\\|b` |", "| **bold** | `a\\|b`  |"),
                ("| *em* x   | c\\|d   |", "| *em* x   | c\\|dabc |"),
            ])
        );
        // Deleting what was typed gives the table as read.
        doc.delete_range(&p, 3, 6);
        assert_eq!(doc.save(), NOTE);
    }

    #[test]
    fn enter_in_the_last_row_adds_one() {
        // `cellBelow`: no row below, so `addRowAfter`, then the cell below.
        let mut doc = Document::open(NOTE);
        let t = TextPath::top(2);
        assert!(doc.edit_table(&t, 2, 1, TableEdit::AddRowAfter));
        doc.insert_text(&Caret { path: cell(&doc, 0, 3, 1), at: 0 }, "n");
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| :--- | :-: | ---: |", "| :-- | :-: | --: |"),
                ("| pear | 10 | green |", "| pear | 10 | green |\n|   | n |   |"),
            ])
        );
        // Enter in the header row: the cell below, typing at its start.
        let mut doc = Document::open(NOTE);
        doc.insert_text(&Caret { path: cell(&doc, 0, 1, 2), at: 0 }, "n");
        assert_eq!(doc.save(), note_with(&[("| apple | 3 | red |", "| apple | 3 | nred |")]));
    }

    #[test]
    fn a_table_in_a_list_item() {
        let mut doc = Document::open("- item\n\n  | A | B |\n  | --- | --- |\n  | 1 | 2 |\n");
        let p = TextPath { block: 0, steps: vec![Step::List(0, 1)], cell: Some((1, 0)) };
        assert_eq!(doc.flat(&p).unwrap().text, "1");
        doc.insert_text(&Caret { path: p, at: 1 }, "x");
        assert_eq!(doc.save(), "- item\n\n  | A | B |\n  | --- | --- |\n  | 1x | 2 |\n");
    }

    #[test]
    fn one_session() {
        let mut doc = Document::open(NOTE);
        doc.insert_text(&Caret { path: cell(&doc, 0, 1, 0), at: 5 }, "s");
        // Tab selects the next cell's text; typing replaces it.
        let p = cell(&doc, 0, 1, 1);
        let c = doc.delete_between(&Caret { path: p.clone(), at: 0 }, &Caret { path: p.clone(), at: 1 });
        doc.insert_text(&c, "7");
        doc.insert_text(&Caret { path: cell(&doc, 0, 1, 2), at: 3 }, "|");
        // Down to the cell below at the same offset, then out of the table.
        doc.insert_text(&Caret { path: cell(&doc, 0, 2, 2), at: 4 }, "X");
        doc.insert_text(&Caret { path: TextPath::top(3), at: 0 }, "M");
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| apple | 3 | red |", "| apples | 7 | red\\| |"),
                ("| pear | 10 | green |", "| pear | 10 | greeXn |"),
                ("Middle paragraph.", "MMiddle paragraph."),
            ])
        );
        doc.insert_text(&Caret { path: cell(&doc, 1, 1, 0), at: 0 }, "Z");
        assert!(doc.save().contains("| Mark      | Value  |\n| --------- | ------ |\n| **Zbold** | `a\\|b` |\n| *em* x    | c\\|d   |"));
    }

    #[test]
    fn pasting_lines_into_a_cell() {
        // Electron: one paragraph pasted; its line break a soft break, which
        // the writer writes as a space (`cellText`), the table written whole.
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 1, 0);
        let c = doc.paste(&Caret { path: p.clone(), at: 5 }, " **b** x|y\nz");
        assert_eq!(doc.flat(&p).unwrap().text, "apple b x|y\nz");
        assert_eq!(c.at, "apple b x|y\nz".len());
        assert_eq!(doc.save(), note_with(&[("| :--- | :-: | ---: |", "| :-- | :-: | --: |"), ("| apple | 3 | red |", "| apple **b** x\\|y z | 3 | red |")]));
    }

    fn rect(doc: &Document, n: usize, anchor: (usize, usize), head: (usize, usize)) -> CellRect {
        CellRect { table: TextPath { cell: None, ..cell(doc, n, 0, 0) }, anchor, head }
    }

    #[test]
    fn emptying_selected_cells() {
        let mut doc = Document::open(NOTE);
        let r = rect(&doc, 0, (1, 0), (2, 1));
        assert!(doc.clear_cells(&r));
        assert_eq!(doc.save(), note_with(&[("| apple | 3 | red |", "|   |   | red |"), ("| pear | 10 | green |", "|   |   | green |")]));
        assert!(!doc.clear_cells(&r));
    }

    /// Text typed over selected cells (the gate: emptied, then typed with
    /// the head cell's marks).
    fn type_over(doc: &mut Document, r: &CellRect, text: &str) {
        let marks = doc.typing_marks_over(r);
        doc.clear_cells(r);
        crate::rules::insert_text_with_marks(doc, &Caret { path: r.cell(r.head), at: 0 }, text, Some(marks));
    }

    #[test]
    fn typing_over_selected_cells() {
        let mut doc = Document::open(NOTE);
        let r = rect(&doc, 1, (1, 0), (2, 1));
        type_over(&mut doc, &r, "Z");
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| Mark     | Value  |", "| Mark | Value |"),
                ("| -------- | ------ |", "| ---- | ----- |"),
                ("| **bold** | `a\\|b` |", "|      |       |"),
                ("| *em* x   | c\\|d   |", "|      | Z     |"),
            ])
        );
        // The head cell started bold: what is typed is bold.
        let mut doc = Document::open(NOTE);
        let r = rect(&doc, 1, (2, 0), (1, 0));
        type_over(&mut doc, &r, "Z");
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| Mark     | Value  |", "| Mark  | Value  |"),
                ("| -------- | ------ |", "| ----- | ------ |"),
                ("| **bold** | `a\\|b` |", "| **Z** | `a\\|b` |"),
                ("| *em* x   | c\\|d   |", "|       | c\\|d   |"),
            ])
        );
    }

    #[test]
    fn copying_selected_cells() {
        let doc = Document::open(NOTE);
        assert_eq!(doc.copy_cells(&rect(&doc, 0, (0, 1), (2, 2))).unwrap(), "| Qty | Note |\n| :-: | --: |\n| 3 | red |\n| 10 | green |");
    }

    #[test]
    fn pasting_a_table_into_a_cell() {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 2, 1);
        let (_, r) = doc.paste_into_cell(&Caret { path: p, at: 0 }, "| A | B | C |\n| :- | - | -: |\n| 1 | 2 | 3 |");
        let r = r.unwrap();
        assert_eq!((r.anchor, r.head), ((2, 1), (3, 3)));
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| Name | Qty | Note |", "| Name | Qty | Note |   |"),
                ("| :--- | :-: | ---: |", "| :-- | :-: | --: | --- |"),
                ("| apple | 3 | red |", "| apple | 3 | red |   |"),
                ("| pear | 10 | green |", "| pear | A | B | C |\n|   | 1 | 2 | 3 |"),
            ])
        );
    }

    #[test]
    fn pasting_paragraphs_into_a_cell_cuts_the_table() {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 1, 1);
        let c = doc.paste(&Caret { path: p, at: 1 }, "p\n\nq");
        assert_eq!(doc.flat(&c.path).unwrap().text, "q");
        assert_eq!(c.at, 1);
        assert_eq!(
            doc.save(),
            note_with(&[
                ("| :--- | :-: | ---: |", "| :-- | :-: | --: |"),
                ("| apple | 3 | red |", "| apple | 3p |   |\n\nq\n\n|   |   | red |\n| --- | --- | --: |"),
            ])
        );
    }

    #[test]
    fn formulas_with_pipes_in_cells() {
        // A pipe inside a formula does not end its cell (Electron's
        // `folio_math_tables`), and is written as it is.
        let mut doc = Document::open("| a | b |\n| - | - |\n| $p|q$ x | y |\n");
        let p = TextPath { block: 0, steps: Vec::new(), cell: Some((1, 0)) };
        assert_eq!(doc.table_cells(&TextPath::top(0)), Some((2, 2)));
        let texts = doc.cell_texts(&TextPath::top(0)).unwrap();
        assert_eq!(texts.flat(1, 0).unwrap().atoms, vec![Inline::math("p|q")]);
        assert!(texts.flat(2, 0).is_none());
        assert_eq!(doc.flat(&p).unwrap().atoms, vec![Inline::math("p|q")]);
        let end = doc.flat(&p).unwrap().text.len();
        doc.insert_text(&Caret { path: p.clone(), at: end }, "z");
        assert_eq!(doc.save(), "| a | b |\n| - | - |\n| $p|q$ xz | y |\n");
        // Open for editing: its source in the cell, written as it is.
        let r = doc.open_formula(&p, 0).unwrap();
        assert_eq!(&doc.flat(&p).unwrap().text[r.clone()], "$p|q$");
        assert_eq!(doc.open_cells(0), vec![p.clone()]);
        doc.insert_text(&Caret { path: p.clone(), at: r.end - 1 }, "|r");
        assert!(doc.save().contains("| $p|q|r$ xz | y |"));
        doc.close_formulas(&p, None);
        assert!(doc.open_cells(0).is_empty());
        assert_eq!(doc.flat(&p).unwrap().atoms, vec![Inline::math("p|q|r")]);
        assert_eq!(doc.save(), "| a | b |\n| - | - |\n| $p|q|r$ xz | y |\n");
    }

    #[test]
    fn looking_for_open_formulas_skips_tables_without_live_trees() {
        let doc = Document::open(NOTE);
        let table = cell(&doc, 0, 1, 0).block;
        table_reads::take();
        assert!(doc.open_cells(table).is_empty());
        assert_eq!(table_reads::take(), 0);
    }

    #[test]
    fn open_formulas_are_looked_up_once_a_table() {
        // Two tables in one quote, each with a formula open in its last row.
        let looked_up = |rows: usize| {
            let table = format!("> | a | b |\n> | - | - |\n{}> | $x$ | y |\n", "> | 1 | 2 |\n".repeat(rows));
            let mut doc = Document::open(&format!("{table}>\n> between\n>\n{}", table.replace("$x$", "$z$")));
            let formulas: Vec<TextPath> = doc.places_in(0).into_iter().filter(|p| p.cell == Some((rows + 1, 0))).collect();
            assert_eq!(formulas.len(), 2);
            for p in &formulas {
                doc.open_formula(p, 0).unwrap();
            }
            table_reads::take();
            assert_eq!(doc.open_cells(0), formulas);
            table_reads::take()
        };
        let few = looked_up(1);
        assert!(few > 0);
        assert_eq!(looked_up(200), few);
    }

    #[test]
    fn pasting_with_type_markdown_off_inserts_literal_text_in_cell() {
        let mut doc = Document::open(NOTE);
        let p = cell(&doc, 0, 1, 1);
        let (_, r) = doc.paste_into_cell_with(&Caret { path: p, at: 1 }, "**x** | `y`", false);
        assert!(r.is_none());
        assert_eq!(
            doc.save(),
            note_with(&[("| apple | 3 | red |", "| apple | 3\\*\\*x\\*\\* \\| \\`y\\` | red |")])
        );
    }
}
