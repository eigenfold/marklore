//! Structure edits on GFM pipe tables (`Block::Raw { kind: RawKind::Table }`)
//! as the Electron editor's right-click menu makes them (`src/rich/menu.js`:
//! rows, columns, a column's alignment, deleting or inserting a table).
//!
//! A table is read as Electron's tree holds it (`src/markdown.js` with
//! markdown-it's table rule: each cell's text, alignment and whether it is a
//! header cell), edited as `prosemirror-tables` edits it, and written as
//! Electron's `write` does: the change between two writings of the table
//! (`table` in `src/rich/markdown.js`) is carried onto the table's own text
//! where the two line up, when that reads back as the edited table; else the
//! table is written whole.

use crate::doc::{Document, Entry};
use crate::edit::{Caret, TextPath};
use crate::merge::splices;
use crate::model::{Block, RawKind};
pub use crate::rawview::Align;

/// The table Electron's `insertTable` puts in: two columns, an empty header
/// row and one empty row, as its writer writes it.
pub const NEW_TABLE: &str = "|   |   |\n| --- | --- |\n|   |   |";

/// Whether a cell's inline events read wholly bold: everything shown is inside
/// a strong span (`**…**` or `__…__`), also where that span sits inside other
/// formatting (`*__Label__*`, a link), with only white space outside it.
pub(crate) fn is_strong_events<'a>(
    events: impl IntoIterator<Item = pulldown_cmark::Event<'a>>,
) -> bool {
    use pulldown_cmark::{Event, Tag, TagEnd};
    let mut strong = 0usize;
    let mut bold = false;
    for event in events {
        match event {
            Event::Start(Tag::Strong) => strong += 1,
            Event::End(TagEnd::Strong) => strong = strong.saturating_sub(1),
            Event::Start(Tag::Paragraph | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. })
            | Event::End(TagEnd::Paragraph | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link) => {}
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) => {
                if t.trim().is_empty() {
                    continue;
                }
                if strong == 0 {
                    return false;
                }
                bold = true;
            }
            Event::InlineHtml(_) if strong > 0 => {}
            _ => return false,
        }
    }
    bold
}

/// Whether a cell's Markdown, trimmed, reads wholly bold: everything shown
/// is inside a strong span (`**…**` or `__…__`), also where that span sits
/// inside other formatting (`*__Label__*`, a link), with only white space
/// outside it.
pub fn is_strong_cell(text: &str) -> bool {
    is_strong_events(pulldown_cmark::Parser::new_ext(text.trim(), crate::read::options()))
}

/// `Table::header_is_blank` for a header row given as its cells' Markdown.
pub fn cells_are_blank<'a>(cells: impl IntoIterator<Item = &'a str>) -> bool {
    cells.into_iter().all(|c| c.trim().is_empty())
}

/// `Table::first_column_is_row_header` for the body rows given as their
/// first cells' Markdown (`None`: a row without cells); no rows never are.
pub fn first_cells_are_row_headers<'a>(first_cells: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    let mut any = false;
    for cell in first_cells {
        if !cell.is_some_and(is_strong_cell) {
            return false;
        }
        any = true;
    }
    any
}

/// An edit at one cell of a table (`row` 0 is the header row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableEdit {
    AddRowBefore,
    AddRowAfter,
    AddColumnBefore,
    AddColumnAfter,
    AlignColumn(Align),
    DeleteRow,
    DeleteColumn,
}

/// One cell as Electron's tree holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// The cell's Markdown, trimmed (escaped pipes kept as written).
    pub text: String,
    pub align: Align,
    /// A `table_header` cell (the header row as read; rows and columns added
    /// next to header cells take their kind as `prosemirror-tables` does).
    pub header: bool,
}

impl Cell {
    fn empty(header: bool) -> Cell {
        Cell { text: String::new(), align: Align::None, header }
    }
}

/// A table as Electron's tree holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    /// Whether its columns were padded to line up (`-{4,}` in the delimiter
    /// row as read), kept through edits.
    pub padded: bool,
    /// `rows[0]` is the first row (the header as read); every row has the
    /// same number of cells.
    pub rows: Vec<Vec<Cell>>,
}

impl Table {
    /// Reads a pipe table as markdown-it's table rule does; `None` when the
    /// text is not exactly one table.
    pub fn parse(source: &str) -> Option<Table> {
        let source = crate::strip_eol(source);
        let lines: Vec<&str> = source.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        if lines.len() < 2 || lines.iter().any(|l| l.trim().is_empty()) {
            return None;
        }
        // The delimiter row: split on every pipe; empty only at either end.
        let parts: Vec<&str> = lines[1].trim_start().split('|').collect();
        let mut aligns = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let t = part.trim();
            if t.is_empty() {
                if i == 0 || i + 1 == parts.len() {
                    continue;
                }
                return None;
            }
            aligns.push(align_of(t)?);
        }
        let head = lines[0].trim();
        if !head.contains('|') {
            return None;
        }
        let header = split_row(head);
        if header.is_empty() || header.len() != aligns.len() {
            return None;
        }
        let padded = lines[1].contains("----");
        let width = aligns.len();
        let row = |cells: Vec<String>, header: bool| -> Vec<Cell> {
            (0..width)
                .map(|c| Cell { text: cells.get(c).cloned().unwrap_or_default(), align: aligns[c], header })
                .collect()
        };
        let mut rows = vec![row(header, true)];
        for line in &lines[2..] {
            rows.push(row(split_row(line.trim()), false));
        }
        Some(Table { padded, rows })
    }

    pub fn width(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }

    /// Whether every header cell is empty (only white space): a table
    /// written without a header row. Reading views, exports and rich copy
    /// leave such a header out; the file keeps it, as Markdown needs one.
    pub fn header_is_blank(&self) -> bool {
        self.rows.first().is_some_and(|row| cells_are_blank(row.iter().map(|c| c.text.as_str())))
    }

    /// Whether the first column is a row-header column: every body row's
    /// first cell is wholly bold (`is_strong_cell`). A table without body
    /// rows never is.
    pub fn first_column_is_row_header(&self) -> bool {
        first_cells_are_row_headers(self.rows.iter().skip(1).map(|row| row.first().map(|c| c.text.as_str())))
    }

    pub fn height(&self) -> usize {
        self.rows.len()
    }

    fn row_is_header(&self, r: usize) -> bool {
        self.rows.get(r).is_some_and(|row| row.iter().all(|c| c.header))
    }

    fn column_is_header(&self, c: usize) -> bool {
        self.rows.iter().all(|row| row.get(c).is_some_and(|cell| cell.header))
    }

    /// Applies `edit` at cell `(row, col)` as `prosemirror-tables` and
    /// Electron's `align` do. `false` when nothing changes (the only row or
    /// column cannot be deleted; an alignment the column already has).
    pub fn apply(&mut self, row: usize, col: usize, edit: TableEdit) -> bool {
        let (width, height) = (self.width(), self.height());
        if row >= height || col >= width {
            return false;
        }
        match edit {
            TableEdit::AddRowBefore => self.add_row(row),
            TableEdit::AddRowAfter => self.add_row(row + 1),
            TableEdit::AddColumnBefore => self.add_column(col),
            TableEdit::AddColumnAfter => self.add_column(col + 1),
            TableEdit::AlignColumn(a) => {
                let mut changed = false;
                for r in &mut self.rows {
                    changed |= r[col].align != a;
                    r[col].align = a;
                }
                return changed;
            }
            TableEdit::DeleteRow => {
                if height == 1 {
                    return false;
                }
                self.rows.remove(row);
            }
            TableEdit::DeleteColumn => {
                if width == 1 {
                    return false;
                }
                for r in &mut self.rows {
                    r.remove(col);
                }
            }
        }
        true
    }

    /// `prosemirror-tables` `addRow`: the new row's cells are of the kind of
    /// the row above (of the row below at the top), plain cells next to a
    /// header row at either end; no alignment.
    fn add_row(&mut self, at: usize) {
        let height = self.height();
        let mut refrow: Option<isize> = Some(if at > 0 { -1 } else { 0 });
        if self.row_is_header((at as isize + refrow.unwrap()) as usize) {
            refrow = if at == 0 || at == height { None } else { Some(0) };
        }
        let cells = (0..self.width())
            .map(|c| {
                let header = refrow.is_some_and(|d| self.rows[(at as isize + d) as usize][c].header);
                Cell::empty(header)
            })
            .collect();
        self.rows.insert(at, cells);
    }

    /// `prosemirror-tables` `addColumn`, likewise by columns.
    fn add_column(&mut self, at: usize) {
        let width = self.width();
        let mut refcol: Option<isize> = Some(if at > 0 { -1 } else { 0 });
        if self.column_is_header((at as isize + refcol.unwrap()) as usize) {
            refcol = if at == 0 || at == width { None } else { Some(0) };
        }
        for r in &mut self.rows {
            let header = refcol.is_some_and(|d| r[(at as isize + d) as usize].header);
            r.insert(at, Cell::empty(header));
        }
    }

    /// The table as Electron's writer writes it (`table` in
    /// `src/rich/markdown.js`): alignments from the first row, padded columns
    /// lined up (wide characters count twice).
    pub fn to_markdown(&self) -> String {
        let aligns: Vec<Align> = self.rows[0].iter().map(|c| c.align).collect();
        let widths: Vec<usize> = (0..aligns.len())
            .map(|c| {
                if self.padded {
                    self.rows.iter().map(|r| text_width(&r[c].text)).max().unwrap_or(0).max(3)
                } else {
                    3
                }
            })
            .collect();
        let pad = |text: &str, c: usize| -> String {
            if !self.padded {
                return if text.is_empty() { " ".to_string() } else { text.to_string() };
            }
            let room = widths[c].saturating_sub(text_width(text));
            match aligns[c] {
                Align::Right => format!("{}{text}", " ".repeat(room)),
                Align::Center => format!("{}{text}{}", " ".repeat(room / 2), " ".repeat(room - room / 2)),
                _ => format!("{text}{}", " ".repeat(room)),
            }
        };
        let line = |row: &[Cell]| -> String {
            let cells: Vec<String> = (0..aligns.len()).map(|c| pad(&row[c].text, c)).collect();
            format!("| {} |", cells.join(" | "))
        };
        let rule: Vec<String> = aligns
            .iter()
            .zip(&widths)
            .map(|(a, &w)| match a {
                Align::Center => format!(":{}:", "-".repeat(w - 2)),
                Align::Right => format!("{}:", "-".repeat(w - 1)),
                Align::Left => format!(":{}", "-".repeat(w - 1)),
                Align::None => "-".repeat(w),
            })
            .collect();
        let mut lines = vec![line(&self.rows[0]), format!("| {} |", rule.join(" | "))];
        lines.extend(self.rows[1..].iter().map(|r| line(r)));
        lines.join("\n")
    }
}

/// Whether `text` reads back as exactly `table` (Electron's `readsAs`).
pub fn reads_as(text: &str, table: &Table) -> bool {
    Table::parse(text).is_some_and(|t| t == *table)
}

/// The edited table's text (Electron's `write` and `merge` for one block):
/// its text as read when it is unchanged; else that text with the change
/// between the two writings carried over, when that reads back as the edited
/// table; else the table written whole. A table with no text of its own (a
/// new one) is written whole.
pub fn write_table(origin: Option<(&str, &Table)>, table: &Table) -> String {
    let after = table.to_markdown();
    if let Some((source, read)) = origin {
        if read == table {
            return source.to_string();
        }
        for merged in splices(source, &read.to_markdown(), &after) {
            if reads_as(&merged, table) {
                return merged;
            }
        }
        return crate::match_crlf(source, &after);
    }
    after
}

fn align_of(t: &str) -> Option<Align> {
    let left = t.starts_with(':');
    let right = t.len() > 1 && t.ends_with(':');
    let mid = &t[usize::from(left)..t.len() - usize::from(right)];
    if mid.is_empty() || !mid.bytes().all(|b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (true, false) => Align::Left,
        (false, true) => Align::Right,
        (false, false) => Align::None,
    })
}

/// Returns the byte span inside `line` for each cell according to
/// `Table::parse`'s pipe-splitting and formula-pipe rules.
pub fn row_cell_byte_spans(line: &str) -> Vec<std::ops::Range<usize>> {
    let lead = line.len() - line.trim_start().len();
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut char_bytes: Vec<usize> = trimmed.char_indices().map(|(i, _)| i).collect();
    char_bytes.push(trimmed.len());
    let guarded = math_pipes(&chars);
    let mut parts: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start_byte = 0usize;
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '|' && !guarded[i] && !(i > 0 && chars[i - 1] == '\\') {
            let end_byte = char_bytes[i];
            parts.push(start_byte..end_byte);
            start_byte = char_bytes[i + 1];
        }
    }
    parts.push(start_byte..trimmed.len());
    if parts.first().is_some_and(|r| r.is_empty()) {
        parts.remove(0);
    }
    if parts.last().is_some_and(|r| r.is_empty()) {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|r| (lead + r.start)..(lead + r.end))
        .collect()
}

/// A row's cells, trimmed, as markdown-it's `escapedSplit` splits it (a pipe
/// right after a backslash does not split), after Electron's
/// `folio_math_tables` has hidden the pipes inside formulas; an empty first
/// or last part (the outer pipes) dropped.
fn split_row(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let guarded = math_pipes(&chars);
    let mut parts = Vec::new();
    let mut cur = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '|' && !guarded[i] && !(i > 0 && chars[i - 1] == '\\') {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    if parts.first().is_some_and(String::is_empty) {
        parts.remove(0);
    }
    if parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    parts.into_iter().map(|p| p.trim().to_string()).collect()
}

/// The pipes Electron hides from the table rule (`src/markdown.js`,
/// `folio_math_tables`): unescaped pipes inside `\(..\)`, `$$..$$` and
/// `$..$` formulas; code spans are passed over as they are.
pub(crate) fn math_pipes(s: &[char]) -> Vec<bool> {
    let mut guard = vec![false; s.len()];
    // Once no `closer` stands after a place, none does after a later one.
    const TICK: usize = 0;
    const PAREN: usize = 1;
    const DOLLAR: usize = 2;
    const CLOSERS: [&[char]; 3] = [&['`'], &['\\', ')'], &['$']];
    let mut gone = [false; 3];
    let mut find = |closer: usize, from: usize| {
        if gone[closer] {
            return None;
        }
        let at = (from..s.len()).find(|&j| s[j..].starts_with(CLOSERS[closer]));
        gone[closer] = at.is_none();
        at
    };
    let mark = |from: usize, to: usize, guard: &mut Vec<bool>| {
        for k in from..to {
            if s[k] == '|' && !(k > from && s[k - 1] == '\\') {
                guard[k] = true;
            }
        }
    };
    let mut i = 0;
    while i < s.len() {
        // `[^`]*` between two backticks: kept as it is.
        if s[i] == '`' {
            if let Some(j) = find(TICK, i + 1) {
                i = j + 1;
                continue;
            }
        }
        if s[i..].starts_with(&['\\', '(']) {
            if let Some(j) = find(PAREN, i + 2) {
                mark(i, j + 2, &mut guard);
                i = j + 2;
                continue;
            }
        }
        if s[i..].starts_with(&['$', '$']) {
            // `\$\$[^$]+\$\$`
            if let Some(j) = find(DOLLAR, i + 2).filter(|&j| j > i + 2 && s.get(j + 1) == Some(&'$')) {
                mark(i, j + 2, &mut guard);
                i = j + 2;
                continue;
            }
        }
        if s[i] == '$' && !(i > 0 && s[i - 1].is_ascii_digit()) && s.get(i + 1).is_some_and(|c| !c.is_whitespace()) {
            // `(?<!\d)\$(?!\s)[^$\n]*?(?<!\s)\$`: the next dollar closes it.
            if let Some(j) = find(DOLLAR, i + 1).filter(|&j| !s[j - 1].is_whitespace()) {
                mark(i, j + 1, &mut guard);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    guard
}

/// `src` with the pipes inside formulas hidden from the table rule (Electron's
/// `folio_math_tables`), so `| $a|b$ | c |` reads as a row of two cells, and
/// the character that stands for them. It is of the same length and not in
/// `src`, so offsets stay; whoever reads the parsed text puts the pipes back,
/// in code as in prose, so no line needs to be known as code here.
pub(crate) fn mask_math_pipes(src: &str) -> Option<(String, char)> {
    if !src.contains('|') || !(src.contains('$') || src.contains("\\(")) {
        return None;
    }
    let marker = ('\u{1}'..='\u{8}').chain('\u{e}'..='\u{1f}').find(|&c| !src.contains(c))?;
    let mut out = String::with_capacity(src.len());
    for line in src.split_inclusive('\n') {
        if line.contains('|') {
            let chars: Vec<char> = line.chars().collect();
            let guard = math_pipes(&chars);
            out.extend(chars.iter().zip(guard).map(|(&c, g)| if g { marker } else { c }));
        } else {
            out.push_str(line);
        }
    }
    (out != src).then_some((out, marker))
}

/// Column width as Electron's `textWidth` counts it.
fn text_width(text: &str) -> usize {
    text.chars()
        .map(|ch| match ch as u32 {
            0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
}

impl Document {
    /// The table at `path` as Electron's tree would hold it now.
    pub fn table_at(&self, path: &TextPath) -> Option<Table> {
        let Some(Block::Raw { source, kind: RawKind::Table, .. }) = self.node(path) else { return None };
        self.tables.get(source).cloned().or_else(|| Table::parse(source))
    }

    /// The text a change to the table at `path` is carried onto, and the
    /// table it reads as: Electron carries every change from the table as
    /// read from the file (a top-level block); a table inside a list item
    /// from its text now (`now`).
    pub(crate) fn table_origin(&self, path: &TextPath, now: Table) -> Option<(String, Table)> {
        if path.steps.is_empty() {
            self.blocks[path.block]
                .origin
                .and_then(|k| match (&self.slots()[k].node, &self.slots()[k].text) {
                    (Block::Raw { kind: RawKind::Table, .. }, Some(text)) => Some(text.clone()),
                    _ => None,
                })
                .and_then(|text| Table::parse(&text).map(|t| (text, t)))
        } else {
            // Its lines after the first keep the item's indent as read; the
            // list writes that indent itself.
            match self.node(path) {
                Some(Block::Raw { source, .. }) => {
                    Some((source.split('\n').map(str::trim_start).collect::<Vec<_>>().join("\n"), now))
                }
                _ => None,
            }
        }
    }

    /// Edits the table at `path` at cell `(row, col)`; `false` when that is
    /// not a table or nothing changes.
    pub fn edit_table(&mut self, path: &TextPath, row: usize, col: usize, edit: TableEdit) -> bool {
        let Some(now) = self.table_at(path) else { return false };
        let mut table = now.clone();
        if !table.apply(row, col, edit) {
            return false;
        }
        let origin = self.table_origin(path, now);
        let text = write_table(origin.as_ref().map(|(s, t)| (s.as_str(), t)), &table);
        self.tables.insert(text.clone(), table);
        if let Some(Block::Raw { source, .. }) = self.node_mut(path) {
            crate::edit::replace_source(source, None, &text, None);
        }
        true
    }

    /// Deletes the table at `path` (`prosemirror-tables` `deleteTable`); the
    /// caret goes to the start of the text block after it, else to the end
    /// of the one before (an empty paragraph when nothing is left).
    pub fn delete_table(&mut self, path: &TextPath) -> Option<Caret> {
        if !matches!(self.node(path), Some(Block::Raw { kind: RawKind::Table, .. })) {
            return None;
        }
        let (_, restored) = self.remove_preserving_defs(path);
        if self.blocks.is_empty() {
            self.blocks.push(Entry::new(Block::empty_paragraph(), None));
        }
        let paths = self.text_paths();
        let cut = TextPath { block: path.block + restored, ..path.clone() };
        if let Some(after) = paths.iter().find(|p| **p >= cut) {
            return Some(Caret { path: after.clone(), at: 0 });
        }
        let before = paths.iter().rfind(|p| restored == 0 || p.block < path.block)?;
        let at = self.flat(before).map_or(0, |f| f.text.len());
        Some(Caret { path: before.clone(), at })
    }

    /// Electron's `insertTable`: a new table after top-level block `after`;
    /// returns its index.
    pub fn insert_table_after(&mut self, after: usize) -> usize {
        self.insert_table_source_after(after, NEW_TABLE.to_string())
    }

    /// Inserts the table written as `source` after block `after`.
    pub fn insert_table_source_after(&mut self, after: usize, source: String) -> usize {
        let at = (after + 1).min(self.blocks.len());
        self.blocks.insert(at, Entry::new(Block::raw(source, RawKind::Table), None));
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected notes are Electron's own output: its table commands
    // (`prosemirror-tables`, `menu.js` `align` and `insertTable`) and its
    // `write` run with Node on the same notes and edits.

    use TableEdit::*;

    fn edit(src: &str, steps: &[(usize, usize, usize, TableEdit)]) -> Vec<(bool, String)> {
        let mut doc = Document::open(src);
        let mut out = Vec::new();
        for &(block, row, col, e) in steps {
            let ok = doc.edit_table(&TextPath::top(block), row, col, e);
            out.push((ok, doc.save()));
        }
        out
    }

    fn one(src: &str, block: usize, row: usize, col: usize, e: TableEdit) -> String {
        edit(src, &[(block, row, col, e)]).pop().unwrap().1
    }

    const ALIGNED: &str = "Before\n\n| A | B |\n| :--- | ---: |\n| 1 | 2 |\n| 3 | 4 |\n\nAfter\n";

    #[test]
    fn rows_and_columns_in_an_aligned_table() {
        let cases: [(usize, usize, TableEdit, &str); 13] = [
            (0, 0, AddRowBefore, "|   |   |\n| --- | --- |\n| A | B |\n| 1 | 2 |\n| 3 | 4 |"),
            (0, 0, AddRowAfter, "| A | B |\n| :-- | --: |\n|   |   |\n| 1 | 2 |\n| 3 | 4 |"),
            (1, 0, AddRowBefore, "| A | B |\n| :-- | --: |\n|   |   |\n| 1 | 2 |\n| 3 | 4 |"),
            (1, 0, AddRowAfter, "| A | B |\n| :-- | --: |\n| 1 | 2 |\n|   |   |\n| 3 | 4 |"),
            (2, 1, AddRowAfter, "| A | B |\n| :-- | --: |\n| 1 | 2 |\n| 3 | 4 |\n|   |   |"),
            (1, 0, AddColumnBefore, "|   | A | B |\n| --- | :-- | --: |\n|   | 1 | 2 |\n|   | 3 | 4 |"),
            (1, 0, AddColumnAfter, "| A |   | B |\n| :-- | --- | --: |\n| 1 |   | 2 |\n| 3 |   | 4 |"),
            (0, 1, AddColumnAfter, "| A | B |   |\n| :-- | --: | --- |\n| 1 | 2 |   |\n| 3 | 4 |   |"),
            (1, 1, AlignColumn(Align::Center), "| A | B |\n| :--- | :--: |\n| 1 | 2 |\n| 3 | 4 |"),
            (1, 0, AlignColumn(Align::Left), "| A | B |\n| :--- | ---: |\n| 1 | 2 |\n| 3 | 4 |"),
            (0, 0, DeleteRow, "| 1 | 2 |\n| :-- | --: |\n| 3 | 4 |"),
            (1, 0, DeleteRow, "| A | B |\n| :--- | ---: |\n| 3 | 4 |"),
            (1, 0, DeleteColumn, "| B |\n| --: |\n| 2 |\n| 4 |"),
        ];
        for (row, col, e, table) in cases {
            assert_eq!(one(ALIGNED, 1, row, col, e), format!("Before\n\n{table}\n\nAfter\n"), "{e:?} at {row},{col}");
        }
        // The alignment it already has: no change, no undo step.
        assert!(!edit(ALIGNED, &[(1, 1, 0, AlignColumn(Align::Left))])[0].0);
    }

    #[test]
    fn padded_table_with_marks_and_escaped_pipes() {
        let src = "Before\n\n| Name   | Val  |\n| :----- | ---: |\n| **hi** | `a\\|b` |\n| *x*    | c\\|d |\n\nAfter\n";
        assert_eq!(
            one(src, 1, 1, 0, AddRowAfter),
            "Before\n\n| Name   |    Val |\n| :----- | -----: |\n| **hi** | `a\\|b` |\n|        |        |\n| *x*    |   c\\|d |\n\nAfter\n"
        );
        assert_eq!(
            one(src, 1, 1, 0, AlignColumn(Align::Center)),
            "Before\n\n|  Name  |    Val |\n| :----: | -----: |\n| **hi** | `a\\|b` |\n|  *x*   | c\\|d |\n\nAfter\n"
        );
        assert_eq!(
            one(src, 1, 2, 0, DeleteColumn),
            "Before\n\n|    Val |\n| -----: |\n| `a\\|b` |\n| c\\|d |\n\nAfter\n"
        );
    }

    #[test]
    fn wide_characters_formulas_marks_ragged_rows() {
        let cjk = "| 中文 | Val |\n| ---- | --- |\n| 好   | 1   |\n";
        assert_eq!(one(cjk, 0, 1, 0, AddRowAfter), "| 中文 | Val |\n| ---- | --- |\n| 好   | 1   |\n|      |     |\n");
        assert_eq!(one(cjk, 0, 1, 0, AlignColumn(Align::Center)), "| 中文 | Val |\n| :--: | --- |\n|  好  | 1   |\n");

        let math = "| F | C | T |\n| --- | --- | --- |\n| $|x|$ | `a\\|b` | x\\|y |\n";
        assert_eq!(
            one(math, 0, 1, 0, AddRowAfter),
            "| F | C | T |\n| --- | --- | --- |\n| $|x|$ | `a\\|b` | x\\|y |\n|   |   |   |\n"
        );

        let marks = "| *em* _em2_ | **b** __b2__ | ~~s~~ | [l](u \"t\") | a * b |\n| --- | --- | --- | --- | --- |\n| 1 | 2 | 3 | 4 | <tag> |\n";
        assert_eq!(
            one(marks, 0, 1, 0, AddRowAfter),
            format!("{}|   |   |   |   |   |\n", marks)
        );

        let more = "| x |\n| --- |\n| \\*lit\\* |\n| a_b_c |\n| <b>h</b> |\n| `co\\`de` |\n| 1. x |\n| # x |\n| ![i](p.png) |\n| a  b |\n";
        assert_eq!(
            one(more, 0, 0, 0, AddRowAfter),
            "| x |\n| --- |\n|   |\n| \\*lit\\* |\n| a_b_c |\n| <b>h</b> |\n| `co\\`de` |\n| 1. x |\n| # x |\n| ![i](p.png) |\n| a  b |\n"
        );

        let ragged = "| A | B | C |\n| --- | --- | --- |\n| 1 |\n| 2 | 3 | 4 | 5 |\n";
        assert_eq!(
            one(ragged, 0, 1, 0, AddRowAfter),
            "| A | B | C |\n| --- | --- | --- |\n| 1 |\n|   |   |   |\n| 2 | 3 | 4 | 5 |\n"
        );

        let bare = "A | B\n--- | :---:\n1 | 2\n";
        assert_eq!(one(bare, 0, 1, 0, AddRowAfter), "| A | B |\n| --- | :-: |\n| 1 | 2 |\n|   |   |\n");
    }

    #[test]
    fn last_row_and_column_as_prosemirror_tables() {
        let one_body = "| H1 | H2 |\n| --- | --- |\n| B1 | B2 |\n";
        assert_eq!(one(one_body, 0, 1, 0, DeleteRow), "| H1 | H2 |\n| --- | --- |\n");
        // The header row goes too: the row under it becomes the first.
        assert_eq!(one(one_body, 0, 0, 0, DeleteRow), "| B1 | B2 |\n| --- | --- |\n");
        // The only row and the only column stay.
        let header_only = "| H1 | H2 |\n| --- | --- |\n";
        assert_eq!(edit(header_only, &[(0, 0, 0, DeleteRow)])[0], (false, header_only.to_string()));
        let one_col = "| H1 |\n| --- |\n| B1 |\n";
        assert_eq!(edit(one_col, &[(0, 1, 0, DeleteColumn)])[0], (false, one_col.to_string()));
    }

    #[test]
    fn edits_carry_on_from_the_table_as_read() {
        // A row put above the header has no alignment; taken away again, the
        // table is as it was read.
        let src = "| A | B |\n| :--- | ---: |\n| 1 | 2 |\n";
        let out = edit(src, &[(0, 0, 0, AddRowBefore), (0, 0, 0, DeleteRow)]);
        assert_eq!(out[0].1, "|   |   |\n| --- | --- |\n| A | B |\n| 1 | 2 |\n");
        assert_eq!(out[1].1, src);
    }

    #[test]
    fn deleting_and_inserting_tables() {
        let del = |src: &str, block: usize| {
            let mut doc = Document::open(src);
            let caret = doc.delete_table(&TextPath::top(block)).unwrap();
            (doc.save(), caret)
        };
        assert_eq!(del(ALIGNED, 1), ("Before\n\nAfter\n".to_string(), Caret { path: TextPath::top(1), at: 0 }));
        assert_eq!(del("| A | B |\n| --- | --- |\n| 1 | 2 |\n", 0).0, "\n");
        assert_eq!(del("Before\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n", 1), ("Before\n".to_string(), Caret { path: TextPath::top(0), at: 6 }));
        assert_eq!(del("| A | B |\n| --- | --- |\n| 1 | 2 |\n\nAfter\n", 0).0, "After\n");

        let ins = |src: &str, after: usize| {
            let mut doc = Document::open(src);
            doc.insert_table_after(after);
            doc.save()
        };
        assert_eq!(ins("Before\n\nAfter\n", 0), "Before\n\n|   |   |\n| --- | --- |\n|   |   |\n\nAfter\n");
        assert_eq!(ins("Before\n", 0), "Before\n\n|   |   |\n| --- | --- |\n|   |   |\n");
        assert_eq!(ins("Before", 0), "Before\n\n|   |   |\n| --- | --- |\n|   |   |");
        assert_eq!(ins("", 0), "\n\n|   |   |\n| --- | --- |\n|   |   |");
        assert_eq!(ins("\n", 0), "\n\n|   |   |\n| --- | --- |\n|   |   |\n");
        assert_eq!(ins("- one\n- two\n\nAfter\n", 0), "- one\n- two\n\n|   |   |\n| --- | --- |\n|   |   |\n\nAfter\n");
        assert_eq!(ins("# H\nText\n", 0), "# H\n\n|   |   |\n| --- | --- |\n|   |   |\n\nText\n");
    }

    #[test]
    fn tables_inside_list_items() {
        let src = "- item\n\n  | A | B |\n  | --- | --- |\n  | 1 | 2 |\n";
        let mut doc = Document::open(src);
        let path = TextPath { block: 0, steps: vec![crate::edit::Step::List(0, 1)], cell: None };
        assert!(doc.edit_table(&path, 1, 0, AddRowAfter));
        assert_eq!(doc.save(), "- item\n\n  | A | B |\n  | --- | --- |\n  | 1 | 2 |\n  |   |   |\n");

        let mut doc = Document::open("- item\n\n  | A | B |\n  | --- | --- |\n  | 1 | 2 |\n- next\n");
        assert!(doc.delete_table(&path).is_some());
        assert_eq!(doc.save(), "- item\n\n- next\n");
    }

    /// The whole menu once over a note with two tables (one aligned, one
    /// padded with marks and escaped pipes), saved after each edit: Electron's
    /// notes after the same edits in one session.
    #[test]
    fn every_menu_entry_in_one_session() {
        let src = "# Tables\n\nIntro paragraph.\n\n| Name | Qty | Note |\n| :--- | :-: | ---: |\n| apple | 3 | red |\n| pear | 10 | green |\n\nMiddle paragraph.\n\n| Mark     | Value  |\n| -------- | ------ |\n| **bold** | `a\\|b` |\n| *em* x   | c\\|d   |\n\nEnd paragraph.\n";
        let t0 = "| Name | Qty | Note |\n| :-- | :-: | --: |\n|   |   |   |\n| apple | 3 | red |\n|   |   |   |\n| pear | 10 | green |";
        let t0r = "| Name | Qty | Note |\n| --: | :-: | --: |\n|   |   |   |\n|   |   |   |\n| pear | 10 | green |";
        let t1 = "|     | Mark     | Value  |\n| --- | :------- | :----: |\n|     | **bold** | `a\\|b` |\n|     | *em* x   |  c\\|d  |";
        let wrap = |a: &str, b: &str| format!("# Tables\n\nIntro paragraph.\n\n{a}\n\nMiddle paragraph.\n\n{b}\n\nEnd paragraph.\n");
        let mut doc = Document::open(src);
        let step = |doc: &mut Document, block: usize, row: usize, col: usize, e: TableEdit| {
            assert!(doc.edit_table(&TextPath::top(block), row, col, e));
            doc.save()
        };
        let s = step(&mut doc, 2, 1, 0, AddRowBefore);
        assert_eq!(s, wrap("| Name | Qty | Note |\n| :-- | :-: | --: |\n|   |   |   |\n| apple | 3 | red |\n| pear | 10 | green |", "| Mark     | Value  |\n| -------- | ------ |\n| **bold** | `a\\|b` |\n| *em* x   | c\\|d   |"));
        let s = step(&mut doc, 2, 2, 1, AddRowAfter);
        assert_eq!(s, wrap(t0, "| Mark     | Value  |\n| -------- | ------ |\n| **bold** | `a\\|b` |\n| *em* x   | c\\|d   |"));
        let s = step(&mut doc, 4, 1, 0, AddColumnBefore);
        assert_eq!(s, wrap(t0, "|     | Mark     | Value  |\n| --- | -------- | ------ |\n|     | **bold** | `a\\|b` |\n|     | *em* x   | c\\|d   |"));
        let s = step(&mut doc, 4, 0, 2, AddColumnAfter);
        assert_eq!(s, wrap(t0, "|     | Mark     | Value  |     |\n| --- | -------- | ------ | --- |\n|     | **bold** | `a\\|b` |     |\n|     | *em* x   | c\\|d   |     |"));
        let s = step(&mut doc, 4, 1, 1, AlignColumn(Align::Left));
        assert_eq!(s, wrap(t0, "|     | Mark     | Value  |     |\n| --- | :------- | ------ | --- |\n|     | **bold** | `a\\|b` |     |\n|     | *em* x   | c\\|d   |     |"));
        let s = step(&mut doc, 4, 2, 2, AlignColumn(Align::Center));
        assert_eq!(s, wrap(t0, "|     | Mark     | Value  |     |\n| --- | :------- | :----: | --- |\n|     | **bold** | `a\\|b` |     |\n|     | *em* x   |  c\\|d  |     |"));
        let s = step(&mut doc, 2, 0, 0, AlignColumn(Align::Right));
        assert_eq!(s, wrap("| Name | Qty | Note |\n| --: | :-: | --: |\n|   |   |   |\n| apple | 3 | red |\n|   |   |   |\n| pear | 10 | green |", "|     | Mark     | Value  |     |\n| --- | :------- | :----: | --- |\n|     | **bold** | `a\\|b` |     |\n|     | *em* x   |  c\\|d  |     |"));
        let s = step(&mut doc, 2, 2, 1, DeleteRow);
        assert_eq!(s, wrap(t0r, "|     | Mark     | Value  |     |\n| --- | :------- | :----: | --- |\n|     | **bold** | `a\\|b` |     |\n|     | *em* x   |  c\\|d  |     |"));
        let s = step(&mut doc, 4, 1, 3, DeleteColumn);
        assert_eq!(s, wrap(t0r, t1));
        doc.delete_table(&TextPath::top(2)).unwrap();
        assert_eq!(doc.save(), format!("# Tables\n\nIntro paragraph.\n\nMiddle paragraph.\n\n{t1}\n\nEnd paragraph.\n"));
        doc.insert_table_after(2);
        assert_eq!(doc.save(), format!("# Tables\n\nIntro paragraph.\n\nMiddle paragraph.\n\n{NEW_TABLE}\n\n{t1}\n\nEnd paragraph.\n"));
    }

    #[test]
    fn reading_rows_as_markdown_it() {
        // Code spans do not keep a pipe from splitting; formulas and a
        // backslash before it do.
        let t = Table::parse("| a | `x|y` | $p|q$ | \\(r|s\\) | b\\|c | 2$|$ |\n|---|---|---|---|---|---|---|---|\n").unwrap();
        let texts: Vec<&str> = t.rows[0].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["a", "`x", "y`", "$p|q$", "\\(r|s\\)", "b\\|c", "2$", "$"]);
        assert!(Table::parse("| a | b |\n|---|\n").is_none());
        assert!(Table::parse("| a |\n| --- |\n\n| b |").is_none());
        assert!(Table::parse("| a |\n| -x- |").is_none());
    }

    #[test]
    fn row_cell_byte_spans_respects_formula_and_escaped_pipes() {
        let line = "  | $a|b$ | target | \\(c|d\\) | x\\|y |";
        let spans = row_cell_byte_spans(line);
        let texts: Vec<&str> = spans.iter().map(|r| line[r.clone()].trim()).collect();
        assert_eq!(texts, ["$a|b$", "target", "\\(c|d\\)", "x\\|y"]);

        let no_outer = "first | $p|q$ | last";
        let spans2 = row_cell_byte_spans(no_outer);
        let texts2: Vec<&str> = spans2.iter().map(|r| no_outer[r.clone()].trim()).collect();
        assert_eq!(texts2, ["first", "$p|q$", "last"]);
    }

    #[test]
    fn blank_header_is_all_empty_header_cells() {
        assert!(Table::parse(NEW_TABLE).unwrap().header_is_blank());
        assert!(Table::parse("|  |\t|\n| --- | --- |").unwrap().header_is_blank());
        assert!(!Table::parse("|   | B |\n| --- | --- |\n| 1 | 2 |").unwrap().header_is_blank());
        assert!(!Table::parse("| A | B |\n| --- | --- |").unwrap().header_is_blank());
    }

    #[test]
    fn row_header_column_needs_every_body_first_cell_wholly_bold() {
        let rh = |src: &str| Table::parse(src).unwrap().first_column_is_row_header();
        // All bold, either delimiter.
        assert!(rh("| A | B |\n| --- | --- |\n| **x** | 1 |\n| __y z__ | 2 |"));
        assert!(rh("|   |   |\n| --- | --- |\n| **行 1** | 1 |"));
        // One plain cell.
        assert!(!rh("| A | B |\n| --- | --- |\n| **x** | 1 |\n| y | 2 |"));
        // A partly bold cell.
        assert!(!rh("| A | B |\n| --- | --- |\n| **x** | 1 |\n| **y** z | 2 |"));
        assert!(!rh("| A | B |\n| --- | --- |\n| **x** and **y** | 1 |"));
        // An empty cell.
        assert!(!rh("| A | B |\n| --- | --- |\n| **x** | 1 |\n|   | 2 |"));
        // No body rows; a bold header alone does not count.
        assert!(!rh("| **A** | B |\n| --- | --- |"));
        // Italic is not strong.
        assert!(!rh("| A | B |\n| --- | --- |\n| *x* | 1 |"));
        assert!(is_strong_cell("  **a** "));
        assert!(!is_strong_cell("****"));
        assert!(!is_strong_cell(""));
        // Bold inside other formatting, or bold throughout in pieces.
        assert!(rh("| A | B |\n| --- | --- |\n| *__Label__* | 1 |\n| _**x y**_ | 2 |"));
        assert!(is_strong_cell("[**a**](https://example.com)"));
        assert!(is_strong_cell("***a***"));
        assert!(is_strong_cell("**a** **b**"));
        // Something shown outside the bold span.
        assert!(!is_strong_cell("*__a__ b*"));
        assert!(!is_strong_cell("**a**`c`"));
        assert!(!is_strong_cell("**a**![i](i.png)"));
    }
}
