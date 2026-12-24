//! A table's column widths, by Electron's rules (`src/table-layout.js`,
//! `src/table-widths.js`), as numbers: what is measured comes from the
//! window that draws the table.
//!
//! A table whose columns fit at their natural width (each cell's text on as
//! few lines as it has) keeps the browser's own table layout (`auto_layout`).
//! One that does not, and that Electron lays out itself (at most 12 columns,
//! no images or code blocks in it), gets "reading widths": from widths
//! between each column's narrowest (its longest word) and natural width
//! (`width_choices`), the ones that wrap the fewest lines in all
//! (`choose_column_widths`), unless that makes the table taller than the
//! browser's own layout would.

use std::collections::HashMap;

/// Minimum readable content width of a table cell in ems: CJK text breaks
/// between any two ideographs, so its raw `min-content` is one character;
/// flooring a cell's minimum at `min(natural, READABLE_CELL_EM * em)` keeps
/// text columns at least four CJK characters wide (without bloating shorter
/// cells) when a wide table shrinks or overflows into horizontal scroll.
pub const READABLE_CELL_EM: f64 = 4.0;

/// Readable minimum content width for one cell: never narrower than its
/// longest unbreakable piece or inline atom, and at least
/// `READABLE_CELL_EM * em` capped at the cell's own natural width.
pub fn readable_cell_min(narrowest: f64, atomic: f64, natural: f64, em: f64) -> f64 {
    narrowest.max(atomic).max(natural.min(READABLE_CELL_EM * em))
}

/// A width a column may take and the lines its measured cells would wrap
/// onto beyond their own at that width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WidthOption {
    pub width: f64,
    pub cost: u32,
}

/// The widths, one from each column's options, that wrap the fewest lines in
/// all within `available` (wider ones among equals), in steps of `step`
/// (`chooseColumnWidths`, a multiple-choice knapsack). `None` when no choice
/// fits.
pub fn choose_column_widths(columns: &[Vec<WidthOption>], available: f64, step: f64) -> Option<Vec<f64>> {
    let capacity = (available / step).floor() as i64;
    // The states in the order they were first reached, as a JavaScript `Map`
    // keeps them: ties go to the earlier one.
    let mut states: Vec<(i64, u32, Vec<f64>)> = vec![(0, 0, Vec::new())];
    for options in columns {
        let mut next: Vec<(i64, u32, Vec<f64>)> = Vec::new();
        let mut at: HashMap<i64, usize> = HashMap::new();
        for (used, cost, widths) in &states {
            for option in options {
                let width = (option.width / step).ceil() as i64;
                let total = used + width;
                if total > capacity {
                    continue;
                }
                let cost = cost + option.cost;
                let mut chosen = widths.clone();
                chosen.push(width as f64 * step);
                match at.get(&total) {
                    None => {
                        at.insert(total, next.len());
                        next.push((total, cost, chosen));
                    }
                    Some(&i) if cost < next[i].1 => next[i] = (total, cost, chosen),
                    Some(_) => {}
                }
            }
        }
        states = next;
    }
    let mut best: Option<&(i64, u32, Vec<f64>)> = None;
    for state in &states {
        if best.is_none_or(|b| state.1 < b.1 || (state.1 == b.1 && state.0 > b.0)) {
            best = Some(state);
        }
    }
    best.map(|b| b.2.clone())
}

/// The step widths are chosen in for `available` (`Math.max(4, ⌈available / 128⌉)`).
pub fn reading_step(available: f64) -> f64 {
    (available / 128.0).ceil().max(4.0)
}

/// The widths each column is tried at: its narrowest, its widest that leaves
/// the others their narrowest (at most its natural width), its width in the
/// browser's own layout (`native`), and 15 evenly between, each rounded up
/// to `step`, none below its narrowest or past `available`.
pub fn width_choices(minimum: &[f64], natural: &[f64], native: &[f64], available: f64, step: f64) -> Vec<Vec<f64>> {
    let min_sum: f64 = minimum.iter().sum();
    minimum
        .iter()
        .enumerate()
        .map(|(c, &min)| {
            let max = natural[c].min(available - min_sum + min);
            let mut list: Vec<f64> = Vec::new();
            let tried = [min, max, native.get(c).copied().unwrap_or(min)]
                .into_iter()
                .chain((0..15).map(|i| min + ((max - min) * i as f64) / 14.0));
            for v in tried {
                let v = (v / step).ceil() * step;
                if v >= min && v <= available && !list.contains(&v) {
                    list.push(v);
                }
            }
            list.sort_by(f64::total_cmp);
            list
        })
        .collect()
}

/// The lines one cell wraps onto beyond its own (`cost`) at each of `widths`
/// (ascending). A wider cell never takes more lines, so widths between two
/// that cost the same are not laid out. Not for a cell with lines of different
/// heights, whose cost can go up with its width.
pub fn costs_by_width(widths: &[f64], mut cost: impl FnMut(f64) -> u32) -> Vec<u32> {
    let mut costs = vec![0; widths.len()];
    let Some(last) = widths.len().checked_sub(1) else { return costs };
    costs[last] = cost(widths[last]);
    if last > 0 {
        costs[0] = cost(widths[0]);
    }
    let mut spans = vec![(0, last)];
    while let Some((lo, hi)) = spans.pop() {
        if hi - lo < 2 {
            continue;
        }
        if costs[lo] == costs[hi] {
            let same = costs[lo];
            costs[lo + 1..hi].fill(same);
            continue;
        }
        let mid = lo + (hi - lo) / 2;
        costs[mid] = cost(widths[mid]);
        spans.push((lo, mid));
        spans.push((mid, hi));
    }
    costs
}

/// The rows measured in a column of `lengths.len()` cells (`lengths`: each
/// cell's text length): all of 16 or fewer, else the first, the 7 longest
/// and 8 evenly spaced.
pub fn sample_rows(lengths: &[usize]) -> Vec<usize> {
    let n = lengths.len();
    if n <= 16 {
        return (0..n).collect();
    }
    let mut longest: Vec<usize> = (0..n).collect();
    longest.sort_by(|&a, &b| lengths[b].cmp(&lengths[a]));
    let mut out = vec![0];
    for r in longest.into_iter().take(7).chain((0..8).map(|i| ((i * (n - 1)) as f64 / 7.0).round() as usize)) {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

/// Column widths in the browser's own table layout (`table-layout: auto`)
/// in a table `width` wide: each column's natural width (`max`) when they
/// fit, spread over the whole width when it is to be filled; else from
/// their narrowest (`min`) towards their natural width in proportion to the
/// difference, the narrowest when even those do not fit.
pub fn auto_layout(min: &[f64], max: &[f64], width: f64, fill: bool) -> Vec<f64> {
    let (min_sum, max_sum): (f64, f64) = (min.iter().sum(), max.iter().sum());
    if max_sum <= width {
        if fill && max_sum > 0.0 {
            return max.iter().map(|w| w * width / max_sum).collect();
        }
        return max.to_vec();
    }
    if min_sum >= width || max_sum <= min_sum {
        return min.to_vec();
    }
    let ratio = (width - min_sum) / (max_sum - min_sum);
    min.iter().zip(max).map(|(lo, hi)| lo + (hi - lo).max(0.0) * ratio).collect()
}

/// Computed column widths for a wide exported HTML/PDF table.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportTableLayout {
    /// Relative percentage share for each column (`<col style="width:…%">`), summing to 100.
    pub pcts: Vec<f64>,
    /// Minimum table width in `em` (`--table-min-width:…em`), preserving horizontal scroll on screen.
    pub min_width_em: f64,
    /// Print font scale factor (`0.68..=1.0`, `--table-print-scale:…`) so wide tables stay readable on A4.
    pub print_scale: f64,
}

fn is_wide_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}

fn char_width_em(ch: char, in_code: bool) -> f64 {
    if is_wide_char(ch) {
        1.0
    } else if ch.is_ascii_whitespace() {
        0.30
    } else if in_code {
        0.62
    } else if matches!(ch, 'i' | 'l' | 'I' | 't' | 'f' | 'r' | 'j' | '1' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' | '(' | ')' | '[' | ']' | '/' | '-') {
        0.38
    } else if matches!(ch, 'M' | 'W' | 'm' | 'w' | '@' | '%' | '&') {
        0.78
    } else {
        0.56
    }
}

fn parse_svg_width_em(tag: &str) -> Option<f64> {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while let Some(pos) = tag[i..].find("width=") {
        let start = i + pos;
        let prev_ok = start == 0 || bytes[start - 1].is_ascii_whitespace();
        let rest = &tag[start + 6..];
        if prev_ok && let Some(q) = rest.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
            let after_q = &rest[1..];
            if let Some(end) = after_q.find(q as char) {
                let raw = after_q[..end].trim();
                if let Some(em) = raw.strip_suffix("em").and_then(|v| v.parse::<f64>().ok()) {
                    return Some(em.max(0.0));
                }
                if let Some(px) = raw.strip_suffix("px").and_then(|v| v.parse::<f64>().ok()) {
                    return Some((px / 16.0).max(0.0));
                }
            }
        }
        i = start + 6;
    }
    None
}

/// Estimates `(natural_em, narrowest_em, atomic_em, char_len)` for one rendered HTML cell.
fn measure_html_cell(html: &str) -> (f64, f64, f64, usize) {
    let mut natural = 0.0f64;
    let mut line_w = 0.0f64;
    let mut narrowest = 0.0f64;
    let mut atomic = 0.0f64;
    let mut run_w = 0.0f64;
    let mut char_len = 0usize;
    let mut in_code = 0usize;
    let mut in_svg = 0usize;
    let mut rest = html;

    while !rest.is_empty() {
        if rest.starts_with('<') {
            let Some(end) = rest.find('>') else { break };
            let tag = &rest[1..end];
            rest = &rest[end + 1..];
            let trimmed = tag.trim();
            let closing = trimmed.starts_with('/');
            let self_closing = trimmed.ends_with('/');
            let name_src = trimmed.strip_prefix('/').unwrap_or(trimmed).trim_start();
            let name_end = name_src
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(name_src.len());
            let name = &name_src[..name_end];
            if name.eq_ignore_ascii_case("svg") {
                if closing {
                    in_svg = in_svg.saturating_sub(1);
                } else {
                    if let Some(w) = parse_svg_width_em(trimmed) {
                        let capped = w.min(24.0);
                        line_w += w;
                        atomic = atomic.max(capped);
                        narrowest = narrowest.max(capped);
                        run_w = 0.0;
                    }
                    if !self_closing {
                        in_svg += 1;
                    }
                }
            } else if in_svg == 0 {
                if name.eq_ignore_ascii_case("code") {
                    if closing {
                        in_code = in_code.saturating_sub(1);
                    } else if !self_closing {
                        in_code += 1;
                        line_w += 0.5;
                        run_w += 0.5;
                    }
                } else if name.eq_ignore_ascii_case("br") {
                    natural = natural.max(line_w);
                    line_w = 0.0;
                    run_w = 0.0;
                }
            }
            continue;
        }
        let next_tag = rest.find('<').unwrap_or(rest.len());
        let chunk = &rest[..next_tag];
        rest = &rest[next_tag..];
        if in_svg > 0 {
            continue;
        }
        let decoded = crate::rawview::decode_entities(chunk);
        for ch in decoded.chars() {
            char_len += 1;
            let w = char_width_em(ch, in_code > 0);
            line_w += w;
            if ch.is_ascii_whitespace() {
                run_w = 0.0;
            } else if is_wide_char(ch) {
                run_w = 0.0;
                narrowest = narrowest.max(1.0);
            } else {
                run_w += w;
                narrowest = narrowest.max(run_w.min(14.0));
            }
        }
    }
    natural = natural.max(line_w);
    (natural, narrowest, atomic, char_len)
}

/// Computes readable column widths for an exported HTML/PDF table using the
/// reading view's heuristics (`readable_cell_min`, `choose_column_widths`,
/// `auto_layout`). Returns `None` when the table fits naturally in the reading
/// column or contains images / nested tables.
pub fn export_table_layout(rows: &[Vec<String>], compact: bool) -> Option<ExportTableLayout> {
    const SCREEN_COL_EM: f64 = 42.5; // 680px content column / 16px body
    const PRINT_COL_EM: f64 = 45.5; // A4 178mm printable width / 11pt body
    const MIN_BOX_EM: f64 = 2.5;

    let ncols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if ncols == 0 {
        return None;
    }
    for row in rows {
        for cell in row {
            let lower = cell.to_ascii_lowercase();
            if lower.contains("<img") || lower.contains("<table") {
                return None;
            }
        }
    }

    let pad_x_em = if compact { 1.6 } else { 2.0 } + 0.3;
    let nrows = rows.len();
    let empty = String::new();
    let measures: Vec<Vec<(f64, f64, f64, usize)>> = (0..nrows)
        .map(|r| {
            (0..ncols)
                .map(|c| measure_html_cell(rows[r].get(c).unwrap_or(&empty)))
                .collect()
        })
        .collect();

    let mut col_min_content = vec![0.0f64; ncols];
    let mut col_nat_content = vec![0.0f64; ncols];
    for c in 0..ncols {
        for row_m in &measures {
            let (nat, nar, atm, _) = row_m[c];
            col_min_content[c] = col_min_content[c].max(readable_cell_min(nar, atm, nat, 1.0));
            col_nat_content[c] = col_nat_content[c].max(nat);
        }
    }

    let min_box: Vec<f64> = col_min_content
        .iter()
        .map(|&w| (w + pad_x_em).max(MIN_BOX_EM))
        .collect();
    let nat_box: Vec<f64> = col_nat_content
        .iter()
        .enumerate()
        .map(|(c, &w)| (w + pad_x_em).max(min_box[c]))
        .collect();

    if nat_box.iter().sum::<f64>() <= SCREEN_COL_EM {
        return None;
    }

    let min_sum: f64 = min_box.iter().sum();
    let (widths, print_scale) = if min_sum <= SCREEN_COL_EM {
        let native = auto_layout(&min_box, &nat_box, SCREEN_COL_EM, true);
        let chosen = if ncols <= 12 {
            let samples: Vec<Vec<usize>> = (0..ncols)
                .map(|c| sample_rows(&(0..nrows).map(|r| measures[r][c].3).collect::<Vec<_>>()))
                .collect();
            let step = (reading_step(SCREEN_COL_EM * 16.0) / 16.0).max(0.25);
            let choices = width_choices(&min_box, &nat_box, &native, SCREEN_COL_EM, step);
            let options: Vec<Vec<WidthOption>> = (0..ncols)
                .map(|c| {
                    choices[c]
                        .iter()
                        .map(|&w| {
                            let avail = (w - pad_x_em).max(1.0);
                            let cost: u32 = samples[c]
                                .iter()
                                .map(|&r| ((measures[r][c].0 / avail).ceil() - 1.0).max(0.0) as u32)
                                .sum();
                            WidthOption { width: w, cost }
                        })
                        .collect()
                })
                .collect();
            choose_column_widths(&options, SCREEN_COL_EM, step).unwrap_or(native)
        } else {
            native
        };
        let sum: f64 = chosen.iter().sum();
        let scaled: Vec<f64> = if sum > 0.0 {
            chosen.iter().map(|&w| w * SCREEN_COL_EM / sum).collect()
        } else {
            chosen
        };
        (scaled, 1.0)
    } else {
        // Table genuinely overflows the 680px column: keep readable minimums and
        // give long prose columns a comfortable share instead of 4-char strips.
        let mut widths = Vec::with_capacity(ncols);
        let mut print_needs = Vec::with_capacity(ncols);
        for c in 0..ncols {
            let prose_floor = (col_nat_content[c] / 2.5)
                .clamp(READABLE_CELL_EM, 12.0)
                .min(col_nat_content[c]);
            let content_w = col_min_content[c].max(prose_floor);
            widths.push((content_w + pad_x_em).max(min_box[c]));
            print_needs.push((content_w + 1.2).max(MIN_BOX_EM));
        }
        let sum_w: f64 = widths.iter().sum::<f64>().max(1.0);
        let scale = widths
            .iter()
            .zip(&print_needs)
            .map(|(&w, &need)| (w / sum_w) * PRINT_COL_EM / need)
            .fold(1.0f64, f64::min)
            .clamp(0.68, 1.0);
        (widths, scale)
    };

    let min_width_em: f64 = widths.iter().sum();
    if min_width_em <= 0.0 {
        return None;
    }
    let pcts = widths.iter().map(|&w| w / min_width_em * 100.0).collect();
    Some(ExportTableLayout { pcts, min_width_em, print_scale })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_the_first_longest_and_spread_rows() {
        assert_eq!(sample_rows(&[1, 2, 3]), vec![0, 1, 2]);
        let lengths: Vec<usize> = (0..40).map(|i| if i % 10 == 3 { 100 + i } else { i % 4 }).collect();
        let rows = sample_rows(&lengths);
        assert_eq!(&rows[..5], &[0, 33, 23, 13, 3]);
        assert!(rows.contains(&39) && rows.len() <= 16);
    }

    #[test]
    fn choices_stay_between_the_narrowest_and_natural_width() {
        let c = width_choices(&[40.0, 60.0], &[200.0, 80.0], &[120.0, 70.0], 200.0, 4.0);
        assert_eq!(c[0].first(), Some(&40.0));
        assert_eq!(c[0].last(), Some(&140.0));
        assert!(c[0].contains(&120.0));
        assert_eq!(c[1], vec![60.0, 64.0, 68.0, 72.0, 76.0, 80.0]);
        assert_eq!(reading_step(600.0), 5.0);
        assert_eq!(reading_step(100.0), 4.0);
    }

    #[test]
    fn widths_between_two_of_the_same_cost_are_not_laid_out() {
        // Words filled into lines greedily, as text wraps.
        let lines = |words: &[f64], width: f64| -> u32 {
            let (mut lines, mut x) = (1, 0.0);
            for &w in words {
                if x > 0.0 && x + 1.0 + w > width {
                    (lines, x) = (lines + 1, w);
                } else {
                    x += w + if x > 0.0 { 1.0 } else { 0.0 };
                }
            }
            lines
        };
        let widths: Vec<f64> = (0..18).map(|i| 10.0 + 4.0 * f64::from(i)).collect();
        let cells: [&[f64]; 5] =
            [&[], &[7.0], &[5.0, 9.0, 3.0], &[8.0, 2.0, 6.0, 10.0, 4.0, 7.0, 3.0, 9.0], &[10.0; 30]];
        let mut laid_out = 0;
        for words in cells {
            let direct: Vec<u32> = widths.iter().map(|&w| lines(words, w)).collect();
            let costs = costs_by_width(&widths, |w| {
                laid_out += 1;
                lines(words, w)
            });
            assert_eq!(costs, direct, "{words:?}");
        }
        assert!(laid_out < 50, "{laid_out} of 90 layouts");
        assert_eq!(costs_by_width(&[], |_| 1), Vec::<u32>::new());
        assert_eq!(costs_by_width(&[4.0], |_| 3), vec![3]);
        assert_eq!(costs_by_width(&[4.0, 8.0], |w| if w > 4.0 { 1 } else { 2 }), vec![2, 1]);
    }

    #[test]
    fn auto_layout_grows_from_the_narrowest() {
        assert_eq!(auto_layout(&[10.0, 10.0], &[30.0, 50.0], 100.0, false), vec![30.0, 50.0]);
        assert_eq!(auto_layout(&[10.0, 10.0], &[30.0, 50.0], 160.0, true), vec![60.0, 100.0]);
        assert_eq!(auto_layout(&[10.0, 10.0], &[30.0, 50.0], 50.0, false), vec![20.0, 30.0]);
        assert_eq!(auto_layout(&[10.0, 10.0], &[30.0, 50.0], 15.0, false), vec![10.0, 10.0]);
    }

    #[test]
    fn readable_cell_min_lifts_cjk_without_bloating_short_or_atomic_cells() {
        let em = 18.0;
        // CJK column: narrowest is 1 ideograph (18 px), natural is 108 px -> 4 em (72 px).
        assert_eq!(readable_cell_min(18.0, 0.0, 108.0, em), 72.0);
        // Short 2-char CJK column stays at its own natural width (36 px), not bloated to 72 px.
        assert_eq!(readable_cell_min(18.0, 0.0, 36.0, em), 36.0);
        // ASCII word wider than 4 em keeps its unbreakable width (115 px).
        assert_eq!(readable_cell_min(115.0, 0.0, 190.1, em), 115.0);
        // Math formula atom keeps its exact atom width (185.2 px).
        assert_eq!(readable_cell_min(185.2, 185.2, 185.2, em), 185.2);
    }

    #[test]
    fn showcase_readlist_nine_columns_stay_readable_and_scroll() {
        let em = 18.0;
        let pad_hdr = 18.0 + 28.9;
        let pad_body = 18.0 + 18.0;
        // (hdr_nar, hdr_nat, body_nar, body_atm, body_nat) from `阅读清单与导出.md` at 18 px.
        let cols = [
            (18.0, 36.0, 10.0, 0.0, 10.0),     // c0 序号
            (18.0, 36.0, 18.0, 0.0, 108.0),    // c1 主题
            (18.0, 72.0, 18.0, 0.0, 90.0),     // c2 推荐章节
            (18.0, 72.0, 185.2, 185.2, 185.2), // c3 核心方程
            (28.9, 98.0, 18.0, 0.0, 152.4),    // c4 采样/窗要点
            (18.0, 36.0, 18.0, 0.0, 36.0),     // c5 难度
            (18.0, 72.0, 32.7, 0.0, 56.0),     // c6 预计用时
            (18.0, 36.0, 18.0, 0.0, 54.0),     // c7 状态
            (18.0, 36.0, 18.0, 0.0, 162.0),    // c8 备注
        ];
        let mins: Vec<f64> = cols
            .iter()
            .map(|&(hn, hnat, bn, ba, bnat)| {
                let h = readable_cell_min(hn, 0.0, hnat, em) + pad_hdr;
                let b = readable_cell_min(bn, ba, bnat, em) + pad_body;
                h.max(b)
            })
            .collect();
        let nats: Vec<f64> = cols
            .iter()
            .map(|&(_, hnat, _, _, bnat)| (hnat + pad_hdr).max(bnat + pad_body))
            .collect();
        let got = auto_layout(&mins, &nats, 678.0, false);
        assert_eq!(got, mins);
        // Short columns stay compact while CJK text columns get >= 108 px (4 chars/line) and math stays exact.
        assert!((got[0] - 82.9).abs() < 1e-6);
        assert!((got[5] - 82.9).abs() < 1e-6);
        assert!(got[1] >= 108.0 && got[2] >= 118.9 && got[4] >= 118.9 && got[8] >= 108.0);
        assert!((got[3] - 221.2).abs() < 1e-6);
        assert!(got.iter().sum::<f64>() > 1000.0);
    }

    #[test]
    fn showcase_fourier_five_columns_keep_headers_readable() {
        let em = 18.0;
        let pad_hdr = 18.0 + 28.9;
        let pad_body = 18.0 + 18.0;
        // (hdr_nar, hdr_nat, body_nar, body_atm, body_nat) from `傅里叶分析.md` at 18 px.
        let cols = [
            (18.0, 54.0, 115.0, 0.0, 190.1),   // c0 窗函数
            (18.0, 36.0, 72.0, 72.0, 72.0),    // c1 形状
            (18.0, 72.0, 57.0, 57.0, 57.0),    // c2 主瓣宽度
            (38.3, 115.7, 30.0, 0.0, 30.0),    // c3 旁瓣衰减 (dB)
            (18.0, 72.0, 130.2, 130.2, 130.2), // c4 能量范数
        ];
        let mins: Vec<f64> = cols
            .iter()
            .map(|&(hn, hnat, bn, ba, bnat)| {
                let h = readable_cell_min(hn, 0.0, hnat, em) + pad_hdr;
                let b = readable_cell_min(bn, ba, bnat, em) + pad_body;
                h.max(b)
            })
            .collect();
        let nats: Vec<f64> = cols
            .iter()
            .map(|&(_, hnat, _, _, bnat)| (hnat + pad_hdr).max(bnat + pad_body))
            .collect();
        // At 678 px (single sidebar / fixed column): fits without overflow, c2/c3 headers stay readable, c4 unclipped.
        let fit = auto_layout(&mins, &nats, 678.0, false);
        assert!((fit.iter().sum::<f64>() - 678.0).abs() < 1e-6);
        assert!((fit[2] - 118.9).abs() < 1e-6);
        assert!(fit[3] >= 120.0);
        assert!((fit[4] - 166.2).abs() < 1e-6);
        // At 590 px (both sidebars open): overflows cleanly into hscroll instead of stacking c2/c3 per character.
        let narrow = auto_layout(&mins, &nats, 590.0, false);
        assert_eq!(narrow, mins);
        assert!((narrow[2] - 118.9).abs() < 1e-6 && (narrow[3] - 118.9).abs() < 1e-6);
        assert!(narrow.iter().sum::<f64>() > 590.0);
    }

    #[test]
    fn export_table_layout_keeps_narrow_tables_native_and_sizes_wide_cjk_tables() {
        // Small table fits naturally: returns None.
        let small = vec![
            vec!["编号".into(), "名称".into()],
            vec!["1".into(), "甲".into()],
        ];
        assert_eq!(export_table_layout(&small, false), None);

        // Table containing an image stays on native layout.
        let with_img = vec![
            vec!["甲".into(), "乙".into(), "丙".into(), "丁".into(), "戊".into(), "己".into()],
            vec![
                "<img src=\"a.png\">".into(),
                "很长的一段中文说明内容用于触发宽度".into(),
                "很长的一段中文说明内容用于触发宽度".into(),
                "很长的一段中文说明内容用于触发宽度".into(),
                "很长的一段中文说明内容用于触发宽度".into(),
                "很长的一段中文说明内容用于触发宽度".into(),
            ],
        ];
        assert_eq!(export_table_layout(&with_img, false), None);

        // 7-column wide CJK + code table (fixture shape): overflows with readable widths and print scale.
        let wide = vec![
            vec![
                "编号".into(), "模块名称".into(), "负责人".into(), "所属子系统".into(),
                "关键配置项".into(), "导出状态说明".into(), "备注信息".into(),
            ],
            vec![
                "T01".into(), "独立 HTML 导出".into(), "核心组".into(), "<code>marklore-core</code>".into(),
                "<code>export_toc</code>".into(), "单文件内联 CSS 与字体子集，无脚本 CSP".into(), "96 MB 上限".into(),
            ],
            vec![
                "T04".into(), "表格列宽优化".into(), "排版组".into(), "<code>tablewidths</code>".into(),
                "<code>table_width</code>".into(), "阅读视图按中文 4em 下限计算可读列宽并横向滚动".into(), "导出缺失".into(),
            ],
        ];
        let layout = export_table_layout(&wide, false).expect("wide table gets reading columns");
        assert_eq!(layout.pcts.len(), 7);
        let pct_sum: f64 = layout.pcts.iter().sum();
        assert!((pct_sum - 100.0).abs() < 1e-6);
        assert!(layout.min_width_em > 42.5, "should exceed column and hscroll: {}", layout.min_width_em);
        assert!(layout.print_scale < 1.0 && layout.print_scale >= 0.68, "print scale: {}", layout.print_scale);
        // Short ID column stays narrower than code identifier and description columns.
        assert!(layout.pcts[0] < layout.pcts[3]);
        assert!(layout.pcts[0] < layout.pcts[5]);
        // Each column keeps enough ems to avoid 1-2 char crushing.
        let col_ems: Vec<f64> = layout.pcts.iter().map(|p| p / 100.0 * layout.min_width_em).collect();
        assert!(col_ems[0] >= 4.0 && col_ems[2] >= 5.0 && col_ems[3] >= 9.0 && col_ems[5] >= 10.0, "{col_ems:?}");
    }
}
