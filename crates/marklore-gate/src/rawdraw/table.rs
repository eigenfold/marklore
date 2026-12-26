use super::*;

// ---------------------------------------------------------------------------
// Table layout & GPUI flex-row rendering
// (flex-row structure & device rounding adapted from `gpui-kit`, Apache-2.0,
//  and `Ely-GPUI-Components`, MIT)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct TablePins {
    pub rows: Vec<usize>,
    pub preview_row: Option<(usize, u64)>,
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
    fn_hash: u64,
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
    image_scope: Option<TableImageScope>,
    fn_occ_hash: u64,
}

struct CachedTableLayout {
    ctx: TableLayoutContext,
    table: Rc<PreparedTable>,
    preview_row: Option<(usize, u64)>,
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
    header_h: Pixels,
    body_h: Rc<Vec<Pixels>>,
    divider_h: Pixels,
}

struct MeasuredTableData {
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
    header_h: Pixels,
    body_h: Rc<Vec<Pixels>>,
    divider_h: Pixels,
}

thread_local! {
    static TABLE_CACHE: RefCell<HashMap<u64, CachedTableLayout>> = RefCell::new(HashMap::new());
}

pub(super) fn clear_cache() {
    TABLE_CACHE.with(|c| c.borrow_mut().clear());
}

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

#[derive(Clone)]
struct OwnedTableMarks {
    spans: crate::aimarks::RawMarkMap,
    editor: gpui::Entity<crate::editor::Editor>,
    popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pressed: Rc<RefCell<Option<String>>>,
    has_dialog: bool,
}

impl OwnedTableMarks {
    fn from_ctx(m: &RawMarksCtx<'_>) -> Self {
        Self {
            spans: m.spans.clone(),
            editor: m.editor.clone(),
            popup: m.popup.clone(),
            rects: m.rects.clone(),
            pressed: m.pressed.clone(),
            has_dialog: m.has_dialog,
        }
    }

    fn for_slot(&self, slot: usize) -> Option<(&[crate::aimarks::Span], RawMarkClick)> {
        let spans = self.spans.get(&slot).filter(|s| !s.is_empty())?;
        Some((
            spans.as_slice(),
            RawMarkClick {
                editor: self.editor.clone(),
                popup: self.popup.clone(),
                rects: self.rects.clone(),
                pressed: self.pressed.clone(),
                has_dialog: self.has_dialog,
            },
        ))
    }
}

type FnOccMap = HashMap<(usize, usize), (Option<TextPath>, Vec<(String, usize)>)>;

#[allow(clippy::too_many_arguments)]
fn render_prepared_cell(
    cell: &PreparedCell,
    raw_inlines: Option<&[Inline]>,
    cell_path: &TextPath,
    fn_occ: (Option<TextPath>, Vec<(String, usize)>),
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
    let mut el = MathInlineElement::new(flat, style.clone(), formulas.clone(), align_to_text_align(align))
        .with_fn_occ(fn_occ)
        .with_hits(hits.unwrap_or(&[]).to_vec())
        .with_images(images.map(|c| (c, cell_path.clone())));
    if let Some((ai_marks, click)) = marks {
        el = el.with_ai_marks(ai_marks.to_vec(), click);
    }
    el.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn build_row_cells(
    row: usize,
    table: &PreparedTable,
    path: &TextPath,
    ncols: usize,
    prepared: &[PreparedCell],
    raw_cells: &[Vec<Inline>],
    cstyle: &TextStyle,
    first_slot: usize,
    col_boxes: &[Pixels],
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    is_grid: bool,
    line_color: Hsla,
    head: &crate::tablecell::HeadLook,
    order: &[usize],
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&OwnedTableMarks>,
    cells: Option<&crate::tablecell::CellBox>,
    cell_images: Option<&ImageContext>,
    fn_occ_map: Option<&FnOccMap>,
) -> Vec<AnyElement> {
    let mut slot = first_slot;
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
                cell_div = cell_div.border_r_1().border_color(line_color);
            }
            cell_div = head.body_cell(cell_div, row, j, order);
            if j < raw_cells.len() {
                let cur_slot = slot;
                slot += 1;
                cell_div = cell_div.child(match cells {
                    Some(f) => f(row, j, cstyle, align_to_text_align(align), (pad_x, pad_y, end)),
                    None => {
                        let cell_hits = hits.and_then(|m| m.get(&cur_slot)).map(Vec::as_slice);
                        let cell_marks = marks.and_then(|m| m.for_slot(cur_slot));
                        let cell_path = TextPath { cell: Some((row, j)), ..path.clone() };
                        let occ = fn_occ_map
                            .and_then(|m| m.get(&(row, j)).cloned())
                            .unwrap_or((None, Vec::new()));
                        match prepared.get(j) {
                            Some(cell) => render_prepared_cell(
                                cell,
                                raw_cells.get(j).map(Vec::as_slice),
                                &cell_path,
                                occ,
                                cstyle,
                                formulas,
                                align,
                                cell_hits,
                                cell_marks,
                                cell_images,
                            ),
                            None => div().into_any_element(),
                        }
                    }
                });
            }
            cell_div.into_any_element()
        })
        .collect()
}

fn measure_row_height(
    row_div: gpui::Div,
    children: Vec<AnyElement>,
    row_space: gpui::Size<AvailableSpace>,
    window: &mut Window,
    cx: &mut App,
) -> Pixels {
    row_div
        .children(children)
        .into_any_element()
        .layout_as_root(row_space, window, cx)
        .height
}

fn row_reuse_plan(
    prev: &CachedTableLayout,
    table: &PreparedTable,
    preview_row: Option<(usize, u64)>,
) -> (usize, usize) {
    let prev_n = prev.table.rows.len();
    let new_n = table.rows.len();
    let min_n = prev_n.min(new_n);
    let mut prefix = 0usize;
    while prefix < min_n
        && prev.table.rows[prefix] == table.rows[prefix]
        && prev.preview_row.map(|(r, _)| r) != Some(prefix + 1)
        && preview_row.map(|(r, _)| r) != Some(prefix + 1)
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < min_n - prefix {
        let pr = prev_n - 1 - suffix;
        let nr = new_n - 1 - suffix;
        if prev.table.rows[pr] != table.rows[nr]
            || prev.preview_row.map(|(r, _)| r) == Some(pr + 1)
            || preview_row.map(|(r, _)| r) == Some(nr + 1)
        {
            break;
        }
        suffix += 1;
    }
    (prefix, suffix)
}

#[allow(clippy::too_many_arguments)]
fn cached_table_layout(
    table: &Rc<PreparedTable>,
    path: &TextPath,
    max_table_w: Pixels,
    outer: Pixels,
    full_width: bool,
    cell_style: &TextStyle,
    header_style: &TextStyle,
    table_style: crate::settings::TableStyle,
    is_read: bool,
    wrap_text: Align,
    head: &crate::tablecell::HeadLook,
    row_divider: Hsla,
    line_color: Hsla,
    formulas: &Formulas,
    cells: Option<&crate::tablecell::CellBox>,
    cell_images: Option<&ImageContext>,
    fn_occ_map: Option<&FnOccMap>,
    fn_occ_hash: u64,
    first_slot: usize,
    row_slot: &[usize],
    preview_row: Option<(usize, u64)>,
    window: &mut Window,
    cx: &mut App,
) -> MeasuredTableData {
    let settings = crate::settings::current();
    let style_name = settings.reading_style.as_str();
    let scale_bits = window.scale_factor().to_bits();
    let dark = crate::theme::current().is_dark();
    let caret_cells = cells.is_some();
    let image_scope = cell_images.map(|ctx| TableImageScope {
        store: ctx.store.entity_id(),
        revision: ctx.store.read(cx).rev(),
        viewport_height: ctx.viewport_h.to_bits(),
        note: ctx.note_path.clone(),
        library: ctx.library_root.clone(),
    });
    let ctx = TableLayoutContext {
        ref_hash: active_ref_defs_hash(),
        fn_hash: active_footnotes_hash(),
        is_read,
        wrap_text,
        max_table_w_bits: f32::from(max_table_w).to_bits(),
        outer_bits: f32::from(outer).to_bits(),
        style_name,
        size_bits: f32::from(cell_style.size).to_bits(),
        lh_bits: cell_style.line_height.to_bits(),
        scale_bits,
        full_width,
        caret_cells,
        table_style: table_style.as_str(),
        dark,
        font: cell_style.font.clone(),
        header_font: header_style.font.clone(),
        mono: cell_style.mono.clone(),
        strong_weight_bits: settings.emphasis_font_weight(cell_style.dpr).0.to_bits(),
        dpr_bits: cell_style.dpr.to_bits(),
        image_scope,
        fn_occ_hash,
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    table.source.hash(&mut h);
    ctx.hash(&mut h);
    preview_row.hash(&mut h);
    let key = h.finish();

    if let Some(hit) = TABLE_CACHE.with(|c| {
        c.borrow().get(&key).and_then(|e| {
            (e.ctx == ctx && e.preview_row == preview_row && e.table.source == table.source).then(|| {
                MeasuredTableData {
                    pad_x: e.pad_x,
                    pad_y: e.pad_y,
                    pad_end: e.pad_end,
                    col_boxes: Rc::clone(&e.col_boxes),
                    header_cells: Rc::clone(&e.header_cells),
                    body_cells: Rc::clone(&e.body_cells),
                    header_h: e.header_h,
                    body_h: Rc::clone(&e.body_h),
                    divider_h: e.divider_h,
                }
            })
        })
    }) {
        return hit;
    }

    let t = crate::trace::begin();
    crate::trace::count_miss("table");
    let images_for_cols = cell_images.map(|c| (c, &*cx));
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
        images_for_cols,
        cell_style,
        header_style,
        formulas,
        window,
    );

    let ncols = table.align.len();
    let col_boxes = Rc::new(col_boxes);
    let total_w: Pixels = col_boxes.iter().copied().fold(px(0.0), |a, b| a + b);
    let row_space = gpui::size(AvailableSpace::Definite(total_w), AvailableSpace::MinContent);
    let is_grid = matches!(table_style, crate::settings::TableStyle::Grid);

    let divider_h = div()
        .w(total_w)
        .flex_none()
        .border_b_1()
        .into_any_element()
        .layout_as_root(row_space, window, cx)
        .height;

    let best_prev = TABLE_CACHE.with(|c| {
        let map = c.borrow();
        let mut best: Option<(usize, usize, usize, CachedTableSnapshot)> = None;
        for e in map.values() {
            if e.ctx != ctx
                || e.col_boxes != col_boxes
                || e.pad_x != pad_x
                || e.pad_y != pad_y
                || e.pad_end != pad_end
                || e.table.align != table.align
            {
                continue;
            }
            let (prefix, suffix) = row_reuse_plan(e, table, preview_row);
            let score = prefix + suffix;
            if best.as_ref().is_none_or(|(bs, ..)| score > *bs) {
                best = Some((
                    score,
                    prefix,
                    suffix,
                    CachedTableSnapshot {
                        table: Rc::clone(&e.table),
                        preview_row: e.preview_row,
                        header_cells: Rc::clone(&e.header_cells),
                        body_cells: Rc::clone(&e.body_cells),
                        header_h: e.header_h,
                        body_h: Rc::clone(&e.body_h),
                    },
                ));
            }
        }
        best
    });

    let header_can_reuse = best_prev.as_ref().is_some_and(|(_, _, _, prev)| {
        prev.table.header == table.header
            && prev.table.rows.is_empty() == table.rows.is_empty()
            && prev.preview_row.map(|(r, _)| r) != Some(0)
            && preview_row.map(|(r, _)| r) != Some(0)
    });
    let header_cells = if caret_cells {
        Rc::new(Vec::new())
    } else if header_can_reuse {
        Rc::clone(&best_prev.as_ref().unwrap().3.header_cells)
    } else {
        Rc::new(table.header.iter().map(|c| prepare_cell(c, header_style)).collect())
    };
    let header_h = if table.header.is_empty() || head.hides_header() {
        px(0.0)
    } else if header_can_reuse {
        best_prev.as_ref().unwrap().3.header_h
    } else {
        let hrow = head.header_row(div().w(total_w).flex_none().flex().flex_row(), !table.rows.is_empty(), row_divider);
        let children = build_row_cells(
            0,
            table,
            path,
            ncols,
            &header_cells,
            &table.header,
            header_style,
            first_slot,
            &col_boxes,
            pad_x,
            pad_y,
            pad_end,
            is_grid,
            line_color,
            head,
            &[],
            formulas,
            None,
            None,
            cells,
            cell_images,
            fn_occ_map,
        );
        measure_row_height(hrow, children, row_space, window, cx)
    };

    let new_n = table.rows.len();
    let mut body_cells_vec = if caret_cells { Vec::new() } else { Vec::with_capacity(new_n) };
    let mut body_h_vec = Vec::with_capacity(new_n);
    for r_ix in 0..new_n {
        let reused_from = best_prev.as_ref().and_then(|(_, prefix, suffix, prev)| {
            let prev_n = prev.table.rows.len();
            if r_ix < *prefix {
                Some((prev, r_ix))
            } else if r_ix >= new_n - *suffix {
                Some((prev, prev_n - (new_n - r_ix)))
            } else if r_ix < prev_n
                && prev.table.rows[r_ix] == table.rows[r_ix]
                && prev.preview_row.map(|(r, _)| r) != Some(r_ix + 1)
                && preview_row.map(|(r, _)| r) != Some(r_ix + 1)
            {
                Some((prev, r_ix))
            } else {
                None
            }
        });
        if let Some((prev, pr)) = reused_from {
            if !caret_cells {
                body_cells_vec.push(prev.body_cells[pr].clone());
            }
            body_h_vec.push(prev.body_h[pr]);
        } else {
            let prepared_slice: &[PreparedCell] = if caret_cells {
                &[]
            } else {
                let row_prepared: Vec<PreparedCell> = table.rows[r_ix].iter().map(|c| prepare_cell(c, cell_style)).collect();
                body_cells_vec.push(row_prepared);
                body_cells_vec.last().unwrap().as_slice()
            };
            // Measure without the bottom divider border; divider_h is added per shown row order.
            let rdiv = div().w(total_w).flex_none().flex().flex_row();
            let children = build_row_cells(
                r_ix + 1,
                table,
                path,
                ncols,
                prepared_slice,
                &table.rows[r_ix],
                cell_style,
                row_slot[r_ix],
                &col_boxes,
                pad_x,
                pad_y,
                pad_end,
                is_grid,
                line_color,
                head,
                &[],
                formulas,
                None,
                None,
                cells,
                cell_images,
                fn_occ_map,
            );
            body_h_vec.push(measure_row_height(rdiv, children, row_space, window, cx));
        }
    }

    let body_cells = Rc::new(body_cells_vec);
    let body_h = Rc::new(body_h_vec);
    crate::trace::end(t, "table_measure", "");

    TABLE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 128 {
            map.clear();
        }
        map.insert(
            key,
            CachedTableLayout {
                ctx,
                table: Rc::clone(table),
                preview_row,
                pad_x,
                pad_y,
                pad_end,
                col_boxes: Rc::clone(&col_boxes),
                header_cells: Rc::clone(&header_cells),
                body_cells: Rc::clone(&body_cells),
                header_h,
                body_h: Rc::clone(&body_h),
                divider_h,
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
        header_h,
        body_h,
        divider_h,
    }
}

struct CachedTableSnapshot {
    table: Rc<PreparedTable>,
    preview_row: Option<(usize, u64)>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
    header_h: Pixels,
    body_h: Rc<Vec<Pixels>>,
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
    first_slot: usize,
    row_slot: Vec<usize>,
    order: Vec<usize>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<crate::tablecell::CellBox>,
    cell_images: Option<ImageContext>,
    fn_occ_map: Option<Rc<FnOccMap>>,
    fn_occ_hash: u64,
    doc_ctx: RawDocCtx,
    wrap: marklore_core::rawview::WrapAlign,
    pins: TablePins,
}

impl RenderOnce for TableElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            max_width,
            table,
            path,
            style,
            formulas,
            hits,
            marks,
            first_slot,
            row_slot,
            order,
            record,
            cells,
            cell_images,
            fn_occ_map,
            fn_occ_hash,
            doc_ctx,
            wrap,
            pins,
        } = self;
        with_doc_ctx(doc_ctx.ref_defs.clone(), doc_ctx.footnotes.clone(), doc_ctx.is_read, || {
            html::with_wrap_align(wrap, || {
                let cfg = crate::settings::current();
                let mut cell_style = style.clone();
                cell_style.line_height = cfg.table_line_height();
                let header_style = cell_style.table_header_for_cfg(&cfg);
                let table_style = cfg.table_style;
                let is_plain = matches!(table_style, crate::settings::TableStyle::Plain);
                let is_grid = matches!(table_style, crate::settings::TableStyle::Grid);
                let border_extra = if is_plain { px(0.0) } else { px(2.0) };
                let max_table_w = (max_width - border_extra).max(px(120.0));
                let p = crate::theme::palette();
                let row_divider = if is_grid { p.line } else { table_row_line_color() };
                let head = crate::tablecell::HeadLook::from_flags(
                    table.header_is_blank,
                    table.first_col_row_header,
                    doc_ctx.is_read,
                    table_style,
                );

                let MeasuredTableData {
                    pad_x,
                    pad_y,
                    pad_end,
                    col_boxes,
                    header_cells,
                    body_cells,
                    header_h,
                    body_h,
                    divider_h,
                } = cached_table_layout(
                    &table,
                    &path,
                    max_table_w,
                    max_width,
                    cfg.table_width == crate::settings::TableWidth::Full,
                    &cell_style,
                    &header_style,
                    table_style,
                    doc_ctx.is_read,
                    wrap.text,
                    &head,
                    row_divider,
                    p.line,
                    &formulas,
                    cells.as_ref(),
                    cell_images.as_ref(),
                    fn_occ_map.as_deref(),
                    fn_occ_hash,
                    first_slot,
                    &row_slot,
                    pins.preview_row,
                    window,
                    cx,
                );

                let total_w: Pixels = col_boxes.iter().copied().fold(px(0.0), |a, b| a + b);
                let has_header = !table.header.is_empty();
                let last_row = order.len().saturating_sub(1);
                let mut row_ys = Vec::with_capacity(usize::from(has_header) + order.len() + 1);
                let mut y = px(0.0);
                row_ys.push(y);
                if has_header {
                    y += header_h;
                    row_ys.push(y);
                }
                for (shown, &r_ix) in order.iter().enumerate() {
                    y += body_h.get(r_ix).copied().unwrap_or(px(0.0));
                    if shown < last_row {
                        y += divider_h;
                    }
                    row_ys.push(y);
                }
                let total_h = y;
                let row_ys = Rc::new(row_ys);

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
                let shows_nothing = head.hides_header() && table.rows.is_empty();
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

                let scope = record.as_ref().map_or(0usize, |(sink, _)| sink.scope_id());
                let motion_id = record.as_ref().map(|(_, p)| table_motion_id(scope, p));
                let clip = record.clone();
                let scroll = (total_w + border_extra > max_width + px(0.5)).then(|| {
                    let key = format!("table:{scope}:{path:?}");
                    (ElementId::from(format!("table-scroll:{key}")), key, total_w)
                });
                let body = TableBody {
                    table,
                    path,
                    ncols: col_boxes.len(),
                    total_w,
                    total_h,
                    header_h,
                    row_ys,
                    has_header,
                    pad_x,
                    pad_y,
                    pad_end,
                    col_boxes,
                    header_cells,
                    body_cells,
                    cell_style,
                    header_style,
                    is_grid,
                    row_divider,
                    line_color: p.line,
                    head,
                    formulas,
                    hits,
                    marks,
                    first_slot,
                    row_slot,
                    order,
                    record,
                    motion_id: motion_id.clone(),
                    cells,
                    cell_images,
                    fn_occ_map,
                    doc_ctx,
                    wrap,
                    pins,
                };

                let mut frame = if let Some((scroll_id, shot_key, inner_w)) = scroll {
                    let inner = div().w(inner_w).flex_none().flex().flex_col().child(body);
                    frame.child(hscroll::TableScrollFrame {
                        scroll_id,
                        shot_key,
                        inner_w,
                        inner: inner.into_any_element(),
                        ink: p.reading_ink,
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
                                radius: if soft { 8.0 } else { 0.0 },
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
                html::aligned_table_box(frame_el)
            })
        })
    }
}

struct TableBody {
    table: Rc<PreparedTable>,
    path: TextPath,
    ncols: usize,
    total_w: Pixels,
    total_h: Pixels,
    header_h: Pixels,
    row_ys: Rc<Vec<Pixels>>,
    has_header: bool,
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
    cell_style: TextStyle,
    header_style: TextStyle,
    is_grid: bool,
    row_divider: Hsla,
    line_color: Hsla,
    head: crate::tablecell::HeadLook,
    formulas: Formulas,
    hits: Option<RawHitMap>,
    marks: Option<OwnedTableMarks>,
    first_slot: usize,
    row_slot: Vec<usize>,
    order: Vec<usize>,
    record: Option<(TableHits, TextPath)>,
    motion_id: Option<ElementId>,
    cells: Option<crate::tablecell::CellBox>,
    cell_images: Option<ImageContext>,
    fn_occ_map: Option<Rc<FnOccMap>>,
    doc_ctx: RawDocCtx,
    wrap: marklore_core::rawview::WrapAlign,
    pins: TablePins,
}

impl IntoElement for TableBody {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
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
        style.size.width = self.total_w.into();
        style.size.height = self.total_h.into();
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
        with_doc_ctx(self.doc_ctx.ref_defs.clone(), self.doc_ctx.footnotes.clone(), self.doc_ctx.is_read, || {
            html::with_wrap_align(self.wrap, || {
                let total_body = self.order.len();
                let body_base = usize::from(self.has_header);
                let has_visible_header = self.has_header && !self.head.hides_header();
                let body_start_y = self.row_ys[body_base];
                let body_end_y = self.row_ys[body_base + total_body];

                let viewport = self.record.as_ref().and_then(|(sink, path)| {
                    sink.touch_band(path, cx);
                    sink.record(
                        path.clone(),
                        TableBoxes::new(
                            bounds.origin,
                            self.total_w,
                            Rc::clone(&self.row_ys),
                            (*self.col_boxes).clone(),
                            self.order.clone(),
                            None,
                        ),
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
                            && bounds.origin.y + self.header_h > win_top;
                        let body_ys = &self.row_ys[body_base..=body_base + total_body];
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
                for &r in &self.pins.rows {
                    if r == 0 {
                        if has_visible_header {
                            draw_header = true;
                        }
                    } else {
                        let shown_1 = crate::tablesort::shown_row(&self.order, r);
                        if shown_1 >= 1 {
                            let shown = shown_1 - 1;
                            if shown < total_body && !vis_body.contains(&shown) && !extra_shown.contains(&shown) {
                                extra_shown.push(shown);
                            }
                        }
                    }
                }

                let p = crate::theme::palette();
                let overlay = self.motion_id.as_ref().and_then(|_| crate::motion::current_hover_overlay(window));
                let row_space = gpui::size(AvailableSpace::Definite(self.total_w), AvailableSpace::MinContent);
                let last_row = total_body.saturating_sub(1);
                let mut drawn_rows = Vec::with_capacity(usize::from(draw_header) + vis_body.len() + extra_shown.len());

                if draw_header {
                    let hrow = self.head.header_row(
                        div().w(self.total_w).flex_none().flex().flex_row(),
                        !self.table.rows.is_empty(),
                        self.row_divider,
                    );
                    let children = build_row_cells(
                        0,
                        &self.table,
                        &self.path,
                        self.ncols,
                        &self.header_cells,
                        &self.table.header,
                        &self.header_style,
                        self.first_slot,
                        &self.col_boxes,
                        self.pad_x,
                        self.pad_y,
                        self.pad_end,
                        self.is_grid,
                        self.line_color,
                        &self.head,
                        &self.order,
                        &self.formulas,
                        self.hits.as_ref(),
                        self.marks.as_ref(),
                        self.cells.as_ref(),
                        self.cell_images.as_ref(),
                        self.fn_occ_map.as_deref(),
                    );
                    let mut el = hrow.children(children).into_any_element();
                    el.layout_as_root(row_space, window, cx);
                    el.prepaint_at(bounds.origin, window, cx);
                    drawn_rows.push(el);
                }

                for shown in vis_body.clone().chain(extra_shown.into_iter()) {
                    let r_ix = self.order[shown];
                    let mut rdiv = div().w(self.total_w).flex_none().flex().flex_row();
                    if shown < last_row {
                        rdiv = rdiv.border_b_1().border_color(self.row_divider);
                    }
                    let prepared_slice: &[PreparedCell] = self.body_cells.get(r_ix).map(Vec::as_slice).unwrap_or(&[]);
                    let children = build_row_cells(
                        r_ix + 1,
                        &self.table,
                        &self.path,
                        self.ncols,
                        prepared_slice,
                        &self.table.rows[r_ix],
                        &self.cell_style,
                        self.row_slot[r_ix],
                        &self.col_boxes,
                        self.pad_x,
                        self.pad_y,
                        self.pad_end,
                        self.is_grid,
                        self.line_color,
                        &self.head,
                        &self.order,
                        &self.formulas,
                        self.hits.as_ref(),
                        self.marks.as_ref(),
                        self.cells.as_ref(),
                        self.cell_images.as_ref(),
                        self.fn_occ_map.as_deref(),
                    );
                    let rdiv = rdiv.children(children);
                    let mut el: AnyElement = if let Some(id) = &self.motion_id {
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
                    let row_y = self.row_ys[body_base + shown];
                    el.layout_as_root(row_space, window, cx);
                    el.prepaint_at(point(bounds.origin.x, bounds.origin.y + row_y), window, cx);
                    drawn_rows.push(el);
                }

                if let Some((sink, path)) = &self.record {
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
                            header_h: self.header_h,
                            #[cfg(test)]
                            last_drawn_count: drawn_rows.len(),
                        },
                    );
                }

                drawn_rows
            })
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
    }
}

fn compute_fn_occ_map(
    table: &PreparedTable,
    path: &TextPath,
    order: &[usize],
    fn_occ: &mut HashMap<(TextPath, String), usize>,
) -> (FnOccMap, u64) {
    let ncols = table.align.len();
    let mut map: FnOccMap = HashMap::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut record_cell_occ = |row: usize, j: usize, inlines: &[Inline]| {
        if cell_has_inline_footnote(inlines) {
            let flat = Flat::from_inlines(inlines);
            let cell_path = TextPath { cell: Some((row, j)), ..path.clone() };
            let occ = fn_occ_for_flat(&flat, &cell_path, fn_occ);
            row.hash(&mut h);
            j.hash(&mut h);
            occ.0.hash(&mut h);
            occ.1.hash(&mut h);
            map.insert((row, j), occ);
        }
    };
    if !table.header.is_empty() {
        for j in 0..ncols {
            if let Some(cell) = table.header.get(j) {
                record_cell_occ(0, j, cell);
            }
        }
    }
    for &r_ix in order {
        for j in 0..ncols {
            if let Some(cell) = table.rows[r_ix].get(j) {
                record_cell_occ(r_ix + 1, j, cell);
            }
        }
    }
    (map, h.finish())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_table(
    max_width: Pixels,
    table: &Rc<PreparedTable>,
    path: &TextPath,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<crate::tablecell::CellBox>,
    order: Option<&[usize]>,
    cell_images: Option<&ImageContext>,
    table_pins: Option<TablePins>,
    _window: &mut Window,
) -> AnyElement {
    let ncols = table.align.len();
    // The body rows in the order shown (`tablesort.rs`), each with the slot
    // of its first cell: find's hits are numbered in the rows' own order.
    let order: Vec<usize> = match order {
        Some(o) if o.len() == table.rows.len() => o.to_vec(),
        _ => (0..table.rows.len()).collect(),
    };
    let first_slot = *slot;
    let header_slots = table.header.len().min(ncols);
    let mut row_slot = Vec::with_capacity(table.rows.len());
    let mut next = first_slot + header_slots;
    for row in &table.rows {
        row_slot.push(next);
        next += row.len().min(ncols);
    }
    *slot = next;

    // Precompute footnote occurrence offsets in deterministic shown order
    // (only when cells are drawn read-only and at least one cell holds an inline footnote).
    let (fn_occ_map, fn_occ_hash) = if cells.is_none() && table.has_inline_footnotes {
        let (map, hash) = compute_fn_occ_map(table, path, &order, fn_occ);
        (Some(Rc::new(map)), hash)
    } else {
        (None, 0)
    };

    let doc_ctx = RAW_DOC_CTX.with(|c| c.borrow().clone());
    let wrap = html::wrap_align();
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
        first_slot,
        row_slot,
        order,
        record,
        cells,
        cell_images: cell_images.cloned(),
        fn_occ_map,
        fn_occ_hash,
        doc_ctx,
        wrap,
        pins: table_pins.unwrap_or_default(),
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

/// A drawn table's geometry (window origin, width, cumulative row Y offsets,
/// header first) and column widths, as laid out in the last frame.
#[derive(Debug, Clone)]
pub struct TableBoxes {
    pub(crate) origin: Point<Pixels>,
    pub(crate) width: Pixels,
    /// Cumulative Y offsets relative to `origin.y`: length `row_count() + 1`.
    pub(crate) row_ys: Rc<Vec<Pixels>>,
    pub cols: Vec<Pixels>,
    /// The body rows in the order drawn (`order[i]`: the body row, 0 the
    /// first under the header, drawn `i`-th; `tablesort.rs`).
    pub order: Vec<usize>,
    /// The part shown, when the rows (drawn scrolled) run on past it.
    pub(crate) view: Option<Bounds<Pixels>>,
}

impl TableBoxes {
    pub fn new(
        origin: Point<Pixels>,
        width: Pixels,
        row_ys: Rc<Vec<Pixels>>,
        cols: Vec<Pixels>,
        order: Vec<usize>,
        view: Option<Bounds<Pixels>>,
    ) -> Self {
        Self { origin, width, row_ys, cols, order, view }
    }

    #[cfg(test)]
    pub(crate) fn from_rows(
        rows: Vec<Bounds<Pixels>>,
        cols: Vec<Pixels>,
        order: Vec<usize>,
        view: Option<Bounds<Pixels>>,
    ) -> Self {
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
    #[cfg(test)]
    last_drawn_count: usize,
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
    virtuals: Rc<RefCell<TableVirtuals>>,
}

impl TableHits {
    /// Called as the note is drawn again (with the painted text blocks).
    pub fn clear(&self) {
        self.boxes.borrow_mut().clear();
        let mut v = self.virtuals.borrow_mut();
        v.bands.clear();
        v.entities.clear();
    }

    pub(crate) fn clear_block(&self, block: usize) {
        self.boxes.borrow_mut().retain(|p, _| p.block != block);
        self.virtuals.borrow_mut().bands.retain(|p, _| p.block != block);
    }

    pub(crate) fn sync_after_scroll(
        &self,
        keep: Option<&std::collections::HashSet<usize>>,
        deltas: &HashMap<usize, Pixels>,
    ) {
        let mut tables = self.boxes.borrow_mut();
        if let Some(keep) = keep {
            tables.retain(|p, _| keep.contains(&p.block));
            self.virtuals.borrow_mut().bands.retain(|p, _| keep.contains(&p.block));
        }
        for (p, boxes) in tables.iter_mut() {
            if let Some(&dy) = deltas.get(&p.block) {
                boxes.shift_y(dy);
            }
        }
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
            let dy = item_dy(path.block).unwrap_or(px(0.0));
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

    /// Whether `pos` is on a part of cell `path` scrolled out of view.
    pub fn hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        if path.cell.is_none() { return false; }
        let table = TextPath { cell: None, ..path.clone() };
        self.boxes.borrow().get(&table).is_some_and(|b| !b.shows(pos))
    }

    /// The drawn tables in reading order.
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn tables(&self) -> Vec<(TextPath, TableBoxes)> {
        self.boxes.borrow().iter().map(|(p, b)| (p.clone(), b.clone())).collect()
    }

    #[cfg(test)]
    pub(crate) fn drawn_row_count(&self, table: &TextPath) -> Option<usize> {
        self.virtuals.borrow().bands.get(table).map(|b| b.last_drawn_count)
    }
}

/// The middle of cell `(row, col)`.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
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
                100,
                std::path::PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(size(px(width), px(height)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(mode, w, cx)));
        settle_frames(vcx);
        f(ed, vcx);
    }

    #[test]
    #[cfg(feature = "shot")]
    fn thousand_row_table_virtualizes_and_keeps_exact_height() {
        let table_md = big_table_markdown(1000);
        let md = format!("Before\n\n{table_md}\nAfter\n");
        let table = TextPath::top(1);
        with_table_window(md, 1000.0, 700.0, crate::modes::Mode::Edit, |ed, vcx| {
            let check_band = |vcx: &mut gpui::VisualTestContext, label: &str| {
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let drawn = e.table_hits.drawn_row_count(&table).expect("drawn count");
                    assert!(drawn > 0 && drawn < 150, "{label}: expected virtualized rows, got {drawn}");
                    let painted_cells = e.painted.keys().filter(|p| p.block == 1 && p.cell.is_some()).count();
                    assert!(painted_cells < 300, "{label}: too many painted cells: {painted_cells}");
                });
            };
            check_band(vcx, "frame 1");

            // Frame 2 after explicit notify/refresh stays virtualized and keeps the exact height.
            let initial_h = vcx.update(|w, cx| {
                let (style, formulas, cells, list_w, table_h, row_count, item_h) = {
                    let e = ed.read(cx);
                    let b = e.table_hits.tables().into_iter().find(|(p, _)| *p == table).expect("table boxes").1;
                    let (_, h) = e.list.item_span_snapped_untracked(1, 1.0).expect("item height");
                    (
                        e.style.clone(),
                        e.formulas.clone(),
                        e.cell_renderer(&ed, &table),
                        e.live_list_width(Some(w)),
                        *b.row_ys.last().unwrap() + px(2.0),
                        b.row_count(),
                        h,
                    )
                };
                assert_eq!(row_count, 1001);
                let view = cached_view(RawKind::Table, &table_md);
                let PreparedView::Table(prepared) = &*view else {
                    panic!("expected table");
                };
                let mut slot = 0usize;
                let mut fn_occ = HashMap::new();
                let full_h = render_table(
                    px(list_w),
                    prepared,
                    &table,
                    &style,
                    &formulas,
                    None,
                    None,
                    &mut slot,
                    &mut fn_occ,
                    None,
                    cells,
                    None,
                    None,
                    None,
                    w,
                )
                .layout_as_root(gpui::size(AvailableSpace::Definite(px(list_w)), AvailableSpace::MinContent), w, cx)
                .height;
                assert!(
                    (f32::from(full_h) - f32::from(table_h)).abs() <= 0.5,
                    "full_h={full_h:?} table_h={table_h:?}"
                );
                item_h
            });

            vcx.update(|w, cx| {
                ed.update(cx, |_, cx| cx.notify());
                w.refresh();
            });
            settle_frames(vcx);
            check_band(vcx, "frame 2");
            vcx.update(|_, cx| {
                let h = ed.read(cx).list.item_span_snapped_untracked(1, 1.0).expect("item height").1;
                assert_eq!(h, initial_h, "height jumped on frame 2");
            });

            for dy in [400.0, 400.0, 400.0, 12000.0, 18000.0] {
                vcx.update(|w, cx| {
                    let list = ed.read(cx).list.clone();
                    list.scroll_by_as_wheel(px(dy), ed.entity_id(), w, cx);
                });
                settle_frames(vcx);
                check_band(vcx, &format!("after dy={dy}"));
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let (_, h) = e.list.item_span_snapped_untracked(1, 1.0).expect("item height");
                    assert_eq!(h, initial_h, "height jumped after dy={dy}");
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
                    e.scroll_to_current_match(w);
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
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    w.focus(&e.focus, cx);
                    e.caret = marklore_core::edit::Caret {
                        path: TextPath { cell: Some((1, 0)), ..TextPath::top(0) },
                        at: 0,
                    };
                    cx.notify();
                });
            });
            settle_frames(vcx);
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
        let order: Vec<usize> = (0..prepared.rows.len()).collect();
        let mut tracker = HashMap::new();
        let (occ_map, _) = compute_fn_occ_map(prepared, &TextPath::top(0), &order, &mut tracker);
        let row900_path = TextPath { cell: Some((900, 1)), ..TextPath::top(0) };
        let (occ_path, offsets) = occ_map.get(&(900, 1)).expect("row 900 footnote offsets");
        assert_eq!(occ_path.as_ref(), Some(&row900_path));
        let a_occ = offsets.iter().find(|(s, _)| s == "^[fn-a]").map(|(_, o)| *o).expect("fn-a occ");
        let c_occ = offsets.iter().find(|(s, _)| s == "^[fn-c]").map(|(_, o)| *o).expect("fn-c occ");
        assert_eq!(c_occ, 0, "fn-c first appears in cell (900, 1)");
        assert_eq!(a_occ, 0, "fn-a first appears in cell (900, 1)");
        assert_eq!(fn_idx.number_for_raw(Some(&row900_path), "^[fn-c]", c_occ), Some(3));
        assert_eq!(fn_idx.number_for_raw(Some(&row900_path), "^[fn-a]", a_occ), Some(4));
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
                let (lb, lay) = e.painted.get(&last_cell).expect("last col cell painted");
                assert!(hscroll::reveal_table_match(
                    e.table_hits.scope_id(),
                    &last_cell,
                    lb,
                    &[HitSpan::Flat(0..1)],
                    lay,
                ));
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
}
