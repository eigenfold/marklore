//! A drawn table's column widths, by Electron's rules (`src/table-layout.js`
//! `optimizeTable`, `src/tables.css`), measured with the window's own text
//! layout (`marklore_core::tablewidths` holds the arithmetic).
//!
//! Cells are padded `0.62em 1em` (`0.45em 0.8em` in the compact style:
//! `--pad-table-cell`); a header cell keeps room at its end for the sort
//! button (`#rich .table-scroll th`: `max(18px, 1.15em) + 8px`). A table
//! whose columns fit at their natural width takes the browser's own layout:
//! that width, or the whole column with "full width" (`table-width`). One
//! that does not fit gets Electron's reading widths when it lays the table
//! out itself (at most 12 columns, no images), else the browser's layout
//! between the columns' narrowest and natural widths.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, Pixels, Window, px};
use marklore_core::Inline;
use marklore_core::edit::{Flat, TextPath};
use marklore_core::tablesort::cell_text;
use marklore_core::tablewidths::{
    WidthOption, auto_layout, choose_column_widths, costs_by_width, readable_cell_min, reading_step,
    sample_rows, width_choices,
};

use crate::images::ImageContext;
use crate::rawdraw::FnOccMap;
use crate::textblock::{Formulas, TextStyle, TextWraps, layout_unwrapped_with_footnotes_at};

/// A table's cell padding and column widths, and what its rows measured on
/// the way to them (the header first).
pub(crate) struct Columns {
    pub pad_x: Pixels,
    pub pad_y: Pixels,
    /// A header cell's padding at its end (room for the sort button).
    pub pad_end: Pixels,
    pub boxes: Rc<Vec<Pixels>>,
    pub measures: Vec<RowMeasure>,
}

impl Columns {
    /// Whether a cell in column `col` has the same box in both.
    pub(crate) fn same_box(&self, other: &Columns, col: usize) -> bool {
        self.pad_x == other.pad_x
            && self.pad_y == other.pad_y
            && self.pad_end == other.pad_end
            && self.boxes[col] == other.boxes[col]
    }
}

/// `--pad-table-cell`: `(vertical, horizontal)` in ems.
fn cell_padding() -> (f32, f32) {
    match crate::settings::current().reading_style {
        crate::settings::ReadingStyle::Compact => (0.45, 0.8),
        _ => (0.62, 1.0),
    }
}

/// The room a header cell keeps at its end for the sort button
/// (`padding-inline-end: calc(max(18px, 1.15em) + 8px)`).
pub(crate) fn header_end_pad(style: &TextStyle) -> Pixels {
    px((1.15 * f32::from(style.size)).max(18.0 * style.page_scale) + 8.0 * style.page_scale)
}

/// What one cell measures: its natural width (no wrapping), its narrowest
/// (its longest unbreakable piece), its widest inline object, its text length,
/// and its lines at any width (`None` for a cell drawn as runs or empty).
struct Measure {
    natural: f32,
    narrowest: f32,
    atomic: f32,
    length: usize,
    wraps: Option<TextWraps>,
}

/// What the cells of one row measure. The next layout of the table takes it
/// over for a row that stayed as it was.
pub(crate) struct RowMeasure {
    cells: Rc<Vec<Measure>>,
    /// The heights asked for, by column and text width.
    heights: RefCell<HashMap<(usize, u32), f32>>,
}

/// A cell's place, for the numbers of the footnotes in it: its path, and how
/// many of each came before it under that path.
#[derive(Clone, Copy)]
struct CellAt<'a> {
    path: &'a TextPath,
    owner: Option<usize>,
    before: &'a [(String, usize)],
}

/// One cell's content, kept to measure it again at other widths.
enum Content {
    Runs(gpui::SharedString, Vec<gpui::TextRun>),
    Rich(Flat),
    Empty,
}

fn content(
    inlines: &[Inline],
    style: &TextStyle,
    caret_cells: bool,
    fn_place: Option<&marklore_core::footnotes::RefPlace>,
) -> Content {
    if inlines.is_empty() {
        Content::Empty
    } else if caret_cells || crate::rawdraw::needs_rich_layout(inlines) {
        Content::Rich(Flat::from_inlines(inlines))
    } else {
        let (text, runs) = crate::rawdraw::inlines_to_runs(inlines, style, fn_place);
        if text.is_empty() { Content::Empty } else { Content::Runs(text, runs) }
    }
}

#[allow(clippy::too_many_arguments)]
fn measure(
    inlines: &[Inline],
    content: &Content,
    at: CellAt,
    style: &TextStyle,
    image_room: Pixels,
    images: Option<(&ImageContext, &App)>,
    formulas: &Formulas,
    window: &mut Window,
) -> Measure {
    #[cfg(test)]
    crate::rawdraw::table_work::count(|w| {
        w.cells_measured += 1;
        w.cells_laid_out += 1;
    });
    let length = cell_text(inlines).encode_utf16().count();
    match content {
        Content::Empty => Measure { natural: 0.0, narrowest: 0.0, atomic: 0.0, length, wraps: None },
        Content::Runs(text, runs) => {
            let Ok(lines) = window.text_system().shape_text(text.clone(), style.size, runs, None, None) else {
                return Measure { natural: 0.0, narrowest: 0.0, atomic: 0.0, length, wraps: None };
            };
            let (mut natural, mut narrowest) = (0.0f32, 0.0f32);
            for line in &lines {
                natural = natural.max(f32::from(line.unwrapped_layout.width));
                // The pieces between line break opportunities (UAX #14, as
                // the window wraps), trailing spaces left out.
                thread_local! {
                    static LINE_SEGMENTER: icu_segmenter::LineSegmenterBorrowed<'static> =
                        icu_segmenter::LineSegmenter::new_for_non_complex_scripts(Default::default());
                }
                let s = line.text.as_ref();
                let mut from = 0;
                LINE_SEGMENTER.with(|seg| {
                    for to in seg.segment_str(s) {
                        if to <= from {
                            continue;
                        }
                        let end = from + s[from..to].trim_end_matches([' ', '\n']).len();
                        let w = line.unwrapped_layout.x_for_index(end) - line.unwrapped_layout.x_for_index(from);
                        narrowest = narrowest.max(f32::from(w));
                        from = to;
                    }
                });
            }
            Measure { natural, narrowest, atomic: 0.0, length, wraps: None }
        }
        Content::Rich(flat) => {
            let layout = crate::rawdraw::with_active_footnotes(|fns| {
                layout_unwrapped_with_footnotes_at(flat, style, image_room, formulas, images, fns, Some(at.path), at.owner, at.before, window)
            });
            let (natural, narrowest, atomic) = layout.intrinsic_widths(flat);
            Measure {
                natural: f32::from(natural),
                narrowest: f32::from(narrowest),
                atomic: f32::from(atomic),
                length,
                wraps: Some(layout.wraps(flat, style, window)),
            }
        }
    }
}

/// The lines a cell drawn as runs or empty has before any wrapping.
fn own_lines(content: &Content) -> usize {
    match content {
        Content::Runs(text, _) => 1 + text.matches('\n').count(),
        Content::Empty | Content::Rich(_) => 1,
    }
}

/// The height of a cell's runs laid out `width` wide.
fn runs_height(content: &Content, style: &TextStyle, width: f32, window: &mut Window) -> f32 {
    let line = f32::from(style.size) * style.line_height;
    let Content::Runs(text, runs) = content else { return line };
    #[cfg(test)]
    crate::rawdraw::table_work::count(|w| w.cells_laid_out += 1);
    let wrap = (width > 0.0).then(|| px(width.max(1.0)));
    match window.text_system().shape_text(text.clone(), style.size, runs, wrap, None) {
        Ok(lines) => lines.iter().map(|l| l.wrap_boundaries.len() + 1).sum::<usize>() as f32 * line,
        Err(_) => line,
    }
}

pub(crate) fn holds_image(inlines: &[Inline]) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Raw { source } => {
            let s = source.trim_start().to_ascii_lowercase();
            s.starts_with("![") || s.starts_with("<img")
        }
        Inline::Link { children, .. } | Inline::Html { children, .. } => holds_image(children),
        _ => false,
    })
}

/// The columns of the table at `path` with `header` and `rows` (each row's
/// cells, the header's count of columns `ncols`), drawn in a frame whose
/// columns may take `max_table_w` and whose box takes `outer` (borders
/// included, the width Electron's `available` is taken from). `kept` has what
/// each row that stayed as it was measured in the table's last layout (the
/// header first); only the others are measured. `fn_occ_map` has the inline
/// footnotes counted before a cell, for a table inside another block.
#[allow(clippy::too_many_arguments)]
pub(crate) fn columns(
    path: &TextPath,
    kept: &[Option<&RowMeasure>],
    header: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    ncols: usize,
    max_table_w: Pixels,
    outer: Pixels,
    full: bool,
    caret_cells: bool,
    has_images: bool,
    images: Option<(&ImageContext, &App)>,
    cell_style: &TextStyle,
    header_style: &TextStyle,
    formulas: &Formulas,
    fn_owner: Option<usize>,
    fn_occ_map: Option<&FnOccMap>,
    window: &mut Window,
) -> Columns {
    // Device-pixel rounding adapted from `gpui-kit` (`crates/base/src/text/node.rs:4284`, Apache-2.0).
    let scale = window.scale_factor();
    let device_ceil = |w: f32| (w * scale).ceil() / scale;
    let em = f32::from(cell_style.size);
    let (pad_y_em, pad_x_em) = cell_padding();
    let pad_x = device_ceil(em * pad_x_em);
    let pad_y = device_ceil(em * pad_y_em);
    let pad_end = device_ceil(f32::from(header_end_pad(cell_style)));
    let empty: Vec<Inline> = Vec::new();
    // Row 0 is the header.
    let cell = |r: usize, c: usize| -> &Vec<Inline> {
        if r == 0 { header.get(c).unwrap_or(&empty) } else { rows[r - 1].get(c).unwrap_or(&empty) }
    };
    let style_of = |r: usize| if r == 0 { header_style } else { cell_style };
    let grid = crate::settings::current().table_style == crate::settings::TableStyle::Grid;
    let pads = |r: usize, c: usize| {
        let border = if grid && c + 1 < ncols { 1.0 } else { 0.0 };
        let end = if r == 0 { pad_end } else { pad_x };
        pad_x + end + border
    };
    let nrows = rows.len() + 1;
    let cell_path = |r: usize, c: usize| TextPath { cell: Some((r, c)), ..path.clone() };
    let before = |r: usize, c: usize| -> &[(String, usize)] {
        fn_occ_map.and_then(|m| m.get(&(r, c))).map_or(&[][..], |(_, before)| before.as_slice())
    };
    let contents: Vec<OnceCell<Content>> = (0..nrows * ncols).map(|_| OnceCell::new()).collect();
    let content_of = |r: usize, c: usize| {
        contents[r * ncols + c].get_or_init(|| {
            let place = marklore_core::footnotes::RefPlace::at(fn_owner, cell_path(r, c));
            content(cell(r, c), style_of(r), caret_cells, Some(&place))
        })
    };
    let rows_measured: Vec<RowMeasure> = (0..nrows)
        .map(|r| {
            let cells = match kept[r] {
                Some(row) => Rc::clone(&row.cells),
                None => Rc::new(
                    (0..ncols)
                        .map(|c| {
                            let image_room = max_table_w - px(pads(r, c));
                            let at = CellAt { path: &cell_path(r, c), owner: fn_owner, before: before(r, c) };
                            measure(cell(r, c), content_of(r, c), at, style_of(r), image_room, images, formulas, window)
                        })
                        .collect(),
                ),
            };
            RowMeasure { cells, heights: RefCell::default() }
        })
        .collect();
    let measures: Vec<Rc<Vec<Measure>>> = rows_measured.iter().map(|row| Rc::clone(&row.cells)).collect();
    let line = |r: usize| f32::from(style_of(r).size) * style_of(r).line_height;
    // The height of a cell's text laid out `width` wide, as the last layout
    // of the row found it if it asked for the same width.
    let height_at = |r: usize, c: usize, width: f32, window: &mut Window| -> f32 {
        let key = (c, width.to_bits());
        let now = rows_measured[r].heights.borrow().get(&key).copied();
        let known = now.or_else(|| kept[r].and_then(|row| row.heights.borrow().get(&key).copied()));
        let h = known.unwrap_or_else(|| match &measures[r][c].wraps {
            Some(wraps) => {
                let width = if width > 0.0 { px(width) } else { Pixels::MAX };
                f32::from(wraps.height(width)).max(line(r))
            }
            None => runs_height(content_of(r, c), style_of(r), width, window),
        });
        rows_measured[r].heights.borrow_mut().insert(key, h);
        h
    };

    // Keep each column at least as wide as its longest unbreakable word/atom
    // (CSS min-content, floored at 2.5em) and give CJK text cells a readable
    // 4em floor (capped at natural width) so narrow panes scroll instead of
    // stacking ideographs one per line.
    let min_content = |r: usize, c: usize| -> f32 {
        let m = &measures[r][c];
        readable_cell_min(
            f64::from(m.narrowest),
            f64::from(m.atomic),
            f64::from(m.natural),
            f64::from(em),
        ) as f32
    };
    let min_box = 2.5 * em;
    let native_min: Vec<f32> = (0..ncols)
        .map(|c| {
            (0..nrows)
                .map(|r| device_ceil(min_content(r, c)) + pads(r, c))
                .fold(min_box, f32::max)
                + 1.0 / scale
        })
        .collect();
    let natural_box: Vec<f32> = (0..ncols)
        .map(|c| {
            (0..nrows)
                .map(|r| device_ceil(measures[r][c].natural) + pads(r, c))
                .fold(min_box, f32::max)
                + 1.0 / scale
        })
        .enumerate()
        .map(|(c, w)| w.max(native_min[c]))
        .collect();
    let width = f32::from(max_table_w);
    let to_f64 = |v: &[f32]| v.iter().map(|&x| f64::from(x)).collect::<Vec<f64>>();
    let native: Vec<f32> =
        auto_layout(&to_f64(&native_min), &to_f64(&natural_box), f64::from(width), full).into_iter().map(|w| w as f32).collect();
    // Electron's reading widths (`optimizeTable`).
    let reading = |window: &mut Window| -> Option<Vec<f32>> {
        // Reckoned in the pixels of an unscaled page, so that a scaled one gets the same columns.
        let k = cell_style.page_scale;
        let available = (f32::from(outer) / k - 4.0).floor() * k;
        if ncols == 0 || ncols > 12 || available < 100.0 * k || has_images {
            return None;
        }
        let samples: Vec<Vec<usize>> = (0..ncols)
            .map(|c| sample_rows(&(0..nrows).map(|r| measures[r][c].length).collect::<Vec<_>>()))
            .collect();
        if samples.iter().enumerate().map(|(c, rs)| rs.iter().map(|&r| measures[r][c].length).sum::<usize>()).sum::<usize>() > 50000 {
            return None;
        }
        let minimum: Vec<f64> = (0..ncols)
            .map(|c| {
                samples[c]
                    .iter()
                    .map(|&r| f64::from(min_content(r, c) + pads(r, c) + 2.0 * k))
                    .fold(f64::from(native_min[c]), f64::max)
            })
            .collect();
        let natural: Vec<f64> = (0..ncols)
            .map(|c| {
                samples[c]
                    .iter()
                    .map(|&r| f64::from(measures[r][c].natural + pads(r, c) + 2.0 * k))
                    .fold(0.0, f64::max)
                    .max(minimum[c])
            })
            .collect();
        let available = f64::from(available);
        if natural.iter().sum::<f64>() <= available {
            return None;
        }
        let fill = |widths: &[f64]| -> Vec<f32> {
            let sum: f64 = widths.iter().sum();
            widths.iter().map(|w| (w / sum * f64::from(width)) as f32).collect()
        };
        if minimum.iter().sum::<f64>() > available {
            // Electron gives the narrowest widths and lets the table scroll sideways.
            return Some(overflow_widths(&minimum, &native_min));
        }
        let step = reading_step(available / f64::from(k)) * f64::from(k);
        let choices = width_choices(&minimum, &natural, &to_f64(&native), available, step);
        let mut options: Vec<Vec<WidthOption>> = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let mut list: Vec<WidthOption> = choices[c].iter().map(|&width| WidthOption { width, cost: 0 }).collect();
            for &r in &samples[c] {
                let unwrapped = |w: f64| w as f32 - pads(r, c) > measures[r][c].natural + k;
                if choices[c].iter().all(|&w| unwrapped(w)) {
                    continue;
                }
                let base = height_at(r, c, 0.0, window);
                let own_lines = measures[r][c].wraps.as_ref().map_or_else(|| own_lines(content_of(r, c)), TextWraps::own_lines);
                let tall = base > own_lines as f32 * line(r) + k;
                let cost = |w: f64| {
                    if unwrapped(w) {
                        return 0;
                    }
                    let h = height_at(r, c, w as f32 - pads(r, c), window);
                    ((h - base) / line(r)).round().max(0.0) as u32
                };
                // Two tall formulas can share a line in a narrow cell and stand on
                // one each in a wider one: such a cell can grow with its width.
                let costs: Vec<u32> = if tall { choices[c].iter().copied().map(cost).collect() } else { costs_by_width(&choices[c], cost) };
                for (option, cost) in list.iter_mut().zip(costs) {
                    option.cost += cost;
                }
            }
            options.push(list);
        }
        let reading = fill(&choose_column_widths(&options, available, step)?);
        // Not a taller table than the browser's own layout for fewer breaks.
        let table_height = |boxes: &[f32], window: &mut Window| -> f32 {
            (0..nrows)
                .map(|r| (0..ncols).map(|c| height_at(r, c, boxes[c] - pads(r, c), window)).fold(0.0, f32::max))
                .sum()
        };
        (table_height(&reading, window) <= table_height(&native, window) + 2.0 * k).then_some(reading)
    };
    let boxes = reading(window).unwrap_or(native);
    Columns {
        pad_x: px(pad_x),
        pad_y: px(pad_y),
        pad_end: px(pad_end),
        boxes: Rc::new(boxes.into_iter().map(px).collect()),
        measures: rows_measured,
    }
}

fn overflow_widths(minimum: &[f64], native_min: &[f32]) -> Vec<f32> {
    minimum
        .iter()
        .zip(native_min)
        .map(|(&w, &lo)| (w as f32).max(lo))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::overflow_widths;
    use marklore_core::tablewidths::auto_layout;

    #[test]
    fn overflowing_table_keeps_readable_minimum_widths() {
        let got = overflow_widths(&[90.0, 45.0, 120.0], &[60.0, 55.0, 100.0]);
        assert_eq!(got, vec![90.0, 55.0, 120.0]);
        assert!(got.iter().sum::<f32>() > 200.0);
    }

    #[test]
    fn auto_layout_never_goes_below_min_content_and_overflows() {
        let mins = [110.0, 140.0, 160.0, 120.0, 180.0];
        let naturals = [110.0, 140.0, 180.0, 130.0, 260.0];
        let got = auto_layout(&mins, &naturals, 576.0, false);
        assert_eq!(got, mins);
        assert!(got.iter().sum::<f64>() > 576.0);
    }

    #[test]
    fn line_segmenter_breaks_cjk_per_character_but_keeps_ascii_words_whole() {
        let seg = icu_segmenter::LineSegmenter::new_for_non_complex_scripts(Default::default());
        let en: Vec<&str> = {
            let s = "Rectangular Window";
            let cuts: Vec<usize> = seg.segment_str(s).collect();
            cuts.windows(2).map(|w| &s[w[0]..w[1]]).collect()
        };
        assert_eq!(en, vec!["Rectangular ", "Window"]);

        let zh: Vec<&str> = {
            let s = "窗函数对比";
            let cuts: Vec<usize> = seg.segment_str(s).collect();
            cuts.windows(2).map(|w| &s[w[0]..w[1]]).collect()
        };
        assert_eq!(zh, vec!["窗", "函", "数", "对", "比"]);
    }
}
