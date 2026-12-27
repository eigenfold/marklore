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
use std::time::{Duration, Instant};

use crate::motion::{self, Tween};
use crate::smooth_scroll::{Place, SmoothScroller};

use gpui::{
    App, Bounds, Context, DispatchPhase, EntityId, HitboxBehavior, Hsla, IntoElement, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderOnce, Styled, Task,
    Window, canvas, fill, point, px, size,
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

/// How far beyond the viewport `ListState` lays out items when not dragging the thumb.
/// The pane now includes the former toolbar band, so reserve less offscreen space.
pub(crate) const OVERDRAW: f32 = 720.0;

/// Re-aims left before taking the current estimate as settled.
const TRIES: u8 = 8;
/// How long the pointer rests before the page is aimed again.
pub(crate) const REST: Duration = Duration::from_millis(80);

/// A thumb being dragged, taken hold of where it is or brought to the pointer
/// by a press beside it. It stays under the pointer, and the page follows it:
/// unmeasured rows count at the average height, so the estimated length changes
/// as they come on screen, and the page is aimed again until it sits where the
/// thumb says.
#[derive(Clone, Copy)]
struct Grab {
    /// Pointer offset into the thumb.
    dy: Pixels,
    /// Thumb height at the press.
    h: Pixels,
    /// Where the thumb is, 0 (top) to 1 (end).
    f: f32,
    /// Where the thumb was at the press, as `f`: rows measured since it last
    /// moved may have set it apart from the page, which goes on from `start`.
    thumb: f32,
    /// Where the page was at the press. A press beside the thumb takes hold of
    /// both at the top.
    start: Place,
    /// The pointer's height at the last press or move: only up and down count.
    y: Pixels,
    /// Re-aims left before the estimate is taken as it is.
    tries: u8,
    /// The last move.
    moved: Instant,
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

    /// With the scroll offset of `start` as the rows known now give it, the
    /// page being at `offset`. In a list with other rows than at the press the
    /// drag goes on from where it is.
    fn started(self, list: &ListState, offset: Pixels) -> (Self, Pixels) {
        match self.start.passed(list) {
            Some(passed) => (self, offset - passed),
            None => (Self { thumb: self.f, start: Place::here(list), ..self }, offset),
        }
    }

    /// The place the thumb asks for, which [`aim`] puts `by` from `start`: at
    /// either end of the track that end of the page, whatever its estimate.
    fn place(&self, by: Pixels, list: &ListState) -> Place {
        if self.f <= 0.0 {
            Place::top(list)
        } else if self.f >= 1.0 {
            Place::end(list)
        } else {
            self.start.moved(by)
        }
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
    /// Single pending REST re-aim timer (cancelled/replaced on re-arm or drag end).
    rest_task: Cell<Option<Task<()>>>,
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
            rest_task: Cell::new(None),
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
        self.rest_task.set(None);
        let held = self.held.take().is_some();
        if held {
            set_overdraw(list, px(OVERDRAW));
            self.cancels.set(self.cancels.get().wrapping_add(1));
        }
        held
    }

    /// The held thumb goes to the pointer at `y` on the track of `bounds`, as
    /// far as the track goes, and the page springs after it (Electron's
    /// scrollbar motion).
    fn follow(
        self: &Rc<Self>,
        g: Grab,
        y: Pixels,
        bounds: Bounds<Pixels>,
        list: &ListState,
        smooth: &Rc<SmoothScroller>,
        view_id: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (offset, content, view) = estimated_metrics(list);
        let (g, start) = g.started(list, offset);
        let g = Grab { f: g.under(y, bounds), y, tries: TRIES, moved: Instant::now(), ..g };
        let to = aim(g.f, (g.thumb, start), content, view);
        smooth.scroll_to_drag(g.place(to - start, list), window, cx);
        self.held.set(Some(Grab { glide: smooth.generation(), ..g }));
        cx.notify(view_id);
        // A frame once the pointer rests, to aim the page again.
        let sb = self.clone();
        let task = window.spawn(cx, async move |cx| {
            cx.background_executor().timer(REST).await;
            let _ = cx.update(|_, cx| {
                sb.rest_task.set(None);
                if sb.held.get().is_some_and(|g| g.down) {
                    cx.notify(view_id);
                }
            });
        });
        self.rest_task.set(Some(task));
    }

    /// The button went up: the page settles where the thumb was left.
    fn let_go(&self, g: Grab, list: &ListState, smooth: &SmoothScroller) {
        self.rest_task.set(None);
        if smooth.is_animating() || at_an_end(g.f) {
            self.held.set(Some(Grab { down: false, ..g }));
        } else {
            self.held.set(None);
            set_overdraw(list, px(OVERDRAW));
        }
    }

    /// Last computed thumb `(top, height, fraction)` and track center `x`, if overflowing.
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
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
        self.held.set(Some(Grab {
            dy: px(0.0),
            h: px(40.0),
            f: 0.5,
            thumb: 0.0,
            start: Place::top(list),
            y: px(0.0),
            tries: TRIES,
            moved: Instant::now(),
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
                let animating = following.is_animating();
                if animating && grab.is_some_and(|g| !g.down) {
                    // The glide may end without a scroll that draws this again.
                    window.on_next_frame(move |_, cx| cx.notify(view_id));
                }
                // While the page springs after the thumb it is short of the
                // aim on purpose: check the aim once it has settled.
                if let Some(g) = grab.filter(|_| !animating) {
                    let (g, start) = g.started(&list, offset);
                    if let Some(to) = reaim(&g, start, offset, content, view, Instant::now()) {
                        sb.held.set(Some(Grab { tries: g.tries - 1, ..g }));
                        g.place(to - start, &list).go(&list);
                        let scrolled_view = following.scrolled_view_id();
                        window.on_next_frame(move |_, cx| {
                            cx.notify(view_id);
                            if let Some(v) = scrolled_view {
                                cx.notify(v);
                            }
                        });
                    } else if !g.down {
                        // Let go and settled: the estimate has the thumb again.
                        sb.held.set(None);
                        set_overdraw(&list, px(OVERDRAW));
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
                    sb.rest_task.set(None);
                    if sb.held.take().is_some() {
                        set_overdraw(&list2, px(OVERDRAW));
                    }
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
                        smooth.cancel();
                        sb.rest_task.set(None);
                        set_overdraw(&list, px(0.0));
                        let on_thumb = ev.position.y >= top && ev.position.y <= top + h;
                        let mut g = Grab {
                            // Beside the thumb: its middle comes to the pointer.
                            dy: if on_thumb { ev.position.y - top } else { h * 0.5 },
                            h,
                            f,
                            thumb: 0.0,
                            start: Place::top(&list),
                            y: ev.position.y,
                            // Nothing to aim at before the thumb moves.
                            tries: 0,
                            moved: Instant::now(),
                            down: true,
                            glide: smooth.generation(),
                        };
                        if on_thumb {
                            // As a move back to this point will count it.
                            g.thumb = g.under(ev.position.y, bounds);
                            g.start = Place::here(&list);
                            sb.held.set(Some(g));
                            cx.notify(view_id);
                        } else {
                            sb.follow(g, ev.position.y, bounds, &list, &smooth, view_id, window, cx);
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
                                    sb.follow(g, ev.position.y, bounds, &list, &smooth, view_id, window, cx);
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
    let h_target = (track * (view / content)).max(px(MIN_H)).min(track);
    let h = match prev {
        Some((_, prev_y, prev_h, prev_track))
            if (f32::from(prev_track) - f32::from(track)).abs() <= 0.5 =>
        {
            if delta > px(0.0) && f > 0.0 && (track - h_target) * f < prev_y {
                (track - prev_y / f).clamp(px(MIN_H), h_target)
            } else if delta < px(0.0) && f > 0.0 && (track - h_target) * f > prev_y {
                (track - prev_y / f).clamp(h_target, track)
            } else if delta == px(0.0) {
                prev_h.clamp(px(MIN_H), track)
            } else {
                h_target
            }
        }
        _ => h_target,
    };
    Some(((track - h) * f, h, f))
}

/// Whether a thumb at `f` is at either end of its track.
fn at_an_end(f: f32) -> bool {
    f <= 0.0 || f >= 1.0
}

/// The scroll offset a thumb at `f` puts the page at in `content`, both having
/// started `from` where they were at the press, the page at the offset its
/// place then has now: top is top, and the end is the real end, which the
/// estimate may put short of it.
fn aim(f: f32, from: (f32, Pixels), content: Pixels, view: Pixels) -> Pixels {
    let (thumb, start) = from;
    if f <= 0.0 {
        px(0.0)
    } else if f >= 1.0 {
        px(f32::MAX)
    } else if f < thumb {
        start * (f / thumb)
    } else {
        start + ((content - view).max(px(0.0)) - start) * ((f - thumb) / (1.0 - thumb))
    }
}

/// Whether the page has drifted from a held thumb (the estimate changed).
fn drifted(g: &Grab, start: Pixels, offset: Pixels, content: Pixels, view: Pixels) -> bool {
    let to = aim(g.f, (g.thumb, start), content, view).min((content - view).max(px(0.0)));
    g.tries > 0 && (offset - to).abs() > px(0.5)
}

/// Whether something else has scrolled the page since the thumb was taken
/// hold of: a wheel turn or a jump starts a new `glide`, while the thumb is
/// held as after it was let go. Once let go at either end, keys and a search
/// in the source move the list itself, here seen as a `delta` away from that
/// end (`None`: the list was filled anew). The page is then theirs, and the
/// thumb follows it.
fn scrolled_since(g: &Grab, glide: u64, delta: Option<Pixels>) -> bool {
    let away = |d: Pixels| if g.f >= 1.0 { d < px(-0.5) } else { d > px(0.5) };
    glide != g.glide || !g.down && at_an_end(g.f) && delta.is_none_or(away)
}

/// Where to aim the page again at `now`, if anywhere: not while the pointer
/// is moving (its moves aim the page). Once let go the page stays where it
/// came to rest, but a thumb left at either end means that end, whatever is
/// measured there.
fn reaim(
    g: &Grab,
    start: Pixels,
    offset: Pixels,
    content: Pixels,
    view: Pixels,
    now: Instant,
) -> Option<Pixels> {
    let due = if g.down { now.duration_since(g.moved) >= REST } else { at_an_end(g.f) };
    (due && drifted(g, start, offset, content, view)).then(|| aim(g.f, (g.thumb, start), content, view))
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

fn scroll_delta_from(
    list: &ListState,
    prev: gpui::ListOffset,
    prev_gen: u64,
) -> (Option<Pixels>, gpui::ListOffset, u64) {
    list.scroll_delta_from(prev, prev_gen)
}

#[cfg(test)]
mod tests {
    use super::{Grab, Place, REST, TRIES, advance_fraction, aim, drifted, reaim, scrolled_since, thumb, thumb_step};
    use gpui::px;
    use std::time::Instant;

    fn held(f: f32) -> Option<Grab> {
        Some(Grab {
            dy: px(0.0),
            h: px(40.0),
            f,
            thumb: 0.0,
            start: Place::default(),
            y: px(0.0),
            tries: TRIES,
            moved: Instant::now(),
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

    #[test]
    fn a_held_thumb_takes_the_page_with_it() {
        let view = px(600.0);
        let top = px(0.0);
        assert_eq!(aim(1.0, (0.0, top), px(10_000.0), view), px(f32::MAX));
        assert_eq!(aim(0.5, (0.0, top), px(10_600.0), view), px(5_000.0));
        let g = held(0.5).unwrap();
        assert!(drifted(&g, top, px(5_000.0), px(4_600.0), view));
        assert!(!drifted(&g, top, px(2_000.0), px(4_600.0), view));
        assert!(drifted(&held(1.0).unwrap(), top, px(3_900.0), px(4_600.0), view), "short of the end");
        assert!(!drifted(&held(1.0).unwrap(), top, px(4_000.0), px(4_600.0), view), "at the end");
        assert!(!drifted(&Grab { tries: 0, ..g }, top, px(5_000.0), px(4_600.0), view));
    }

    /// Rows measured since have set the thumb and the page apart.
    #[test]
    fn a_thumb_taken_hold_of_moves_the_page_from_where_it_is() {
        let (content, view) = (px(10_600.0), px(600.0));
        let start = px(5_000.0);
        let from = (0.25, start);
        assert_eq!(aim(0.25, from, content, view), px(5_000.0), "not moved yet");
        assert_eq!(aim(0.125, from, content, view), px(2_500.0));
        assert_eq!(aim(0.0, from, content, view), px(0.0), "the top");
        assert_eq!(aim(0.625, from, content, view), px(7_500.0));
        assert_eq!(aim(1.0, from, content, view), px(f32::MAX), "the end");
        let g = Grab { thumb: 0.25, ..held(0.25).unwrap() };
        assert_eq!(reaim(&g, start, px(5_000.0), content, view, g.moved + REST), None, "where it is");
        let pressed = Grab { tries: 0, ..held(0.25).unwrap() };
        assert_eq!(reaim(&pressed, px(0.0), px(5_000.0), content, view, g.moved + REST), None, "not moved");
    }

    /// Pressed 20000 px down a page of 80000; until it moves, idle frames find
    /// 2000 px more above it and 28000 below.
    #[test]
    fn a_small_move_goes_its_way_whatever_was_measured_since_the_press() {
        let (view, content, start) = (px(600.0), px(110_000.0), px(22_000.0));
        let pressed = px(20_000.0) / (px(80_000.0) - view);
        let at = |f: f32| aim(f, (pressed, start), content, view);
        assert_eq!(at(pressed), start, "back where it was pressed");
        assert!(at(pressed - 0.001) < start && at(pressed - 0.001) > start - px(200.0), "{:?}", at(pressed - 0.001));
        assert!(at(pressed + 0.001) > start && at(pressed + 0.001) < start + px(200.0), "{:?}", at(pressed + 0.001));
    }

    #[test]
    fn the_page_is_aimed_again_only_at_rest() {
        let view = px(600.0);
        let g = held(0.5).unwrap();
        let (offset, content) = (px(5_000.0), px(4_600.0));
        let top = px(0.0);
        assert_eq!(reaim(&g, top, offset, content, view, g.moved), None, "moving");
        assert_eq!(reaim(&g, top, offset, content, view, g.moved + REST), Some(px(2_000.0)), "resting");
        assert_eq!(
            reaim(&Grab { down: false, ..g }, top, offset, content, view, g.moved),
            None,
            "let go never re-aims"
        );
        assert_eq!(reaim(&g, top, px(2_000.0), content, view, g.moved + REST), None, "already there");
    }

    #[test]
    fn a_thumb_let_go_at_the_end_takes_the_page_to_the_real_end() {
        let view = px(600.0);
        let (offset, content) = (px(9_000.0), px(10_000.0));
        let (top, end) = (px(0.0), Some(px(f32::MAX)));
        let down = held(1.0).unwrap();
        let up = Grab { down: false, ..down };
        assert_eq!(reaim(&down, top, offset, content, view, down.moved), None, "moving");
        assert_eq!(reaim(&down, top, offset, content, view, down.moved + REST), end, "resting");
        assert_eq!(reaim(&up, top, offset, content, view, up.moved), end, "let go");
        assert_eq!(reaim(&up, top, content - view, content, view, up.moved), None, "already there");
        assert_eq!(reaim(&Grab { tries: 0, ..up }, top, offset, content, view, up.moved), None);
    }

    /// Taken hold of 200 px down and brought to the top, 100 px short of it.
    #[test]
    fn a_thumb_let_go_at_the_top_takes_the_page_to_the_real_top() {
        let (content, view) = (px(4_100.0), px(300.0));
        let up = Grab { thumb: 0.05, down: false, ..held(0.0).unwrap() };
        assert_eq!(reaim(&up, px(300.0), px(100.0), content, view, up.moved), Some(px(0.0)));
        assert_eq!(reaim(&up, px(300.0), px(0.0), content, view, up.moved), None, "already there");
        // Taken hold of again up there, while the page is still on its way.
        assert_eq!(aim(0.0, (0.0, px(300.0)), content, view), px(0.0));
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
    fn cancel_clears_rest_task_and_held_state() {
        let sb = super::Scrollbar::default();
        sb.held.set(held(0.5));
        let list = gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.0));
        sb.cancel(&list);
        assert!(sb.held.get().is_none());
        assert!(sb.rest_task.take().is_none());
    }
}
