//! Where the texts of a raw block were drawn, those included that no
//! selection takes: what brings a text into view asks here
//! (`Editor::drawn_text`), what takes a caret or a selection asks `painted`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{Bounds, Pixels, TextAlign};
use marklore_core::edit::TextPath;

use crate::find::HitSpan;
use crate::textblock::BlockLayout;

/// A text as last painted.
#[derive(Clone)]
pub(crate) struct DrawnText {
    /// In the window.
    pub(crate) bounds: Bounds<Pixels>,
    form: Form,
}

#[derive(Clone)]
enum Form {
    Laid(Rc<BlockLayout>, TextAlign),
    /// Parts of the text in boxes of their own, measured from the origin of the bounds.
    Pieces(Rc<[(Range<usize>, Bounds<Pixels>)]>),
}

impl DrawnText {
    pub(crate) fn laid(bounds: Bounds<Pixels>, lay: Rc<BlockLayout>, align: TextAlign) -> Self {
        Self { bounds, form: Form::Laid(lay, align) }
    }

    /// A text whose parts are painted in the boxes `pieces`; `None` without one.
    pub(super) fn pieces(pieces: impl Iterator<Item = (Range<usize>, Bounds<Pixels>)>) -> Option<Self> {
        let mut pieces: Vec<_> = pieces.collect();
        let bounds = pieces.iter().map(|(_, at)| *at).reduce(|all, at| all.union(&at))?;
        for (_, at) in &mut pieces {
            at.origin = at.origin - bounds.origin;
        }
        Some(Self { bounds, form: Form::Pieces(pieces.into()) })
    }

    /// Where `span` of the text shows, in the window.
    pub(crate) fn rects(&self, span: &HitSpan) -> Vec<Bounds<Pixels>> {
        let mut rects = match &self.form {
            Form::Laid(lay, align) => lay.span_rects_aligned(span, self.bounds.size.width, *align),
            Form::Pieces(pieces) => pieces.iter().filter(|(part, _)| holds(part, span)).map(|(_, at)| *at).collect(),
        };
        for at in &mut rects {
            at.origin = at.origin + self.bounds.origin;
        }
        rects
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn layout(&self) -> Option<&BlockLayout> {
        match &self.form {
            Form::Laid(lay, _) => Some(lay),
            Form::Pieces(_) => None,
        }
    }
}

fn holds(part: &Range<usize>, span: &HitSpan) -> bool {
    match span {
        HitSpan::Flat(range) => range.start < part.end && part.start < range.end,
        HitSpan::Atom { flat_at, .. } => part.contains(flat_at),
    }
}

/// The texts painted in the last frame, by their path.
pub(crate) type DrawnTexts = Rc<RefCell<BTreeMap<TextPath, DrawnText>>>;

/// The text at `path`, which says where it is drawn.
#[derive(Clone)]
pub(super) struct DrawnAt {
    pub(super) texts: DrawnTexts,
    pub(super) path: TextPath,
}

impl DrawnAt {
    pub(super) fn record(&self, text: DrawnText) {
        self.texts.borrow_mut().insert(self.path.clone(), text);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::*;

    #[test]
    fn a_text_in_boxes_of_its_own_finds_the_box_a_hit_is_in() {
        let at = |x: f32, y: f32| Bounds::new(point(px(x), px(y)), size(px(10.0), px(8.0)));
        let text = DrawnText::pieces([(0..4, at(20.0, 30.0)), (4..7, at(5.0, 50.0))].into_iter()).expect("pieces");
        assert_eq!(text.bounds, at(20.0, 30.0).union(&at(5.0, 50.0)));
        assert_eq!(text.rects(&HitSpan::Flat(1..3)), [at(20.0, 30.0)]);
        assert_eq!(text.rects(&HitSpan::Flat(2..5)), [at(20.0, 30.0), at(5.0, 50.0)]);
        assert_eq!(text.rects(&HitSpan::Atom { flat_at: 4, sub: 0..1 }), [at(5.0, 50.0)]);
        assert!(DrawnText::pieces(std::iter::empty()).is_none());
    }
}
