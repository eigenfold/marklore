use super::*;

// ---------------------------------------------------------------------------
// Table layout & GPUI flex-row rendering
// (flex-row structure & device rounding adapted from `gpui-kit`, Apache-2.0,
//  and `Ely-GPUI-Components`, MIT)
// ---------------------------------------------------------------------------

fn prepare_cell(inlines: &[Inline], style: &TextStyle) -> PreparedCell {
    if needs_rich_layout(inlines) {
        PreparedCell::Math(Rc::new(Flat::from_inlines(inlines)))
    } else {
        let (text, runs) = inlines_to_runs(inlines, style);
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

#[allow(clippy::too_many_arguments)]
fn render_prepared_cell(
    cell: &PreparedCell,
    raw_inlines: Option<&[Inline]>,
    cell_path: &TextPath,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    style: &TextStyle,
    formulas: &Formulas,
    align: Align,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    images: Option<&ImageContext>,
) -> AnyElement {
    let flat = match (cell, marks.is_some()) {
        (PreparedCell::Runs(..), true) if raw_inlines.is_some() => {
            Rc::new(Flat::from_inlines(raw_inlines.unwrap()))
        }
        (PreparedCell::Runs(text, runs), _) => {
            let runs = hits
                .filter(|h| !h.is_empty())
                .map(|h| apply_highlights_to_runs(runs, h))
                .unwrap_or_else(|| runs.clone());
            return styled_text_from_runs(text.clone(), runs, style, align);
        }
        (PreparedCell::Math(flat), _) => Rc::clone(flat),
    };
    let occ = fn_occ_for_flat(&flat, cell_path, fn_occ);
    let mut el = MathInlineElement::new(flat, style.clone(), formulas.clone(), align_to_text_align(align))
        .with_fn_occ(occ)
        .with_hits(hits.unwrap_or(&[]).to_vec())
        .with_images(images.map(|c| (c, cell_path.clone())));
    if let Some((ai_marks, click)) = marks {
        el = el.with_ai_marks(ai_marks.to_vec(), click);
    }
    el.into_any_element()
}

struct MeasuredTableData {
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
}

// Image metadata lives in an entity. Resolve it when GPUI supplies App,
// before requesting the row and cell layouts.
#[derive(IntoElement)]
pub(super) struct ImageTable {
    pub(super) max_width: Pixels,
    pub(super) table: Rc<PreparedTable>,
    pub(super) style: TextStyle,
    pub(super) formulas: Formulas,
    pub(super) images: ImageContext,
    pub(super) record: Option<(TableHits, TextPath)>,
    pub(super) cells: crate::tablecell::CellBox,
    pub(super) order: Option<Vec<usize>>,
    pub(super) wrap: marklore_core::rawview::WrapAlign,
}

impl RenderOnce for ImageTable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut slot = 0;
        let mut fn_occ = HashMap::new();
        let path = self.record.as_ref().map(|(_, p)| p.clone()).unwrap_or_else(|| TextPath::top(0));
        html::with_wrap_align(self.wrap, || render_table(
            self.max_width, &self.table, &path, &self.style, &self.formulas, None, None, &mut slot,
            &mut fn_occ, self.record, Some(self.cells.as_ref()), self.order.as_deref(),
            Some((&self.images, cx)), None, window,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn cached_table_col_widths(
    table: &PreparedTable,
    max_table_w: Pixels,
    outer: Pixels,
    full_width: bool,
    caret_cells: bool,
    cell_style: &TextStyle,
    header_style: &TextStyle,
    formulas: &Formulas,
    images: Option<(&ImageContext, &App)>,
    window: &mut Window,
) -> MeasuredTableData {
    let size_bits = f32::from(cell_style.size).to_bits();
    let lh_bits = cell_style.line_height.to_bits();
    let scale = window.scale_factor();
    let scale_bits = scale.to_bits();
    let settings = crate::settings::current();
    let style_name = settings.reading_style.as_str();
    let table_style = settings.table_style;
    let dpr_bits = cell_style.dpr.to_bits();
    let dark = crate::theme::current().is_dark();
    let image_scope = images.map(|(ctx, cx)| TableImageScope {
        store: ctx.store.entity_id(),
        revision: ctx.store.read(cx).rev(),
        viewport_height: ctx.viewport_h.to_bits(),
        note: ctx.note_path.clone(),
        library: ctx.library_root.clone(),
    });
    let ref_hash = active_ref_defs_hash();
    let fn_hash = active_footnotes_hash();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    table.source.hash(&mut h);
    ref_hash.hash(&mut h);
    fn_hash.hash(&mut h);
    f32::from(max_table_w).to_bits().hash(&mut h);
    f32::from(outer).to_bits().hash(&mut h);
    style_name.hash(&mut h);
    size_bits.hash(&mut h);
    lh_bits.hash(&mut h);
    scale_bits.hash(&mut h);
    full_width.hash(&mut h);
    caret_cells.hash(&mut h);
    table_style.as_str().hash(&mut h);
    dark.hash(&mut h);
    cell_style.font.hash(&mut h);
    header_style.font.hash(&mut h);
    cell_style.mono.hash(&mut h);
    dpr_bits.hash(&mut h);
    image_scope.hash(&mut h);
    let key = h.finish();

    if let Some(hit) = TABLE_CACHE.with(|c| {
        c.borrow().get(&key).and_then(|e| {
            (e.max_table_w == max_table_w
                && e.outer == outer
                && e.style_name == style_name
                && e.size_bits == size_bits
                && e.lh_bits == lh_bits
                && e.scale_bits == scale_bits
                && e.full_width == full_width
                && e.caret_cells == caret_cells
                && e.table_style == table_style
                && e.dark == dark
                && e.font == cell_style.font
                && e.header_font == header_style.font
                && e.mono == cell_style.mono
                && e.dpr_bits == dpr_bits
                && e.image_scope == image_scope
                && e.ref_hash == ref_hash
                && e.fn_hash == fn_hash
                && e.source == table.source)
                .then(|| MeasuredTableData {
                    pad_x: e.pad_x,
                    pad_y: e.pad_y,
                    pad_end: e.pad_end,
                    col_boxes: Rc::clone(&e.col_boxes),
                    header_cells: Rc::clone(&e.header_cells),
                    body_cells: Rc::clone(&e.body_cells),
                })
        })
    }) {
        return hit;
    }

    let t = crate::trace::begin();
    crate::trace::count_miss("table");
    // Electron's column widths (`table-layout.js`): `tablewidths.rs`.
    let crate::tablewidths::Columns { pad_x, pad_y, pad_end, boxes: col_boxes } = crate::tablewidths::columns(
        &table.header,
        &table.rows,
        table.align.len(),
        max_table_w,
        outer,
        full_width,
        caret_cells,
        table.has_images,
        images,
        cell_style,
        header_style,
        formulas,
        window,
    );

    let col_boxes = Rc::new(col_boxes);
    let header_cells = Rc::new(
        table
            .header
            .iter()
            .map(|c| prepare_cell(c, header_style))
            .collect::<Vec<_>>(),
    );
    let body_cells = Rc::new(
        table
            .rows
            .iter()
            .map(|r| r.iter().map(|c| prepare_cell(c, cell_style)).collect())
            .collect::<Vec<_>>(),
    );
    crate::trace::end(t, "table_measure", "");

    TABLE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 128 {
            map.clear();
        }
        map.insert(
            key,
            CachedTableCols {
                source: table.source.clone(),
                ref_hash,
                fn_hash,
                max_table_w,
                outer,
                style_name,
                size_bits,
                lh_bits,
                scale_bits,
                full_width,
                caret_cells,
                table_style,
                dark,
                font: cell_style.font.clone(),
                header_font: header_style.font.clone(),
                mono: cell_style.mono.clone(),
                dpr_bits,
                image_scope,
                pad_x,
                pad_y,
                pad_end,
                col_boxes: Rc::clone(&col_boxes),
                header_cells: Rc::clone(&header_cells),
                body_cells: Rc::clone(&body_cells),
            },
        );
    });
    MeasuredTableData {
        pad_x,
        pad_y,
        pad_end,
        col_boxes,
        header_cells,
        body_cells,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_table(
    max_width: Pixels,
    table: &PreparedTable,
    path: &TextPath,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<CellRenderer>,
    order: Option<&[usize]>,
    images: Option<(&ImageContext, &App)>,
    cell_images: Option<&ImageContext>,
    window: &mut Window,
) -> AnyElement {
    let cfg = crate::settings::current();
    let mut cell_style = style.clone();
    cell_style.line_height = cfg.table_line_height();
    let header_style = cell_style.table_header_for_cfg(&cfg);

    let border_extra = if matches!(cfg.table_style, crate::settings::TableStyle::Plain) {
        px(0.0)
    } else {
        px(2.0)
    };
    let max_table_w = (max_width - border_extra).max(px(120.0));
    let MeasuredTableData {
        pad_x,
        pad_y,
        pad_end,
        col_boxes,
        header_cells,
        body_cells,
    } = cached_table_col_widths(
        table,
        max_table_w,
        max_width,
        cfg.table_width == crate::settings::TableWidth::Full,
        cells.is_some(),
        &cell_style,
        &header_style,
        formulas,
        images,
        window,
    );
    let ncols = table.align.len();
    let total_w: Pixels = col_boxes.iter().copied().fold(px(0.0), |a, b| a + b);
    let p = crate::theme::palette();
    let table_style = cfg.table_style;
    let is_plain = matches!(table_style, crate::settings::TableStyle::Plain);
    let is_grid = matches!(table_style, crate::settings::TableStyle::Grid);
    let row_divider = if is_grid { p.line } else { table_row_line_color() };
    let is_read = RAW_DOC_CTX.with(|c| c.borrow().is_read);
    let head = crate::tablecell::HeadLook::of(&table.source, is_read, table_style);

    // The body rows in the order shown (`tablesort.rs`), each with the slot
    // of its first cell: find's hits are numbered in the rows' own order.
    let order: Vec<usize> = match order {
        Some(o) if o.len() == body_cells.len() => o.to_vec(),
        _ => (0..body_cells.len()).collect(),
    };
    let first_slot = *slot;
    let header_slots = header_cells.len().min(ncols);
    let mut row_slot = Vec::with_capacity(body_cells.len());
    let mut next = first_slot + header_slots;
    for row in body_cells.iter() {
        row_slot.push(next);
        next += row.len().min(ncols);
    }
    *slot = next;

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
    let shows_nothing = head.hides_header() && body_cells.is_empty();
    frame = match table_style {
        _ if shows_nothing => frame,
        crate::settings::TableStyle::Soft => frame
            .rounded(px(8.0))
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

    // `row` is the row as written (0: the header).
    let mut render_row_cells = |row: usize, prepared: &[PreparedCell], raw_cells: &[Vec<Inline>], cstyle: &TextStyle, first: usize| -> Vec<AnyElement> {
        let mut slot = first;
        (0..ncols)
            .map(|j| {
                let align = html::table_cell_align(row, table.align.get(j).copied().unwrap_or(Align::None));
                // A header cell keeps room at its end for the sort button.
                let end = if row == 0 { pad_end } else { pad_x };
                let mut cell_div = div()
                    .flex_none()
                    .w(col_boxes[j])
                    .min_w_0()
                    .pl(pad_x)
                    .pr(end)
                    .py(pad_y)
                    .overflow_hidden();
                if is_grid && j + 1 < ncols {
                    cell_div = cell_div.border_r_1().border_color(p.line);
                }
                cell_div = head.body_cell(cell_div, row, j, &order);
                if let Some(cell) = prepared.get(j) {
                    let cell_hits = hits.and_then(|m| m.get(&slot)).map(Vec::as_slice);
                    let cell_marks = if cells.is_none() { slot_marks(marks, slot) } else { None };
                    slot += 1;
                    // A cell of the note's table: its text takes a caret.
                    cell_div = cell_div.child(match cells {
                        Some(f) => f(row, j, cstyle, align_to_text_align(align), (pad_x, pad_y, end)),
                        None => {
                            let cell_path = TextPath { cell: Some((row, j)), ..path.clone() };
                            render_prepared_cell(cell, raw_cells.get(j).map(Vec::as_slice), &cell_path, fn_occ, cstyle, formulas, align, cell_hits, cell_marks, cell_images)
                        }
                    });
                }
                cell_div.into_any_element()
            })
            .collect()
    };

    let header = (!header_cells.is_empty()).then(|| {
        let hrow = head.header_row(div().w(total_w).flex_none().flex().flex_row(), !body_cells.is_empty(), row_divider);
        hrow.when(!head.hides_header(), |r| r.children(render_row_cells(0, &header_cells, &table.header, &header_style, first_slot)))
    });

    let scope = record.as_ref().map_or(0usize, |(sink, _)| sink.scope_id());
    let motion_id = record.as_ref().map(|(_, path)| table_motion_id(scope, path));
    let last_row = order.len().saturating_sub(1);
    let mut rows = Vec::with_capacity(order.len());
    for (shown, &r_ix) in order.iter().enumerate() {
        let mut rdiv = div().w(total_w).flex_none().flex().flex_row();
        if shown < last_row {
            rdiv = rdiv.border_b_1().border_color(row_divider);
        }
        let row = rdiv.children(render_row_cells(r_ix + 1, &body_cells[r_ix], &table.rows[r_ix], &cell_style, row_slot[r_ix]));
        rows.push((r_ix, row));
    }

    let scroll = (total_w + border_extra > max_width + px(0.5)).then(|| {
        let key = format!("table:{scope}:{path:?}");
        (ElementId::from(format!("table-scroll:{key}")), key, total_w)
    });
    let record_data = record.map(|(sink, path)| (sink, path, col_boxes.clone(), order));

    let frame = if let Some(id) = motion_id {
        TableFrame { id, frame, header, rows, soft: !is_plain && !is_grid, scroll, record: record_data }.into_any_element()
    } else {
        let rows = rows.into_iter().map(|(_, r)| r.into_any_element()).collect();
        attach_table_body(frame, header, rows, scroll, None).into_any_element()
    };
    html::aligned_table_box(frame)
}

fn attach_table_body(
    frame: gpui::Div,
    header: Option<gpui::Div>,
    rows: Vec<AnyElement>,
    scroll: Option<(ElementId, String, Pixels)>,
    record: Option<(TableHits, TextPath, Rc<Vec<Pixels>>, Vec<usize>)>,
) -> gpui::Div {
    let clip = record.as_ref().map(|(sink, path, ..)| (sink.clone(), path.clone()));
    let rec = |d: gpui::Div| match record {
        Some((sink, path, cols, order)) => d.on_children_prepainted(move |boxes, _, _| {
            sink.record(path.clone(), TableBoxes { rows: boxes, cols: cols.to_vec(), order: order.clone(), view: None });
        }),
        None => d,
    };
    if let Some((scroll_id, shot_key, inner_w)) = scroll {
        let inner = rec(div().w(inner_w).flex_none().flex().flex_col().children(header).children(rows));
        let ink = crate::theme::palette().reading_ink;
        frame.child(hscroll::TableScrollFrame {
            scroll_id,
            shot_key,
            inner_w,
            inner: inner.into_any_element(),
            ink,
            clip,
        })
    } else {
        rec(frame.children(header).children(rows))
    }
}

#[derive(IntoElement)]
struct TableFrame {
    id: ElementId,
    frame: gpui::Div,
    header: Option<gpui::Div>,
    rows: Vec<(usize, gpui::Div)>,
    soft: bool,
    scroll: Option<(ElementId, String, Pixels)>,
    record: Option<(TableHits, TextPath, Rc<Vec<Pixels>>, Vec<usize>)>,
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

impl RenderOnce for TableFrame {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self { id, frame, header, rows, soft, scroll, record } = self;
        let p = crate::theme::palette();
        let overlay = crate::motion::current_hover_overlay(window);
        let row_els: Vec<AnyElement> = rows
            .into_iter()
            .map(|(ix, row)| {
                let row_id: ElementId = ("table-row", ix).into();
                if let Some(overlay) = &overlay {
                    return crate::motion::attach_note_hover(
                        row.id(row_id),
                        overlay,
                        table_row_key(&id, ix),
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
                    .into_any_element();
                }
                row.id(row_id).hover(move |style| style.bg(p.table_row_hover)).into_any_element()
            })
            .collect();
        let mut frame = attach_table_body(frame, header, row_els, scroll, record).id(id.clone());
        let plain_tb = frame.style().border_widths.left.is_none();
        if let Some(overlay) = overlay {
            frame = frame.when(soft, |el| el.shadow(prose_shadow(0.0, 8.0, 2.0, 8.0)));
            return crate::motion::attach_note_hover(
                frame,
                &overlay,
                crate::motion::OverlayKey::Id(id),
                crate::motion::HoverVisual::Frame {
                    idle_border: p.table_border,
                    hover_border: p.table_hover_border,
                    radius: if soft { 8.0 } else { 0.0 },
                    plain_tb,
                    soft_shadow: soft,
                    details_shadow: false,
                },
                crate::shell_style::motion::BASE,
                false,
                false,
            )
            .into_any_element();
        }
        frame
            .when(soft, |el| el.shadow(prose_shadow(0.0, 8.0, 2.0, 8.0)))
            .hover(move |style| {
                let style = style.border_color(p.table_hover_border);
                if soft { style.shadow(prose_shadow(1.0, 8.0, 2.0, 8.0)) } else { style }
            })
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Which cell of a drawn table is under the pointer (the context menu's table
// entries act on it, as Electron's act on the cell the right-click put the
// caret in)
// ---------------------------------------------------------------------------

/// A drawn table's rows (window bounds, header first) and column widths, as
/// laid out in the last frame.
#[derive(Debug, Clone)]
pub struct TableBoxes {
    pub rows: Vec<Bounds<Pixels>>,
    pub cols: Vec<Pixels>,
    /// The body rows in the order drawn (`order[i]`: the body row, 0 the
    /// first under the header, drawn `i`-th; `tablesort.rs`).
    pub order: Vec<usize>,
    /// The part shown, when the rows (drawn scrolled) run on past it.
    pub(crate) view: Option<Bounds<Pixels>>,
}

impl TableBoxes {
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

/// The tables drawn in the last frame, by the path of their block.
#[derive(Clone, Default)]
pub struct TableHits(Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>>);

impl TableHits {
    /// Called as the note is drawn again (with the painted text blocks).
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    fn record(&self, path: TextPath, boxes: TableBoxes) {
        self.0.borrow_mut().insert(path, boxes);
    }

    pub(crate) fn scope_id(&self) -> usize {
        Rc::as_ptr(&self.0) as usize
    }

    pub(crate) fn inner(&self) -> &Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>> { &self.0 }

    pub(crate) fn clip(&self, path: &TextPath, view: Option<Bounds<Pixels>>) {
        self.0.borrow_mut().get_mut(path).into_iter().for_each(|b| b.view = view);
    }

    /// The table, row and column under `pos` (the row as written), if shown.
    pub fn cell_at(&self, pos: gpui::Point<Pixels>) -> Option<(TextPath, usize, usize)> {
        self.0.borrow().iter().find_map(|(path, b)| {
            let (r, c) = table_cell_at(&b.rows, &b.cols, pos).filter(|_| b.shows(pos))?;
            Some((path.clone(), b.written_row(r), c))
        })
    }

    /// Whether `pos` is on a part of cell `path` scrolled out of view.
    pub fn hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        if path.cell.is_none() { return false; }
        let table = TextPath { cell: None, ..path.clone() };
        self.0.borrow().get(&table).is_some_and(|b| !b.shows(pos))
    }

    /// The drawn tables in reading order.
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn tables(&self) -> Vec<(TextPath, TableBoxes)> {
        self.0.borrow().iter().map(|(p, b)| (p.clone(), b.clone())).collect()
    }
}

/// Row and column of a table under `pos`: the row whose bounds hold it, the
/// column by the widths laid out from the row's left edge.
pub fn table_cell_at(rows: &[Bounds<Pixels>], cols: &[Pixels], pos: gpui::Point<Pixels>) -> Option<(usize, usize)> {
    let r = rows.iter().position(|b| b.contains(&pos))?;
    let mut right = rows[r].left();
    for (c, w) in cols.iter().enumerate() {
        right += *w;
        if pos.x < right {
            return Some((r, c));
        }
    }
    cols.len().checked_sub(1).map(|c| (r, c))
}

/// The middle of cell `(row, col)`.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn table_cell_center(b: &TableBoxes, row: usize, col: usize) -> Option<gpui::Point<Pixels>> {
    let r = b.rows.get(row)?;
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
        let rows = [row(50.0, 40.0), row(90.0, 64.0), row(154.0, 40.0)];
        let cols = [px(80.0), px(140.0), px(80.0)];
        let at = |x: f32, y: f32| table_cell_at(&rows, &cols, gpui::point(px(x), px(y)));
        assert_eq!(at(110.0, 60.0), Some((0, 0)));
        assert_eq!(at(181.0, 100.0), Some((1, 1)));
        assert_eq!(at(330.0, 193.0), Some((2, 2)));
        assert_eq!(at(320.0, 193.0), Some((2, 1)));
        assert_eq!(at(110.0, 40.0), None);
        assert_eq!(at(90.0, 100.0), None);
        let b = TableBoxes { rows: rows.to_vec(), cols: cols.to_vec(), order: Vec::new(), view: None };
        let c = table_cell_center(&b, 1, 1).unwrap();
        assert_eq!(at(f32::from(c.x), f32::from(c.y)), Some((1, 1)));
    }

    #[test]
    fn table_hits_only_on_the_part_shown() {
        // Three 100px columns in a frame showing x 100..250, scrolled 120px
        // sideways: the rows are drawn from x -20.
        let row = |y: f32| Bounds::new(gpui::point(px(-20.0), px(y)), size(px(300.0), px(40.0)));
        let hits = TableHits::default();
        let table = TextPath::top(2);
        hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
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
            hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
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
        hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
        hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        let cell = TextPath { cell: Some((1, 2)), ..table };
        let moves = (0..15).map(|i| gpui::point(px(190.0 + 10.0 * i as f32), px(100.0)));
        let last = moves.filter(|&p| !hits.hides(&cell, p)).last().map(|p| f32::from(p.x));
        assert_eq!(last, Some(240.0));
    }
}
