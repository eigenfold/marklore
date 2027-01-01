// Copyright (c) 2026 s1dashu (Quiet.md, MIT License)
// Copy-adapted from quiet-md/src/editor/scrollbar.rs and quiet-md/src/design/scroll.rs.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! The note's scrollbar: a thin trackless thumb on the right edge, matching
//! Electron's CSS (`8 px` lane, `2 px` inset -> `4 px` pill thumb, `20%` ink
//! at rest, `35%` on hover or drag), drawn over the virtualized list after it
//! lays out so it never lags a frame behind.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use crate::motion::{self, Tween};
use crate::smooth_scroll::SmoothScroller;

use gpui::{
    App, Bounds, Context, DispatchPhase, EntityId, HitboxBehavior, Hsla, IntoElement, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderOnce, Styled, Window,
    canvas, fill, point, px, size,
};

/// Visible thumb width (`8 px` CSS bar minus `2 px` transparent border on each side).
const THUMB_W: f32 = 4.0;
/// Inset from top, bottom, and right edge (`2 px` CSS border).
const INSET: f32 = 2.0;
/// Minimum thumb height in logical pixels.
const MIN_H: f32 = 32.0;
/// Pointer grab lane width (wider than the 4 px thumb for easy grabbing).
pub(crate) const HIT_W: f32 = 12.0;
/// Rest and hover/held opacity relative to note ink (`--reading-ink` 20% -> 35%).
const ALPHA_REST: f32 = 0.20;
const ALPHA_ACTIVE: f32 = 0.35;
/// Hover/press tone ease duration.
const TONE_FADE: Duration = Duration::from_millis(150);

/// Tolerance in pixels for ignoring sub-pixel layout jitter at scroll ends.
const SCROLL_EPS: f32 = 0.5;
/// How far beyond the viewport `ListState` lays out items when not dragging the thumb.
/// The pane now includes the former toolbar band, so reserve less offscreen space.
pub(crate) const OVERDRAW: f32 = 720.0;

/// A thumb being dragged, taken hold of where it is or brought to the pointer
/// by a press beside it. It stays under the pointer, and the page follows it
/// ([`SmoothScroller::drag_thumb`]).
#[derive(Clone, Copy)]
struct Grab {
    /// Pointer offset into the thumb.
    dy: Pixels,
    /// Thumb height at the press.
    h: Pixels,
    /// Where the thumb is, 0 (top) to 1 (end).
    f: f32,
    /// The pointer's height at the last press or move: only up and down count.
    y: Pixels,
    /// The button is still down (else the page is settling after it).
    down: bool,
    /// The glide that follows the thumb ([`SmoothScroller::generation`]):
    /// another one means that something else scrolls the page now.
    glide: u64,
}

impl Grab {
    /// Where the pointer at `y` on the track of `bounds` brings the thumb, as
    /// far as the track goes.
    fn under(&self, y: Pixels, bounds: Bounds<Pixels>) -> f32 {
        let travel = (bounds.size.height - px(INSET * 2.0) - self.h).max(px(1.0));
        ((y - self.dy - bounds.top() - px(INSET)) / travel).clamp(0.0, 1.0)
    }
}

struct ScrollbarProps {
    sb: Rc<Scrollbar>,
    list: ListState,
    ink: Hsla,
    smooth: Rc<SmoothScroller>,
    /// [`Scrollbar::cancels`]: a thumb let go from outside is drawn again.
    cancels: u64,
}

impl PartialEq for ScrollbarProps {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.sb, &other.sb)
            && self.ink == other.ink
            && Rc::ptr_eq(&self.smooth, &other.smooth)
            && self.cancels == other.cancels
    }
}

struct ScrollbarView {
    props: Rc<RefCell<ScrollbarProps>>,
}

impl ScrollbarView {
    fn new(props: Rc<RefCell<ScrollbarProps>>) -> Self {
        Self { props }
    }
}

#[derive(IntoElement)]
struct ScrollbarElement {
    props: ScrollbarProps,
}

impl RenderOnce for ScrollbarElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = Rc::as_ptr(&self.props.sb) as usize;
        motion::keyed_view(("scrollbar-view", key).into(), window, cx, ScrollbarView::new, self.props)
            // Over the pane it is a child of, whatever else is laid out in it.
            .cached(gpui::StyleRefinement::default().absolute().inset_0())
    }
}

#[derive(Clone, Copy)]
struct TrackState {
    f: f32,
    y: Pixels,
    h: Pixels,
    track: Pixels,
    top: gpui::ListOffset,
    epoch: u64,
}

pub struct Scrollbar {
    /// The pointer was over the thumb last frame.
    hot: Cell<bool>,
    /// The page thumb while dragged.
    held: Cell<Option<Grab>>,
    /// Hover/drag colour easing.
    tone: Cell<Tween<f32>>,
    /// Monotonic thumb tracking state across frames.
    track: Cell<Option<TrackState>>,
    /// Last computed thumb `(top, height, f)` in window coordinates (for script inspection).
    last_thumb: Cell<Option<(Pixels, Pixels, f32)>>,
    /// Last track horizontal center (for script inspection).
    last_center_x: Cell<Pixels>,
    /// How many drags [`Scrollbar::cancel`] has ended.
    cancels: Cell<u64>,
}

impl Default for Scrollbar {
    fn default() -> Self {
        Self {
            hot: Cell::new(false),
            held: Cell::new(None),
            tone: Cell::new(Tween::new(0.0)),
            track: Cell::new(None),
            last_thumb: Cell::new(None),
            last_center_x: Cell::new(px(0.0)),
            cancels: Cell::new(0),
        }
    }
}

impl Scrollbar {
    /// Cancels an active thumb drag (for example when zoom changes item heights).
    /// Whether there was one: the view that holds the scrollbar then has to be
    /// drawn again, or the thumb keeps its held look.
    pub fn cancel(&self, list: &ListState) -> bool {
        self.track.set(None);
        let held = self.release(list);
        if held {
            self.cancels.set(self.cancels.get().wrapping_add(1));
        }
        held
    }

    /// The thumb is held no more, nor the list for it. Whether it was.
    fn release(&self, list: &ListState) -> bool {
        let held = self.held.take().is_some();
        if held {
            list.release_place();
            set_overdraw(list, px(OVERDRAW));
        }
        held
    }

    /// The held thumb goes to the pointer at `y` on the track of `bounds`, as
    /// far as the track goes, and the page springs after it (Electron's
    /// scrollbar motion).
    fn follow(
        &self,
        g: Grab,
        y: Pixels,
        bounds: Bounds<Pixels>,
        smooth: &Rc<SmoothScroller>,
        view_id: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let f = g.under(y, bounds);
        smooth.drag_thumb(f, window, cx);
        self.held.set(Some(Grab { f, y, glide: smooth.generation(), ..g }));
        cx.notify(view_id);
    }

    /// The button went up: the page goes on to where the thumb was left.
    fn let_go(&self, g: Grab, list: &ListState, smooth: &SmoothScroller) {
        if smooth.is_animating() {
            self.held.set(Some(Grab { down: false, ..g }));
        } else {
            self.release(list);
        }
    }

    /// Last computed thumb `(top, height, fraction)` and track center `x`, if overflowing.
    #[cfg(feature = "shot")]
    pub fn snapshot(&self) -> Option<(Pixels, Pixels, f32, Pixels)> {
        let (top, h, f) = self.last_thumb.get()?;
        Some((top, h, f, self.last_center_x.get()))
    }

    pub fn render(
        self: &Rc<Self>,
        list: ListState,
        ink: Hsla,
        smooth: Rc<SmoothScroller>,
    ) -> impl IntoElement + use<> {
        ScrollbarElement {
            props: ScrollbarProps { sb: self.clone(), list, ink, smooth, cancels: self.cancels.get() },
        }
    }
}

#[cfg(all(test, feature = "shot"))]
impl Scrollbar {
    /// The thumb pressed halfway down the track, the page following it.
    pub(crate) fn hold_for_test(&self, list: &ListState, smooth: &SmoothScroller) {
        set_overdraw(list, px(0.0));
        smooth.hold_thumb(0.5);
        self.held.set(Some(Grab {
            dy: px(0.0),
            h: px(40.0),
            f: 0.5,
            y: px(0.0),
            down: true,
            glide: smooth.generation(),
        }));
    }

    pub(crate) fn is_held(&self) -> bool {
        self.held.get().is_some()
    }
}

impl gpui::Render for ScrollbarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sb, list, ink, smooth) = {
            let p = self.props.borrow();
            (p.sb.clone(), p.list.clone(), p.ink, p.smooth.clone())
        };
        let sb2 = sb.clone();
        let list2 = list.clone();
        let following = smooth.clone();
        let view_id = cx.entity_id();
        canvas(
            move |bounds, window, _| {
                let (offset, content, view) = estimated_metrics(&list);
                let prev_track = sb.track.get();
                let (delta, curr_top, curr_gen) = match prev_track {
                    Some(prev) => scroll_delta_from(&list, prev.top, prev.epoch),
                    None => scroll_delta_from(&list, gpui::ListOffset::default(), u64::MAX),
                };
                let mut grab = sb.held.get();
                if grab.is_some_and(|g| scrolled_since(&g, following.generation(), delta)) {
                    // From where it was held the thumb follows that scroll.
                    sb.cancel(&list);
                    grab = None;
                }
                if grab.is_some_and(|g| !g.down) {
                    if following.is_animating() {
                        // The glide may end without a scroll that draws this again.
                        window.on_next_frame(move |_, cx| cx.notify(view_id));
                    } else {
                        // Let go and settled: the estimate has the thumb again.
                        sb.release(&list);
                        grab = None;
                    }
                }
                let track = (bounds.size.height - px(INSET * 2.0)).max(px(1.0));
                let prev_step = prev_track
                    .filter(|_| delta.is_some())
                    .map(|p| (p.f, p.y, p.h, p.track));
                let Some((y, h, f)) = thumb_step(
                    prev_step,
                    delta.unwrap_or(px(0.0)),
                    offset,
                    content,
                    view,
                    track,
                    grab,
                ) else {
                    sb.track.set(None);
                    sb.last_thumb.set(None);
                    return None;
                };
                sb.track.set(Some(TrackState { f, y, h, track, top: curr_top, epoch: curr_gen }));
                let top = bounds.top() + px(INSET) + y;
                sb.last_thumb.set(Some((top, h, f)));
                sb.last_center_x.set(bounds.right() - px(INSET + THUMB_W * 0.5));
                let zone = Bounds::new(
                    point(bounds.right() - px(HIT_W), bounds.top()),
                    size(px(HIT_W), bounds.size.height),
                );
                Some((
                    top,
                    h,
                    f,
                    window.insert_hitbox(zone, HitboxBehavior::BlockMouseExceptScroll),
                ))
            },
            move |bounds, state, window, cx| {
                let sb = sb2;
                let Some((top, h, f, hitbox)) = state else {
                    sb.release(&list2);
                    return;
                };
                window.set_cursor_style(gpui::CursorStyle::Arrow, &hitbox);
                let hovered = hitbox.is_hovered(window) && {
                    let mouse = window.mouse_position();
                    mouse.y >= top && mouse.y <= top + h
                };
                sb.hot.set(hovered);
                let dragging = sb.held.get().is_some_and(|g| g.down);
                let target = if dragging || hovered { 1.0 } else { 0.0 };
                let tone = if !motion::enabled(cx) {
                    sb.tone.set(Tween::new(target));
                    target
                } else if sb.tone.get().settled(target) {
                    target
                } else {
                    let tick = motion::frame_tick(window, cx);
                    let mut tween = sb.tone.get();
                    let (tone, running) = tween.sample(
                        target,
                        tick,
                        (TONE_FADE, motion::EASE),
                        motion::mix_number,
                        || "scrollbar-tone".into(),
                    );
                    sb.tone.set(tween);
                    if running {
                        window.request_animation_frame();
                    }
                    tone
                };
                let color = Hsla {
                    a: ink.a * (ALPHA_REST + (ALPHA_ACTIVE - ALPHA_REST) * tone),
                    ..ink
                };
                let thumb_rect = Bounds::new(
                    point(bounds.right() - px(INSET + THUMB_W), top),
                    size(px(THUMB_W), h),
                );
                window.paint_quad(fill(thumb_rect, color).corner_radii(px(THUMB_W * 0.5)));

                window.on_mouse_event({
                    let (sb, hitbox, list, smooth) =
                        (sb.clone(), hitbox.clone(), list2.clone(), smooth.clone());
                    move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || ev.button != MouseButton::Left
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        cx.stop_propagation();
                        set_overdraw(&list, px(0.0));
                        let on_thumb = ev.position.y >= top && ev.position.y <= top + h;
                        let g = Grab {
                            // Beside the thumb: its middle comes to the pointer.
                            dy: if on_thumb { ev.position.y - top } else { h * 0.5 },
                            h,
                            f,
                            y: ev.position.y,
                            down: true,
                            glide: 0,
                        };
                        // As a move back to this point will count it.
                        let thumb = g.under(ev.position.y, bounds);
                        if on_thumb {
                            smooth.taken_by_hand(cx);
                            smooth.hold_thumb(thumb);
                            sb.held.set(Some(Grab { glide: smooth.generation(), ..g }));
                            cx.notify(view_id);
                        } else {
                            // The press names a place in the whole page, so the
                            // page counts from where it is in the whole.
                            smooth.taken_by_hand(cx);
                            let (offset, content, view) = estimated_metrics(&list);
                            smooth.hold_track(
                                thumb,
                                advance_fraction(None, 0.0, f32::from(offset), f32::from(content), f32::from(view)),
                            );
                            sb.follow(g, ev.position.y, bounds, &smooth, view_id, window, cx);
                        }
                    }
                });

                window.on_mouse_event({
                    let (sb, hitbox, list, smooth) = (sb.clone(), hitbox.clone(), list2.clone(), smooth.clone());
                    move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        match sb.held.get().filter(|g| g.down) {
                            // Something else has scrolled the page since the last frame.
                            Some(g) if g.glide != smooth.generation() => {
                                sb.cancel(&list);
                                cx.notify(view_id);
                            }
                            Some(g) if ev.pressed_button == Some(MouseButton::Left) => {
                                cx.stop_propagation();
                                if ev.position.y != g.y {
                                    sb.follow(g, ev.position.y, bounds, &smooth, view_id, window, cx);
                                }
                            }
                            // The button went up somewhere we didn't see.
                            Some(g) => {
                                sb.let_go(g, &list, &smooth);
                                cx.notify(view_id);
                            }
                            None => {
                                let now_hot = hitbox.is_hovered(window)
                                    && ev.position.y >= top
                                    && ev.position.y <= top + h;
                                if now_hot != sb.hot.get() {
                                    cx.notify(view_id);
                                }
                            }
                        }
                    }
                });

                window.on_mouse_event({
                    let (sb, list, smooth) = (sb.clone(), list2.clone(), smooth.clone());
                    move |ev: &MouseUpEvent, phase, _window, cx| {
                        if phase == DispatchPhase::Bubble
                            && ev.button == MouseButton::Left
                            && let Some(g) = sb.held.get().filter(|g| g.down)
                        {
                            sb.let_go(g, &list, &smooth);
                            cx.stop_propagation();
                            cx.notify(view_id);
                        }
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .w(px(HIT_W))
    }
}

/// The thumb's top within the track and its height, for the scroll `offset`
/// in `content` seen through `view` on a `track` this tall; `None` when it
/// all fits. A held thumb is where it was dragged to.
#[cfg(test)]
fn thumb(
    offset: Pixels,
    content: Pixels,
    view: Pixels,
    track: Pixels,
    grab: Option<Grab>,
) -> Option<(Pixels, Pixels)> {
    thumb_step(None, px(0.0), offset, content, view, track, grab).map(|(y, h, _)| (y, h))
}

/// Advances the thumb fraction monotonically using the remaining scroll distance
/// so off-screen estimate revisions never push the thumb backward. When block
/// heights are already exact, this algebraically equals `offset / (content - view)`.
fn advance_fraction(prev_f: Option<f32>, delta: f32, offset: f32, content: f32, view: f32) -> f32 {
    let max_scroll = (content - view).max(0.0);
    if max_scroll <= 0.0 || offset <= 0.0 {
        return 0.0;
    }
    if delta == 0.0
        && let Some(prev) = prev_f
    {
        return prev.clamp(0.0, 1.0);
    }
    let remaining = (max_scroll - offset).max(0.0);
    if remaining <= 0.0 {
        return 1.0;
    }
    let Some(prev) = prev_f else {
        return (offset / max_scroll).clamp(0.0, 1.0);
    };
    if delta > 0.0 {
        (prev + (1.0 - prev) * (delta / (delta + remaining))).clamp(prev, 1.0)
    } else {
        let d = -delta;
        (prev - prev * (d / (d + offset))).clamp(0.0, prev)
    }
}

/// Computes `(y, h, f)` for the thumb from the previous tracked state and this
/// frame's scroll delta, keeping `y` monotonic in the direction of scroll.
fn thumb_step(
    prev: Option<(f32, Pixels, Pixels, Pixels)>,
    delta: Pixels,
    offset: Pixels,
    content: Pixels,
    view: Pixels,
    track: Pixels,
    grab: Option<Grab>,
) -> Option<(Pixels, Pixels, f32)> {
    if content <= view + px(1.0) {
        return None;
    }
    if let Some(g) = grab {
        return Some(((track - g.h) * g.f, g.h, g.f));
    }
    let f = advance_fraction(
        prev.map(|p| p.0),
        f32::from(delta),
        f32::from(offset),
        f32::from(content),
        f32::from(view),
    );
    // A track shorter than the least thumb is all thumb.
    let min_h = px(MIN_H).min(track);
    let h_target = (track * (view / content)).max(min_h);
    let h = match prev {
        Some((_, prev_y, prev_h, prev_track))
            if (f32::from(prev_track) - f32::from(track)).abs() <= 0.5 =>
        {
            if delta > px(0.0) && f > 0.0 && (track - h_target) * f < prev_y {
                (track - prev_y / f).clamp(min_h, h_target)
            } else if delta < px(0.0) && f > 0.0 && (track - h_target) * f > prev_y {
                (track - prev_y / f).clamp(h_target, track)
            } else if delta == px(0.0) {
                prev_h.clamp(min_h, track)
            } else {
                h_target
            }
        }
        _ => h_target,
    };
    Some(((track - h) * f, h, f))
}

/// Whether a thumb at `f` is at either end of its track.
pub(crate) fn at_an_end(f: impl Into<f64>) -> bool {
    let f = f.into();
    f <= 0.0 || f >= 1.0
}

/// Whether something else has scrolled the page since the thumb was taken
/// hold of: a wheel turn or a jump starts a new `glide`, while the thumb is
/// held as after it was let go. Once let go at either end, keys and a search
/// in the source move the list itself, here seen as a `delta` away from that
/// end (`None`: the list was filled anew). The page is then theirs, and the
/// thumb follows it.
fn scrolled_since(g: &Grab, glide: u64, delta: Option<Pixels>) -> bool {
    let away = |d: Pixels| {
        if g.f >= 1.0 { d < px(-SCROLL_EPS) } else { d > px(SCROLL_EPS) }
    };
    glide != g.glide || !g.down && at_an_end(g.f) && delta.is_none_or(away)
}

pub(crate) fn estimated_metrics(list: &ListState) -> (Pixels, Pixels, Pixels) {
    list.estimated_scroll_metrics()
}

pub(crate) fn scroll_to_estimated(list: &ListState, offset: Pixels) {
    list.scroll_to_estimated_offset(offset);
}

fn set_overdraw(list: &ListState, overdraw: Pixels) {
    list.set_overdraw(overdraw);
}

pub(crate) fn with_item_height_hints(
    list: ListState,
    heights: impl IntoIterator<Item = Pixels>,
) -> ListState {
    list.with_item_height_hints(heights)
}

pub(crate) fn set_item_height_hints(
    list: &ListState,
    heights: impl IntoIterator<Item = Pixels>,
) {
    list.set_item_height_hints(heights);
}

/// Drops the heights of a list whose rows all get another size, estimates included,
/// without splicing structure so scroll anchors, held places, and pending reveals stay intact.
pub(crate) fn forget_heights(list: &ListState) {
    list.remeasure_with_height_hints(None, std::iter::empty());
}

/// Replaces all row height estimates (including the top row) while keeping scroll
/// anchors, held places, and pending reveals intact. `item_width` is the list's
/// content width those estimates were computed for (`None` if unknown).
pub(crate) fn replace_item_height_hints(
    list: &ListState,
    item_width: Option<Pixels>,
    heights: Vec<Pixels>,
) {
    if list.item_count() == 0 {
        return;
    }
    list.remeasure_with_height_hints(item_width, heights);
}

fn scroll_delta_from(
    list: &ListState,
    prev: gpui::ListOffset,
    prev_gen: u64,
) -> (Option<Pixels>, gpui::ListOffset, u64) {
    list.scroll_delta_from(prev, prev_gen)
}

#[cfg(test)]
mod tests {
    use super::{Grab, advance_fraction, scrolled_since, thumb, thumb_step};
    use gpui::px;

    fn held(f: f32) -> Option<Grab> {
        Some(Grab {
            dy: px(0.0),
            h: px(40.0),
            f,
            y: px(0.0),
            down: true,
            glide: 7,
        })
    }

    #[test]
    fn the_thumb_reaches_the_end_with_the_page() {
        let (view, track) = (px(600.0), px(600.0));
        for content in [px(1200.0), px(24_000.0), px(250_000.0)] {
            let (y, h) = thumb(content - view, content, view, track, None).unwrap();
            assert_eq!(y + h, track, "{content:?}");
            assert_eq!(thumb(px(0.0), content, view, track, None).unwrap().0, px(0.0));
        }
        assert!(thumb(px(0.0), px(600.5), view, track, None).is_none(), "it all fits");
        let (y, h) = thumb(px(5_000.0), px(250_000.0), view, track, held(1.0)).unwrap();
        assert_eq!((y + h, h), (track, px(40.0)));
        assert_eq!(thumb(px(0.0), px(9_000.0), view, track, held(0.5)).unwrap().0, px(280.0));
    }

    /// However many rows are still counted at the average height.
    #[test]
    fn a_place_far_down_unmeasured_rows_is_as_far_down_as_asked() {
        let list = gpui::ListState::new(50_000, gpui::ListAlignment::Top, px(0.0));
        super::set_item_height_hints(&list, vec![px(20.09375); 32]);
        for offset in [px(100.0), px(600_000.0), px(1_000_000.0)] {
            super::scroll_to_estimated(&list, offset);
            let (place, ..) = super::estimated_metrics(&list);
            assert!((place - offset).abs() <= px(0.5), "{place:?}, not {offset:?}");
        }
        super::scroll_to_estimated(&list, px(2_000_000.0));
        assert_eq!(list.logical_scroll_top().item_ix, 50_000);
    }

    #[test]
    fn a_thumb_let_go_gives_the_page_up_to_whatever_scrolls_it_next() {
        let down = held(1.0).unwrap();
        let up = Grab { down: false, ..down };
        let halfway = Grab { f: 0.5, ..up };
        let (on, still, back) = (Some(px(40.0)), Some(px(0.0)), Some(px(-40.0)));
        assert!(!scrolled_since(&up, 7, on), "its own glide");
        assert!(!scrolled_since(&up, 7, still));
        assert!(scrolled_since(&up, 8, still), "a wheel turn");
        assert!(scrolled_since(&up, 7, back), "a key in the source");
        assert!(scrolled_since(&up, 7, None), "another text");
        assert!(!scrolled_since(&halfway, 7, back), "its own glide upwards");
        assert!(scrolled_since(&halfway, 8, still));
        assert!(!scrolled_since(&down, 7, back), "still held, its own glide");
        assert!(!scrolled_since(&down, 7, None), "still held");
        assert!(scrolled_since(&down, 8, still), "held, and a wheel turn or a key takes over");
        let top = Grab { f: 0.0, ..up };
        assert!(!scrolled_since(&top, 7, back), "its own glide to the top");
        assert!(scrolled_since(&top, 7, on), "a key in the source leaves the top");
    }

    #[test]
    fn advance_fraction_matches_exact_ratio_when_heights_are_exact() {
        let (content, view) = (10_600.0f32, 600.0f32);
        let mut f = Some(0.0f32);
        let mut offset = 0.0f32;
        for step in [250.0, 400.0, 1350.0, 3000.0, 5000.0] {
            offset += step;
            let next = advance_fraction(f, step, offset, content, view);
            let exact = offset / (content - view);
            assert!((next - exact).abs() < 1e-5, "down step={step}: {next} vs {exact}");
            f = Some(next);
        }
        for step in [-1500.0, -2500.0, -4000.0, -2000.0] {
            offset += step;
            let next = advance_fraction(f, step, offset, content, view);
            let exact = offset / (content - view);
            assert!((next - exact).abs() < 1e-5, "up step={step}: {next} vs {exact}");
            f = Some(next);
        }
        assert_eq!(f, Some(0.0));
    }

    #[test]
    fn scrolling_down_never_moves_thumb_up_when_content_grows() {
        let (view, track) = (px(600.0), px(600.0));
        let mut content = px(50_000.0);
        let mut offset = px(0.0);
        let mut prev: Option<(f32, gpui::Pixels, gpui::Pixels, gpui::Pixels)> = None;
        let mut prev_y = px(0.0);

        // Simulate 200 small downward steps while off-screen tall blocks & images expand content.
        for i in 0..200 {
            let delta = px(45.0);
            offset += delta;
            if i % 3 == 0 {
                content += px(350.0);
            }
            let (y, h, f) = thumb_step(prev, delta, offset, content, view, track, None).unwrap();
            assert!(y >= prev_y, "step {i}: thumb moved up {prev_y:?} -> {y:?}");
            prev = Some((f, y, h, track));
            prev_y = y;
        }
        // Scroll the remaining distance to the exact bottom.
        let rem = content - view - offset;
        let (y, h, f) = thumb_step(prev, rem, content - view, content, view, track, None).unwrap();
        assert!(y >= prev_y);
        assert_eq!(f, 1.0);
        assert_eq!(y + h, track);
    }

    #[test]
    fn scrolling_down_never_jumps_or_reverses_when_content_shrinks_with_tall_thumb() {
        let (view, track) = (px(600.0), px(600.0));
        let mut content = px(4_000.0);
        let mut offset = px(0.0);
        let mut prev: Option<(f32, gpui::Pixels, gpui::Pixels, gpui::Pixels)> = None;
        let mut prev_y = px(0.0);

        for i in 0..40 {
            let delta = px(40.0);
            offset += delta;
            if content > px(2_200.0) {
                content -= px(35.0);
            }
            let (y, h, f) = thumb_step(prev, delta, offset, content, view, track, None).unwrap();
            assert!(y >= prev_y, "step {i}: thumb moved up {prev_y:?} -> {y:?}");
            prev = Some((f, y, h, track));
            prev_y = y;
        }
        let rem = content - view - offset;
        let (y, h, f) = thumb_step(prev, rem, content - view, content, view, track, None).unwrap();
        assert!(y >= prev_y);
        assert_eq!(f, 1.0);
        assert_eq!(y + h, track);
    }

    #[test]
    fn scrolling_up_never_moves_thumb_down_when_content_changes() {
        let (view, track) = (px(600.0), px(600.0));
        let mut content = px(90_000.0);
        let mut offset = px(40_000.0);
        let (y0, h0, f0) = thumb_step(None, px(0.0), offset, content, view, track, None).unwrap();
        let mut prev = Some((f0, y0, h0, track));
        let mut prev_y = y0;

        for i in 0..100 {
            let delta = px(-50.0);
            offset += delta;
            content += if i % 2 == 0 { px(400.0) } else { px(-200.0) };
            let (y, h, f) = thumb_step(prev, delta, offset, content, view, track, None).unwrap();
            assert!(y <= prev_y, "step {i}: thumb moved down {prev_y:?} -> {y:?}");
            prev = Some((f, y, h, track));
            prev_y = y;
        }
        let (y, _, f) = thumb_step(prev, -offset, px(0.0), content, view, track, None).unwrap();
        assert_eq!(f, 0.0);
        assert_eq!(y, px(0.0));
    }

    #[test]
    fn a_track_lower_than_the_least_thumb_is_all_thumb() {
        let (view, track) = (px(24.0), px(20.0));
        let mut prev = None;
        for offset in [px(0.0), px(300.0), px(150.0), px(976.0), px(0.0)] {
            let (y, h, f) = thumb_step(prev, -offset, px(976.0), px(1_000.0), view, track, None).unwrap();
            assert_eq!((y, h), (px(0.0), track));
            prev = Some((f, y, h, track));
        }
        // And one that was drawn on a longer track.
        let tall = Some((0.5, px(100.0), px(40.0), px(240.0)));
        let (y, h, _) = thumb_step(tall, px(-500.0), px(976.0), px(1_000.0), view, track, None).unwrap();
        assert_eq!((y, h), (px(0.0), track));
    }

    #[test]
    fn stationary_thumb_does_not_jump_during_idle_remeasure() {
        let (view, track) = (px(600.0), px(600.0));
        let (y0, h0, f0) = thumb_step(None, px(0.0), px(20_000.0), px(80_000.0), view, track, None).unwrap();
        let (y1, h1, f1) = thumb_step(
            Some((f0, y0, h0, track)),
            px(0.0),
            px(22_000.0),
            px(110_000.0),
            view,
            track,
            None,
        )
        .unwrap();
        assert_eq!((y1, h1, f1), (y0, h0, f0));
    }

    #[test]
    fn stationary_thumb_holds_near_bottom_when_estimate_shrinks() {
        let (view, track) = (px(600.0), px(600.0));
        let (y0, h0, f0) = thumb_step(None, px(0.0), px(9_000.0), px(10_000.0), view, track, None).unwrap();
        let (y1, h1, f1) = thumb_step(
            Some((f0, y0, h0, track)),
            px(0.0),
            px(9_000.0),
            px(9_400.0),
            view,
            track,
            None,
        )
        .unwrap();
        assert_eq!((y1, h1, f1), (y0, h0, f0));
    }

    #[test]
    fn tone_tween_settles_to_idle_and_stops_animating() {
        use crate::motion::{EASE, FrameTick, Tween, mix_number};
        use std::time::Duration;

        let period = Duration::from_micros(16_667);
        let mut tween = Tween::new(0.0f32);
        assert!(tween.settled(0.0));
        assert!(!tween.settled(1.0));

        let mut running = true;
        let mut val = 0.0f32;
        for seq in 1..=30u64 {
            let tick = FrameTick { seq, time: period.mul_f64(seq as f64), period };
            let (v, r) = tween.sample(1.0, tick, (super::TONE_FADE, EASE), mix_number, || "sb".into());
            val = v;
            running = r;
            if !running {
                break;
            }
        }
        assert!(!running);
        assert_eq!(val, 1.0);
        assert!(tween.settled(1.0));
    }

    #[test]
    fn cancel_clears_the_held_state() {
        let sb = super::Scrollbar::default();
        sb.held.set(held(0.5));
        let list = gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.0));
        sb.cancel(&list);
        assert!(sb.held.get().is_none());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn replace_item_height_hints_keeps_held_place_and_pending_reveal() {
        use gpui::{Context, IntoElement, ListAlignment, ListState, Render, Styled, Window, div, list, size};

        struct ListView {
            list: ListState,
        }

        impl Render for ListView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                list(self.list.clone(), |_, _, _| div().w_full().h(px(30.0)).into_any_element()).size_full()
            }
        }

        let mut cx = gpui::TestAppContext::single();
        let (view, vcx) = cx.add_window_view(|_, _| {
            let state = super::with_item_height_hints(
                ListState::new(40, ListAlignment::Top, px(0.0)),
                vec![px(20.0); 40],
            );
            ListView { list: state }
        });
        vcx.simulate_resize(size(px(400.0), px(200.0)));
        vcx.update(|w, cx| {
            w.activate_window();
            w.draw(cx).clear(cx);
        });

        let state = view.read_with(vcx, |v, _| v.list.clone());
        // The held place is halfway down an unmeasured row. Both its
        // prefix and the height of the row itself change before the reveal.
        let held_row = 14;
        let expected = vcx.update(|w, cx| {
            super::replace_item_height_hints(&state, Some(px(400.0)), vec![px(20.0); 40]);
            view.update(cx, |_, cx| cx.notify());
            w.draw(cx).clear(cx);
            let vp = state.viewport_bounds();
            assert!(!state.is_item_measured(held_row));
            let (y, h) = state.item_span(held_row).unwrap();
            assert_eq!(h, px(20.0));
            let before = y - vp.top() + h * 0.5;
            state.hold_place_at(before);
            assert!((state.held_offset().unwrap() - before).abs() <= px(1.0));
            state.scroll_to_reveal_measured_item(30);
            let mut heights = vec![px(36.0); 40];
            heights[held_row] = px(42.0);
            super::replace_item_height_hints(&state, Some(px(400.0)), heights);
            let expected = px(36.0 * held_row as f32 + 21.0);
            assert!(expected > before + px(40.0));
            let held = state.held_offset().expect("held place after replacement");
            assert!((held - expected).abs() <= px(1.0), "held {held:?}, expected {expected:?}");
            view.update(cx, |_, cx| cx.notify());
            w.draw(cx).clear(cx);
            expected
        });
        vcx.update(|_, _| {
            let held = state.held_offset().expect("held place after drawing");
            assert!((held - expected).abs() <= px(1.0), "held {held:?}, expected {expected:?}");
            assert!(!state.is_item_measured(held_row));
            let vp = state.viewport_bounds();
            assert!(state.laid_out_item_range().contains(&30));
            let b30 = state.bounds_for_item(30).expect("pending reveal must survive replacing hints");
            assert!(
                b30.top() >= vp.top() - px(0.5) && b30.bottom() <= vp.bottom() + px(0.5),
                "revealed item 30 must lie inside viewport: item={b30:?} vp={vp:?}"
            );
            state.scroll_to_held_place();
            let top = state.logical_scroll_top();
            assert_eq!(top.item_ix, held_row);
            assert!((top.offset_in_item - px(21.0)).abs() <= px(1.0));
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn width_change_keeps_hints_only_for_matching_layout() {
        use gpui::{Context, IntoElement, ListAlignment, ListState, ParentElement, Render, Styled, Window, canvas, div, list, size};

        struct ListView {
            list: ListState,
            width: f32,
            hints: Option<(f32, f32)>,
        }

        impl Render for ListView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let state = self.list.clone();
                let hints = self.hints.take();
                div().size_full().child(div().relative().w(px(self.width)).h_full()
                    .child(canvas(move |_, _, _| {
                        if let Some((width, height)) = hints {
                            super::replace_item_height_hints(&state, Some(px(width)), vec![px(height); 40]);
                        }
                    }, |_, _, _, _| {}).absolute().size_full())
                    .child(list(self.list.clone(), |_, _, _| div().w_full().h(px(30.0)).into_any_element()).size_full()))
            }
        }

        let mut cx = gpui::TestAppContext::single();
        let (view, vcx) = cx.add_window_view(|_, _| {
            let state = ListState::new(40, ListAlignment::Top, px(0.0))
                .measure_in_idle_frames()
                .with_item_height_hints(vec![px(20.0); 40]);
            state.pause_idle_measure(true);
            ListView { list: state, width: 400.0, hints: None }
        });
        vcx.simulate_resize(size(px(400.0), px(200.0)));
        vcx.update(|w, cx| {
            w.activate_window();
            w.draw(cx).clear(cx);
        });

        let state = view.read_with(vcx, |v, _| v.list.clone());
        vcx.update(|w, cx| {
            super::replace_item_height_hints(&state, Some(px(400.0)), vec![px(20.0); 40]);
            w.refresh();
            w.draw(cx).clear(cx);
        });
        assert_eq!(state.item_span(35).unwrap().1, px(20.0));
        assert!(!state.is_item_measured(35));
        // Plain remeasure() leaves all rows unmeasured without matching width: width change must drop hints.
        view.update(vcx, |view, cx| {
            state.remeasure();
            view.width = 300.0;
            cx.notify();
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        vcx.update(|_, _| {
            assert!(state.item_span(35).is_none(), "plain remeasure + width change must drop stale hints");
        });

        // Hints supplied for the exact new width (320) must stay on resize from 300 to 320.
        view.update(vcx, |view, cx| {
            view.width = 320.0;
            view.hints = Some((320.0, 42.0));
            cx.notify();
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert_eq!(state.viewport_bounds().size.width, px(320.0));
        vcx.update(|_, _| {
            assert!(!state.is_item_measured(35));
            assert_eq!(state.item_span(35).map(|(_, h)| h), Some(px(42.0)), "matching width hints must stay");
        });

        vcx.update(|w, cx| {
            state.scroll_to(gpui::ListOffset { item_ix: 35, offset_in_item: px(0.0) });
            w.refresh();
            w.draw(cx).clear(cx);
            assert_eq!(state.bounds_for_item(35).unwrap().size.height, px(30.0));
            state.scroll_to(gpui::ListOffset::default());
            w.refresh();
            w.draw(cx).clear(cx);
        });

        // Hints supplied for another width (350) must be dropped on resize to 280.
        view.update(vcx, |view, cx| {
            view.width = 280.0;
            view.hints = Some((350.0, 55.0));
            cx.notify();
        });
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        assert_eq!(state.viewport_bounds().size.width, px(280.0));
        vcx.update(|_, _| {
            assert!(state.item_span(35).is_none(), "mismatched width hints must be dropped on width change");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn replace_item_height_hints_preserves_pending_upward_scroll() {
        use gpui::{Context, IntoElement, ListAlignment, ListOffset, ListState, Render, Styled, Window, div, list, size};

        struct ListView {
            list: ListState,
        }

        impl Render for ListView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                list(self.list.clone(), |_, _, _| div().w_full().h(px(40.0)).into_any_element()).size_full()
            }
        }

        let mut cx = gpui::TestAppContext::single();
        let (view, vcx) = cx.add_window_view(|_, _| {
            let state = ListState::new(40, ListAlignment::Top, px(0.0));
            ListView { list: state }
        });
        vcx.simulate_resize(size(px(400.0), px(200.0)));
        vcx.update(|w, cx| {
            w.activate_window();
            w.draw(cx).clear(cx);
        });

        let state = view.read_with(vcx, |v, _| v.list.clone());
        vcx.update(|w, cx| {
            state.reset(40);
            state.scroll_to(ListOffset { item_ix: 20, offset_in_item: px(0.0) });
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.update(|w, cx| {
            // Scroll upward across unmeasured rows above item 20, setting PendingScroll::Above.
            assert!(state.is_item_measured(20) && !state.is_item_measured(19));
            state.scroll_by(px(-80.0));
            super::replace_item_height_hints(&state, Some(px(400.0)), vec![px(40.0); 40]);
            w.refresh();
            w.draw(cx).clear(cx);
        });
        vcx.update(|_, _| {
            let top = state.logical_scroll_top();
            assert_eq!(top, ListOffset { item_ix: 18, offset_in_item: px(0.0) }, "pending upward scroll of 80px must land at item 18, got {top:?}");
        });
    }
}
