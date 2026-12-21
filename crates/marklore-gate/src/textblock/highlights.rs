//! A highlight follows the marked byte range through shaping and wrapping.
//! Text and math share one background, without changing their glyph metrics.

use super::{BlockLayout, Draw, Flat, HtmlMark, TextStyle, line_vertical_extents};
use gpui::{Bounds, Hsla, Pixels, point, px, size};
use marklore_core::htmlmark::PaintKind;
use std::ops::Range;

pub(super) fn mark(marks: &[HtmlMark]) -> Option<&HtmlMark> {
    marks.iter().rev().find(|m| PaintKind::Highlight.matches(m))
}

impl BlockLayout {
    pub(super) fn layout_highlights(
        &mut self,
        flat: &Flat,
        style: &TextStyle,
        dark: bool,
        base_a: Pixels,
        base_d: Pixels,
    ) {
        let mut runs: Vec<(Range<usize>, &HtmlMark, Hsla)> = Vec::new();
        let mut end = 0;
        for (len, marks) in &flat.html_marks {
            let start = end;
            end += *len;
            let Some(tag) = mark(marks) else { continue };
            let Some(color) = crate::htmlstyle::resolve_html_marks(marks, style, dark).bg else { continue };
            // Other formatting (e.g. an underline) can split one mark.
            if let Some((last, prev, bg)) = runs.last_mut()
                && last.end == start && *prev == tag && *bg == color
            {
                last.end = end;
            } else {
                runs.push((start..end, tag, color));
            }
        }
        if runs.is_empty() {
            return;
        }
        for k in 0..self.lines.len() {
            let l = &self.lines[k];
            let (asc, desc) = line_vertical_extents(base_a, base_d, px(0.0),
                l.pieces.iter().map(|p| (p.ascent, p.descent, p.y_offset, true)));
            let top = (l.baseline - asc).max(l.top);
            let bottom = (l.baseline + desc).min(l.bottom);
            let mut bands = Vec::new();
            let first = runs.partition_point(|(r, _, _)| r.end <= l.range.start);
            for (r, _, color) in &runs[first..] {
                if r.start >= l.range.end {
                    break;
                }
                // Code pills, images and breaks keep their own backgrounds.
                for group in l.pieces.split(|p| match &p.draw {
                    Draw::Formula { .. } => false,
                    Draw::Text(_) => p.is_atom || p.pill.is_some(),
                    Draw::Image(_) | Draw::Break => true,
                }) {
                    let (Some(a), Some(b)) = (group.first(), group.last()) else { continue };
                    let from = r.start.max(a.range.start);
                    let to = r.end.min(b.range.end);
                    if from >= to {
                        continue;
                    }
                    let left = self.x_in_line(k, from);
                    let right = self.x_in_line(k, to);
                    if right > left {
                        bands.push((Bounds::new(point(left, top), size(right - left, bottom - top)), *color));
                    }
                }
            }
            self.lines[k].highlights = bands;
        }
    }
}

#[cfg(all(test, feature = "shot"))]
mod tests {
    use super::*;
    use marklore_core::Inline;

    #[test]
    fn text_and_math_share_a_band_only_within_one_mark_and_line() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, _| {
            let style = crate::initial_text_style(&crate::settings::Settings::default(), 1280.0);
            let formulas = super::super::Formulas::default();
            let text = |s: &str| Inline::Text { text: s.into(), marks: Default::default() };
            let highlighted = |hex: &str, children| Inline::Html {
                mark: PaintKind::Highlight.make_mark(hex), children,
            };
            let flat = Flat::from_inlines(&[
                highlighted("#f2d878", vec![text("before "), Inline::math("x"), text(" after")]),
                highlighted("#88ccff", vec![text("next")]),
            ]);
            let layout = |width, window: &mut gpui::Window| {
                super::super::layout(&flat, &style, width, &formulas, None, None, None, window)
            };
            let wide = layout(px(800.0), window);
            assert_eq!(wide.lines.len(), 1);
            let line = &wide.lines[0];
            assert!(line.pieces.iter().any(|p| matches!(p.draw, Draw::Formula { bg: None, .. })));
            let [(band, first), (next, second)] = line.highlights.as_slice() else { panic!("expected two marks") };
            assert_ne!(first, second);
            assert_eq!(band.left(), px(0.0));
            assert_eq!(band.right(), wide.x_in_line(0, flat.text.len() - "next".len()));
            assert_eq!(band.right(), next.left());
            assert_eq!(band.top(), next.top());
            assert_eq!(band.bottom(), next.bottom());
            let narrow = layout(band.size.width * 0.6, window);
            assert!(narrow.lines.len() > 1);
            for l in &narrow.lines {
                assert!(!l.highlights.is_empty());
                assert!(l.highlights.iter().all(|(b, _)| b.top() >= l.top && b.bottom() <= l.bottom));
            }
        });
    }
}
