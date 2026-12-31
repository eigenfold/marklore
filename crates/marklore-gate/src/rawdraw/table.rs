use super::*;
use std::collections::BTreeMap;
use std::rc::Weak;

use gpui::{AvailableSpace, Style};
use marklore_core::cell::CellTexts;
use marklore_core::rawview::{RawTexts, TableView, WrapAlign};

use crate::tablesort::{RowOrder, SortedTable};
use crate::tablewidths::{Columns, RowMeasure};

// ---------------------------------------------------------------------------
// Table layout & GPUI flex-row rendering
// (flex-row structure & device rounding adapted from `gpui-kit`, Apache-2.0,
//  and `Ely-GPUI-Components`, MIT)
// ---------------------------------------------------------------------------

/// A table's text as read, with what its drawing needs of the whole table:
/// made once for the text and shared, so a frame looks at the rows it draws.
pub(crate) struct PreparedTable {
    view: Rc<TableView>,
    pub(super) has_images: bool,
    pub(super) header_is_blank: bool,
    pub(super) first_col_row_header: bool,
    has_inline_footnotes: bool,
    /// The footnote references of each cell that holds some, in reading
    /// order, by row (0: the header) and column.
    footnotes: BTreeMap<(usize, usize), Vec<String>>,
    /// The body rows in the order written.
    written: Rc<RowOrder>,
}

impl std::ops::Deref for PreparedTable {
    type Target = TableView;

    fn deref(&self) -> &TableView {
        &self.view
    }
}

impl PreparedTable {
    pub(super) fn new(view: Rc<TableView>, shape: Option<&marklore_core::table::Table>) -> Self {
        let ncols = view.align.len();
        let mut footnotes = BTreeMap::new();
        for (r, row) in std::iter::once(&view.header).chain(&view.rows).enumerate() {
            for (c, cell) in row.iter().take(ncols).enumerate() {
                let refs = footnote_refs(cell);
                if !refs.is_empty() {
                    footnotes.insert((r, c), refs);
                }
            }
        }
        Self {
            has_images: view.header.iter().chain(view.rows.iter().flatten()).any(|cell| crate::tablewidths::holds_image(cell)),
            header_is_blank: shape.is_some_and(|t| t.header_is_blank()),
            first_col_row_header: shape.is_some_and(|t| t.first_column_is_row_header()),
            has_inline_footnotes: footnotes
                .values()
                .flatten()
                .any(|source: &String| marklore_core::footnotes::parse_inline_footnote(source).is_some()),
            footnotes,
            written: Rc::new(RowOrder::written(view.rows.len())),
            view,
        }
    }

    /// The same table with `header` and `rows` as its cells.
    fn with_cells(&self, header: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> Self {
        let view = TableView { align: self.align.clone(), header: header.to_vec(), rows: rows.to_vec() };
        Self {
            header_is_blank: self.header_is_blank,
            first_col_row_header: self.first_col_row_header,
            ..Self::new(Rc::new(view), None)
        }
    }

    /// The cells of row `row` (0: the header).
    fn row(&self, row: usize) -> &[Vec<Inline>] {
        match row.checked_sub(1) {
            Some(r) => &self.rows[r],
            None => &self.header,
        }
    }
}

/// The footnote references in a cell, in reading order.
fn footnote_refs(cell: &[Inline]) -> Vec<String> {
    if !needs_rich_layout(cell) {
        return Vec::new();
    }
    Flat::from_inlines(cell)
        .objects()
        .filter_map(|(_, atom)| match atom {
            Inline::Raw { source } if marklore_core::footnotes::is_any_footnote_ref(source) => Some(source.clone()),
            _ => None,
        })
        .collect()
}

/// The cells of a note's table that take a caret.
#[derive(Clone)]
pub(crate) struct CaretCells {
    pub rows: usize,
    pub cols: usize,
    pub texts: Rc<CellTexts>,
}

/// A table of a note at one version of the note, for the frames that draw it.
pub(crate) struct NoteTable {
    pub(super) view: Rc<PreparedView>,
    pub(crate) cells: Option<CaretCells>,
    pub(crate) sorted: Option<Rc<SortedTable>>,
}

impl NoteTable {
    /// Cells that read otherwise than `source` are laid out as they are
    /// drawn, from `cells`.
    pub(crate) fn new(source: &str, cells: Option<CaretCells>, sorted: Option<Rc<SortedTable>>) -> Self {
        let read = cached_view(RawKind::Table, source);
        let view = match (&*read, cells.as_ref().and_then(|cells| cells.texts.live())) {
            (PreparedView::Table(table), Some([header, rows @ ..])) => {
                Rc::new(PreparedView::Table(Rc::new(table.with_cells(header, rows))))
            }
            _ => Rc::clone(&read),
        };
        Self { view, cells, sorted }
    }
}

/// What a note's tables depend on: the note's revision, live document edits,
/// the writings of its cells, how the tables are sorted, and how emphasis is read.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct NoteVersion {
    pub doc_rev: u64,
    pub edit_rev: u64,
    pub table_writes: u64,
    pub sorts: u64,
    pub cjk_emphasis: bool,
}

/// What a note's cached raw-block texts and views depend on: the note's
/// revision, live document edit revision, raw-block inner revision, emphasis
/// setting, and link definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RawVersion {
    doc_rev: u64,
    edit_rev: u64,
    raw_inner_rev: u64,
    cjk_emphasis: bool,
    ref_hash: u64,
}

impl RawVersion {
    pub(crate) fn with_edit(doc_rev: u64, edit_rev: u64, doc: &marklore_core::Document) -> Self {
        Self {
            doc_rev,
            edit_rev,
            raw_inner_rev: doc.raw_inner_rev(),
            cjk_emphasis: marklore_core::read::cjk_emphasis(),
            ref_hash: doc.ref_defs().hash(),
        }
    }

    #[cfg(test)]
    pub(crate) fn of(doc_rev: u64, doc: &marklore_core::Document) -> Self {
        Self::with_edit(doc_rev, 0, doc)
    }
}

#[derive(Default)]
struct NoteRead {
    table: Option<(NoteVersion, Rc<NoteTable>)>,
    texts: Option<((RawVersion, RawKind), Rc<RawTexts>)>,
    view: Option<((RawVersion, RawKind), Rc<PreparedView>)>,
    last_paint: u64,
    last_used: u64,
}

/// The table at `path` of the note drawn into `hits`, read once for each
/// version of the note.
pub(crate) fn note_table(
    hits: &TableHits,
    path: &TextPath,
    version: NoteVersion,
    read: impl FnOnce() -> NoteTable,
) -> Rc<NoteTable> {
    let place = TablePlace { owner: TableOwner::of_note(hits), path: path.clone() };
    let paint = hits.paint_gen();
    let kept = TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.notes.get_mut(&place)?;
        let hit = entry
            .table
            .as_ref()
            .filter(|(v, _)| *v == version)
            .map(|(_, table)| Rc::clone(table))?;
        entry.last_used = stamp;
        entry.last_paint = paint;
        Some(hit)
    });
    if let Some(table) = kept {
        return table;
    }
    #[cfg(test)]
    table_work::count(|w| w.tables_read += 1);
    let table = Rc::new(read());
    TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.note_entry(place, version.doc_rev, None, Some(version), paint);
        entry.table = Some((version, Rc::clone(&table)));
        entry.last_used = stamp;
        entry.last_paint = paint;
    });
    table
}

/// The texts of the raw block at `path` of the note drawn into `hits`, kept by
/// path and `(RawVersion, RawKind)` so lookups neither hash nor copy `source`.
pub(crate) fn note_raw_texts(
    hits: &TableHits,
    path: &TextPath,
    version: RawVersion,
    kind: RawKind,
    read: impl FnOnce() -> Rc<RawTexts>,
) -> Rc<RawTexts> {
    let place = TablePlace { owner: TableOwner::of_note(hits), path: path.clone() };
    let key = (version, kind);
    let paint = hits.paint_gen();
    let kept = TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.notes.get_mut(&place)?;
        let hit = entry
            .texts
            .as_ref()
            .filter(|(v, _)| *v == key)
            .map(|(_, texts)| Rc::clone(texts))?;
        entry.last_used = stamp;
        entry.last_paint = paint;
        Some(hit)
    });
    if let Some(texts) = kept {
        return texts;
    }
    let texts = read();
    TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.note_entry(place, version.doc_rev, Some(version), None, paint);
        entry.texts = Some((key, Rc::clone(&texts)));
        entry.last_used = stamp;
        entry.last_paint = paint;
    });
    texts
}

/// The parsed view of the raw block at `path` of the note drawn into `hits`,
/// kept by path and `(RawVersion, RawKind)` so painting neither hashes nor
/// compares `source`.
pub(super) fn note_raw_view(
    hits: &TableHits,
    path: &TextPath,
    version: RawVersion,
    kind: RawKind,
    read: impl FnOnce() -> Rc<PreparedView>,
) -> Rc<PreparedView> {
    let place = TablePlace { owner: TableOwner::of_note(hits), path: path.clone() };
    let key = (version, kind);
    let paint = hits.paint_gen();
    let kept = TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.notes.get_mut(&place)?;
        let hit = entry
            .view
            .as_ref()
            .filter(|(v, _)| *v == key)
            .map(|(_, view)| Rc::clone(view))?;
        entry.last_used = stamp;
        entry.last_paint = paint;
        Some(hit)
    });
    if let Some(view) = kept {
        return view;
    }
    let view = read();
    TABLE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let stamp = cache.next_stamp();
        let entry = cache.note_entry(place, version.doc_rev, Some(version), None, paint);
        entry.view = Some((key, Rc::clone(&view)));
        entry.last_used = stamp;
        entry.last_paint = paint;
    });
    view
}

#[derive(Clone, Default)]
pub struct TablePins {
    pub rows: Vec<usize>,
    pub preview_row: Option<(usize, u64)>,
}

/// Whose table it is, by address: the note's that draws it, or, for a table
/// drawn inside another block, the one of its text as read. It is part of
/// what is kept for the table, so the address goes to nothing else meanwhile.
#[derive(Clone)]
enum TableOwner {
    Note(Weak<RefCell<BTreeMap<TextPath, TableBoxes>>>),
    Text(Rc<PreparedTable>),
}

impl TableOwner {
    fn of_note(hits: &TableHits) -> Self {
        Self::Note(Rc::downgrade(hits.inner()))
    }

    fn address(&self) -> usize {
        match self {
            Self::Note(boxes) => boxes.as_ptr() as usize,
            Self::Text(table) => Rc::as_ptr(table) as usize,
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Note(boxes) => boxes.strong_count() > 0,
            Self::Text(_) => true,
        }
    }
}

impl PartialEq for TableOwner {
    fn eq(&self, other: &Self) -> bool {
        self.address() == other.address()
    }
}

impl Eq for TableOwner {}

impl Hash for TableOwner {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.address().hash(state);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TablePlace {
    owner: TableOwner,
    path: TextPath,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TableImageScope {
    store: gpui::EntityId,
    revision: u64,
    viewport_height: u32,
    note: std::path::PathBuf,
    library: Option<std::path::PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TableLayoutContext {
    ref_hash: u64,
    is_read: bool,
    wrap_text: Align,
    max_table_w_bits: u32,
    outer_bits: u32,
    style_name: &'static str,
    size_bits: u32,
    lh_bits: u32,
    scale_bits: u32,
    full_width: bool,
    caret_cells: bool,
    table_style: &'static str,
    dark: bool,
    font: Font,
    header_font: Font,
    mono: Font,
    strong_weight_bits: u32,
    dpr_bits: u32,
    page_scale_bits: u32,
    image_scope: Option<TableImageScope>,
    fn_owner: Option<usize>,
    fn_occ_hash: u64,
}

/// The numbers a table's footnote references show, by row (0: the header).
type FootnoteNumbers = HashMap<usize, Vec<Option<usize>>>;

/// A table as last laid out at its place. Rows count from the header, row 0.
struct TableLayout {
    table: Rc<PreparedTable>,
    preview_row: Option<(usize, u64)>,
    /// The index `numbers` is from.
    footnotes: RefCell<Option<Arc<FootnoteIndex>>>,
    numbers: FootnoteNumbers,
    columns: Columns,
    total_w: Pixels,
    /// Empty when the cells take a caret (they draw themselves).
    prepared: Vec<Rc<Vec<PreparedCell>>>,
    /// The height of each cell, row by row.
    cell_heights: Vec<Pixels>,
    /// Without the divider under a body row, which the last one shown lacks.
    heights: Vec<Pixels>,
    divider_h: Pixels,
    /// The rows' places in the order last shown.
    row_ys: RefCell<Option<(Rc<RowOrder>, Rc<Vec<Pixels>>)>>,
}

impl TableLayout {
    /// The tops of the rows shown in `order`, the header's first (one that is
    /// not there has no height), and the end of the last.
    fn row_ys(&self, order: &Rc<RowOrder>) -> Rc<Vec<Pixels>> {
        if let Some((shown, ys)) = &*self.row_ys.borrow()
            && Rc::ptr_eq(shown, order)
        {
            return Rc::clone(ys);
        }
        #[cfg(test)]
        table_work::count(|w| w.orders_placed += 1);
        let last_row = order.len().saturating_sub(1);
        let mut ys = Vec::with_capacity(order.len() + 2);
        let mut y = px(0.0);
        ys.push(y);
        y += self.heights[0];
        ys.push(y);
        for (shown, &row) in order.iter().enumerate() {
            y += self.heights[row + 1];
            if shown < last_row {
                y += self.divider_h;
            }
            ys.push(y);
        }
        let ys = Rc::new(ys);
        *self.row_ys.borrow_mut() = Some((Rc::clone(order), Rc::clone(&ys)));
        ys
    }
}

const NOTES_CAP: usize = 128;
const LAYOUTS_CAP: usize = 128;

fn is_ancestor(parent: &TextPath, child: &TextPath) -> bool {
    parent.block == child.block
        && parent.cell.is_none()
        && child.steps.starts_with(&parent.steps)
}

/// What is kept of the tables and raw blocks drawn: each note's as read
/// (`note_table`, `note_raw_texts`, `note_raw_view`), and each table's last
/// layout in a context.
#[derive(Default)]
struct TableCache {
    stamp: u64,
    notes: HashMap<TablePlace, NoteRead>,
    layouts: HashMap<(TablePlace, TableLayoutContext), (u64, Rc<TableLayout>)>,
}

impl TableCache {
    fn next_stamp(&mut self) -> u64 {
        self.stamp = self.stamp.wrapping_add(1);
        self.stamp
    }

    fn evict_notes(
        &mut self,
        place: &TablePlace,
        cur_doc_rev: u64,
        cur_raw: Option<RawVersion>,
        cur_table: Option<NoteVersion>,
        cur_paint: u64,
    ) {
        if self.notes.len() < NOTES_CAP || self.notes.contains_key(place) {
            return;
        }
        self.notes.retain(|k, _| k.owner.is_alive());
        self.notes.retain(|k, v| {
            if k.owner != place.owner {
                return true;
            }
            if v.table.as_ref().is_some_and(|(tv, _)| {
                tv.doc_rev != cur_doc_rev || cur_table.is_some_and(|cv| *tv != cv)
            }) {
                v.table = None;
            }
            if v.texts.as_ref().is_some_and(|((tv, _), _)| {
                tv.doc_rev != cur_doc_rev || cur_raw.is_some_and(|cv| *tv != cv)
            }) {
                v.texts = None;
            }
            if v.view.as_ref().is_some_and(|((vv, _), _)| {
                vv.doc_rev != cur_doc_rev || cur_raw.is_some_and(|cv| *vv != cv)
            }) {
                v.view = None;
            }
            v.table.is_some() || v.texts.is_some() || v.view.is_some()
        });
        while self.notes.len() >= NOTES_CAP {
            let victim = self
                .notes
                .iter()
                .filter(|(k, _)| k.owner != place.owner)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
                .or_else(|| {
                    self.notes
                        .iter()
                        .filter(|(k, v)| {
                            k.owner == place.owner
                                && !is_ancestor(&k.path, &place.path)
                                && !(cur_paint > 0 && v.last_paint == cur_paint)
                        })
                        .min_by_key(|(_, v)| (v.texts.is_some(), v.last_used))
                        .map(|(k, _)| k.clone())
                });
            match victim {
                Some(k) => {
                    self.notes.remove(&k);
                }
                None => break,
            }
        }
    }

    fn note_entry(
        &mut self,
        place: TablePlace,
        cur_doc_rev: u64,
        cur_raw: Option<RawVersion>,
        cur_table: Option<NoteVersion>,
        cur_paint: u64,
    ) -> &mut NoteRead {
        self.evict_notes(&place, cur_doc_rev, cur_raw, cur_table, cur_paint);
        self.notes.entry(place).or_default()
    }

    fn keep_layout(&mut self, key: (TablePlace, TableLayoutContext), value: Rc<TableLayout>) {
        let stamp = self.next_stamp();
        if self.layouts.len() >= LAYOUTS_CAP && !self.layouts.contains_key(&key) {
            self.layouts.retain(|(p, _), _| p.owner.is_alive());
            while self.layouts.len() >= LAYOUTS_CAP {
                let victim = self
                    .layouts
                    .iter()
                    .min_by_key(|(_, (used, _))| *used)
                    .map(|(k, _)| k.clone());
                match victim {
                    Some(k) => {
                        self.layouts.remove(&k);
                    }
                    None => break,
                }
            }
        }
        self.layouts.insert(key, (stamp, value));
    }
}

thread_local! {
    static TABLE_CACHE: RefCell<TableCache> = RefCell::default();
}

pub(super) fn clear_cache() {
    TABLE_CACHE.with(|c| c.borrow_mut().layouts.clear());
}

#[cfg(all(test, feature = "shot"))]
pub(super) fn cached_footnote_numbers(owner: Option<usize>) -> Vec<(usize, Vec<Option<usize>>)> {
    TABLE_CACHE.with(|c| {
        let cache = c.borrow();
        let mut out = Vec::new();
        for ((_, ctx), (_, lay)) in &cache.layouts {
            if ctx.fn_owner == owner {
                for (&row, nums) in &lay.numbers {
                    out.push((row, nums.clone()));
                }
            }
        }
        out.sort_by_key(|(r, _)| *r);
        out
    })
}

/// The work done for tables, for tests to count.
#[cfg(test)]
pub(crate) mod table_work {
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub(crate) struct Work {
        pub tables_read: usize,
        pub orders_placed: usize,
        pub cells_measured: usize,
        /// Each layout of a cell's text, to measure it or to place it.
        pub cells_laid_out: usize,
        pub rows_measured: usize,
        pub rows_drawn: usize,
    }

    thread_local! {
        static WORK: std::cell::Cell<Work> = std::cell::Cell::new(Work::default());
    }

    pub(crate) fn count(add: impl FnOnce(&mut Work)) {
        WORK.with(|w| {
            let mut now = w.get();
            add(&mut now);
            w.set(now);
        });
    }

    /// The work since the last call.
    #[cfg(feature = "shot")]
    pub(crate) fn take() -> Work {
        WORK.with(|w| w.take())
    }
}

fn prepare_cell(
    inlines: &[Inline],
    style: &TextStyle,
    fn_place: Option<&marklore_core::footnotes::RefPlace>,
) -> PreparedCell {
    if needs_rich_layout(inlines) {
        PreparedCell::Math(Rc::new(Flat::from_inlines(inlines)))
    } else {
        let (text, runs) = inlines_to_runs(inlines, style, fn_place);
        PreparedCell::Runs(text, runs)
    }
}

/// Images in a table drawn without the editor's cell renderer: each cell
/// draws its pictures, placed by the cell rather than by the note.
pub(super) fn cell_images(table: &PreparedTable, images: Option<&ImageContext>) -> Option<ImageContext> {
    let mut images = images.filter(|_| table.has_images)?.clone();
    images.layout = None;
    Some(images)
}

#[derive(Clone)]
struct OwnedTableMarks {
    raw_path: TextPath,
    spans: crate::aimarks::RawMarkMap,
    click: RawMarkClick,
}

impl OwnedTableMarks {
    fn from_ctx(m: &RawMarksCtx<'_>) -> Self {
        Self {
            raw_path: m.raw_path.clone(),
            spans: m.spans.clone(),
            click: m.base_click(),
        }
    }

    fn for_slot(&self, slot: usize) -> Option<(&[crate::aimarks::Span], RawMarkClick)> {
        let spans = self.spans.get(&slot).filter(|s| !s.is_empty())?;
        Some((spans.as_slice(), self.click.at_slot(&self.raw_path, slot)))
    }
}

/// Runs `f` with what the drawing of a note reads from around it: what
/// `gpui` calls later (`render`, `prepaint`) runs outside of it.
fn in_doc_ctx<R>(ctx: &RawDocCtx, f: impl FnOnce() -> R) -> R {
    with_doc_ctx(ctx.ref_defs.clone(), ctx.footnotes.clone(), ctx.is_read, || with_active_ref_defs(f))
}

/// Where the numbering of a cell's inline footnotes starts, for tables drawn
/// inside another block: by row (0: the header) and column, the path the
/// cell's footnotes are counted under and how many of each came before it.
pub(crate) type FnOccMap = HashMap<(usize, usize), (Option<TextPath>, Vec<(String, usize)>)>;

/// How a table looks beside its columns.
struct TableLook {
    cell_style: TextStyle,
    header_style: TextStyle,
    table_style: crate::settings::TableStyle,
    head: crate::tablecell::HeadLook,
    row_divider: Hsla,
    line_color: Hsla,
}

impl TableLook {
    fn is_grid(&self) -> bool {
        matches!(self.table_style, crate::settings::TableStyle::Grid)
    }

    fn style_of(&self, row: usize) -> &TextStyle {
        if row == 0 { &self.header_style } else { &self.cell_style }
    }

    /// The frame of row `row` (0: the header), without its cells.
    fn row_frame(&self, row: usize, total_w: Pixels, has_body: bool) -> gpui::Div {
        let frame = div().w(total_w).flex_none().flex().flex_row();
        if row == 0 { self.head.header_row(frame, has_body, self.row_divider) } else { frame }
    }
}

fn render_prepared_cell(
    cell: &PreparedCell,
    raw_inlines: Option<&[Inline]>,
    cell_path: &TextPath,
    fn_owner: Option<usize>,
    fn_occ: (Option<TextPath>, Vec<(String, usize)>),
    style: &TextStyle,
    formulas: &Formulas,
    align: Align,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    images: Option<&ImageContext>,
    drawn: Option<DrawnAt>,
) -> AnyElement {
    // Hits and marks are places in the flat text.
    let shows_places = marks.is_some() || hits.is_some_and(|hits| !hits.is_empty());
    let flat = match (cell, raw_inlines) {
        (PreparedCell::Runs(..), Some(inlines)) if shows_places => Rc::new(Flat::from_inlines(inlines)),
        (PreparedCell::Runs(text, runs), _) => {
            let row = styled_text_from_runs(text.clone(), runs.clone(), style, align);
            return html::drawn_in_children(row, drawn, vec![0..text.len()]).into_any_element();
        }
        (PreparedCell::Math(flat), _) => Rc::clone(flat),
    };
    let mut el = MathInlineElement::new(flat, style.clone(), formulas.clone(), align_to_text_align(align))
        .with_fn_occ(fn_occ)
        .with_fn_owner(fn_owner)
        .with_hits(hits.unwrap_or(&[]).to_vec())
        .with_drawn(drawn)
        .with_images(images.map(|c| (c, cell_path.clone())));
    if let Some((ai_marks, click)) = marks {
        el = el.with_ai_marks(ai_marks.to_vec(), click);
    }
    el.into_any_element()
}

/// The numbers the footnote references of `table` show, each counted as its
/// cell's drawing counts it (`textblock.rs`).
fn footnote_numbers(
    table: &PreparedTable,
    path: &TextPath,
    fn_owner: Option<usize>,
    fn_occ_map: Option<&FnOccMap>,
    index: Option<&FootnoteIndex>,
) -> FootnoteNumbers {
    let mut numbers = FootnoteNumbers::new();
    let Some(index) = index.filter(|index| !index.is_empty()) else {
        return numbers;
    };
    for (&(row, col), sources) in &table.footnotes {
        let cell_path = TextPath { cell: Some((row, col)), ..path.clone() };
        let (at, before): (_, &[(String, usize)]) = match fn_occ_map.and_then(|m| m.get(&(row, col))) {
            Some((at, before)) => (at.as_ref(), before.as_slice()),
            None => (Some(&cell_path), &[][..]),
        };
        let place = at.map(|p| marklore_core::footnotes::RefPlace::at(fn_owner, p.clone()));
        let shown = numbers.entry(row).or_default();
        for (i, source) in sources.iter().enumerate() {
            let earlier = before.iter().find(|(s, _)| s == source).map_or(0, |(_, n)| *n)
                + sources[..i].iter().filter(|s| *s == source).count();
            shown.push(place.as_ref().and_then(|pl| index.ref_at(pl, source, earlier).map(|r| r.num)));
        }
    }
    numbers
}

/// For each row of `table` (0: the header) the row of the last layout that
/// it still is: the same cells showing the same footnote numbers. Rows match
/// from the top, then from the bottom, then in place.
fn unchanged_rows(last: &TableLayout, table: &PreparedTable, numbers: &FootnoteNumbers) -> Vec<Option<usize>> {
    let was = last.table.rows.len() + 1;
    let now = table.rows.len() + 1;
    let mut from = vec![None; now];
    if last.table.align != table.align {
        return from;
    }
    let same = |a: usize, b: usize| last.table.row(a) == table.row(b) && last.numbers.get(&a) == numbers.get(&b);
    let mut prefix = 0;
    while prefix < was.min(now) && same(prefix, prefix) {
        from[prefix] = Some(prefix);
        prefix += 1;
    }
    // The header stays out of the rows matched from the bottom.
    let first = prefix.max(1);
    let mut suffix = 0;
    while suffix < was.min(now) - first && same(was - 1 - suffix, now - 1 - suffix) {
        from[now - 1 - suffix] = Some(was - 1 - suffix);
        suffix += 1;
    }
    for row in first..was.min(now - suffix) {
        if same(row, row) {
            from[row] = Some(row);
        }
    }
    from
}

/// The content of the formula open in row `row`, which its height depends on.
fn preview_of(preview_row: Option<(usize, u64)>, row: usize) -> Option<u64> {
    preview_row.filter(|(r, _)| *r == row).map(|(_, content)| content)
}

/// The raw block a table is in, whose texts its cells are.
pub(super) struct TableTexts {
    pub(super) texts: Rc<RawTexts>,
    pub(super) raw: TextPath,
    /// Where they say they are drawn.
    pub(super) drawn: Option<DrawnTexts>,
}

#[derive(IntoElement)]
struct TableElement {
    max_width: Pixels,
    table: Rc<PreparedTable>,
    path: TextPath,
    style: TextStyle,
    formulas: Formulas,
    hits: Option<RawHitMap>,
    marks: Option<OwnedTableMarks>,
    texts: Option<TableTexts>,
    order: Rc<RowOrder>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<crate::tablecell::CellBox>,
    cell_images: Option<ImageContext>,
    fn_owner: Option<usize>,
    fn_occ_map: Option<Rc<FnOccMap>>,
    fn_occ_hash: u64,
    doc_ctx: RawDocCtx,
    wrap: WrapAlign,
    pins: TablePins,
}

impl TableElement {
    /// The cell in column `col` of row `row` (0: the header). `place` is as
    /// in `HeadLook::body_cell`; a cell that is only measured has none, and
    /// shows no find hits or AI marks.
    fn cell(
        &self,
        row: usize,
        col: usize,
        place: Option<(usize, usize)>,
        look: &TableLook,
        columns: &Columns,
        prepared: &[Rc<Vec<PreparedCell>>],
    ) -> AnyElement {
        let table = &self.table;
        let ncols = table.align.len();
        let cstyle = look.style_of(row);
        let (pad_x, pad_y) = (columns.pad_x, columns.pad_y);
        // A header cell keeps room at its end for the sort button.
        let end = if row == 0 { columns.pad_end } else { pad_x };
        let align = html::table_cell_align(row, table.align[col], self.wrap);
        let mut cell_div = div()
            .flex_none()
            .w(columns.boxes[col])
            .min_w_0()
            .pl(pad_x)
            .pr(end)
            .py(pad_y)
            .overflow_hidden();
        if look.is_grid() && col + 1 < ncols {
            cell_div = cell_div.border_r_1().border_color(look.line_color);
        }
        cell_div = look.head.body_cell(cell_div, row, col, place);
        let Some(inlines) = table.row(row).get(col) else { return cell_div.into_any_element() };
        if let Some(f) = &self.cells {
            return cell_div.child(f(row, col, cstyle, align_to_text_align(align), (pad_x, pad_y, end))).into_any_element();
        }
        let cell_path = TextPath { cell: Some((row, col)), ..self.path.clone() };
        let within = self.texts.as_ref().filter(|_| place.is_some());
        let number = within.and_then(|within| Some(within.texts.at(&within.raw, &cell_path)?.0));
        let drawn = within.zip(number).and_then(|(within, number)| {
            Some(DrawnAt { texts: within.drawn.clone()?, path: marklore_core::Document::raw_html_path(&within.raw, number) })
        });
        let hits = self.hits.as_ref().zip(number).and_then(|(m, number)| m.get(&number)).map(Vec::as_slice);
        let marks = self.marks.as_ref().zip(number).and_then(|(m, number)| m.for_slot(number));
        let occ = match &self.fn_occ_map {
            Some(m) => m.get(&(row, col)).cloned().unwrap_or_default(),
            None if table.footnotes.contains_key(&(row, col)) => (Some(cell_path.clone()), Vec::new()),
            None => Default::default(),
        };
        cell_div
            .child(render_prepared_cell(
                &prepared[row][col],
                Some(inlines.as_slice()),
                &cell_path,
                self.fn_owner,
                occ,
                cstyle,
                &self.formulas,
                align,
                hits,
                marks,
                self.cell_images.as_ref(),
                drawn,
            ))
            .into_any_element()
    }

    /// The table laid out in columns that may take `max_table_w`: as it was
    /// last at its place, or with the rows that changed since measured again.
    fn layout(
        &self,
        max_table_w: Pixels,
        cfg: &crate::settings::Settings,
        look: &TableLook,
        window: &mut Window,
        cx: &mut App,
    ) -> Rc<TableLayout> {
        let table = &self.table;
        let caret_cells = self.cells.is_some();
        let full_width = cfg.table_width == crate::settings::TableWidth::Full;
        let cell_style = &look.cell_style;
        let preview_row = self.pins.preview_row;
        let place = TablePlace {
            owner: match &self.record {
                Some((hits, _)) => TableOwner::of_note(hits),
                None => TableOwner::Text(Rc::clone(table)),
            },
            path: self.path.clone(),
        };
        let ctx = TableLayoutContext {
            ref_hash: active_ref_defs_hash(),
            is_read: self.doc_ctx.is_read,
            wrap_text: self.wrap.text,
            max_table_w_bits: f32::from(max_table_w).to_bits(),
            outer_bits: f32::from(self.max_width).to_bits(),
            style_name: cfg.reading_style.as_str(),
            size_bits: f32::from(cell_style.size).to_bits(),
            lh_bits: cell_style.line_height.to_bits(),
            scale_bits: window.scale_factor().to_bits(),
            full_width,
            caret_cells,
            table_style: look.table_style.as_str(),
            dark: crate::theme::current().is_dark(),
            font: cell_style.font.clone(),
            header_font: look.header_style.font.clone(),
            mono: cell_style.mono.clone(),
            strong_weight_bits: cfg.emphasis_font_weight(cell_style.dpr).0.to_bits(),
            dpr_bits: cell_style.dpr.to_bits(),
            page_scale_bits: cell_style.page_scale.to_bits(),
            image_scope: self.cell_images.as_ref().map(|images| TableImageScope {
                store: images.store.entity_id(),
                revision: images.store.read(cx).rev(),
                viewport_height: images.viewport_h.to_bits(),
                note: images.note_path.clone(),
                library: images.library_root.clone(),
            }),
            fn_owner: self.fn_owner,
            fn_occ_hash: self.fn_occ_hash,
        };
        let key = (place, ctx);
        let last = TABLE_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            let stamp = cache.next_stamp();
            let entry = cache.layouts.get_mut(&key)?;
            entry.0 = stamp;
            Some(Rc::clone(&entry.1))
        });

        let footnotes = &self.doc_ctx.footnotes;
        let same_index = |last: &TableLayout| match (&*last.footnotes.borrow(), footnotes) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let stays = |last: &TableLayout| Rc::ptr_eq(&last.table, table) && last.preview_row == preview_row;
        if let Some(last) = &last
            && stays(last)
            && same_index(last)
        {
            return Rc::clone(last);
        }
        let numbers = footnote_numbers(table, &self.path, self.fn_owner, self.fn_occ_map.as_deref(), footnotes.as_deref());
        if let Some(last) = &last
            && stays(last)
            && last.numbers == numbers
        {
            *last.footnotes.borrow_mut() = footnotes.clone();
            return Rc::clone(last);
        }

        let t = crate::trace::begin();
        crate::trace::count_miss("table");
        let nrows = table.rows.len() + 1;
        let from = last.as_ref().map_or_else(|| vec![None; nrows], |last| unchanged_rows(last, table, &numbers));
        let kept = |row: usize| last.as_ref().zip(from[row]);
        let kept_measures: Vec<Option<&RowMeasure>> =
            (0..nrows).map(|row| kept(row).map(|(last, was)| &last.columns.measures[was])).collect();
        // Electron's column widths (`table-layout.js`): `tablewidths.rs`.
        let columns = crate::tablewidths::columns(
            &self.path,
            &kept_measures,
            &table.header,
            &table.rows,
            table.align.len(),
            max_table_w,
            self.max_width,
            full_width,
            caret_cells,
            table.has_images,
            self.cell_images.as_ref().map(|images| (images, &*cx)),
            cell_style,
            &look.header_style,
            &self.formulas,
            self.fn_owner,
            self.fn_occ_map.as_deref(),
            window,
        );
        let total_w: Pixels = columns.boxes.iter().copied().fold(px(0.0), |a, b| a + b);
        let row_space = gpui::size(AvailableSpace::Definite(total_w), AvailableSpace::MinContent);
        let divider_h = div()
            .w(total_w)
            .flex_none()
            .border_b_1()
            .into_any_element()
            .layout_as_root(row_space, window, cx)
            .height;

        let prepared: Vec<Rc<Vec<PreparedCell>>> = if caret_cells {
            Vec::new()
        } else {
            (0..nrows)
                .map(|row| match kept(row) {
                    Some((last, was)) => Rc::clone(&last.prepared[was]),
                    None => Rc::new(
                        table
                            .row(row)
                            .iter()
                            .enumerate()
                            .map(|(col, cell)| {
                                let place = marklore_core::footnotes::RefPlace::at(
                                    self.fn_owner,
                                    TextPath { cell: Some((row, col)), ..self.path.clone() },
                                );
                                prepare_cell(cell, look.style_of(row), Some(&place))
                            })
                            .collect(),
                    ),
                })
                .collect()
        };
        let has_body = !table.rows.is_empty();
        let ncols = table.align.len();
        let mut cell_heights = vec![px(0.0); nrows * ncols];
        let mut heights = Vec::with_capacity(nrows);
        for row in 0..nrows {
            if row == 0 && (table.header.is_empty() || look.head.hides_header()) {
                heights.push(px(0.0));
                continue;
            }
            let same = kept(row)
                .filter(|(last, was)| preview_of(last.preview_row, *was) == preview_of(preview_row, row));
            let mut tallest = px(0.0);
            let mut laid_out = false;
            for col in 0..ncols {
                let height = match same.filter(|(last, _)| last.columns.same_box(&columns, col)) {
                    Some((last, was)) => last.cell_heights[was * ncols + col],
                    None => {
                        #[cfg(test)]
                        table_work::count(|w| w.cells_laid_out += 1);
                        laid_out = true;
                        let room = gpui::size(AvailableSpace::Definite(columns.boxes[col]), AvailableSpace::MinContent);
                        self.cell(row, col, None, look, &columns, &prepared).layout_as_root(room, window, cx).height
                    }
                };
                cell_heights[row * ncols + col] = height;
                tallest = tallest.max(height);
            }
            let known = same.filter(|(last, _)| !laid_out && (row > 0 || last.table.rows.is_empty() != has_body));
            if let Some((last, was)) = known {
                heights.push(last.heights[was]);
                continue;
            }
            #[cfg(test)]
            table_work::count(|w| w.rows_measured += 1);
            let mut frame = look.row_frame(row, total_w, has_body).child(div().h(tallest)).into_any_element();
            heights.push(frame.layout_as_root(row_space, window, cx).height);
        }
        crate::trace::end(t, "table_measure", "");

        let layout = Rc::new(TableLayout {
            table: Rc::clone(table),
            preview_row,
            footnotes: RefCell::new(footnotes.clone()),
            numbers,
            columns,
            total_w,
            prepared,
            cell_heights,
            heights,
            divider_h,
            row_ys: RefCell::default(),
        });
        TABLE_CACHE.with(|c| c.borrow_mut().keep_layout(key, Rc::clone(&layout)));
        layout
    }
}

impl RenderOnce for TableElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (doc_ctx, wrap) = (self.doc_ctx.clone(), self.wrap);
        in_doc_ctx(&doc_ctx, || {
            let cfg = crate::settings::current();
            let mut cell_style = self.style.clone();
            cell_style.line_height = cfg.table_line_height();
            let header_style = cell_style.table_header_for_cfg(&cfg);
            let table_style = cfg.table_style;
            let is_plain = matches!(table_style, crate::settings::TableStyle::Plain);
            let is_grid = matches!(table_style, crate::settings::TableStyle::Grid);
            let border_extra = if is_plain { px(0.0) } else { px(2.0) };
            let max_width = self.max_width;
            let k = self.style.page_scale;
            let max_table_w = (max_width - border_extra).max(px(120.0 * k));
            let radius = 8.0 * k;
            let p = crate::theme::palette();
            let look = TableLook {
                cell_style,
                header_style,
                table_style,
                head: crate::tablecell::HeadLook::from_flags(
                    self.table.header_is_blank,
                    self.table.first_col_row_header,
                    self.doc_ctx.is_read,
                    table_style,
                    // Inside the frame's line of 1 px.
                    px(radius - 1.0),
                ),
                row_divider: if is_grid { p.line } else { table_row_line_color() },
                line_color: p.line,
            };
            let layout = self.layout(max_table_w, &cfg, &look, window, cx);
            let total_w = layout.total_w;
            let row_ys = layout.row_ys(&self.order);

            // Table frame and flex-row cell grid adapted from `gpui-kit`
            // (`crates/base/src/text/node.rs:4388-4554`, Apache-2.0) and
            // `Ely-GPUI-Components` (`crates/ely-documents/src/render/table.rs:29-105`, MIT).
            let mut frame = div()
                .w(total_w + border_extra)
                .max_w_full()
                .flex()
                .flex_col()
                .overflow_hidden();
            // A blank header-only table shows nothing when reading, not even its frame.
            let shows_nothing = look.head.hides_header() && self.table.rows.is_empty();
            frame = match table_style {
                _ if shows_nothing => frame,
                crate::settings::TableStyle::Soft => frame
                    .rounded(px(radius))
                    .border_1()
                    .border_color(table_border_color())
                    .bg(table_paper_bg()),
                crate::settings::TableStyle::Plain => frame
                    .border_t_1()
                    .border_b_1()
                    .border_color(table_border_color()),
                crate::settings::TableStyle::Grid => frame
                    .border_1()
                    .border_color(table_border_color())
                    .bg(table_paper_bg()),
            };

            let scope = self.record.as_ref().map_or(0usize, |(sink, _)| sink.scope_id());
            let motion_id = self.record.as_ref().map(|(_, p)| table_motion_id(scope, p));
            let clip = self.record.clone();
            let scroll = (total_w + border_extra > max_width + px(0.5)).then(|| {
                let key = format!("table:{scope}:{:?}", self.path);
                (ElementId::from(format!("table-scroll:{key}")), key, total_w)
            });
            let body = TableBody { table: self, look, layout, row_ys, motion_id: motion_id.clone() };

            let mut frame = if let Some((scroll_id, shot_key, inner_w)) = scroll {
                let inner = div().w(inner_w).flex_none().flex().flex_col().child(body);
                frame.child(hscroll::TableScrollFrame {
                    scroll_id,
                    shot_key,
                    inner_w,
                    inner: inner.into_any_element(),
                    ink: p.reading_ink,
                    page_scale: k,
                    clip,
                })
            } else {
                frame.child(body)
            };

            let frame_el: AnyElement = if let Some(id) = motion_id {
                let soft = !is_plain && !is_grid;
                let plain_tb = frame.style().border_widths.left.is_none();
                let overlay = crate::motion::current_hover_overlay(window);
                let frame = frame.id(id.clone()).when(soft, |el| el.shadow(prose_shadow(0.0, 8.0, 2.0, 8.0)));
                if let Some(overlay) = overlay {
                    crate::motion::attach_note_hover(
                        frame,
                        &overlay,
                        crate::motion::OverlayKey::Id(id),
                        crate::motion::HoverVisual::Frame {
                            idle_border: p.table_border,
                            hover_border: p.table_hover_border,
                            radius: if soft { radius } else { 0.0 },
                            plain_tb,
                            soft_shadow: soft,
                            details_shadow: false,
                        },
                        crate::shell_style::motion::BASE,
                        false,
                        false,
                    )
                    .into_any_element()
                } else {
                    frame
                        .hover(move |style| {
                            let style = style.border_color(p.table_hover_border);
                            if soft { style.shadow(prose_shadow(1.0, 8.0, 2.0, 8.0)) } else { style }
                        })
                        .into_any_element()
                }
            } else {
                frame.into_any_element()
            };
            html::aligned_table_box(frame_el, wrap)
        })
    }
}

/// The rows of a table, of which it draws those near the part shown.
struct TableBody {
    table: TableElement,
    look: TableLook,
    layout: Rc<TableLayout>,
    row_ys: Rc<Vec<Pixels>>,
    motion_id: Option<ElementId>,
}

impl Element for TableBody {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = self.layout.total_w.into();
        style.size.height = self.row_ys[self.row_ys.len() - 1].into();
        style.flex_shrink = 0.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let Self { table: drawn, look, layout, row_ys, motion_id } = &*self;
        let TableElement { table, order, record, pins, .. } = drawn;
        in_doc_ctx(&drawn.doc_ctx, || {
            let total_w = layout.total_w;
            let header_h = layout.heights[0];
            let total_body = order.len();
            let has_visible_header = !table.header.is_empty() && !look.head.hides_header();
            let body_start_y = row_ys[1];
            let body_end_y = row_ys[1 + total_body];

            let viewport = record.as_ref().and_then(|(sink, path)| {
                sink.touch_band(path, cx);
                sink.record(
                    path.clone(),
                    TableBoxes {
                        origin: bounds.origin,
                        width: total_w,
                        row_ys: Rc::clone(row_ys),
                        cols: Rc::clone(&layout.columns.boxes),
                        order: Rc::clone(order),
                        view: None,
                    },
                );
                sink.viewport()
            });

            let (mut draw_header, vis_body, drawn_y_start, drawn_y_end) = match viewport {
                Some(vp) if vp.bottom > vp.top => {
                    let win_top = vp.top - vp.overdraw;
                    let win_bottom = vp.bottom + vp.overdraw;
                    let rel_top = f32::from(win_top - bounds.origin.y);
                    let rel_bottom = f32::from(win_bottom - bounds.origin.y);
                    let draw_header = has_visible_header
                        && bounds.origin.y < win_bottom
                        && bounds.origin.y + header_h > win_top;
                    let body_ys = &row_ys[1..=1 + total_body];
                    let start = body_ys[1..].partition_point(|&y_end| f32::from(y_end) <= rel_top);
                    let end = body_ys[start..total_body].partition_point(|&y_start| f32::from(y_start) < rel_bottom) + start;
                    let vis = start..end;
                    let (ys, ye) = if vis.is_empty() {
                        if total_body == 0 || rel_bottom <= f32::from(body_start_y) {
                            (body_start_y, body_start_y)
                        } else {
                            (body_end_y, body_end_y)
                        }
                    } else {
                        (body_ys[vis.start], body_ys[vis.end])
                    };
                    (draw_header, vis, ys, ye)
                }
                _ => (has_visible_header, 0..total_body, body_start_y, body_end_y),
            };

            let mut extra_shown: Vec<usize> = Vec::new();
            for &r in &pins.rows {
                if r == 0 {
                    if has_visible_header {
                        draw_header = true;
                    }
                } else {
                    let shown_1 = crate::tablesort::shown_row(order, r);
                    if shown_1 >= 1 {
                        let shown = shown_1 - 1;
                        if shown < total_body && !vis_body.contains(&shown) && !extra_shown.contains(&shown) {
                            extra_shown.push(shown);
                        }
                    }
                }
            }

            let p = crate::theme::palette();
            let overlay = motion_id.as_ref().and_then(|_| crate::motion::current_hover_overlay(window));
            let row_space = gpui::size(AvailableSpace::Definite(total_w), AvailableSpace::MinContent);
            let last_row = total_body.saturating_sub(1);
            // The cells of row `row` as written, drawn as row `shown`.
            let row_cells = |row: usize, shown: usize| -> Vec<AnyElement> {
                let place = Some((shown, total_body + 1));
                (0..table.align.len())
                    .map(|col| drawn.cell(row, col, place, look, &layout.columns, &layout.prepared))
                    .collect()
            };
            let mut drawn_rows = Vec::with_capacity(usize::from(draw_header) + vis_body.len() + extra_shown.len());
            #[cfg(all(test, feature = "shot"))]
            let mut drawn_bounds = Vec::new();

            if draw_header {
                let mut el = look.row_frame(0, total_w, total_body > 0).children(row_cells(0, 0)).into_any_element();
                let _size = el.layout_as_root(row_space, window, cx);
                el.prepaint_at(bounds.origin, window, cx);
                #[cfg(all(test, feature = "shot"))]
                drawn_bounds.push((0, Bounds::new(bounds.origin, _size)));
                drawn_rows.push(el);
            }

            for shown in vis_body.clone().chain(extra_shown) {
                let row = crate::tablesort::written_row(order, shown + 1);
                let r_ix = row - 1;
                let mut rdiv = look.row_frame(row, total_w, true);
                if shown < last_row {
                    rdiv = rdiv.border_b_1().border_color(look.row_divider);
                }
                let rdiv = rdiv.children(row_cells(row, shown + 1));
                let mut el: AnyElement = if let Some(id) = motion_id {
                    let row_id: ElementId = ("table-row", r_ix).into();
                    if let Some(overlay) = &overlay {
                        crate::motion::attach_note_hover(
                            rdiv.id(row_id),
                            overlay,
                            table_row_key(id, r_ix),
                            crate::motion::HoverVisual::Wash {
                                color: p.accent,
                                max_alpha: 0.06,
                                radius: 0.0,
                                expand_x: 0.0,
                                inset: 0.0,
                            },
                            crate::motion::BUTTON_TINT,
                            true,
                            false,
                        )
                        .into_any_element()
                    } else {
                        rdiv.id(row_id).hover(move |style| style.bg(p.table_row_hover)).into_any_element()
                    }
                } else {
                    rdiv.into_any_element()
                };
                let row_origin = point(bounds.origin.x, bounds.origin.y + row_ys[1 + shown]);
                let _size = el.layout_as_root(row_space, window, cx);
                el.prepaint_at(row_origin, window, cx);
                #[cfg(all(test, feature = "shot"))]
                drawn_bounds.push((1 + shown, Bounds::new(row_origin, _size)));
                drawn_rows.push(el);
            }
            #[cfg(test)]
            table_work::count(|w| w.rows_drawn += drawn_rows.len());

            if let Some((sink, path)) = record {
                let covers_all = vis_body.start == 0
                    && vis_body.end == total_body
                    && (!has_visible_header || draw_header);
                sink.record_band(
                    path,
                    TableBand {
                        covers_all,
                        drawn_y_start,
                        drawn_y_end,
                        body_start_y,
                        body_end_y,
                        has_visible_header,
                        header_drawn: draw_header,
                        header_h,
                        #[cfg(all(test, feature = "shot"))]
                        drawn: drawn_bounds,
                    },
                );
            }

            drawn_rows
        })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _rl: &mut (),
        drawn_rows: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in drawn_rows.iter_mut() {
            row.paint(window, cx);
        }
        #[cfg(all(windows, feature = "shot"))]
        crate::script::latency::table_drawn(drawn_rows.len());
    }
}

/// How the inline footnotes in the cells of the table at `path` are counted;
/// `texts` are those of the raw block at `raw` it is in.
fn cell_notes(table: &PreparedTable, texts: &RawTexts, raw: &TextPath, path: &TextPath) -> (FnOccMap, u64) {
    let mut map = FnOccMap::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for &(row, col) in table.footnotes.keys() {
        let cell = TextPath { cell: Some((row, col)), ..path.clone() };
        let Some((_, text)) = texts.at(raw, &cell) else { continue };
        let notes = text.notes_in(raw);
        (row, col, &notes).hash(&mut h);
        map.insert((row, col), notes);
    }
    (map, h.finish())
}

pub(super) fn render_table(
    max_width: Pixels,
    table: &Rc<PreparedTable>,
    path: &TextPath,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    texts: Option<TableTexts>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<crate::tablecell::CellBox>,
    order: Option<Rc<RowOrder>>,
    cell_images: Option<&ImageContext>,
    pins: TablePins,
    fn_owner: Option<usize>,
    wrap: WrapAlign,
) -> AnyElement {
    // The body rows in the order shown (`tablesort.rs`).
    let order = order.filter(|o| o.len() == table.rows.len()).unwrap_or_else(|| Rc::clone(&table.written));

    // Inside another block the footnotes of several tables can be counted
    // under one path. A table of the note has its cells' own paths.
    let noted = texts.as_ref().filter(|_| cells.is_none() && table.has_inline_footnotes);
    let (fn_occ_map, fn_occ_hash) = match noted {
        Some(within) => {
            let (map, hash) = cell_notes(table, &within.texts, &within.raw, path);
            (Some(Rc::new(map)), hash)
        }
        None => (None, 0),
    };

    let doc_ctx = RAW_DOC_CTX.with(|c| c.borrow().clone());
    let owned_hits = if cells.is_none() { hits.cloned() } else { None };
    let owned_marks = if cells.is_none() { marks.map(OwnedTableMarks::from_ctx) } else { None };

    TableElement {
        max_width,
        table: Rc::clone(table),
        path: path.clone(),
        style: style.clone(),
        formulas: formulas.clone(),
        hits: owned_hits,
        marks: owned_marks,
        texts,
        order,
        record,
        cells,
        cell_images: cell_images.cloned(),
        fn_owner,
        fn_occ_map,
        fn_occ_hash,
        doc_ctx,
        wrap,
        pins,
    }
    .into_any_element()
}

/// Hover overlay element id of a table frame: scoped by `TableHits` so
/// separate renderers (editor, split panes, link previews) do not collide.
fn table_motion_id(scope: usize, path: &TextPath) -> ElementId {
    ElementId::from(format!("table:{scope}:{path:?}"))
}

/// Hover overlay key of a table row: overlays are keyed per view, so the
/// row index alone would make row N of every table share one hover wash.
fn table_row_key(table: &ElementId, ix: usize) -> crate::motion::OverlayKey {
    crate::motion::OverlayKey::Id(ElementId::NamedChild(Arc::new(table.clone()), format!("row-{ix}").into()))
}

// ---------------------------------------------------------------------------
// Which cell of a drawn table is under the pointer (the context menu's table
// entries act on it, as Electron's act on the cell the right-click put the
// caret in)
// ---------------------------------------------------------------------------

/// A drawn table's geometry (window origin, width, cumulative row Y offsets)
/// and column widths, as laid out in the last frame. Its rows count as those
/// of a cell's path do: 0 is the header, of no height where there is none.
#[derive(Debug, Clone)]
pub struct TableBoxes {
    pub(crate) origin: Point<Pixels>,
    pub(crate) width: Pixels,
    /// Cumulative Y offsets relative to `origin.y`: length `row_count() + 1`.
    pub(crate) row_ys: Rc<Vec<Pixels>>,
    pub cols: Rc<Vec<Pixels>>,
    /// The body rows in the order drawn (`order[i]`: the body row, 0 the
    /// first under the header, drawn `i`-th; `tablesort.rs`).
    pub order: Rc<RowOrder>,
    /// The part shown, when the rows (drawn scrolled) run on past it.
    pub(crate) view: Option<Bounds<Pixels>>,
}

impl TableBoxes {
    #[cfg(test)]
    pub(crate) fn from_rows(
        rows: Vec<Bounds<Pixels>>,
        cols: Vec<Pixels>,
        order: Vec<usize>,
        view: Option<Bounds<Pixels>>,
    ) -> Self {
        let (cols, order) = (Rc::new(cols), Rc::new(RowOrder::new(order)));
        if let Some(first) = rows.first() {
            let origin = first.origin;
            let width = first.size.width;
            let mut row_ys = Vec::with_capacity(rows.len() + 1);
            row_ys.push(px(0.0));
            for r in &rows {
                row_ys.push(r.bottom() - origin.y);
            }
            Self { origin, width, row_ys: Rc::new(row_ys), cols, order, view }
        } else {
            Self { origin: point(px(0.0), px(0.0)), width: px(0.0), row_ys: Rc::new(vec![px(0.0)]), cols, order, view }
        }
    }

    pub fn row_count(&self) -> usize {
        self.row_ys.len().saturating_sub(1)
    }

    pub fn row_bounds(&self, shown: usize) -> Option<Bounds<Pixels>> {
        let &y0 = self.row_ys.get(shown)?;
        let &y1 = self.row_ys.get(shown + 1)?;
        Some(Bounds::new(
            point(self.origin.x, self.origin.y + y0),
            size(self.width, (y1 - y0).max(px(0.0))),
        ))
    }

    pub fn row_bounds_written(&self, row: usize) -> Option<Bounds<Pixels>> {
        self.row_bounds(self.shown_row(row))
    }

    pub fn first_row(&self) -> Option<Bounds<Pixels>> {
        self.row_bounds(0)
    }

    pub fn row_at_y(&self, y: Pixels) -> Option<usize> {
        let n = self.row_count();
        if n == 0 {
            return None;
        }
        let rel = f32::from(y - self.origin.y);
        let ys = &self.row_ys;
        if rel < f32::from(ys[0]) || rel >= f32::from(ys[n]) {
            return None;
        }
        let idx = ys[..=n].partition_point(|&ry| f32::from(ry) <= rel);
        let r = idx.checked_sub(1)?;
        (r < n && f32::from(ys[r]) <= rel && rel < f32::from(ys[r + 1])).then_some(r)
    }

    pub fn nearest_row_at_y(&self, y: Pixels) -> Option<(usize, Bounds<Pixels>)> {
        let n = self.row_count();
        if n == 0 {
            return None;
        }
        let r = if let Some(hit) = self.row_at_y(y) {
            hit
        } else if y < self.origin.y + self.row_ys[0] {
            0
        } else {
            n - 1
        };
        self.row_bounds(r).map(|b| (r, b))
    }

    /// Row and column (as shown) under `pos`.
    pub fn cell_at(&self, pos: Point<Pixels>) -> Option<(usize, usize)> {
        if pos.x < self.origin.x || pos.x >= self.origin.x + self.width {
            return None;
        }
        let r = self.row_at_y(pos.y)?;
        let mut right = self.origin.x;
        for (c, w) in self.cols.iter().enumerate() {
            right += *w;
            if pos.x < right {
                return Some((r, c));
            }
        }
        self.cols.len().checked_sub(1).map(|c| (r, c))
    }

    pub fn shift_y(&mut self, dy: Pixels) {
        self.origin.y += dy;
        if let Some(v) = &mut self.view {
            v.origin.y += dy;
        }
    }

    /// The row as written (0: the header) drawn as row `shown`.
    pub fn written_row(&self, shown: usize) -> usize {
        crate::tablesort::written_row(&self.order, shown)
    }

    /// Where row `row` as written (0: the header) is drawn.
    pub fn shown_row(&self, row: usize) -> usize {
        crate::tablesort::shown_row(&self.order, row)
    }

    /// Whether `pos` is on the part shown: the one check (`Editor::painted_for`).
    fn shows(&self, pos: gpui::Point<Pixels>) -> bool { self.view.is_none_or(|v| v.contains(&pos)) }
}

#[derive(Clone, Copy)]
struct TableViewport {
    top: Pixels,
    bottom: Pixels,
    overdraw: Pixels,
}

struct TableBand {
    covers_all: bool,
    drawn_y_start: Pixels,
    drawn_y_end: Pixels,
    body_start_y: Pixels,
    body_end_y: Pixels,
    has_visible_header: bool,
    header_drawn: bool,
    header_h: Pixels,
    /// The rows drawn, by where they are shown (0: the header), as laid out.
    #[cfg(all(test, feature = "shot"))]
    drawn: Vec<(usize, Bounds<Pixels>)>,
}

#[derive(Default)]
struct TableVirtuals {
    viewport: Option<TableViewport>,
    bands: std::collections::BTreeMap<TextPath, TableBand>,
    entities: std::collections::BTreeMap<TextPath, gpui::Entity<u64>>,
}

/// The tables drawn in the last frame, by the path of their block.
#[derive(Clone, Default)]
pub struct TableHits {
    boxes: Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>>,
    scroll_boxes: Rc<RefCell<std::collections::BTreeMap<TextPath, hscroll::ScrollBox>>>,
    virtuals: Rc<RefCell<TableVirtuals>>,
    paint_gen: Rc<std::cell::Cell<u64>>,
}

impl TableHits {
    pub(crate) fn begin_paint(&self) {
        self.paint_gen.set(self.paint_gen.get().wrapping_add(1).max(1));
    }

    pub(super) fn paint_gen(&self) -> u64 {
        self.paint_gen.get()
    }

    /// Called as the note is drawn again (with the painted text blocks).
    pub fn clear(&self) {
        self.boxes.borrow_mut().clear();
        self.scroll_boxes.borrow_mut().clear();
        let mut v = self.virtuals.borrow_mut();
        v.bands.clear();
        v.entities.clear();
    }

    pub(crate) fn clear_block(&self, block: usize) {
        self.boxes.borrow_mut().retain(|p, _| p.block != block);
        self.scroll_boxes.borrow_mut().retain(|p, _| p.block != block);
        self.virtuals.borrow_mut().bands.retain(|p, _| p.block != block);
    }

    pub(crate) fn sync_after_scroll(
        &self,
        keep: Option<&std::collections::HashSet<usize>>,
        deltas: &HashMap<usize, Pixels>,
    ) {
        let mut tables = self.boxes.borrow_mut();
        let mut scrolls = self.scroll_boxes.borrow_mut();
        if let Some(keep) = keep {
            tables.retain(|p, _| keep.contains(&p.block));
            scrolls.retain(|p, _| keep.contains(&p.block));
            self.virtuals.borrow_mut().bands.retain(|p, _| keep.contains(&p.block));
        }
        for (p, boxes) in tables.iter_mut() {
            if let Some(&dy) = deltas.get(&p.block) {
                boxes.shift_y(dy);
            }
        }
        for (p, sb) in scrolls.iter_mut() {
            if let Some(&dy) = deltas.get(&p.block)
                && let Some(view) = &mut sb.view
            {
                view.origin.y += dy;
            }
        }
    }

    pub(super) fn register_scroll_box(&self, path: TextPath, box_info: hscroll::ScrollBox) {
        self.scroll_boxes.borrow_mut().insert(path, box_info);
    }

    pub(super) fn scroll_box(&self, path: &TextPath) -> Option<hscroll::ScrollBox> {
        self.scroll_boxes.borrow().get(path).cloned()
    }

    pub(crate) fn any_hscroll_moved(&self) -> bool {
        self.scroll_boxes
            .borrow()
            .values()
            .any(|sb| f32::from(sb.handle.offset().x - sb.painted_x).abs() >= 0.5)
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn scroll_box_bounds(&self, path: &TextPath) -> Option<Bounds<Pixels>> {
        self.scroll_boxes
            .borrow()
            .get(path)
            .map(|sb| sb.view.unwrap_or_else(|| sb.handle.bounds()))
    }

    /// Scrolls the box around `path` sideways by `dx`, as a wheel over it does.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn scroll_box_sideways(&self, path: &TextPath, dx: Pixels) {
        let boxes = self.scroll_boxes.borrow();
        let handle = &boxes.get(path).expect("scroll box").handle;
        let mut offset = handle.offset();
        offset.x -= dx;
        handle.set_offset(offset);
    }

    fn viewport(&self) -> Option<TableViewport> {
        self.virtuals.borrow().viewport
    }

    fn touch_band(&self, path: &TextPath, cx: &mut App) {
        let entity = {
            let mut v = self.virtuals.borrow_mut();
            v.entities
                .entry(path.clone())
                .or_insert_with(|| cx.new(|_| 0u64))
                .clone()
        };
        let _ = entity.read(cx);
    }

    fn record_band(&self, path: &TextPath, band: TableBand) {
        self.virtuals.borrow_mut().bands.insert(path.clone(), band);
    }

    /// The tables with rows to draw in the coming frame that were not drawn
    /// yet, `item_dy` giving how far the list moved a block since it was
    /// painted. Where that is not known (an item not measured yet comes before
    /// it), the table finds its rows as it is drawn.
    pub(crate) fn prepare_viewport(
        &self,
        top: Pixels,
        bottom: Pixels,
        overdraw: Pixels,
        mut item_dy: impl FnMut(usize) -> Option<Pixels>,
    ) -> Vec<gpui::Entity<u64>> {
        let mut out = Vec::new();
        let mut v = self.virtuals.borrow_mut();
        v.viewport = Some(TableViewport { top, bottom, overdraw });
        if bottom <= top {
            return out;
        }
        let boxes_map = self.boxes.borrow();
        for (path, band) in &v.bands {
            if band.covers_all {
                continue;
            }
            let Some(boxes) = boxes_map.get(path) else {
                continue;
            };
            let Some(dy) = item_dy(path.block) else {
                out.extend(v.entities.get(path).cloned());
                continue;
            };
            let cur_top = boxes.origin.y + dy;
            let need_start = (top - cur_top).max(band.body_start_y);
            let need_end = (bottom - cur_top).min(band.body_end_y);
            let body_uncovered = need_end > need_start
                && (band.drawn_y_start > need_start || band.drawn_y_end < need_end);
            let header_uncovered = band.has_visible_header
                && !band.header_drawn
                && cur_top < bottom
                && cur_top + band.header_h > top;
            if (body_uncovered || header_uncovered)
                && let Some(entity) = v.entities.get(path)
            {
                out.push(entity.clone());
            }
        }
        out
    }

    fn record(&self, path: TextPath, boxes: TableBoxes) {
        self.boxes.borrow_mut().insert(path, boxes);
    }

    pub(crate) fn scope_id(&self) -> usize {
        Rc::as_ptr(&self.boxes) as usize
    }

    pub(crate) fn inner(&self) -> &Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>> { &self.boxes }

    pub(crate) fn clip(&self, path: &TextPath, view: Option<Bounds<Pixels>>) {
        self.boxes.borrow_mut().get_mut(path).into_iter().for_each(|b| b.view = view);
    }

    pub(crate) fn row_bounds(&self, table: &TextPath, written_row: usize) -> Option<Bounds<Pixels>> {
        self.boxes.borrow().get(table)?.row_bounds_written(written_row)
    }

    /// The table, row and column under `pos` (the row as written), if shown.
    pub fn cell_at(&self, pos: gpui::Point<Pixels>) -> Option<(TextPath, usize, usize)> {
        self.boxes.borrow().iter().find_map(|(path, b)| {
            let (r, c) = b.cell_at(pos).filter(|_| b.shows(pos))?;
            Some((path.clone(), b.written_row(r), c))
        })
    }

    /// Whether `pos` is on a part of cell `path` scrolled out of view
    /// (`Editor::table_hides` for any text).
    pub fn hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        let table = TextPath { cell: None, ..path.clone() };
        path.cell.is_some() && self.boxes.borrow().get(&table).is_some_and(|b| !b.shows(pos))
    }

    /// The drawn tables in reading order.
    pub fn tables(&self) -> Vec<(TextPath, TableBoxes)> {
        self.boxes.borrow().iter().map(|(p, b)| (p.clone(), b.clone())).collect()
    }

    /// The rows of `table` last drawn, by where they are shown (0: the
    /// header), each with the bounds it was laid out in.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn drawn_rows(&self, table: &TextPath) -> Vec<(usize, Bounds<Pixels>)> {
        self.virtuals.borrow().bands.get(table).map(|b| b.drawn.clone()).unwrap_or_default()
    }
}

/// The middle of cell `(row, col)`.
#[cfg(any(feature = "shot", test))]
pub fn table_cell_center(b: &TableBoxes, row: usize, col: usize) -> Option<gpui::Point<Pixels>> {
    let r = b.row_bounds(row)?;
    let left: Pixels = b.cols.iter().take(col).copied().fold(r.left(), |a, w| a + w);
    let w = *b.cols.get(col)?;
    Some(gpui::point(left + w / 2.0, r.center().y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_row_hover_keys_differ_between_tables() {
        let a: ElementId = ("table", 1usize).into();
        let b: ElementId = ("table", 2usize).into();
        assert_ne!(table_row_key(&a, 2).to_string(), table_row_key(&b, 2).to_string());
        assert_ne!(table_row_key(&a, 1).to_string(), table_row_key(&a, 2).to_string());
    }

    #[test]
    fn table_hover_keys_differ_across_scopes_and_nested_paths() {
        let top = TextPath::top(2);
        let quote = TextPath { block: 6, steps: vec![marklore_core::edit::Step::Quote(1)], cell: None };
        let list = TextPath { block: 7, steps: vec![marklore_core::edit::Step::List(0, 1)], cell: None };
        let t_s1 = table_motion_id(1, &top);
        let t_s2 = table_motion_id(2, &top);
        assert_ne!(t_s1.to_string(), t_s2.to_string());
        assert_ne!(table_row_key(&t_s1, 0).to_string(), table_row_key(&t_s2, 0).to_string());
        assert_ne!(table_motion_id(1, &quote).to_string(), table_motion_id(1, &list).to_string());
        assert_ne!(
            table_row_key(&table_motion_id(1, &quote), 0).to_string(),
            table_row_key(&table_motion_id(1, &list), 0).to_string()
        );
    }

    #[test]
    fn table_cell_under_the_pointer() {
        let row = |y: f32, h: f32| Bounds::new(gpui::point(px(101.0), px(y)), size(px(300.0), px(h)));
        let rows = vec![row(50.0, 40.0), row(90.0, 64.0), row(154.0, 40.0)];
        let cols = vec![px(80.0), px(140.0), px(80.0)];
        let b = TableBoxes::from_rows(rows, cols, Vec::new(), None);
        let at = |x: f32, y: f32| b.cell_at(gpui::point(px(x), px(y)));
        assert_eq!(at(110.0, 60.0), Some((0, 0)));
        assert_eq!(at(181.0, 100.0), Some((1, 1)));
        assert_eq!(at(330.0, 193.0), Some((2, 2)));
        assert_eq!(at(320.0, 193.0), Some((2, 1)));
        assert_eq!(at(110.0, 40.0), None);
        assert_eq!(at(90.0, 100.0), None);
        let c = table_cell_center(&b, 1, 1).unwrap();
        assert_eq!(at(f32::from(c.x), f32::from(c.y)), Some((1, 1)));
    }

    #[test]
    fn table_boxes_binary_search_sorted_hidden_header_and_shift() {
        let row = |y: f32, h: f32| Bounds::new(point(px(10.0), px(y)), size(px(200.0), px(h)));
        // Hidden header (0 height), then body rows in order [1, 0].
        let mut b = TableBoxes::from_rows(
            vec![row(100.0, 0.0), row(100.0, 30.0), row(130.0, 50.0)],
            vec![px(100.0), px(100.0)],
            vec![1, 0],
            None,
        );
        assert_eq!(b.row_count(), 3);
        assert_eq!(b.row_at_y(px(99.9)), None);
        assert_eq!(b.row_at_y(px(100.0)), Some(1));
        assert_eq!(b.written_row(1), 2);
        assert_eq!(b.row_at_y(px(129.9)), Some(1));
        assert_eq!(b.row_at_y(px(130.0)), Some(2));
        assert_eq!(b.written_row(2), 1);
        assert_eq!(b.row_at_y(px(180.0)), None);
        assert_eq!(b.row_bounds_written(1).unwrap().top(), px(130.0));
        assert_eq!(b.row_bounds_written(2).unwrap().top(), px(100.0));
        assert_eq!(b.nearest_row_at_y(px(50.0)).unwrap().0, 0);
        assert_eq!(b.nearest_row_at_y(px(140.0)).unwrap().0, 2);
        assert_eq!(b.nearest_row_at_y(px(300.0)).unwrap().0, 2);
        b.shift_y(px(-40.0));
        assert_eq!(b.row_bounds(2).unwrap().top(), px(90.0));
        assert_eq!(b.row_at_y(px(90.0)), Some(2));
    }

    #[test]
    fn table_hits_only_on_the_part_shown() {
        // Three 100px columns in a frame showing x 100..250, scrolled 120px
        // sideways: the rows are drawn from x -20.
        let row = |y: f32| Bounds::new(gpui::point(px(-20.0), px(y)), size(px(300.0), px(40.0)));
        let hits = TableHits::default();
        let table = TextPath::top(2);
        hits.record(table.clone(), TableBoxes::from_rows(vec![row(50.0), row(90.0)], vec![px(100.0); 3], vec![0], None));
        hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        let at = |x: f32, y: f32| hits.cell_at(gpui::point(px(x), px(y))).map(|(_, r, c)| (r, c));
        // Scrolled, the second column is drawn from 80 and the third from 180.
        assert_eq!(at(110.0, 100.0), Some((1, 1)));
        assert_eq!(at(200.0, 60.0), Some((0, 2)));
        // Level with a row beside the frame, and left of it: scrolled out.
        assert_eq!(at(270.0, 100.0), None);
        assert_eq!(at(50.0, 100.0), None);
        let cell = TextPath { cell: Some((1, 2)), ..table.clone() };
        assert!(hits.hides(&cell, gpui::point(px(270.0), px(100.0))));
        assert!(!hits.hides(&cell, gpui::point(px(200.0), px(100.0))));
        assert!(!hits.hides(&table, gpui::point(px(270.0), px(100.0))));
        // Scrolled 220px: the third column is drawn from 80, the first two
        // are out of view; back at the start, the first is under x 110.
        let scrolled = |left: f32| {
            let row = |y: f32| Bounds::new(gpui::point(px(left), px(y)), size(px(300.0), px(40.0)));
            hits.record(table.clone(), TableBoxes::from_rows(vec![row(50.0), row(90.0)], vec![px(100.0); 3], vec![0], None));
            hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        };
        scrolled(-120.0);
        assert_eq!(at(110.0, 100.0), Some((1, 2)));
        assert_eq!((at(90.0, 100.0), at(270.0, 100.0)), (None, None));
        scrolled(100.0);
        assert_eq!(at(110.0, 100.0), Some((1, 0)));
        assert!(hits.hides(&cell, gpui::point(px(260.0), px(60.0))));
    }

    #[test]
    fn a_drag_past_the_frame_keeps_its_last_shown_point() {
        // Cell (1, 2) drawn from x 180 in a frame showing x 100..250: a drag
        // level with it, out past the frame, extends only while shown (the
        // drag handler in `textblock.rs` skips the moves `hides` rejects).
        let hits = TableHits::default();
        let table = TextPath::top(0);
        let row = |y: f32| Bounds::new(gpui::point(px(-20.0), px(y)), size(px(300.0), px(40.0)));
        hits.record(table.clone(), TableBoxes::from_rows(vec![row(50.0), row(90.0)], vec![px(100.0); 3], vec![0], None));
        hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        let cell = TextPath { cell: Some((1, 2)), ..table };
        let moves = (0..15).map(|i| gpui::point(px(190.0 + 10.0 * i as f32), px(100.0)));
        let last = moves.filter(|&p| !hits.hides(&cell, p)).last().map(|p| f32::from(p.x));
        assert_eq!(last, Some(240.0));
    }

    #[cfg(feature = "shot")]
    fn big_table_markdown(rows: usize) -> String {
        let mut s = String::from("| Key | Value |\n| --- | --- |\n");
        for r in 1..=rows {
            s.push_str(&format!("| {:04} | row-{r:04} |\n", rows + 1 - r));
        }
        s
    }

    #[cfg(feature = "shot")]
    fn settle_frames(vcx: &mut gpui::VisualTestContext) {
        for _ in 0..10 {
            vcx.run_until_parked();
            if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                return;
            }
        }
    }

    #[cfg(feature = "shot")]
    fn with_table_window(
        md: String,
        width: f32,
        height: f32,
        mode: crate::modes::Mode,
        f: impl FnOnce(gpui::Entity<crate::editor::Editor>, &mut gpui::VisualTestContext),
    ) {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
        });
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            crate::editor::Editor::from_text(
                "Table.md".into(),
                md,
                None,
                crate::editor::state_tests::test_style(),
                "test",
                18,
                std::path::PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(width), px(height)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        settle_frames(vcx);
        f(ed, vcx);
    }

    #[cfg(feature = "shot")]
    fn scroll_by(ed: &gpui::Entity<crate::editor::Editor>, dy: f32, w: &mut Window, cx: &mut App) {
        let list = ed.read(cx).list.clone();
        list.scroll_by_as_wheel(px(dy), ed.entity_id(), w, cx);
    }

    /// The caret at byte `at` of a cell of the note's first block, with the
    /// text from byte `from` on selected if there is one.
    #[cfg(feature = "shot")]
    fn put_caret(
        ed: &gpui::Entity<crate::editor::Editor>,
        vcx: &mut gpui::VisualTestContext,
        cell: (usize, usize),
        at: usize,
        from: Option<usize>,
    ) {
        let path = TextPath { cell: Some(cell), ..TextPath::top(0) };
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                w.focus(&e.focus, cx);
                e.anchor = from.map(|at| marklore_core::edit::Caret { path: path.clone(), at });
                e.caret = marklore_core::edit::Caret { path, at };
                cx.notify();
            });
        });
        settle_frames(vcx);
    }

    /// The work of the frames after `text` was typed at the caret, a cell's.
    #[cfg(feature = "shot")]
    fn typed_work(ed: &gpui::Entity<crate::editor::Editor>, vcx: &mut gpui::VisualTestContext, text: &str) -> table_work::Work {
        table_work::take();
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                gpui::EntityInputHandler::replace_text_in_range(e, None, text, w, cx);
                let now = e.doc.flat(&e.caret.path).expect("the cell").text;
                assert!(now.contains(text), "{text:?} was not typed: {now:?}");
            });
        });
        settle_frames(vcx);
        table_work::take()
    }

    #[test]
    #[cfg(feature = "shot")]
    fn thousand_row_table_virtualizes_and_keeps_exact_height() {
        // Every tenth row wraps, so the rows differ in height.
        let mut md = String::from("Before\n\n| Key | Value |\n| --- | --- |\n");
        for r in 1..=1000 {
            let more = if r % 10 == 0 { "word ".repeat(60) } else { String::new() };
            md.push_str(&format!("| {r:04} | row-{r:04} {more}|\n"));
        }
        md.push_str("\nAfter\n");
        let table = TextPath::top(1);
        let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= 0.1;

        // The whole table drawn, in a window that holds it: where each row
        // really is under the table's top, and how tall.
        let mut whole: Vec<(Pixels, Pixels)> = Vec::new();
        let mut whole_h = px(0.0);
        with_table_window(md.clone(), 1000.0, 90000.0, crate::modes::Mode::Edit, |ed, vcx| {
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let drawn = e.table_hits.drawn_rows(&table);
                assert_eq!(drawn.len(), 1001);
                for (i, pair) in drawn.windows(2).enumerate() {
                    let (above, below) = (pair[0].1, pair[1].1);
                    assert!(near(above.bottom(), below.top()), "row {i} does not meet the next: {above:?} {below:?}");
                }
                let top = drawn[0].1.top();
                whole = drawn.iter().map(|(_, b)| (b.top() - top, b.size.height)).collect();
                whole_h = e.list.item_span_snapped_untracked(1, 1.0).expect("item height").1;
            });
        });
        assert!(whole[10].1 > whole[9].1 + px(10.0), "row 10 does not wrap");

        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            let check_band = |vcx: &mut gpui::VisualTestContext, label: &str| -> Pixels {
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let drawn = e.table_hits.drawn_rows(&table);
                    assert!(
                        !drawn.is_empty() && drawn.len() < 150,
                        "{label}: expected virtualized rows, got {}",
                        drawn.len()
                    );
                    let (first, first_b) = drawn[0];
                    for (shown, b) in drawn {
                        let (top, height) = whole[shown];
                        assert!(near(b.size.height, height), "{label}: row {shown} is {b:?}, not {height:?} tall");
                        assert!(
                            near(b.top() - first_b.top(), top - whole[first].0),
                            "{label}: row {shown} is not where the whole table has it"
                        );
                    }
                    let painted_cells = e.painted.keys().filter(|p| p.block == 1 && p.cell.is_some()).count();
                    assert!(painted_cells < 300, "{label}: too many painted cells: {painted_cells}");
                    let b = e.table_hits.tables().into_iter().find(|(p, _)| *p == table).expect("table boxes").1;
                    assert_eq!(b.row_count(), 1001);
                    let (_, h) = e.list.item_span_snapped_untracked(1, 1.0).expect("item height");
                    assert!(near(h, whole_h), "{label}: height {h:?}, the whole table's is {whole_h:?}");
                    h
                })
            };
            let initial_h = check_band(vcx, "frame 1");

            // Frame 2 after explicit notify/refresh stays virtualized and keeps the exact height.
            vcx.update(|w, cx| {
                ed.update(cx, |_, cx| cx.notify());
                w.refresh();
            });
            settle_frames(vcx);
            assert_eq!(check_band(vcx, "frame 2"), initial_h, "height jumped on frame 2");

            for dy in [400.0, 400.0, 400.0, 12000.0, 18000.0] {
                let label = format!("after dy={dy}");
                vcx.update(|w, cx| {
                    scroll_by(&ed, dy, w, cx);
                    if dy < 1000.0 {
                        return;
                    }
                    // The first frame after a jump past all the rows drawn
                    // shows the rows there, with no gap over or under them.
                    w.draw(cx).clear(cx);
                    let e = ed.read(cx);
                    let view = e.list.viewport_bounds();
                    let drawn = e.table_hits.drawn_rows(&table);
                    let (Some(first), Some(last)) = (drawn.first(), drawn.last()) else {
                        panic!("{label}: no rows drawn");
                    };
                    assert!(first.0 > 200, "{label}: late rows expected, got row {}", first.0);
                    assert!(first.1.top() <= view.top(), "{label}: {first:?} leaves the top of {view:?} empty");
                    assert!(
                        last.0 == 1000 || last.1.bottom() >= view.bottom(),
                        "{label}: {last:?} leaves the bottom of {view:?} empty"
                    );
                });
                settle_frames(vcx);
                assert_eq!(check_band(vcx, &label), initial_h, "height jumped after dy={dy}");
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    if dy == 12000.0 {
                        assert!(
                            e.painted.keys().any(|p| p.block == 1 && p.cell.is_some_and(|(r, _)| r > 200)),
                            "expected late rows painted after dy={dy}"
                        );
                    }
                });
            }
        });
    }

    /// The work of the frames after each scroll of a table of `rows` rows.
    #[cfg(feature = "shot")]
    fn scrolled_work(rows: usize, sort: bool) -> Vec<table_work::Work> {
        let mut work = Vec::new();
        with_table_window(big_table_markdown(rows), 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            if sort {
                table_work::take();
                vcx.update(|_, cx| ed.update(cx, |e, cx| e.sort_table(&TextPath::top(0), 0, cx)));
                settle_frames(vcx);
                let sorted = table_work::take();
                assert_eq!(
                    (sorted.orders_placed, sorted.cells_measured, sorted.rows_measured),
                    (1, 0, 0),
                    "sorting places the rows it has: {sorted:?}"
                );
            }
            table_work::take();
            for dy in [300.0, 2000.0, 3000.0, -1500.0] {
                vcx.update(|w, cx| scroll_by(&ed, dy, w, cx));
                settle_frames(vcx);
                work.push(table_work::take());
            }
        });
        work
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_frame_that_scrolls_costs_the_same_in_a_table_ten_times_as_long() {
        for sort in [false, true] {
            let short = scrolled_work(300, sort);
            for work in &short {
                assert_eq!(
                    table_work::Work { rows_drawn: 0, ..*work },
                    table_work::Work::default(),
                    "a scroll read, placed or measured the table again"
                );
            }
            assert!(short.iter().any(|work| work.rows_drawn > 0), "no scroll drew rows");
            assert_eq!(scrolled_work(3000, sort), short);
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn an_edit_of_a_cell_measures_its_row_alone() {
        // The headings are the widest cells: a letter elsewhere changes no width.
        let mut md = String::from("| HeadingOfKeys | HeadingOfValues |\n| --- | --- |\n");
        for r in 1..=1000 {
            md.push_str(&format!("| {r:04} | row-{r:04} |\n"));
        }
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            put_caret(&ed, vcx, (5, 1), 0, None);
            let work = typed_work(&ed, vcx, "a");
            assert_eq!((work.cells_measured, work.rows_measured), (2, 1), "{work:?}");
            // Its two cells, once to measure them and once to place them.
            assert_eq!(work.cells_laid_out, 4, "{work:?}");
            // A wider column in a table that still fits the page, so that the
            // other column keeps its width: still only the cells of that row
            // are measured for the widths, and each row's height at the new one.
            let work = typed_work(&ed, vcx, "wider than its heading ");
            assert_eq!((work.cells_measured, work.rows_measured), (2, 1001), "{work:?}");
            // The other rows' cells are laid out in the wider column alone.
            assert_eq!(work.cells_laid_out, 4 + 1000, "{work:?}");
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn an_edit_lays_no_cell_out_for_widths_its_column_does_not_get() {
        // Too wide for the page: the reading widths are chosen among many,
        // each judged by the heights the rows would have.
        let mut md = String::from("| HeadingOfTheKeys | Left | Right |\n| --- | --- | --- |\n");
        for r in 1..=1000 {
            let words = |n: usize| "word ".repeat(20 + (r * n) % 13);
            md.push_str(&format!("| {r:04} | {}| {}|\n", words(3), words(5)));
        }
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            let widths = |vcx: &mut gpui::VisualTestContext| {
                vcx.update(|_, cx| {
                    let tables = ed.read(cx).table_hits.tables();
                    let (_, boxes) = tables.into_iter().find(|(path, _)| *path == TextPath::top(0)).expect("the table is drawn");
                    boxes.cols.to_vec()
                })
            };
            for (cell, text) in [((5, 0), "a"), ((5, 1), "more words in a long cell that make it longer still ")] {
                put_caret(&ed, vcx, cell, 0, None);
                let before = widths(vcx);
                let work = typed_work(&ed, vcx, text);
                let changed = before.iter().zip(&widths(vcx)).filter(|(was, now)| was != now).count();
                // The three cells of the row, to measure and to place them,
                // and of the other rows those whose column has a new width.
                assert_eq!(work.cells_laid_out, 3 + 3 + 1000 * changed, "{cell:?}: {work:?}");
            }
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn two_line_breaks_at_a_cells_end_make_its_row_taller() {
        let md = String::from("| Key | Value |\n| --- | --- |\n| a | one |\n| b | two |\n");
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            put_caret(&ed, vcx, (1, 1), "one".len(), None);
            for _ in 0..2 {
                vcx.simulate_keystrokes("shift-enter");
                settle_frames(vcx);
            }
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret.path.cell, Some((1, 1)));
                let text = e.doc.flat(&e.caret.path).expect("the cell").text;
                assert_eq!(text.chars().count(), "one".len() + 2, "{text:?}");
                assert_eq!(e.caret.at, text.len());
                let (bounds, layout) = e.painted.get(&e.caret.path).expect("the caret's cell is drawn");
                let line_end = bounds.top() + layout.caret_rect(e.caret.at, e.upstream).bottom();
                let rows = e.table_hits.drawn_rows(&TextPath::top(0));
                let (_, next) = rows.iter().find(|(row, _)| *row == 2).expect("the next row is drawn");
                assert!(next.top() >= line_end, "the next row starts at {:?}, over the caret's line to {line_end:?}", next.top());
            });
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn scrolling_with_letters_of_a_cell_selected_reads_the_table_no_more() {
        use marklore_core::cell::table_reads;

        let reads = |from: Option<usize>| {
            let mut reads = 0;
            with_table_window(big_table_markdown(300), 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
                put_caret(&ed, vcx, (5, 1), 3, from);
                assert_eq!(vcx.update(|_, cx| ed.read(cx).sel().is_some()), from.is_some());
                table_reads::take();
                for dy in [20.0, 300.0, 2000.0, -2200.0] {
                    vcx.update(|w, cx| scroll_by(&ed, dy, w, cx));
                    settle_frames(vcx);
                }
                reads = table_reads::take();
            });
            reads
        };
        assert_eq!(reads(Some(0)), reads(None));
    }

    #[test]
    #[cfg(feature = "shot")]
    fn a_row_whose_footnote_number_changes_is_measured_again() {
        let mut md = String::from("One^[a]\n\nTwo^[b]\n\n| HeadingOfTheKeys | HeadingOfTheValues |\n| --- | --- |\n");
        for r in 1..=20 {
            let note = if r == 7 { "^[c]" } else { "" };
            md.push_str(&format!("| {r:04} | row{note} |\n"));
        }
        let next = md.replacen("One^[a]", "One", 1);
        with_table_window(md, 1000.0, 1500.0, crate::modes::Mode::Edit, |ed, vcx| {
            table_work::take();
            vcx.update(|_, cx| ed.update(cx, |e, cx| e.apply_document_text(next, true, cx)));
            settle_frames(vcx);
            let work = table_work::take();
            assert_eq!((work.cells_measured, work.rows_measured), (2, 1), "{work:?}");
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn tables_of_one_text_are_laid_out_with_their_own_footnote_numbers() {
        let mut md = String::new();
        for n in 1..=8 {
            md.push_str(&format!("Text {n}^[note {n}]\n\n"));
        }
        let table = "| Head |\n| --- |\n| cell^[same] |\n";
        md.push_str(&format!("{table}\nBetween\n\n{table}"));
        with_table_window(md, 1000.0, 1500.0, crate::modes::Mode::Edit, |ed, vcx| {
            vcx.update(|_, cx| {
                let owner = TableOwner::of_note(&ed.read(cx).table_hits);
                let shown: BTreeMap<usize, FootnoteNumbers> = TABLE_CACHE.with(|c| {
                    let cache = c.borrow();
                    let of_note = cache.layouts.iter().filter(|((place, _), _)| place.owner == owner);
                    of_note.map(|((place, _), (_, layout))| (place.path.block, layout.numbers.clone())).collect()
                });
                let number = |n: usize| FootnoteNumbers::from([(1, vec![Some(n)])]);
                assert_eq!(shown, BTreeMap::from([(8, number(9)), (10, number(10))]));
            });
        });
    }

    /// A table whose cells note the reference definitions in force as they
    /// are built.
    #[cfg(feature = "shot")]
    struct DefsProbe {
        table: Rc<PreparedView>,
        defs: Arc<RefDefs>,
        hits: TableHits,
        seen: Rc<RefCell<Vec<u64>>>,
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for DefsProbe {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let PreparedView::Table(table) = &*self.table else {
                panic!("expected table");
            };
            let seen = Rc::clone(&self.seen);
            let cells: crate::tablecell::CellBox = Box::new(move |_, _, _, _, _| {
                seen.borrow_mut().push(marklore_core::read::active_ref_defs_hash());
                div().h(px(20.0)).into_any_element()
            });
            let path = TextPath::top(0);
            with_doc_ctx(Some(Arc::clone(&self.defs)), None, false, || {
                render_table(
                    px(400.0),
                    table,
                    &path,
                    &crate::editor::state_tests::test_style(),
                    &Formulas::default(),
                    None,
                    None,
                    None,
                    Some((self.hits.clone(), path.clone())),
                    Some(cells),
                    None,
                    None,
                    TablePins::default(),
                    None,
                    WrapAlign::default(),
                )
            })
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn cells_are_measured_and_drawn_with_the_reference_definitions() {
        let defs = Arc::new(marklore_core::refdefs::extract("[p]: pic.png\n"));
        assert_ne!(defs.hash(), 0);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cx = gpui::TestAppContext::single();
        let (probe_defs, probe_seen) = (Arc::clone(&defs), Rc::clone(&seen));
        let (_, vcx) = cx.add_window_view(move |_, _| DefsProbe {
            table: cached_view(RawKind::Table, "| a |\n| --- |\n| b |\n"),
            defs: probe_defs,
            hits: TableHits::default(),
            seen: probe_seen,
        });
        table_work::take();
        seen.borrow_mut().clear();
        vcx.update(|w, cx| {
            clear_cache();
            w.refresh();
            w.draw(cx).clear(cx);
        });
        let work = table_work::take();
        assert!(work.rows_measured > 0 && work.rows_drawn > 0, "{work:?}");
        let seen = seen.borrow();
        assert!(seen.len() >= work.rows_measured + work.rows_drawn);
        assert!(seen.iter().all(|hash| *hash == defs.hash()), "{seen:?}, not {}", defs.hash());
    }

    #[test]
    #[cfg(feature = "shot")]
    fn find_hit_in_row_900_is_jumped_to_and_lit() {
        let mut md = String::from("| Key | Value |\n| --- | --- |\n");
        for r in 1..=1000 {
            let val = if r == 900 { "NEEDLE_ROW_900" } else { "plain" };
            md.push_str(&format!("| {r} | {val} |\n"));
        }
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.open_find(w, cx);
                    e.find_input.update(cx, |f, cx| f.set_text("NEEDLE_ROW_900", cx));
                    e.refresh_find(true, cx);
                    e.scroll_to_current_match(w, cx);
                });
            });
            settle_frames(vcx);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let f = e.find.as_ref().expect("find open");
                assert_eq!(f.current, Some(0));
                let cell = TextPath { cell: Some((900, 1)), ..TextPath::top(0) };
                let (bounds, _) = e.painted.get(&cell).expect("row 900 cell must be painted");
                let view = e.list.viewport_bounds();
                assert!(bounds.bottom() > view.top() && bounds.top() < view.bottom(), "row 900 not in view: {bounds:?} vs {view:?}");
                let hits = e.find_text_hits(&cell);
                assert!(hits.iter().any(|(_, cur)| *cur), "row 900 hit not lit as current");
            });
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn caret_down_moves_past_window_edge_and_reveals_row() {
        let md = big_table_markdown(1000);
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            put_caret(&ed, vcx, (1, 0), 0, None);
            for _ in 0..40 {
                vcx.simulate_keystrokes("down");
                settle_frames(vcx);
            }
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                assert_eq!(e.caret.path.cell, Some((41, 0)));
                let (bounds, _) = e.painted.get(&e.caret.path).expect("caret cell painted");
                let view = e.list.viewport_bounds();
                assert!(bounds.bottom() > view.top() && bounds.top() < view.bottom(), "caret row offscreen: {bounds:?} vs {view:?}");
            });
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn cell_at_and_cell_center_agree_sorted_and_unsorted() {
        let md = big_table_markdown(1000);
        let table = TextPath::top(0);
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            let check_agree = |vcx: &mut gpui::VisualTestContext, expect_sorted: bool| {
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let b = e.table_hits.tables().into_iter().find(|(p, _)| *p == table).expect("table boxes").1;
                    assert_eq!(b.order.iter().enumerate().all(|(i, &o)| i == o), !expect_sorted);
                    for shown in [0usize, 1, 5, 500, 900, 1000] {
                        for col in 0..2 {
                            let c = table_cell_center(&b, shown, col).expect("center");
                            assert_eq!(b.cell_at(c), Some((shown, col)));
                        }
                    }
                    let drawn_written = b.written_row(1);
                    let drawn_path = TextPath { cell: Some((drawn_written, 0)), ..table.clone() };
                    let (pb, _) = e.painted.get(&drawn_path).expect("shown row 1 col 0 painted");
                    let center = table_cell_center(&b, 1, 0).expect("shown row 1 col 0 center");
                    assert!(pb.contains(&center), "painted bounds {pb:?} did not contain center {center:?}");
                });
            };
            check_agree(vcx, false);
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| e.sort_table(&table, 0, cx));
                w.refresh();
            });
            settle_frames(vcx);
            check_agree(vcx, true);
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn cell_selection_from_row_5_to_900_copies_all_rows() {
        let md = big_table_markdown(1000);
        let table = TextPath::top(0);
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.select_cells(
                        marklore_core::cell::CellRect { table, anchor: (5, 0), head: (900, 1) },
                        cx,
                    );
                    let copied = e.copied().expect("copied cells");
                    assert!(!copied.contains("row-0004"));
                    assert!(copied.contains("row-0005"));
                    assert!(copied.contains("row-0500"));
                    assert!(copied.contains("row-0900"));
                    assert!(!copied.contains("row-0901"));
                });
            });
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn footnote_numbers_in_late_rows_stay_right() {
        let mut md = String::from("| Key | Value |\n| --- | --- |\n");
        for r in 1..=1000 {
            let val = match r {
                2 => "^[fn-a]",
                500 => "^[fn-b]",
                900 => "^[fn-c] ^[fn-a]",
                _ => "plain",
            };
            md.push_str(&format!("| {r} | {val} |\n"));
        }
        let doc = marklore_core::Document::open(&md);
        let fn_idx = marklore_core::footnotes::FootnoteIndex::build(&doc);
        let table_view = cached_view(RawKind::Table, &md);
        let PreparedView::Table(prepared) = &*table_view else {
            panic!("expected table");
        };
        let texts = rawview::raw_texts_cached(RawKind::Table, &md);
        let (occ_map, _) = cell_notes(prepared, &texts, &TextPath::top(0), &TextPath::top(0));
        let row900_path = TextPath { cell: Some((900, 1)), ..TextPath::top(0) };
        let (occ_path, offsets) = occ_map.get(&(900, 1)).expect("row 900 footnote offsets");
        assert_eq!(occ_path.as_ref(), Some(&row900_path));
        let a_occ = offsets.iter().find(|(s, _)| s == "^[fn-a]").map(|(_, o)| *o).expect("fn-a occ");
        let c_occ = offsets.iter().find(|(s, _)| s == "^[fn-c]").map(|(_, o)| *o).expect("fn-c occ");
        assert_eq!(c_occ, 0, "fn-c first appears in cell (900, 1)");
        assert_eq!(a_occ, 0, "fn-a first appears in cell (900, 1)");
        let place = marklore_core::footnotes::RefPlace::Body(row900_path);
        assert_eq!(fn_idx.ref_at(&place, "^[fn-c]", c_occ).map(|r| r.num), Some(3));
        assert_eq!(fn_idx.ref_at(&place, "^[fn-a]", a_occ).map(|r| r.num), Some(4));
    }

    #[test]
    #[cfg(feature = "shot")]
    fn wide_thousand_row_table_scrolls_sideways() {
        let mut md = String::from("| C0 | C1 | C2 | C3 | C4 | C5 | C6 | C7 | C8 | C9 |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
        for r in 1..=1000 {
            md.push_str(&format!("| wideword_{r:04}_aa | wideword_{r:04}_bb | wideword_{r:04}_cc | wideword_{r:04}_dd | wideword_{r:04}_ee | wideword_{r:04}_ff | wideword_{r:04}_gg | wideword_{r:04}_hh | wideword_{r:04}_ii | wideword_{r:04}_jj |\n"));
        }
        let table = TextPath::top(0);
        with_table_window(md, 600.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            let (key, left_before) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                let key = format!("table:{}:{table:?}", e.table_hits.scope_id());
                let snap = hscroll::snapshot(&key).expect("hscroll snapshot");
                assert!(snap.shown && snap.max_x > 0.0, "expected horizontal scrollbar: {snap:?}");
                let b = e.table_hits.tables().into_iter().find(|(p, _)| *p == table).expect("table boxes").1;
                let view = b.view.expect("table horizontal clip view");
                let cell0 = TextPath { cell: Some((1, 0)), ..table.clone() };
                assert!(e.table_hits.hides(&cell0, point(view.right() + px(20.0), view.center().y)));
                assert!(!e.table_hits.hides(&cell0, point(view.left() + px(20.0), view.center().y)));
                let last_cell = TextPath { cell: Some((1, 9)), ..table.clone() };
                let text = e.drawn_text(&last_cell).expect("last col cell painted");
                assert!(hscroll::reveal_match(e, &last_cell, &text, &[HitSpan::Flat(0..1)]));
                (key, b.first_row().expect("first row").left())
            });
            vcx.update(|w, cx| {
                ed.update(cx, |_, cx| cx.notify());
                w.refresh();
            });
            settle_frames(vcx);
            vcx.update(|_, cx| {
                let e = ed.read(cx);
                let snap = hscroll::snapshot(&key).expect("hscroll snapshot after");
                assert!(snap.offset_x > 0.0, "expected table to scroll right: {snap:?}");
                let b = e.table_hits.tables().into_iter().find(|(p, _)| *p == table).expect("table boxes").1;
                assert!(b.first_row().expect("first row").left() < left_before);
            });
        });
    }

    #[test]
    fn raw_cache_keeps_active_parent_when_many_children_enter() {
        let hits = TableHits::default();
        let parent = TextPath::top(0);
        let doc = marklore_core::Document::open("<div><p>Parent</p></div>\n");
        let version = RawVersion::of(1, &doc);
        hits.begin_paint();

        let mut parent_reads = 0usize;
        let _ = note_raw_texts(&hits, &parent, version, RawKind::Html, || {
            parent_reads += 1;
            Rc::new(RawTexts::default())
        });
        let _ = note_raw_view(&hits, &parent, version, RawKind::Html, || {
            parent_reads += 1;
            Rc::new(PreparedView::Fallback)
        });
        assert_eq!(parent_reads, 2);

        // Exceed NOTES_CAP with children inside `parent` during the same paint frame.
        for i in 0..(NOTES_CAP + 20) {
            let child = TextPath {
                block: 0,
                steps: vec![marklore_core::edit::Step::Quote(i)],
                cell: None,
            };
            let _ = note_raw_view(&hits, &child, version, RawKind::Html, || {
                Rc::new(PreparedView::Fallback)
            });
        }

        // Parent's texts and view must both still be cached.
        let _ = note_raw_texts(&hits, &parent, version, RawKind::Html, || {
            parent_reads += 1;
            Rc::new(RawTexts::default())
        });
        let _ = note_raw_view(&hits, &parent, version, RawKind::Html, || {
            parent_reads += 1;
            Rc::new(PreparedView::Fallback)
        });
        assert_eq!(parent_reads, 2, "active parent must not be evicted by its own children");
    }

    #[test]
    fn raw_version_distinguishes_inner_rev_refs_and_doc_rev() {
        let hits = TableHits::default();
        let path = TextPath::top(0);
        let mut doc_inner = marklore_core::Document::open("<div><details><summary>F</summary><p>b</p></details></div>\n");
        let v_before_inner = RawVersion::of(1, &doc_inner);
        assert!(doc_inner.toggle_html_details(&path, 0, false));
        let v_after_inner = RawVersion::of(1, &doc_inner);
        assert_ne!(v_before_inner, v_after_inner);

        let v_cjk_off = marklore_core::read::with_cjk_emphasis(false, || RawVersion::of(1, &doc_inner));
        let v_cjk_on = marklore_core::read::with_cjk_emphasis(true, || RawVersion::of(1, &doc_inner));
        assert_ne!(v_cjk_off, v_cjk_on);

        let doc_old = marklore_core::Document::open("<div><p>[a][r]</p></div>\n\n[r]: https://old.example\n");
        let doc_new = marklore_core::Document::open("<div><p>[a][r]</p></div>\n\n[r]: https://new.example\n");
        let v1 = RawVersion::of(1, &doc_old);
        let v_refs = RawVersion::of(1, &doc_new);
        let v_rev = RawVersion::of(2, &doc_old);
        assert_ne!(v1, v_refs);
        assert_ne!(v1, v_rev);

        let mut reads = 0usize;
        let _ = note_raw_texts(&hits, &path, v1, RawKind::Html, || {
            reads += 1;
            Rc::new(RawTexts::default())
        });
        let _ = note_raw_view(&hits, &path, v1, RawKind::Html, || {
            reads += 1;
            Rc::new(PreparedView::Fallback)
        });
        assert_eq!(reads, 2);

        // Changing ref defs invalidates both texts and view even at the same doc_rev.
        let _ = note_raw_texts(&hits, &path, v_refs, RawKind::Html, || {
            reads += 1;
            Rc::new(RawTexts::default())
        });
        let _ = note_raw_view(&hits, &path, v_refs, RawKind::Html, || {
            reads += 1;
            Rc::new(PreparedView::Fallback)
        });
        assert_eq!(reads, 4);
    }
}
