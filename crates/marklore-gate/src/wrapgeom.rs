//! Geometry of wrapped text lines: where each shown row starts, where a
//! place sits on it, and which place lies under a point. Used by the source
//! view, math box and template input, on lines as they were last painted.

use std::rc::Rc;

use gpui::{Bounds, Pixels, Point, WrappedLine, point, px};

use crate::sourcebuf::Buffer;

/// The rows of a laid-out line: byte offsets where each starts, then its length.
pub(crate) fn rows(w: &WrappedLine) -> Vec<usize> {
    let mut v = vec![0];
    for b in w.wrap_boundaries() {
        v.push(w.runs()[b.run_ix].glyphs[b.glyph_ix].index);
    }
    v.push(w.len());
    v
}

pub(crate) fn row_of(rows: &[usize], at: usize) -> usize {
    let n = rows.len() - 1;
    (0..n).rev().find(|&r| rows[r] <= at && (at < rows[r + 1] || r == n - 1)).unwrap_or(0)
}

pub(crate) fn x_in_row(w: &WrappedLine, rows: &[usize], row: usize, at: usize) -> Pixels {
    w.unwrapped_layout.x_for_index(at) - w.unwrapped_layout.x_for_index(rows[row])
}

/// The last place on a row: a wrapped row's end is the next row's
/// start, so it stops a character before.
pub(crate) fn row_end(w: &WrappedLine, rows: &[usize], row: usize) -> usize {
    let (rs, re) = (rows[row], rows[row + 1]);
    if row + 2 >= rows.len() {
        return re;
    }
    let mut k = re.saturating_sub(1).max(rs);
    while k > rs && !w.text.is_char_boundary(k) {
        k -= 1;
    }
    k
}

pub(crate) fn index_in_row(w: &WrappedLine, rows: &[usize], row: usize, x: Pixels) -> usize {
    let start = w.unwrapped_layout.x_for_index(rows[row]);
    let i = w.unwrapped_layout.closest_index_for_x(start + x.max(px(0.0)));
    i.clamp(rows[row], row_end(w, rows, row))
}

/// One text line as painted: its box and layout (`None`: not painted).
pub(crate) type PaintedLine = Option<(Bounds<Pixels>, Rc<WrappedLine>)>;

/// `painted` is `None` when the paint does not show the text any more.
fn painted_layout(painted: Option<&[PaintedLine]>, line: usize) -> Option<Rc<WrappedLine>> {
    painted?.get(line).cloned().flatten().map(|(_, w)| w)
}

/// The text offset under `pos`, from lines painted at the current revision.
pub(crate) fn painted_index_at(buf: &Buffer, line_h: Pixels, painted: &[PaintedLine], pos: Point<Pixels>) -> Option<usize> {
    let (ix, bounds, w) = painted
        .iter()
        .enumerate()
        .filter_map(|(ix, p)| p.as_ref().map(|(b, w)| (ix, *b, w.clone())))
        .min_by(|(_, a, _), (_, b, _)| {
            let d = |r: &Bounds<Pixels>| if pos.y < r.top() { r.top() - pos.y } else if pos.y > r.bottom() { pos.y - r.bottom() } else { px(0.0) };
            d(a).partial_cmp(&d(b)).unwrap_or(std::cmp::Ordering::Equal)
        })?;
    let local = point((pos.x - bounds.left()).max(px(0.0)), (pos.y - bounds.top()).clamp(px(0.0), (bounds.size.height - px(1.0)).max(px(0.0))));
    let rows = rows(&w);
    let row = ((local.y / line_h) as usize).min(rows.len() - 2);
    let i = index_in_row(&w, &rows, row, local.x);
    let start = *buf.starts.get(ix)?;
    Some(start + i.min(buf.line_range(ix).len()))
}

/// Up or Down a shown row from the caret: the offset there and the x kept
/// for the next step. `None` when the caret's line is not painted fresh.
pub(crate) fn vertical_target(buf: &Buffer, goal_x: Option<Pixels>, painted: Option<&[PaintedLine]>, down: bool) -> Option<(usize, Pixels)> {
    let line = buf.line_of(buf.head);
    let rel = buf.head - buf.starts[line];
    let w = painted_layout(painted, line)?;
    let rows = rows(&w);
    let row = row_of(&rows, rel);
    let x = goal_x.unwrap_or_else(|| x_in_row(&w, &rows, row, rel));
    let target = if down {
        if row + 2 < rows.len() {
            Some((line, row + 1))
        } else if line + 1 < buf.lines() {
            Some((line + 1, 0))
        } else {
            None
        }
    } else if row > 0 {
        Some((line, row - 1))
    } else if line > 0 {
        Some((line - 1, painted_layout(painted, line - 1).map(|w| self::rows(&w).len() - 2).unwrap_or(0)))
    } else {
        None
    };
    let at = match target {
        Some((l, r)) => {
            let s = buf.starts[l];
            match painted_layout(painted, l) {
                Some(w) => s + index_in_row(&w, &self::rows(&w), r, x),
                None => s,
            }
        }
        None if down => buf.text.len(),
        None => 0,
    };
    Some((at, x))
}

/// The start or end of the caret's shown row; its whole line when that line
/// is not painted fresh.
pub(crate) fn row_edge_offset(buf: &Buffer, painted: Option<&[PaintedLine]>, end: bool) -> usize {
    let line = buf.line_of(buf.head);
    let r = buf.line_range(line);
    let rel = buf.head - r.start;
    match painted_layout(painted, line) {
        Some(w) => {
            let rows = rows(&w);
            let row = row_of(&rows, rel);
            if end { r.start + row_end(&w, &rows, row) } else { r.start + rows[row] }
        }
        None if end => r.end,
        None => r.start,
    }
}

#[cfg(test)]
mod tests {
    use super::{PaintedLine, painted_index_at, row_edge_offset, vertical_target};
    use crate::editor::hitmap::HitMap;
    use crate::sourcebuf::Buffer;
    use gpui::{Bounds, WrappedLine, point, px, size};
    use std::rc::Rc;

    #[test]
    fn stale_painted_rows_after_shortening_do_not_panic() {
        let mut buf = Buffer::new("line0\nline1\nline2\nline3".into());
        let line_h = px(20.0);
        let rows = |n: usize| -> Vec<PaintedLine> {
            (0..n)
                .map(|i| {
                    Some((
                        Bounds::new(point(px(0.0), px(i as f32 * 20.0)), size(px(120.0), line_h)),
                        Rc::new(WrappedLine::default()),
                    ))
                })
                .collect()
        };
        let painted: HitMap<Vec<PaintedLine>> = HitMap::default();
        *painted.begin(0) = rows(4);
        let index_at = |buf: &Buffer, rev: u64, y: f32| {
            painted.get(rev).and_then(|p| painted_index_at(buf, line_h, &p, point(px(4.0), px(y))))
        };
        // Fresh paint hits row 3 ("line3" starts at byte 18).
        assert_eq!(index_at(&buf, 0, 70.0), Some(18));

        // Shorten buffer to 1 line and advance rev before next paint.
        buf = Buffer::new("short".into());
        buf.move_to(2, false);
        assert_eq!(index_at(&buf, 1, 70.0), None);
        assert_eq!(index_at(&buf, 1, 10.0), None);
        let stale = painted.get(1);
        assert!(stale.is_none());
        assert_eq!(vertical_target(&buf, None, stale.as_deref().map(|v| &v[..]), true), None);
        assert_eq!(row_edge_offset(&buf, stale.as_deref().map(|v| &v[..]), false), 0);
        assert_eq!(row_edge_offset(&buf, stale.as_deref().map(|v| &v[..]), true), 5);
        drop(stale);
        // Rows past the text's end find nothing even when stamped current.
        assert_eq!(painted_index_at(&buf, line_h, &rows(4), point(px(4.0), px(70.0))), None);

        // After repainting the 1-line buffer at rev 1, hit-testing succeeds.
        *painted.begin(1) = rows(1);
        assert_eq!(index_at(&buf, 1, 10.0), Some(0));
    }

    #[test]
    fn painted_index_at_adds_line_start_and_clamps_to_current_line_length() {
        use std::sync::Arc;

        let buf = Buffer::new("line0\nline1".into());
        // A longer layout exercises the final buffer clamp independently of row_end.
        let text = "a".repeat(99);
        let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(Arc::new(gpui::NoopTextSystem))));
        let run = gpui::TextRun { len: text.len(), ..Default::default() };
        let w = Rc::new(system.shape_text(text.into(), px(16.0), &[run], None, None).unwrap().remove(0));
        let line_h = px(20.0);
        let bounds = Bounds::new(point(px(0.0), line_h), w.size(line_h));
        let painted = [None, Some((bounds, w.clone()))];
        let hit = |i| painted_index_at(&buf, line_h, &painted, point(w.unwrapped_layout.x_for_index(i), line_h));
        assert_eq!(hit(3), Some(9));
        assert_eq!(hit(99), Some(11));
    }
}
