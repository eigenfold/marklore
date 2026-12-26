//! The fold guide lines: the thin line under a folder's or a section's
//! triangle that runs beside everything in it, lights up under the pointer
//! and folds on a press. What the lines of a note's text (`sectionfold.rs`)
//! and those of the pages of rows (the folder index and the start page) have
//! in common is here: the width that answers the pointer, the colours, which
//! line a point belongs to and the easing. `RowGuides` with its layer is what
//! the pages of rows add: their lines are drawn row by row, and lit as a
//! whole over the list.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Display;
use std::hash::Hash;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, CursorStyle, DispatchPhase, Hitbox,
    HitboxBehavior, Hsla, ListState, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    Pixels, Point, Render, SharedString, StyleRefinement, TransformationMatrix, Window, canvas,
    fill, point, px, radians, size,
};

use crate::icons::Icon;
use crate::indexrow::rail_axis_x_px;
use crate::motion::{self, CHEVRON, Tween};
use crate::shell_style::sidebar;
use crate::theme::Palette;

/// The hit box of a section's triangle and the hit width of a line
/// (`.fold`, `.section-rail`: 24 px).
pub(crate) const HIT: f32 = 24.0;
pub(crate) const HALF_HIT: f32 = HIT / 2.0;

pub(crate) fn guide_ink(p: &Palette, folded: bool, hot: bool) -> Hsla {
    if hot {
        p.accent.opacity(if folded { 0.75 } else { 0.55 })
    } else if folded {
        p.accent.opacity(0.45)
    } else {
        p.reading_ink.opacity(0.12)
    }
}

/// The area that belongs to a line with its middle at `x`.
pub(crate) fn lane(x: Pixels, top: Pixels, bottom: Pixels) -> Bounds<Pixels> {
    Bounds::from_corners(point(x - px(HALF_HIT), top), point(x + px(HALF_HIT), bottom))
}

/// The one of `lines` the pointer is on: where the areas of several hold it,
/// the last, which is the innermost. None while something covers the page.
pub(crate) fn pointed<T>(lines: &[T], view_unoccluded: bool, holds: impl Fn(&T) -> bool) -> Option<&T> {
    if !view_unoccluded {
        return None;
    }
    lines.iter().rev().find(|line| holds(line))
}

/// How far each line is lit, 0 to 1, for the lines that are not at rest.
pub(crate) struct GuideTweens<K>(RefCell<HashMap<K, Tween<f32>>>);

impl<K> Default for GuideTweens<K> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}

impl<K: Clone + Eq + Hash + Display> GuideTweens<K> {
    pub(crate) fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    /// Moves every line one frame on, `hot` towards lit and the others
    /// towards rest, and asks for the next frame while one is on the way.
    pub(crate) fn sample(&self, hot: Option<&K>, label: &str, window: &mut Window, cx: &mut App) -> HashMap<K, f32> {
        let target = |k: &K| if hot == Some(k) { 1.0 } else { 0.0 };
        let mut tweens = self.0.borrow_mut();
        let settled = hot.is_none_or(|k| tweens.contains_key(k))
            && tweens.iter().all(|(k, tween)| tween.settled(target(k)));
        if settled || !motion::enabled(cx) {
            return hot.map(|k| (k.clone(), 1.0)).into_iter().collect();
        }
        let tick = motion::frame_tick(window, cx);
        if let Some(k) = hot {
            tweens.entry(k.clone()).or_insert_with(|| Tween::new(0.0));
        }
        let mut any_running = false;
        let mut amounts = HashMap::new();
        tweens.retain(|k, tween| {
            let (amount, running) = tween.sample_immediate(
                target(k),
                tick,
                (CHEVRON, motion::EASE),
                motion::mix_number,
                || format!("{label}-{k}"),
            );
            any_running |= running;
            let keep = hot == Some(k) || running || amount > 0.0;
            if keep {
                amounts.insert(k.clone(), amount);
            }
            keep
        });
        if any_running {
            window.request_animation_frame();
        }
        amounts
    }
}

/// What the row in one slot of the list painted, and where.
#[derive(Default)]
struct SlotLines {
    /// The top of the slot at that time: the row has moved with it since.
    top: Pixels,
    /// The row's piece of the line of each folder it is in, outermost first.
    lines: Vec<(Rc<str>, Bounds<Pixels>)>,
    /// The triangle of the row's own folder.
    triangle: Option<(Rc<str>, Bounds<Pixels>, bool)>,
}

#[derive(Clone, PartialEq)]
struct Lit {
    key: Rc<str>,
    on_line: bool,
}

/// The guide lines of one page of rows. The rows note where they paint their
/// pieces, each slot writing over its own; `render_row_guides` lights them.
#[derive(Default)]
pub(crate) struct RowGuides {
    slots: RefCell<HashMap<usize, SlotLines>>,
    lit: RefCell<Option<Lit>>,
    tweens: GuideTweens<Rc<str>>,
    /// What the layer drew the last time it painted: the folder, where, and
    /// whether it was the folder's triangle.
    #[cfg(all(test, feature = "shot"))]
    drawn: RefCell<Vec<(Rc<str>, Bounds<Pixels>, bool)>>,
}

impl RowGuides {
    pub(crate) fn slot(self: &Rc<Self>, slot: usize) -> SlotGuide {
        SlotGuide { guides: self.clone(), slot }
    }

    /// The lines and triangles the layer drew: the folder, where, and whether
    /// it was the triangle.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn drawn(&self) -> Vec<(String, Bounds<Pixels>, bool)> {
        self.drawn.borrow().iter().map(|(key, bounds, triangle)| (key.to_string(), *bounds, *triangle)).collect()
    }

    /// The folder whose line and triangle the layer drew lit, if it drew any.
    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn drawn_key(&self) -> Option<String> {
        let drawn = self.drawn();
        let key = drawn.first()?.0.clone();
        assert!(drawn.iter().all(|(other, ..)| *other == key), "the layer drew more folders than {key}");
        Some(key)
    }

    /// The pieces and triangles of the rows laid out, where they are now.
    fn places(&self, list: &ListState, scale_factor: f32) -> Vec<Place> {
        let slots = self.slots.borrow();
        let mut places = Vec::new();
        for slot in list.laid_out_item_range() {
            let Some((row, (top, _))) = slots.get(&slot).zip(list.item_span_snapped(slot, scale_factor)) else {
                continue;
            };
            let moved = |b: Bounds<Pixels>| Bounds::new(point(b.left(), b.top() + (top - row.top)), b.size);
            for (key, line) in &row.lines {
                let line = moved(*line);
                places.push(Place {
                    key: key.clone(),
                    area: lane(line.center().x, line.top(), line.bottom()),
                    part: Part::Line(line),
                });
            }
            if let Some((key, triangle, closed)) = &row.triangle {
                places.push(Place {
                    key: key.clone(),
                    area: moved(*triangle),
                    part: Part::Triangle { closed: *closed },
                });
            }
        }
        places
    }
}

/// Where the row in one slot notes its lines. A row drawn in a moving fold
/// has none.
#[derive(Clone)]
pub(crate) struct SlotGuide {
    guides: Rc<RowGuides>,
    slot: usize,
}

impl SlotGuide {
    fn note(&self, write: impl FnOnce(&mut SlotLines, Bounds<Pixels>) + 'static) -> AnyElement {
        let SlotGuide { guides, slot } = self.clone();
        canvas(|_, _, _| (), move |bounds, _, _, _| {
            write(guides.slots.borrow_mut().entry(slot).or_default(), bounds);
        })
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// The first child of the whole slot, whatever it shows.
    pub(crate) fn begin(&self) -> AnyElement {
        self.note(|row, bounds| *row = SlotLines { top: bounds.top(), ..SlotLines::default() })
    }

    /// A child of the element `indexrow::render_ancestor_rails` draws in.
    pub(crate) fn lines(&self, ancestor_rails: &[(usize, String)]) -> AnyElement {
        let rails: Vec<(f32, Rc<str>)> = ancestor_rails
            .iter()
            .map(|(depth, key)| (rail_axis_x_px(*depth), Rc::from(key.as_str())))
            .collect();
        self.note(move |row, bounds| {
            row.lines = rails
                .into_iter()
                .map(|(x, key)| {
                    let origin = point(bounds.left() + px(x), bounds.top());
                    (key, Bounds::new(origin, size(px(sidebar::GUIDE), bounds.size.height)))
                })
                .collect();
        })
    }

    /// A child of the triangle's box.
    pub(crate) fn triangle(&self, key: &str, closed: bool) -> AnyElement {
        let key: Rc<str> = Rc::from(key);
        self.note(move |row, bounds| row.triangle = Some((key, bounds, closed)))
    }
}

/// What takes the pointer for the folder `key`.
struct Place {
    key: Rc<str>,
    area: Bounds<Pixels>,
    part: Part,
}

enum Part {
    Line(Bounds<Pixels>),
    /// It lights the folder's line and takes its own presses.
    Triangle { closed: bool },
}

struct LayerProps {
    guides: Rc<RowGuides>,
    list: ListState,
    moving: bool,
    toolbar_cover: Pixels,
    paper: Hsla,
    on_fold: Rc<dyn Fn(&str, &mut Window, &mut App)>,
}

/// The page renders when its rows, a fold's motion, the toolbar or the
/// colours change, and paints the rows it shows again: so is the layer, every
/// time. A hover or a scroll does not render the page.
impl PartialEq for LayerProps {
    fn eq(&self, _: &Self) -> bool {
        false
    }
}

/// The layer as last painted, for the pointer.
struct Painted {
    places: Vec<Place>,
    hitbox: Hitbox,
    viewport: Bounds<Pixels>,
    moving: bool,
    toolbar_cover: Pixels,
}

impl Painted {
    /// What takes the pointer at `pos`, for the light and for a press alike:
    /// nothing while a fold moves the rows or under the toolbar.
    fn at(&self, pos: Point<Pixels>, view_unoccluded: bool) -> Option<&Place> {
        if self.moving || motion::pointer_under_toolbar_cover(pos, self.viewport, self.toolbar_cover) {
            return None;
        }
        pointed(&self.places, view_unoccluded, |place| place.area.contains(&pos))
    }

    fn lit(&self, pos: Point<Pixels>, window: &Window) -> Option<Lit> {
        // Not `is_hovered`: a key press or the wheel would put the light out.
        self.at(pos, self.hitbox.should_handle_scroll(window))
            .map(|place| Lit { key: place.key.clone(), on_line: matches!(place.part, Part::Line(_)) })
    }
}

struct GuideLayer {
    props: Rc<RefCell<LayerProps>>,
}

impl Render for GuideLayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view_id = cx.entity_id();
        let props = self.props.clone();
        let list = props.borrow().list.clone();
        canvas(
            move |_, window, _| {
                // Reading the scroll offset repaints the layer when it changes.
                let _ = list.logical_scroll_top();
                let viewport = list.viewport_bounds();
                (viewport, window.insert_hitbox(viewport, HitboxBehavior::Normal))
            },
            move |_, (viewport, hitbox), window, cx| {
                let (guides, on_fold, paper, painted) = {
                    let props = props.borrow();
                    let painted = Rc::new(Painted {
                        // The rows of this frame are painted by now.
                        places: props.guides.places(&props.list, window.scale_factor()),
                        hitbox,
                        viewport,
                        moving: props.moving,
                        toolbar_cover: props.toolbar_cover,
                    });
                    (props.guides.clone(), props.on_fold.clone(), props.paper, painted)
                };
                // Makes the layer paint again when what covers the page goes away.
                let _ = painted.hitbox.is_hovered(window);
                let lit = painted.lit(window.mouse_position(), window);
                *guides.lit.borrow_mut() = lit.clone();
                if painted.moving {
                    guides.tweens.clear();
                }
                let amounts = guides.tweens.sample(lit.as_ref().map(|lit| &lit.key), "row-guide", window, cx);

                let p = crate::theme::palette();
                let clip = motion::uncovered_viewport(viewport, painted.toolbar_cover);
                #[cfg(all(test, feature = "shot"))]
                guides.drawn.borrow_mut().clear();
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    for place in &painted.places {
                        let Some(&amount) = amounts.get(&place.key) else { continue };
                        #[cfg(all(test, feature = "shot"))]
                        let drawn = |bounds: Bounds<Pixels>, triangle: bool| {
                            guides.drawn.borrow_mut().push((place.key.clone(), bounds, triangle));
                        };
                        match place.part {
                            Part::Line(line) => {
                                let ink = motion::mix_color(guide_ink(p, false, false), guide_ink(p, false, true), amount);
                                // Opaque: the row's own line lies under it.
                                window.paint_quad(fill(line, paper.blend(ink)));
                                #[cfg(all(test, feature = "shot"))]
                                drawn(line, false);
                            }
                            Part::Triangle { closed } => {
                                paint_triangle(place.area, closed, p.ink.opacity(amount), window, cx);
                                #[cfg(all(test, feature = "shot"))]
                                drawn(place.area, true);
                            }
                        }
                    }
                });
                if lit.is_some_and(|lit| lit.on_line) {
                    window.set_cursor_style(CursorStyle::PointingHand, &painted.hitbox);
                }

                let press = painted.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                        return;
                    }
                    if let Some(Place { key, part: Part::Line(_), .. }) =
                        press.at(ev.position, press.hitbox.is_hovered(window))
                    {
                        cx.stop_propagation();
                        on_fold(key, window, cx);
                    }
                });
                let moved = guides.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let lit = painted.lit(ev.position, window);
                    if *moved.lit.borrow() != lit {
                        *moved.lit.borrow_mut() = lit;
                        cx.notify(view_id);
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && guides.lit.take().is_some() {
                        cx.notify(view_id);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }
}

/// The chevron of `indexrow::render_twisty`, over the row's own.
fn paint_triangle(twisty: Bounds<Pixels>, closed: bool, ink: Hsla, window: &mut Window, cx: &App) {
    let left = twisty.left() + px(sidebar::ROW_LEFT);
    let right = twisty.right() - px(sidebar::ARROW_GAP);
    let center = point(left + (right - left) / 2.0, twisty.center().y);
    let turn = if closed { 0.0 } else { std::f32::consts::FRAC_PI_2 };
    let scale = window.scale_factor();
    let _ = window.paint_svg(
        Bounds::centered_at(center, size(px(sidebar::ARROW_SIZE), px(sidebar::ARROW_SIZE))),
        SharedString::from(format!("row-guide/{}", Icon::ChevronRight.name())),
        Some(Icon::ChevronRight.svg_bytes()),
        TransformationMatrix::unit()
            .translate(center.scale(scale))
            .rotate(radians(turn))
            .translate(center.scale(-scale)),
        ink,
        cx,
    );
}

#[derive(IntoElement)]
struct RowGuideElement {
    props: LayerProps,
}

impl RenderOnce for RowGuideElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = Rc::as_ptr(&self.props.guides) as usize;
        motion::keyed_view(("row-guides", key).into(), window, cx, |props| GuideLayer { props }, self.props)
            .cached(StyleRefinement::default().absolute().inset_0())
    }
}

/// Lights the guide lines of the rows in `list` and folds a folder by a press
/// on its line; laid over the list, and nothing of it while the rows are
/// `moving`. `paper` is what the page is drawn on.
pub(crate) fn render_row_guides(
    guides: Rc<RowGuides>,
    list: ListState,
    moving: bool,
    toolbar_cover: Pixels,
    paper: Hsla,
    on_fold: impl Fn(&str, &mut Window, &mut App) + 'static,
) -> AnyElement {
    RowGuideElement { props: LayerProps { guides, list, moving, toolbar_cover, paper, on_fold: Rc::new(on_fold) } }
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_between_two_lines_belongs_to_the_inner_one() {
        let at = |x: f32| lane(px(x), px(0.0), px(100.0));
        let lines = [("outer", at(20.0)), ("inner", at(33.0))];
        let on = |x: f32| pointed(&lines, true, |(_, area)| area.contains(&point(px(x), px(50.0)))).map(|(key, _)| *key);
        assert_eq!(on(20.0 - HALF_HIT - 1.0), None);
        assert_eq!(on(20.0 - HALF_HIT), Some("outer"));
        assert_eq!(on(20.0), Some("outer"));
        assert_eq!(on(33.0 - HALF_HIT), Some("inner"));
        assert_eq!(on(33.0), Some("inner"));
        assert_eq!(on(33.0 + HALF_HIT), None);
        assert!(pointed(&lines, false, |_| true).is_none(), "something covers the page");
    }
}
