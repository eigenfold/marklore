//! One placement rule for anchored popups (`DESIGN.md` §7 "Placement"): the
//! selection bubble, link box, color picker, formula box and image bar.
//!
//! 1. Measure, do not estimate: the first frame draws the popup invisibly,
//!    its painted size places it, then it fades in.
//! 2. Candidates in order: the preferred side of the anchor, the opposite
//!    side, then just inside the anchor's top edge; always `POPUP_GAP` away.
//! 3. A candidate is out when it leaves the viewport inset or meets an avoided
//!    surface (each grown by `AVOID_PAD`).
//! 4. Avoided: the edit toolbar band, the find bar, the selection bubble and
//!    an open image bar.
//! 5. One transient popup per selection: the bubble hides while a popup it
//!    opened is up (see `bubble.rs`).
//! 6. Once placed, a popup keeps its side until its anchor or the viewport
//!    moves; it grows away from the anchor.
//!
//! `AnchoredOverlay` is the one host for these popups: placement, surface
//! (depth, z-order, pointer capture), measurement, fade and mounting. Each
//! owner keeps its body, focus and keys.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Anchor, AnchoredPositionMode, AnyElement, App, Bounds, CursorStyle, ElementId, MouseButton, Pixels, Point,
    ScrollHandle, Size, anchored, canvas, deferred, div, point, px,
};

use crate::shell_style::elevation::{self, Elevation, z};
use crate::shell_style::{layout, motion, space};

/// Grows every avoided surface before testing a candidate against it.
pub(crate) const AVOID_PAD: f32 = space::S1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Below,
    Above,
    /// Inside the anchor, `POPUP_GAP` below its (visible) top edge.
    Inside,
}

impl Side {
    fn opposite(self) -> Side {
        match self {
            Side::Below => Side::Above,
            Side::Above => Side::Below,
            Side::Inside => Side::Inside,
        }
    }
}

/// The anchored popups, so each can leave itself out of what it avoids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Popup {
    Bubble,
    LinkBox,
    ColorPicker,
    MathPop,
    ImageBar,
}

/// How a popup sits over the page (`DESIGN.md` §7 table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Surface {
    pub depth: Elevation,
    pub z: usize,
}

impl Popup {
    pub(crate) fn surface(self) -> Surface {
        let (depth, z) = match self {
            Popup::Bubble | Popup::LinkBox => (Elevation::L1, z::FLOAT_MENU),
            Popup::ColorPicker => (Elevation::L2, z::FLOAT_CARD),
            Popup::MathPop => (Elevation::L1, z::FLOAT_CARD),
            Popup::ImageBar => (Elevation::L1, z::FLOAT_COMPACT),
        };
        Surface { depth, z }
    }

    /// Names the popup's fade-in (motion traces in the shot build).
    fn reveal_id(self) -> &'static str {
        match self {
            Popup::Bubble => "rich-selection-bubble-in",
            Popup::LinkBox => "rich-link-box-in",
            Popup::ColorPicker => "text-color-picker-in",
            Popup::MathPop => "math-pop-in",
            Popup::ImageBar => "image-layout-bar-in",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    /// Left edges line up (menus, pickers, bars).
    Start,
    /// Centered on the anchor (display formulas).
    Center,
    /// Right edges line up (topbar right-toolbar popups, review menus).
    End,
}

/// What `place_floating` needs, all in window coordinates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatSpec<'a> {
    pub anchor: Bounds<Pixels>,
    pub size: Size<Pixels>,
    pub viewport: Bounds<Pixels>,
    /// Distance kept from the viewport's edges.
    pub inset: f32,
    pub gap: f32,
    pub min_width: f32,
    pub prefer: Side,
    pub align: Align,
    pub clamp_x: (bool, bool),
    pub inside: bool,
    pub flip_on_overflow: bool,
    /// The side chosen when the popup opened (rule 6).
    pub keep: Option<Side>,
    pub avoid: &'a [Bounds<Pixels>],
}

impl<'a> FloatSpec<'a> {
    pub(crate) fn new(anchor: Bounds<Pixels>, size: Size<Pixels>, viewport: Bounds<Pixels>, prefer: Side) -> Self {
        Self {
            anchor,
            size,
            viewport,
            inset: layout::POPUP_CLAMP_MARGIN,
            gap: layout::POPUP_GAP,
            min_width: 0.0,
            prefer,
            align: Align::Start,
            clamp_x: (true, true),
            inside: true,
            flip_on_overflow: false,
            keep: None,
            avoid: &[],
        }
    }

    pub(crate) fn in_window(anchor: Bounds<Pixels>, size: Size<Pixels>, viewport: Size<Pixels>, prefer: Side) -> Self {
        Self::new(anchor, size, Bounds::new(Point::default(), viewport), prefer)
    }

    pub(crate) fn width(&self) -> Pixels {
        self.size.width.max(px(self.min_width))
    }

    pub(crate) fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub(crate) fn avoid(mut self, avoid: &'a [Bounds<Pixels>]) -> Self {
        self.avoid = avoid;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    pub origin: Point<Pixels>,
    pub side: Side,
}

fn grown(b: Bounds<Pixels>, by: f32) -> (f32, f32, f32, f32) {
    (
        f32::from(b.left()) - by,
        f32::from(b.top()) - by,
        f32::from(b.right()) + by,
        f32::from(b.bottom()) + by,
    )
}

fn overlaps(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

/// Places a popup of `spec.size` next to `spec.anchor` by the rules above.
pub(crate) fn place_floating(spec: FloatSpec<'_>) -> Placement {
    let gap = spec.gap;
    let (w, h) = (f32::from(spec.width()), f32::from(spec.size.height));
    let (vl, vt, vr, vb) = grown(spec.viewport, -spec.inset);
    let (al, at, ar, ab) = grown(spec.anchor, 0.0);

    let mut x = match spec.align {
        Align::Start => al,
        Align::Center => (al + ar - w) * 0.5,
        Align::End => ar - w,
    };
    if spec.clamp_x.1 { x = x.min(vr - w); }
    if spec.clamp_x.0 { x = x.max(vl); }

    // A surface the anchor itself sits on (a toolbar button) cannot be avoided.
    let (cx_, cy_) = ((al + ar) * 0.5, (at + ab) * 0.5);
    let avoid: Vec<(f32, f32, f32, f32)> = spec
        .avoid
        .iter()
        .map(|b| grown(*b, AVOID_PAD))
        .filter(|g| !(cx_ >= g.0 && cx_ <= g.2 && cy_ >= g.1 && cy_ <= g.3))
        .collect();
    let rect = |y: f32| (x, y, x + w, y + h);
    let hits = |y: f32| avoid.iter().any(|a| overlaps(*a, rect(y)));
    let fits = |y: f32| y >= vt - 0.01 && y + h <= vb + 0.01;
    let inside_y = || {
        let mut y = at.max(vt) + gap;
        // Step below any avoided surface the inside spot lands on.
        for _ in 0..avoid.len() {
            match avoid.iter().filter(|a| overlaps(**a, rect(y))).map(|a| a.3).reduce(f32::max) {
                Some(bottom) => y = bottom,
                None => break,
            }
        }
        y
    };
    let y_for = |side: Side| match side {
        Side::Below => ab + gap,
        Side::Above => at - gap - h,
        Side::Inside => inside_y(),
    };
    let at_side = |side: Side, y: f32| Placement { origin: point(px(x), px(y)), side };

    if let Some(side) = spec.keep {
        // Keep the side; only pull it back inside the viewport's top edge.
        return at_side(side, y_for(side).max(vt));
    }
    let all = [spec.prefer, spec.prefer.opposite(), Side::Inside];
    let order = if spec.inside { &all[..] } else { &all[..2] };
    if let Some(&side) = order
        .iter()
        .find(|&&s| fits(y_for(s)) && !hits(y_for(s)))
        .or_else(|| order.iter().find(|&&s| fits(y_for(s))))
    {
        return at_side(side, y_for(side));
    }
    if !spec.inside {
        let side = if spec.flip_on_overflow && y_for(Side::Below) + h > vb + 0.01 { Side::Above } else { spec.prefer };
        return at_side(side, y_for(side));
    }
    at_side(Side::Inside, y_for(Side::Inside).clamp(vt, (vb - h).max(vt)))
}

/// A popup's measured size and chosen side, kept while it is open.
#[derive(Clone, Default)]
pub(crate) struct FloatSlot {
    size: Rc<Cell<Option<Size<Pixels>>>>,
    placed: Rc<Cell<Option<(Bounds<Pixels>, Bounds<Pixels>, Side)>>>,
}

impl FloatSlot {
    /// Forgets the popup (it closed): the next open measures again.
    pub(crate) fn reset(&self) {
        self.size.set(None);
        self.placed.set(None);
    }

    pub(crate) fn measured(&self) -> Option<Size<Pixels>> {
        self.size.get()
    }

    /// Places the popup. Before its first paint it has no size: the
    /// returned flag is false and the popup is drawn invisibly to measure it.
    pub(crate) fn place(&self, spec: FloatSpec<'_>) -> (Point<Pixels>, bool) {
        let Some(size) = self.size.get() else {
            let mut est = spec;
            est.keep = None;
            return (place_floating(est).origin, false);
        };
        let keep = self
            .placed
            .get()
            .filter(|(anchor, viewport, _)| *anchor == spec.anchor && *viewport == spec.viewport)
            .map(|(_, _, side)| side);
        let placed = place_floating(FloatSpec { size, keep, ..spec });
        self.placed.set(Some((spec.anchor, spec.viewport, placed.side)));
        (placed.origin, true)
    }

    /// Records the popup's painted size (and its bounds into `bounds`); a new
    /// size draws one more frame so the popup is placed by it.
    fn recorder(&self, bounds: Option<(BoundsCell, &'static str)>) -> AnyElement {
        let size = self.size.clone();
        canvas(
            |_, _, _| (),
            move |painted, _, window, _| {
                if let Some((cell, _probe)) = &bounds {
                    cell.set(Some(painted));
                    #[cfg(feature = "shot")]
                    crate::chromefont::record(_probe, window.text_style().font_family.as_ref(), false);
                }
                if size.replace(Some(painted.size)) != Some(painted.size) {
                    window.request_animation_frame();
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }
}

pub(crate) type BoundsCell = Rc<Cell<Option<Bounds<Pixels>>>>;

/// A child that stores where its parent was painted in `cell`, border
/// excluded. It is pinned to the parent's corner: without an inset it would
/// start inside the parent's padding, or below its last child. `probe` names
/// the surface to the shot build's font check.
pub(crate) fn record_bounds(cell: BoundsCell, probe: Option<&'static str>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |painted, _, window, _| {
            cell.set(Some(painted));
            #[cfg(feature = "shot")]
            if let Some(name) = probe {
                crate::chromefont::record(name, window.text_style().font_family.as_ref(), false);
            }
            #[cfg(not(feature = "shot"))]
            let _ = (window, probe);
        },
    )
    .absolute()
    .inset_0()
}

/// [`record_bounds`] for a popup that scrolls itself with `scroll`: a plain
/// child moves with the content, the place of the popup does not. It takes no
/// room: one that covers the popup would count as content to scroll.
pub(crate) fn record_scroll_bounds(cell: BoundsCell, scroll: ScrollHandle) -> impl IntoElement {
    canvas(|_, _, _| (), move |_, _, _, _| cell.set(Some(scroll.bounds()))).absolute().size_0()
}

/// The host of an anchored popup: places `body` by `spec` (`spec.size` is
/// the estimate until the popup is measured), gives it its `Popup::surface`,
/// keeps pointer presses on it, and mounts it over the window, kept
/// `POPUP_CLAMP_MARGIN` inside, fading in once placed.
///
/// The deferred, window-anchored mount follows Quiet.md's
/// `editor::overlays::at` (MIT; notice in `bubble.rs`).
pub(crate) struct AnchoredOverlay<'a> {
    popup: Popup,
    slot: &'a FloatSlot,
    spec: FloatSpec<'a>,
    bounds: Option<(BoundsCell, &'static str)>,
    measure_outside: bool,
}

impl<'a> AnchoredOverlay<'a> {
    pub(crate) fn new(popup: Popup, slot: &'a FloatSlot, spec: FloatSpec<'a>) -> Self {
        Self { popup, slot, spec, bounds: None, measure_outside: false }
    }

    /// Also records the popup's painted bounds into `cell` (what other popups
    /// avoid, what scripts read); `probe` names it to the shot build's font check.
    pub(crate) fn track_bounds(mut self, cell: BoundsCell, probe: &'static str) -> Self {
        self.bounds = Some((cell, probe));
        self
    }

    /// Measures the surface from a frame around it rather than from inside
    /// it (the image bar: its size includes the dark theme's border).
    pub(crate) fn measure_outside(mut self) -> Self {
        self.measure_outside = true;
        self
    }

    /// Where the popup goes now, and whether it has been measured (until
    /// then it is drawn invisibly).
    pub(crate) fn place(&self) -> (Point<Pixels>, bool) {
        self.slot.place(self.spec)
    }

    pub(crate) fn render<E>(self, body: E, cx: &App) -> AnyElement
    where
        E: Styled + ParentElement + InteractiveElement + IntoElement + 'static,
    {
        let (origin, visible) = self.place();
        let surface = self.popup.surface();
        let body = elevation::apply_depth(body.occlude(), surface.depth, crate::theme::current())
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        let recorder = self.slot.recorder(self.bounds);
        let id = self.popup.reveal_id();
        let drawn = if self.measure_outside {
            reveal(id, div().relative().child(body).child(recorder), visible, cx)
        } else {
            reveal(id, body.child(recorder), visible, cx)
        };
        mount_with_margin(origin, self.spec.inset, surface.z, drawn)
    }
}

/// Mounts a floating surface in window coordinates, kept `margin` inside the window.
pub(crate) fn mount_with_margin(origin: Point<Pixels>, margin: f32, z: usize, child: impl IntoElement) -> AnyElement {
    deferred(
        anchored()
            .position_mode(AnchoredPositionMode::Window)
            .position(origin)
            .anchor(Anchor::TopLeft)
            .snap_to_window_with_margin(px(margin))
            .child(child),
    )
    .with_priority(z)
    .into_any_element()
}

/// Mounts a window-positioned floating surface with the shared popup edge margin and z-priority.
pub(crate) fn mount_in_window(origin: Point<Pixels>, z: usize, child: impl IntoElement) -> AnyElement {
    mount_with_margin(origin, layout::POPUP_CLAMP_MARGIN, z, child)
}

/// Mounts a fading transient card in window coordinates with `margin` and `z`-priority.
pub(crate) fn mount_fading_in_window<E: Styled + IntoElement + 'static>(
    origin: Point<Pixels>,
    margin: f32,
    z: usize,
    fade_id: impl Into<ElementId>,
    duration: std::time::Duration,
    body: E,
    cx: &App,
) -> AnyElement {
    mount_with_margin(origin, margin, z, crate::motion::fade(fade_id, body, duration, cx))
}

/// The popup as drawn: invisible while it is measured, then faded in.
fn reveal<E: Styled + IntoElement + 'static>(
    id: impl Into<ElementId>,
    el: E,
    visible: bool,
    cx: &App,
) -> AnyElement {
    if visible {
        crate::motion::fade(id, el, motion::BASE, cx)
    } else {
        el.opacity(0.0).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn vp() -> Bounds<Pixels> {
        b(0.0, 0.0, 1000.0, 800.0)
    }

    /// A popup with padding, its wheel and its recorded place, as the menus have.
    #[cfg(feature = "shot")]
    struct ScrollBox {
        scroll: ScrollHandle,
        place: BoundsCell,
        flex: bool,
        content: f32,
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for ScrollBox {
        fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let popup = div()
                .id("popup")
                .w(px(100.0))
                .max_h(px(200.0))
                .p(px(12.0))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .when(self.flex, |d| d.flex().flex_col())
                .child(div().flex_none().h(px(self.content)))
                .child(record_scroll_bounds(self.place.clone(), self.scroll.clone()))
                .child(crate::smooth_scroll::wheel_for_handle("popup-smooth", self.scroll.clone(), None));
            div().size_full().child(popup)
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_popup_that_shows_everything_does_not_scroll_by_its_padding() {
        for flex in [true, false] {
            for (content, height, most) in [(50.0, 74.0, 0.0), (400.0, 200.0, 224.0)] {
                let (scroll, place) = (ScrollHandle::new(), BoundsCell::default());
                let mut cx = gpui::TestAppContext::single();
                let (_, vcx) = cx.add_window_view({
                    let (scroll, place) = (scroll.clone(), place.clone());
                    move |_, _| ScrollBox { scroll, place, flex, content }
                });
                vcx.simulate_resize(size(px(600.0), px(500.0)));
                vcx.run_until_parked();
                assert_eq!(scroll.max_offset().y, px(most), "flex {flex}, content {content}");
                assert_eq!(place.get().unwrap().size.height, px(height), "flex {flex}, content {content}");
            }
        }
    }

    #[test]
    fn prefers_its_side_and_flips_near_an_edge() {
        let sz = size(px(200.0), px(100.0));
        let below = place_floating(FloatSpec::new(b(100.0, 200.0, 80.0, 20.0), sz, vp(), Side::Below));
        assert_eq!(below, Placement { origin: point(px(100.0), px(228.0)), side: Side::Below });

        // No room below: the opposite side, the same gap away.
        let flip = place_floating(FloatSpec::new(b(100.0, 700.0, 80.0, 20.0), sz, vp(), Side::Below));
        assert_eq!(flip, Placement { origin: point(px(100.0), px(592.0)), side: Side::Above });

        // Above preferred, no room: below.
        let up = place_floating(FloatSpec::new(b(100.0, 40.0, 80.0, 20.0), sz, vp(), Side::Above));
        assert_eq!(up, Placement { origin: point(px(100.0), px(68.0)), side: Side::Below });

        // Clamped inside the viewport inset horizontally.
        let right = place_floating(FloatSpec::new(b(950.0, 200.0, 40.0, 20.0), sz, vp(), Side::Below));
        assert_eq!(right.origin.x, px(1000.0 - 200.0 - layout::POPUP_CLAMP_MARGIN));

        // Centered and end-aligned placement (end alignment also clamps at left/right insets).
        let mid = place_floating(FloatSpec::new(b(400.0, 200.0, 200.0, 20.0), sz, vp(), Side::Below).align(Align::Center));
        assert_eq!(mid.origin.x, px(400.0));
        let end = place_floating(FloatSpec::new(b(400.0, 200.0, 80.0, 20.0), sz, vp(), Side::Below).align(Align::End));
        assert_eq!(end.origin.x, px(280.0));
        let end_left = place_floating(FloatSpec::new(b(40.0, 200.0, 28.0, 20.0), sz, vp(), Side::Below).align(Align::End));
        assert_eq!(end_left.origin.x, px(layout::POPUP_CLAMP_MARGIN));
    }

    #[test]
    fn falls_back_inside_a_tall_anchor() {
        // An image taller than the viewport: no room above or below.
        let sz = size(px(360.0), px(120.0));
        let tall = b(100.0, -300.0, 600.0, 1400.0);
        let p = place_floating(FloatSpec::new(tall, sz, vp(), Side::Below));
        assert_eq!(p.side, Side::Inside);
        assert_eq!(p.origin.y, px(layout::POPUP_CLAMP_MARGIN + layout::POPUP_GAP));

        // A toolbar band over the top of the viewport pushes it down.
        let band = [b(0.0, 0.0, 1000.0, 40.0)];
        let p = place_floating(FloatSpec::new(tall, sz, vp(), Side::Below).avoid(&band));
        assert_eq!(p.side, Side::Inside);
        assert_eq!(p.origin.y, px(40.0 + AVOID_PAD));
    }

    #[test]
    fn avoids_the_bubble_toolbar_and_find_bar() {
        let sz = size(px(200.0), px(100.0));
        let anchor = b(100.0, 300.0, 80.0, 20.0);
        // A bar right under the anchor: go above.
        let bubble = [b(80.0, 330.0, 260.0, 36.0)];
        let p = place_floating(FloatSpec::new(anchor, sz, vp(), Side::Below).avoid(&bubble));
        assert_eq!(p, Placement { origin: point(px(100.0), px(192.0)), side: Side::Above });

        // A toolbar band over the room above: the bubble goes below.
        let near_top = b(100.0, 120.0, 80.0, 20.0);
        let band = [b(0.0, 0.0, 1000.0, 40.0)];
        let p = place_floating(FloatSpec::new(near_top, size(px(200.0), px(36.0)), vp(), Side::Above).avoid(&band));
        assert_eq!(p.side, Side::Above);
        let find = [b(0.0, 0.0, 1000.0, 90.0)];
        let p = place_floating(FloatSpec::new(near_top, size(px(200.0), px(36.0)), vp(), Side::Above).avoid(&find));
        assert_eq!(p, Placement { origin: point(px(100.0), px(148.0)), side: Side::Below });

        // A surface the anchor sits on (a toolbar button) is not avoided.
        let button = b(100.0, 8.0, 28.0, 28.0);
        let p = place_floating(FloatSpec::new(button, sz, vp(), Side::Below).avoid(&band));
        assert_eq!(p, Placement { origin: point(px(100.0), px(44.0)), side: Side::Below });
    }

    #[test]
    fn keeps_its_side_while_open_and_grows_away() {
        let slot = FloatSlot::default();
        let anchor = b(100.0, 600.0, 80.0, 20.0);
        let spec = FloatSpec::new(anchor, size(px(200.0), px(100.0)), vp(), Side::Below);

        // Unmeasured: drawn invisibly.
        assert!(!slot.place(spec).1);
        slot.size.set(Some(size(px(200.0), px(100.0))));
        let (o, shown) = slot.place(spec);
        assert!(shown);
        assert_eq!(o, point(px(100.0), px(628.0)));

        // Taller now (an error line): it would flip above, but stays below.
        slot.size.set(Some(size(px(200.0), px(180.0))));
        assert_eq!(slot.place(spec).0, point(px(100.0), px(628.0)));

        // Placed above, it grows upward.
        let high = FloatSlot::default();
        let low_anchor = b(100.0, 700.0, 80.0, 20.0);
        let spec = FloatSpec::new(low_anchor, size(px(200.0), px(100.0)), vp(), Side::Below);
        high.size.set(Some(size(px(200.0), px(100.0))));
        assert_eq!(high.place(spec).0, point(px(100.0), px(592.0)));
        high.size.set(Some(size(px(200.0), px(140.0))));
        assert_eq!(high.place(spec).0, point(px(100.0), px(552.0)));

        // The anchor moved: placed afresh.
        let moved = FloatSpec::new(b(100.0, 200.0, 80.0, 20.0), size(px(200.0), px(100.0)), vp(), Side::Below);
        assert_eq!(high.place(moved).0, point(px(100.0), px(228.0)));
        high.reset();
        assert!(high.measured().is_none());
    }

    #[test]
    fn the_host_flips_clamps_and_avoids() {
        let sz = size(px(200.0), px(100.0));
        let slot = FloatSlot::default();
        let host = |anchor: Bounds<Pixels>, avoid: &[Bounds<Pixels>]| {
            AnchoredOverlay::new(Popup::LinkBox, &slot, FloatSpec::new(anchor, sz, vp(), Side::Below).avoid(avoid)).place()
        };

        // Before its first paint: placed by the estimate, drawn invisibly.
        assert_eq!(host(b(100.0, 200.0, 80.0, 20.0), &[]), (point(px(100.0), px(228.0)), false));
        slot.size.set(Some(sz));
        assert_eq!(host(b(100.0, 200.0, 80.0, 20.0), &[]), (point(px(100.0), px(228.0)), true));

        // No room below the anchor at the viewport's bottom edge: above it.
        assert_eq!(host(b(100.0, 700.0, 80.0, 20.0), &[]), (point(px(100.0), px(592.0)), true));

        // Near the right edge: pulled back inside the viewport inset.
        let (o, _) = host(b(950.0, 200.0, 40.0, 20.0), &[]);
        assert_eq!(o, point(px(1000.0 - 200.0 - layout::POPUP_CLAMP_MARGIN), px(228.0)));

        // An obstacle under the anchor (the selection bubble): above it.
        let bubble = [b(80.0, 330.0, 260.0, 36.0)];
        assert_eq!(host(b(100.0, 300.0, 80.0, 20.0), &bubble), (point(px(100.0), px(192.0)), true));
    }

    #[test]
    fn each_popup_keeps_its_depth_and_stacking() {
        let s = |depth, z| Surface { depth, z };
        assert_eq!(Popup::Bubble.surface(), s(Elevation::L1, z::FLOAT_MENU));
        assert_eq!(Popup::LinkBox.surface(), s(Elevation::L1, z::FLOAT_MENU));
        assert_eq!(Popup::ColorPicker.surface(), s(Elevation::L2, z::FLOAT_CARD));
        assert_eq!(Popup::MathPop.surface(), s(Elevation::L1, z::FLOAT_CARD));
        assert_eq!(Popup::ImageBar.surface(), s(Elevation::L1, z::FLOAT_COMPACT));
    }

    #[test]
    fn custom_gap_min_width_horizontal_clamp_and_flip_only() {
        let win = size(px(1000.0), px(500.0));
        // Narrow 100 px trigger with 224 px min_width, 2 px gap, and raw X (clamp_x = (false, false)).
        let raw = FloatSpec {
            gap: 2.0,
            min_width: 224.0,
            clamp_x: (false, false),
            inside: false,
            ..FloatSpec::in_window(b(2.0, 200.0, 100.0, 32.0), size(px(100.0), px(92.0)), win, Side::Below)
        };
        assert_eq!(raw.width(), px(224.0));
        assert_eq!(place_floating(raw), Placement { origin: point(px(2.0), px(234.0)), side: Side::Below });

        // Left-only horizontal clamp (clamp_x = (true, false)) clamps left edge but not right edge.
        let left_only = FloatSpec {
            clamp_x: (true, false),
            ..FloatSpec { anchor: b(880.0, 200.0, 100.0, 32.0), ..raw }
        };
        assert_eq!(place_floating(left_only).origin.x, px(880.0));
        let left_edge = FloatSpec { anchor: b(2.0, 200.0, 100.0, 32.0), ..left_only };
        assert_eq!(place_floating(left_edge).origin.x, px(layout::POPUP_CLAMP_MARGIN));

        // Flip-only fallback keeps preferred side instead of covering the trigger when neither side fits.
        let tall_menu = FloatSpec {
            size: size(px(224.0), px(280.0)),
            anchor: b(400.0, 240.0, 224.0, 32.0),
            ..raw
        };
        assert_eq!(place_floating(tall_menu), Placement { origin: point(px(400.0), px(274.0)), side: Side::Below });

        // Bottom-overflow flip option flips above when Below overflows bottom, even if Above crosses top.
        let flip_tall = FloatSpec { flip_on_overflow: true, ..tall_menu };
        assert_eq!(place_floating(flip_tall), Placement { origin: point(px(400.0), px(-42.0)), side: Side::Above });
        let top_clipped = FloatSpec { anchor: b(400.0, -30.0, 224.0, 32.0), ..flip_tall };
        assert_eq!(place_floating(top_clipped), Placement { origin: point(px(400.0), px(4.0)), side: Side::Below });
    }
}
