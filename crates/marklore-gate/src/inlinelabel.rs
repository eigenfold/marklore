use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    LayoutId, Pixels, Style, TextAlign, Window, fill, point, px, relative, size,
};
use marklore_core::edit::Flat;

use crate::textblock::{
    BlockLayout, Formulas, TextStyle, layout, layout_unwrapped_with_footnotes_at,
};

/// Read-only inline content drawn as a label (backlink snippets, outline
/// rows, search hit lines): formatting, code and typeset formulas, `hits` on
/// a tinted box (`.backlink-hit`: 1 px padding each side, radius 3). Wrapped
/// at the available width, or one line (`wrap: false`) clipped by the parent;
/// drawn in the text colour it inherits, so a row's hover tint reaches it.
pub(crate) struct InlineLabel {
    pub flat: Flat,
    pub hits: Vec<Range<usize>>,
    pub hit_bg: Hsla,
    pub style: TextStyle,
    pub formulas: Formulas,
    pub wrap: bool,
}

pub(crate) fn ellipsis_cut_index(
    text: &str,
    max_width: f32,
    ellipsis_width: f32,
    measure_prefix: impl Fn(usize) -> f32,
) -> Option<usize> {
    if text.is_empty() || measure_prefix(text.len()) <= max_width {
        return None;
    }
    let budget = (max_width - ellipsis_width).max(0.0);
    let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let idx = bounds.partition_point(|&i| measure_prefix(i) <= budget);
    let cut = if idx == 0 { 0 } else { bounds[idx - 1] };
    Some(cut)
}

pub(crate) fn truncate_flat_with_ellipsis(flat: &Flat, cut: usize) -> Flat {
    let mut out = flat.clone();
    let mut end = cut.min(out.text.len());
    while end > 0 && !out.text.is_char_boundary(end) {
        end -= 1;
    }
    if end < out.text.len() {
        out.delete(end, out.text.len());
    }
    out.append(&Flat::text_piece(
        "…",
        marklore_core::Marks::default(),
        None,
        Vec::new(),
    ));
    out
}

impl InlineLabel {
    fn layout_at(&self, width: Pixels, window: &mut Window) -> BlockLayout {
        if self.wrap {
            layout(&self.flat, &self.style, width, &self.formulas, None, None, None, window)
        } else {
            let lay = layout_unwrapped_with_footnotes_at(
                &self.flat,
                &self.style,
                width,
                &self.formulas,
                None,
                None,
                None,
                None,
                &[],
                window,
            );
            if width <= px(0.0) || self.flat.text.is_empty() || lay.content_width() <= width {
                return lay;
            }
            let ellipsis_line = window.text_system().shape_line(
                "…".into(),
                self.style.size,
                &[gpui::TextRun {
                    len: "…".len(),
                    font: self.style.font.clone(),
                    color: self.style.color,
                    ..Default::default()
                }],
                None,
            );
            let Some(mut cut) = ellipsis_cut_index(
                &self.flat.text,
                f32::from(width),
                f32::from(ellipsis_line.width),
                |at| {
                    if at == self.flat.text.len() {
                        f32::from(lay.content_width())
                    } else {
                        f32::from(lay.caret_rect(at, false).origin.x)
                    }
                },
            ) else {
                return lay;
            };
            let mut trunc = truncate_flat_with_ellipsis(&self.flat, cut);
            let mut out = layout_unwrapped_with_footnotes_at(
                &trunc,
                &self.style,
                width,
                &self.formulas,
                None,
                None,
                None,
                None,
                &[],
                window,
            );
            while cut > 0 && out.content_width() > width {
                cut = self.flat.text[..cut]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(i, _)| i);
                trunc = truncate_flat_with_ellipsis(&self.flat, cut);
                out = layout_unwrapped_with_footnotes_at(
                    &trunc,
                    &self.style,
                    width,
                    &self.formulas,
                    None,
                    None,
                    None,
                    None,
                    &[],
                    window,
                );
            }
            out
        }
    }
}

impl Element for InlineLabel {
    type RequestLayoutState = ();
    type PrepaintState = Option<Rc<BlockLayout>>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut st = Style::default();
        st.size.width = relative(1.0).into();
        let label = InlineLabel {
            flat: self.flat.clone(),
            hits: Vec::new(),
            style: self.style.clone(),
            formulas: self.formulas.clone(),
            ..*self
        };
        let id = window.request_measured_layout(st, move |known, available, window, _| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(400.0),
            });
            size(width, label.layout_at(width, window).height)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        self.style.color = window.text_style().color;
        Some(Rc::new(self.layout_at(bounds.size.width, window)))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(lay) = state.clone() else {
            return;
        };
        for hit in &self.hits {
            for r in lay.rects(hit.clone()) {
                let b = Bounds {
                    origin: bounds.origin + r.origin - point(px(1.0), px(0.0)),
                    size: size(r.size.width + px(2.0), r.size.height),
                };
                window.paint_quad(fill(b, self.hit_bg).corner_radii(px(crate::shell_style::radius::SM)));
            }
        }
        lay.paint_backgrounds(bounds.origin, lay.width, TextAlign::Left, window, cx);
        lay.paint_foregrounds(bounds.origin, lay.width, TextAlign::Left, window, cx);
    }
}
