//! How the blocks of a note are drawn in every view: the editor, the link
//! preview, the tab preview, the review page and raw HTML. A view hands over
//! its texts and what a click does; the look and the motion are here.
//!
//! A `<details>` fold (`DESIGN.md` §15.5) is a borderless body block: a `12 px`
//! arrow in a `24×24` box at the text start, the summary and the open body
//! indented by `DETAILS_INSET`, and a faint guide line under the arrow.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Bounds, ElementId, EntityId, Hsla, MouseButton, Pixels, SharedString, Window, canvas, div, px, svg};
use marklore_core::Block;
use marklore_core::edit::{Step, TextPath};

use crate::motion::{FoldClip, FoldKey, fold_cancel, fold_record_open_height, fold_state};
use crate::textblock::TextStyle;

/// The least width of the content of a list item, a quote, a fold or a
/// footnote: nesting deeper runs out of the column instead of into nothing.
pub(crate) const NESTED_MIN_W: f32 = 40.0;

/// The width inside a block `outer` wide whose marker and padding take `taken`.
pub(crate) fn nested_width(outer: Pixels, taken: Pixels) -> Pixels {
    (outer - taken).max(px(NESTED_MIN_W))
}

const DETAILS_HIT: f32 = 24.0;
const DETAILS_HALF_HIT: f32 = DETAILS_HIT / 2.0;
/// Left indent of the summary and of the open body: the arrow's hit box.
pub(crate) const DETAILS_INSET: f32 = DETAILS_HIT;
/// Centre of the arrow and of the guide line, from the text start.
const DETAILS_AXIS: f32 = DETAILS_HALF_HIT;
const DETAILS_MARK: f32 = 12.0;
const DETAILS_GUIDE_GAP: f32 = 12.0;
const DETAILS_GUIDE_W: f32 = 1.0;
const DETAILS_TRI_RIGHT: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M4 2.5 10 6 4 9.5Z"/></svg>"#;

fn details_guide_ink(p: &crate::theme::Palette, active: bool) -> Hsla {
    p.reading_ink.opacity(if active { 0.28 } else { 0.12 })
}

/// Left and top of the guide line under an arrow on a line `line_px` high.
fn details_guide_rect(line_px: f32) -> (f32, f32) {
    (DETAILS_AXIS - DETAILS_GUIDE_W * 0.5, line_px * 0.5 + DETAILS_GUIDE_GAP)
}

/// The space above each block of an open body.
fn details_body_gap(n: f32) -> f32 {
    match crate::settings::current().reading_style {
        crate::settings::ReadingStyle::Compact => 0.95 * n,
        crate::settings::ReadingStyle::Relaxed => 1.15 * n,
        _ => n,
    }
}

/// The view whose folds move, and the revision of the note it shows: a height
/// measured in another one says nothing about this one.
#[derive(Clone, Copy)]
pub(crate) struct FoldOwner {
    pub(crate) owner: EntityId,
    pub(crate) doc_rev: u64,
}

pub(crate) type FoldToggle = Rc<dyn Fn(&mut Window, &mut App)>;
pub(crate) type FoldHits = Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>;

/// What a view says about a fold it draws.
pub(crate) struct DetailsFrame<'a> {
    /// Unlike that of every other fold in the same view.
    pub(crate) key: String,
    pub(crate) style: &'a TextStyle,
    pub(crate) folded: bool,
    /// The caret is in the fold: its guide line is stronger.
    pub(crate) active: bool,
    pub(crate) on_toggle: Option<FoldToggle>,
    /// Where the painted arrow is recorded, and under which path.
    pub(crate) marker_hits: Option<(FoldHits, TextPath)>,
    /// Under which key the body moves (`motion::fold_start`); `None` where a
    /// fold does not move: the body is there or not.
    pub(crate) motion: Option<(FoldOwner, TextPath)>,
    /// Told the boxes of the body's blocks whenever they are laid out at rest.
    pub(crate) on_rows: Option<Box<dyn Fn(&[Bounds<Pixels>])>>,
}

/// A fold: its arrow, the summary, the body and the guide line. `body` draws
/// the blocks of the body and is asked only when one can be seen; while the
/// fold moves it is given the height that is in view.
pub(crate) fn details_frame(
    frame: DetailsFrame<'_>,
    summary: Option<AnyElement>,
    body: impl FnOnce(Option<f32>) -> Vec<AnyElement>,
) -> AnyElement {
    let DetailsFrame { key, style, folded, active, on_toggle, marker_hits, motion, on_rows } = frame;
    let n = f32::from(style.size);
    let line = px(n * style.line_height);
    let palette = crate::theme::palette();
    let (muted, accent) = (style.muted, palette.accent);

    let marker_id: ElementId = SharedString::from(format!("{key}:btn")).into();
    let arrow_id: ElementId = SharedString::from(format!("{key}:arrow")).into();
    let group: SharedString = key.into();
    let group_hover = group.clone();
    let mut marker = div()
        .id(marker_id)
        .group(group)
        .absolute()
        .left(px(0.0))
        .top(px(f32::from(line) * 0.5 - DETAILS_HALF_HIT))
        .size(px(DETAILS_HIT))
        .child(
            div()
                .absolute()
                .left(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .top(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .size(px(DETAILS_MARK))
                .child(crate::motion::disclosure(arrow_id, !folded, move |_| {
                    svg()
                        .data(DETAILS_TRI_RIGHT)
                        .size(px(DETAILS_MARK))
                        .text_color(muted)
                        .group_hover(group_hover, move |s| s.text_color(accent))
                })),
        );
    if let Some(toggle) = on_toggle {
        marker = marker.cursor_pointer().on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            toggle(window, cx);
        });
    }
    if let Some((hits, path)) = marker_hits {
        marker = marker.child(
            canvas(|_, _, _| (), move |bounds, _, _, _| hits.borrow_mut().push((path, bounds)))
                .absolute()
                .inset_0(),
        );
    }

    let moving = motion.as_ref().and_then(|(owner, path)| {
        let fold = FoldKey::Details(path.clone());
        let step = fold_state(owner.owner, &fold)?;
        if step.target_expanded == folded {
            // Folded or unfolded since by something else than a click.
            fold_cancel(owner.owner, &fold);
            return None;
        }
        Some(step)
    });
    let in_view = moving.map_or(!folded, |step| step.cur_h > 0.5);
    let measured = moving.is_some_and(|step| step.need_measure);
    let room = moving
        .filter(|step| !step.need_measure)
        .map(|step| (step.cur_h + 48.0).min(step.viewport_h + 40.0));
    let blocks = if in_view || measured { body(room) } else { Vec::new() };

    let guide = (in_view && !blocks.is_empty()).then(|| {
        let (left, top) = details_guide_rect(f32::from(line));
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .bottom_0()
            .w(px(DETAILS_GUIDE_W))
            .bg(details_guide_ink(palette, active))
    });
    let gap = px(details_body_gap(n));
    let mut col = div()
        .w_full()
        .pl(px(DETAILS_INSET))
        .flex()
        .flex_col()
        .children(blocks.into_iter().map(|block| div().pt(gap).child(block)));
    if moving.is_none()
        && let Some(on_rows) = on_rows
    {
        col = col.on_children_prepainted(move |boxes, _, _| on_rows(&boxes));
    }
    let body = match (motion, moving) {
        (Some((owner, path)), Some(step)) => {
            Some(FoldClip::new(owner.owner, FoldKey::Details(path), step, col.into_any_element()).into_any_element())
        }
        (Some((owner, path)), None) if !folded => {
            let record = canvas(
                move |bounds, _, _| {
                    let height = f32::from(bounds.size.height);
                    fold_record_open_height(owner.owner, owner.doc_rev, FoldKey::Details(path), height);
                },
                |_, _, _, _| {},
            );
            Some(div().relative().w_full().child(col).child(record.absolute().inset_0()).into_any_element())
        }
        _ => (!folded).then(|| col.into_any_element()),
    };

    div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .relative()
                .w_full()
                .pl(px(DETAILS_INSET))
                .min_h(line)
                .children(summary)
                .child(marker),
        )
        .children(body)
        .children(guide)
        .into_any_element()
}

/// The blocks of the body of the fold at `path` (its children after the
/// summary), each drawn by `draw` with its index and its path: all of them, or
/// as many as are needed to fill `room`.
pub(crate) fn body_blocks(
    children: &[Block],
    path: &TextPath,
    style: &TextStyle,
    width: Pixels,
    room: Option<f32>,
    code_cap: &dyn Fn(&TextPath, &str) -> Option<f32>,
    mut draw: impl FnMut(usize, &Block, &TextPath) -> AnyElement,
) -> Vec<AnyElement> {
    let n = f32::from(style.size);
    let gap = details_body_gap(n);
    let mut out = Vec::new();
    let mut filled = 0.0f32;
    for (i, child) in children.iter().enumerate().skip(1) {
        if room.is_some_and(|room| !out.is_empty() && filled >= room) {
            break;
        }
        let mut child_path = path.clone();
        child_path.steps.push(Step::Details(i));
        out.push(draw(i, child, &child_path));
        if room.is_some() {
            filled += gap
                + crate::sections::block_height_hint_for(child, child_path, n, style.line_height, f32::from(width), code_cap);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Theme, palette_for};

    #[test]
    fn guide_ink_and_geometry_match_section_rails() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = palette_for(theme);
            let rest = details_guide_ink(&p, false);
            let active = details_guide_ink(&p, true);
            assert!((rest.a - 0.12).abs() < 0.001);
            assert!(active.a > rest.a);
        }
        assert_eq!(DETAILS_INSET, DETAILS_HIT);
        assert_eq!(DETAILS_AXIS, DETAILS_HALF_HIT);
        assert_eq!(details_guide_rect(27.2), (11.5, 25.6));
    }

    #[test]
    fn nested_content_keeps_its_least_width() {
        assert_eq!(nested_width(px(300.0), px(24.0)), px(276.0));
        assert_eq!(nested_width(px(50.0), px(24.0)), px(NESTED_MIN_W));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_moving_fold_draws_the_blocks_its_room_shows() {
        let doc = marklore_core::Document::open(
            "<details open>\n<summary>S</summary>\n\nOne.\n\nTwo.\n\nThree.\n\n</details>\n",
        );
        let Block::Details { children, .. } = &doc.blocks[0].block else { panic!("a fold") };
        let style = crate::editor::state_tests::test_style();
        let drawn = |room: Option<f32>| {
            let mut paths = Vec::new();
            let blocks = body_blocks(children, &TextPath::top(0), &style, px(400.0), room, &|_, _| None, |i, _, path| {
                assert_eq!(path.steps, vec![Step::Details(i)]);
                paths.push(i);
                div().into_any_element()
            });
            assert_eq!(blocks.len(), paths.len());
            paths
        };
        assert_eq!(drawn(None), vec![1, 2, 3], "at rest all of them");
        assert_eq!(drawn(Some(1.0)), vec![1], "the first fills what is in view");
        assert_eq!(drawn(Some(f32::MAX)), vec![1, 2, 3]);
    }
}
