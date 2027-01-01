// Copyright (c) 2026 1keep contributors (gpui-motion, MIT OR Apache-2.0)
// Copyright (c) 2026 Ely GPUI Component contributors (Ely-GPUI-Components, MIT)
// Copy-adapted from gpui-motion/integrations/gpui-kit/src/scroll_native.rs
// and Ely-GPUI-Components/crates/ely-core/src/layout/scroll.rs.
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

//! Smooth scrolling for `ListState`, stepped once per frame as Electron's
//! reader does (`src/smooth-scroll.js`, setting "触控板、滚轮与滚动条"):
//! wheel notches, PageUp/PageDown and large caret reveals
//! glide on a critically damped spring (tau 70 ms on the first notch;
//! once a same-direction notch train establishes an interval, `aim` ramps at
//! the tracked notch rate and the spring tightens to tau 25 ms so the start
//! stays crisp while steady notches glide without pulses); precision-touchpad
//! input, which arrives about every 8 ms out of step with the display, is
//! collected and followed by exponential smoothing (tau 34 ms), with an 80 ms
//! stickiness window so trailing `Lines` deltas from touchpad inertia are
//! kept on `Touchpad` and device switches preserve position and velocity.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Bounds, DispatchPhase, Div, ElementId, Entity, EntityId, ListOffset, ListState, Pixels,
    ScrollHandle, Size, Stateful, WeakEntity, Window, point, px,
};

use crate::editor::Editor;
use crate::scrollbar::{at_an_end, estimated_metrics, scroll_to_estimated};
use crate::tabbar_ext::{TabStripGlide, TabWheelAction, classify_tab_wheel, tab_glide_instant};

/// How a glide follows its target, as Electron's `MOTION` table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// Exponential smoothing, tau 34 ms: dense touchpad input.
    Touchpad,
    /// Critically damped spring, tau 70 ms on a single notch; steady notch
    /// trains track the notch rate via a ramping `aim` with tau 25 ms so the
    /// start stays crisp while steady scrolling has minimal ripple.
    Wheel,
    /// Exponential smoothing, tau 34 ms: the caret moved past the edge of
    /// the view (arrows, typing). Electron jumps there at once; the gate
    /// follows it as it follows the touchpad.
    Caret,
    /// Critically damped spring, tau 30 ms: the page follows a held
    /// scrollbar thumb (Electron's `scrollbar` motion).
    Drag,
}

impl Motion {
    fn tau_ms(self) -> f64 {
        match self {
            Motion::Touchpad | Motion::Caret => 34.0,
            Motion::Wheel => 70.0,
            Motion::Drag => 30.0,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Motion::Touchpad => "touchpad",
            Motion::Wheel => "wheel",
            Motion::Caret => "caret",
            Motion::Drag => "drag",
        }
    }
}

const WHEEL_TRAIN_TAU_MS: f64 = 25.0;
const WHEEL_TRAIN_MAX_GAP_MS: f64 = 300.0;
const WHEEL_TRAIN_GAP_ALPHA: f64 = 0.2;
const WHEEL_TRAIN_RATE_ALPHA: f64 = 0.4;
const WHEEL_TRAIN_HEADROOM: f64 = 1.15;
const TOUCHPAD_STICKY_MS: u64 = 80;
/// Upper bound on one frame's elapsed time (ms) for frame-stepped scroll and drag motion.
pub(crate) const MAX_FRAME_DT_MS: f64 = 64.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GlideEpoch {
    global: u64,
    window: u64,
}

#[derive(Default)]
struct WindowGlides {
    ended: u64,
    active_touchpad: usize,
}

#[derive(Default)]
struct GestureAxis {
    scroll: gpui::OngoingScroll,
    /// What the event being dispatched came to; forgotten when it is done.
    this_event: Option<gpui::Point<Pixels>>,
}

thread_local! {
    static LAST_TOUCHPAD_PIXELS: Cell<Option<Instant>> = const { Cell::new(None) };
    static GLOBAL_GLIDES_RESET: Cell<u64> = const { Cell::new(0) };
    static WINDOW_GLIDES: RefCell<std::collections::HashMap<Option<gpui::WindowId>, WindowGlides>> =
        RefCell::new(std::collections::HashMap::new());
    static WINDOW_GESTURE_AXIS: RefCell<std::collections::HashMap<gpui::WindowId, GestureAxis>> =
        RefCell::new(std::collections::HashMap::new());
    static VIEW_SCROLL_EPOCHS: RefCell<std::collections::HashMap<EntityId, u64>> =
        RefCell::new(std::collections::HashMap::new());
}

/// One running touchpad glide in `window`.
pub(crate) struct TouchpadGlideGuard {
    window: Option<gpui::WindowId>,
    born: GlideEpoch,
}

impl TouchpadGlideGuard {
    pub(crate) fn acquire(window: Option<gpui::WindowId>) -> Self {
        let born = glides_ended(window);
        WINDOW_GLIDES.with(|m| {
            let mut m = m.borrow_mut();
            let g = m.entry(window).or_default();
            g.active_touchpad = g.active_touchpad.saturating_add(1);
        });
        Self { window, born }
    }
}

impl Drop for TouchpadGlideGuard {
    fn drop(&mut self) {
        if self.born == glides_ended(self.window) {
            WINDOW_GLIDES.with(|m| {
                if let Some(g) = m.borrow_mut().get_mut(&self.window) {
                    g.active_touchpad = g.active_touchpad.saturating_sub(1);
                }
            });
        }
    }
}

/// A glide started by hand in `window` belongs to the value this had then, and
/// is over once it has another.
pub(crate) fn glides_ended(window: Option<gpui::WindowId>) -> GlideEpoch {
    let global = GLOBAL_GLIDES_RESET.with(Cell::get);
    let win = WINDOW_GLIDES.with(|m| m.borrow().get(&window).map_or(0, |g| g.ended));
    GlideEpoch { global, window: win }
}

/// A window hidden or minimised draws no frames: no glide in it goes on, and
/// none in it counts as a running touchpad glide any more. Other windows keep theirs.
pub(crate) fn end_glides_when_hidden(window: &Window) {
    let wid = window.window_handle().window_id();
    window
        .observe_window_visibility(move |visibility, _, _| {
            if !visibility.is_visible() {
                end_hand_glides_for(wid);
            }
        })
        .detach();
}

fn end_hand_glides_for(window: gpui::WindowId) {
    WINDOW_GLIDES.with(|m| {
        let mut m = m.borrow_mut();
        let g = m.entry(Some(window)).or_default();
        g.ended = g.ended.wrapping_add(1);
        g.active_touchpad = 0;
    });
    WINDOW_GESTURE_AXIS.with(|m| {
        m.borrow_mut().remove(&window);
    });
}

fn is_touchpad_gliding() -> bool {
    WINDOW_GLIDES.with(|m| m.borrow().values().any(|g| g.active_touchpad > 0))
}

fn record_touchpad_pixels(now: Instant) {
    LAST_TOUCHPAD_PIXELS.with(|slot| slot.set(Some(now)));
}

fn is_touchpad_sticky(now: Instant) -> bool {
    LAST_TOUCHPAD_PIXELS.with(|slot| {
        slot.get().is_some_and(|t| {
            now.checked_duration_since(t)
                .is_some_and(|d| d <= Duration::from_millis(TOUCHPAD_STICKY_MS))
        })
    })
}

pub(crate) fn view_scroll_epoch(view: EntityId) -> u64 {
    VIEW_SCROLL_EPOCHS.with(|m| m.borrow().get(&view).copied().unwrap_or(0))
}

/// Counts a movement of `view`. The count goes with the view.
pub(crate) fn note_view_scroll(view: EntityId, cx: &mut App) {
    let first = VIEW_SCROLL_EPOCHS.with(|m| {
        let mut m = m.borrow_mut();
        let first = !m.contains_key(&view);
        let e = m.entry(view).or_insert(0);
        *e = e.wrapping_add(1);
        first
    });
    if first {
        cx.on_entity_release(view, move |_| {
            VIEW_SCROLL_EPOCHS.with(|m| m.borrow_mut().remove(&view));
        })
        .detach();
    }
}

/// Calls `then` once the event at hand has been handled, if `view` itself
/// moved on it. For whoever closes something over that view: scrolling another
/// surface, or a wheel that moved nothing, leaves it open.
pub(crate) fn after_own_move(
    view: EntityId,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let before = view_scroll_epoch(view);
    window.defer(cx, move |window, cx| {
        if view_scroll_epoch(view) != before {
            then(window, cx);
        }
    });
}

/// Whether a wheel event was consumed (`used`) and whether it actually moved
/// or started moving its scroll target (`moved`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WheelOutcome {
    pub(crate) used: bool,
    pub(crate) moved: bool,
}

impl WheelOutcome {
    pub(crate) const IGNORED: Self = Self { used: false, moved: false };
    pub(crate) const MOVED: Self = Self { used: true, moved: true };

    /// What moves nothing at an end is still used while a glide there runs out.
    fn of(was_gliding: bool, moved: bool) -> Self {
        Self { used: moved || was_gliding, moved }
    }
}

/// Tells of a movement, once: the count of the moved view, then whoever has
/// something open over it.
fn report_move(
    outcome: WheelOutcome,
    view: Option<EntityId>,
    on_scroll: Option<&OnScrollHook>,
    window: &mut Window,
    cx: &mut App,
) {
    if !outcome.moved {
        return;
    }
    if let Some(view) = view {
        note_view_scroll(view, cx);
    }
    if let Some(tell) = on_scroll {
        tell(window, cx);
    }
}

#[cfg(test)]
pub(crate) fn clear_touchpad_memory_for_test() {
    LAST_TOUCHPAD_PIXELS.with(|slot| slot.set(None));
}

/// What earlier tests on this thread left behind: the touchpad's last event
/// and every glide counted as running. For the start of a test.
#[cfg(all(test, feature = "shot"))]
pub(crate) fn forget_glides_for_test() {
    clear_touchpad_memory_for_test();
    GLOBAL_GLIDES_RESET.with(|n| n.set(n.get().wrapping_add(1)));
    WINDOW_GLIDES.with(|m| {
        for g in m.borrow_mut().values_mut() {
            g.ended = g.ended.wrapping_add(1);
            g.active_touchpad = 0;
        }
    });
    WINDOW_GESTURE_AXIS.with(|m| m.borrow_mut().clear());
}

/// Minimal shift along the vertical axis to bring `[target_top, target_bottom]`
/// inside `[view_top + margin, view_bottom - margin]`, adapted from Ely's
/// `bring_into_view`.
pub(crate) fn bring_into_view_shift(
    target_top: Pixels,
    target_bottom: Pixels,
    view_top: Pixels,
    view_bottom: Pixels,
    margin: Pixels,
) -> Pixels {
    let first = view_top + margin;
    let last = view_bottom - margin;
    if last <= first {
        return Pixels::ZERO;
    }
    if target_top < first {
        target_top - first
    } else if target_bottom > last {
        (target_bottom - last).min(target_top - first)
    } else {
        Pixels::ZERO
    }
}

/// Change the padding folded into item zero without moving a scrolled line.
/// Items after it already anchor by item and offset, so their offsets stay put.
pub(crate) fn set_first_item_inset(list: &ListState, inset: &mut Pixels, next: Pixels) {
    if *inset == next {
        return;
    }
    let delta = next - std::mem::replace(inset, next);
    if list.item_count() == 0 {
        return;
    }
    let mut top = list.logical_scroll_top();
    list.remeasure_items(0..1);
    if top.item_ix == 0 && top.offset_in_item > px(0.0) {
        top.offset_in_item = (top.offset_in_item + delta).max(px(0.0));
        list.scroll_to(top);
    }
}

/// A page that follows a held scrollbar thumb; thumb positions are 0 (top) to
/// 1 (end). Three places stay the same while the thumb is held: the top, the
/// end, and where the page was at the press. The way between them is measured
/// anew at each move, because rows get their height as they come on screen:
/// each move goes from where the page is toward the next of the three
/// ([`way`]), so the page goes the thumb's way and reaches all three exactly.
/// The list itself holds the place of the press ([`ListState::hold_place`]).
/// Positions tell less than a step at offsets that tell no more than half
/// pixels.
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// The thumb's position that belongs to the place the list holds.
    press: f64,
    /// The thumb's position that belongs to where the page is.
    page: f64,
    /// Where the thumb is.
    to: f64,
}

impl Drag {
    /// A press that finds the page where it is now, the thumb's `thumb`.
    fn at(thumb: f64) -> Self {
        Self { press: thumb, page: thumb, to: thumb }
    }

    /// The page's scroll offset and that of the press, and how far the page
    /// goes; `None` once the list has other rows than at the press.
    fn offsets(&self, list: &ListState) -> Option<(Pixels, Pixels, Pixels)> {
        let held = list.held_offset()?;
        let (here, content, view) = estimated_metrics(list);
        let end = (content - view).max(px(0.0));
        // A press at the end is the end, whichever row was there.
        Some((here, if self.press >= 1.0 { end } else { held }, end))
    }

    /// How far the page has to go to where the thumb is.
    fn left(&self, list: &ListState) -> Option<f32> {
        let (here, press, end) = self.offsets(list)?;
        let (from, step) = way(self.to, (self.page, here), (self.press, press), end);
        Some(f32::from(from - here + step))
    }

    /// Takes the page to the place that belongs to `thumb`, a distance in
    /// pixels with `scroll`, and keeps in `page` how far it came: the list's
    /// offset may not tell the whole step, or round it up. Returns whether the
    /// list was placed without `scroll`.
    fn go(&mut self, thumb: f64, list: &ListState, scroll: impl FnOnce(f32)) -> bool {
        if at_an_end(thumb) {
            self.page = thumb;
            if thumb <= 0.0 {
                list.scroll_to(ListOffset::default());
            } else {
                list.scroll_to_end();
                list.hold_end();
            }
            return true;
        }
        let Some((here, press, end)) = self.offsets(list) else {
            return false;
        };
        let passes = passes(thumb, self.page, self.press);
        let from = if passes { self.press } else { self.page };
        let (start, step) = way(thumb, (self.page, here), (self.press, press), end);
        // Toward the press, which is still to come, a distance in pixels could
        // go past it over rows lower than estimated.
        let placed = passes || (self.press - from) * (thumb - from) > 0.0;
        if passes {
            list.scroll_to_held_place();
            apply_scroll_step(list, f32::from(step));
        } else if placed {
            scroll_to_estimated(list, here + step);
        } else {
            scroll(f32::from(step));
        }
        let went = estimated_metrics(list).0 - start;
        self.page = if step == px(0.0) { thumb } else { from + (thumb - from) * f64::from(went / step) };
        placed
    }
}

/// Whether a thumb brought from `page` to `thumb` comes by the `press`.
fn passes(thumb: f64, page: f64, press: f64) -> bool {
    thumb == press || (thumb - press) * (page - press) < 0.0
}

/// The way of a page that follows a thumb to `thumb`, from the scroll offset
/// it starts at: from the `page`, or from the `press` if the thumb passes it,
/// toward the next of the top, the press and the `end` by the share of the
/// thumb's way there. Positions are the thumb's with the offset that belongs
/// to it.
fn way(thumb: f64, page: (f64, Pixels), press: (f64, Pixels), end: Pixels) -> (Pixels, Pixels) {
    let from = if passes(thumb, page.0, press.0) { press } else { page };
    if thumb == from.0 {
        return (from.1, px(0.0));
    }
    let up = thumb < from.0;
    let next = if up && press.0 < from.0 || !up && press.0 > from.0 {
        press
    } else if up {
        (0.0, px(0.0))
    } else {
        (1.0, end)
    };
    (from.1, (next.1 - from.1) * ((thumb - from.0) / (next.0 - from.0)) as f32)
}

/// Why the frame carrying a smooth-scroll tick ran.
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only Windows tells why a frame was drawn; elsewhere it is always `Other`")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameReason {
    Paced,
    Immediate,
    Refresh,
    Other,
}

impl FrameReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Paced => "paced",
            Self::Immediate => "immediate",
            Self::Refresh => "refresh",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputKind {
    Lines,
    Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputTag {
    kind: InputKind,
    reclassified: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FrameInputs {
    lines: bool,
    pixels: bool,
    reclassified_lines: bool,
}

impl FrameInputs {
    fn record(&mut self, tag: InputTag) {
        match (tag.kind, tag.reclassified) {
            (InputKind::Pixels, _) => self.pixels = true,
            (InputKind::Lines, false) => self.lines = true,
            (InputKind::Lines, true) => self.reclassified_lines = true,
        }
    }

    fn is_empty(self) -> bool {
        !self.lines && !self.pixels && !self.reclassified_lines
    }

    fn write_to(self, out: &mut String) {
        let mut first = true;
        for (on, label) in [
            (self.pixels, "Pixels"),
            (self.lines, "Lines"),
            (self.reclassified_lines, "Lines(reclassified)"),
        ] {
            if on {
                if !first {
                    out.push('+');
                }
                out.push_str(label);
                first = false;
            }
        }
    }
}

/// Per-frame diagnostic sample kept in memory during a glide when `MARKLORE_FRAME_LOG=1`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameRecord {
    ms: f64,
    reason: FrameReason,
    motion: Motion,
    pos: f64,
    step: f64,
    target: f64,
    inputs: FrameInputs,
    present_before: u32,
    present_count: Option<u32>,
    shown_refresh: Option<u32>,
}

/// One glide, in pixels from where it started (the list holds the absolute
/// position; each frame moves it by the change of `current`).
struct State {
    active: bool,
    /// The `RevealRequest::id` that started this glide, if any.
    reveal_id: Option<u64>,
    /// Current glide belongs to an outline jump (must not merge with user scrolls).
    outline: bool,
    /// Direction (`-1.0`, `0.0`, `1.0`) of an active outline glide so live retargets never reverse.
    outline_dir: f64,
    /// Monotonic counter incremented on cancel or new start.
    epoch: u64,
    /// A frame callback is queued (`Window::on_next_frame`).
    scheduled: bool,
    motion: Motion,
    /// The thumb the page follows, from its press until something else
    /// scrolls the page.
    drag: Option<Drag>,
    /// Where the list was before the last frame that moved it.
    before: Option<ListOffset>,
    current: f64,
    /// Step too small for the list's offset to represent, kept for a later frame.
    carry: f64,
    target: f64,
    /// Intermediate target that a `Wheel` notch train tracks at `wheel_rate`.
    aim: f64,
    /// px per ms.
    velocity: f64,
    /// Effective spring time constant (ms) for an active non-outline `Wheel` glide.
    wheel_tau: f64,
    /// Steady ramp speed (px/ms) of `aim` toward `target` during a notch train; 0 when stationary.
    wheel_rate: f64,
    /// Time (ms) elapsed since the previous wheel notch in the current glide.
    notch_age: f64,
    /// Smoothed interval (ms) between consecutive wheel notches in the current train.
    notch_gap: f64,
    /// Wheel/touchpad event kinds received since the previous frame tick.
    pending_inputs: FrameInputs,
    /// When the last frame's callback ran.
    last: Option<Instant>,
    /// When each frame of the current glide ran, for the log line at its end.
    frames: Vec<Instant>,
    /// Holds the active touchpad glide count of `window` while this state glides on `Motion::Touchpad`.
    touchpad_glide: Option<TouchpadGlideGuard>,
    /// Window whose glide this state belongs to (`None` in headless unit tests).
    window: Option<gpui::WindowId>,
    /// [`glides_ended`] when this glide was last aimed.
    born: GlideEpoch,
    /// Detailed per-frame records kept in memory when `MARKLORE_FRAME_LOG=1`.
    frame_log: Vec<FrameRecord>,
    /// How many refreshes each frame stepped (frame clock), for the log.
    steps: [u32; 3],
}

impl State {
    fn new() -> Self {
        Self {
            active: false,
            reveal_id: None,
            outline: false,
            outline_dir: 0.0,
            epoch: 0,
            scheduled: false,
            motion: Motion::Wheel,
            drag: None,
            before: None,
            current: 0.0,
            carry: 0.0,
            target: 0.0,
            aim: 0.0,
            velocity: 0.0,
            wheel_tau: Motion::Wheel.tau_ms(),
            wheel_rate: 0.0,
            notch_age: 0.0,
            notch_gap: 0.0,
            pending_inputs: FrameInputs::default(),
            last: None,
            frames: Vec::new(),
            touchpad_glide: None,
            window: None,
            born: GlideEpoch::default(),
            frame_log: Vec::new(),
            steps: [0; 3],
        }
    }

    fn stop(&mut self) {
        self.active = false;
        self.reveal_id = None;
        self.outline = false;
        self.outline_dir = 0.0;
        self.before = None;
        self.velocity = 0.0;
        self.current = 0.0;
        self.carry = 0.0;
        self.target = 0.0;
        self.aim = 0.0;
        self.wheel_tau = Motion::Wheel.tau_ms();
        self.wheel_rate = 0.0;
        self.notch_age = 0.0;
        self.notch_gap = 0.0;
        self.pending_inputs = FrameInputs::default();
        self.last = None;
        self.touchpad_glide = None;
        self.frame_log.clear();
    }

    /// The glide goes to a place that was asked for (a heading, a search hit,
    /// the caret), not where a hand sent it.
    fn is_jump(&self) -> bool {
        self.outline || self.reveal_id.is_some() || self.motion == Motion::Caret
    }

    /// The window was hidden while a hand's glide ran ([`end_hand_glides_for`]).
    fn outlived(&self) -> bool {
        self.active && !self.is_jump() && self.born != glides_ended(self.window)
    }

    fn stop_outlived(&mut self) -> bool {
        let outlived = self.outlived();
        if outlived {
            self.stop();
        }
        outlived
    }

    fn sync_touchpad_glide(&mut self) {
        let want = self.active && self.motion == Motion::Touchpad;
        if want && self.touchpad_glide.is_none() {
            self.touchpad_glide = Some(TouchpadGlideGuard::acquire(self.window));
        } else if !want {
            self.touchpad_glide = None;
        }
    }

    /// Reclassifies a `Lines` event arriving within `TOUCHPAD_STICKY_MS` of
    /// the last `Pixels` event as `Touchpad`, without extending the window.
    fn classify_wheel(&mut self, raw: Motion, now: Instant) -> (Motion, InputTag) {
        match raw {
            Motion::Touchpad => {
                record_touchpad_pixels(now);
                (
                    Motion::Touchpad,
                    InputTag {
                        kind: InputKind::Pixels,
                        reclassified: false,
                    },
                )
            }
            Motion::Wheel => {
                if is_touchpad_sticky(now) {
                    (
                        Motion::Touchpad,
                        InputTag {
                            kind: InputKind::Lines,
                            reclassified: true,
                        },
                    )
                } else {
                    (
                        Motion::Wheel,
                        InputTag {
                            kind: InputKind::Lines,
                            reclassified: false,
                        },
                    )
                }
            }
            other => (
                other,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: false,
                },
            ),
        }
    }

    fn note_input(&mut self, tag: InputTag) {
        self.pending_inputs.record(tag);
    }

    #[cfg(test)]
    fn by(&mut self, delta: f64, motion: Motion, min_delta: f64, max_delta: f64) {
        self.by_in(delta, motion, min_delta, max_delta, None);
    }

    /// Moves the target by `delta` (`min_delta..=max_delta` from where the
    /// list is now), as Electron's `by`: a glide under way keeps its speed.
    fn by_in(&mut self, delta: f64, motion: Motion, min_delta: f64, max_delta: f64, window: Option<gpui::WindowId>) {
        let prev_motion = self.motion;
        if self.window != window {
            self.touchpad_glide = None;
        }
        self.window = window;
        self.born = glides_ended(window);
        self.drag = None;
        self.before = None;
        // Another motion takes over from a dragged thumb where the page is:
        // what was left of the way to the thumb is not the reader's any more.
        let was_active = self.active && (prev_motion != Motion::Drag || motion == Motion::Drag);
        if !was_active {
            self.active = true;
            self.current = 0.0;
            self.carry = 0.0;
            self.target = 0.0;
            self.aim = 0.0;
            self.velocity = 0.0;
            self.wheel_tau = Motion::Wheel.tau_ms();
            self.wheel_rate = 0.0;
            self.notch_age = 0.0;
            self.notch_gap = 0.0;
            self.pending_inputs = FrameInputs::default();
            self.last = None;
            self.frames.clear();
            self.frame_log.clear();
            self.steps = [0; 3];
            present_samples();
        }
        let left = self.target - self.current;
        let wheel_to_touchpad =
            was_active && !self.outline && prev_motion == Motion::Wheel && motion == Motion::Touchpad;
        let touchpad_to_wheel =
            was_active && !self.outline && prev_motion == Motion::Touchpad && motion == Motion::Wheel;
        // A caret shift is measured from where the list is now, not from the
        // glide's target: a held arrow key re-aims the glide under way (the
        // farther of the two in one direction) rather than adding to it.
        let wanted = if motion == Motion::Caret && was_active && prev_motion == Motion::Caret
            && self.reveal_id.is_some()
        {
            delta - self.carry
        } else if motion == Motion::Caret && prev_motion == Motion::Caret {
            let from_list = left + self.carry;
            if from_list * delta > 0.0 && from_list.abs() >= delta.abs() {
                left
            } else {
                delta - self.carry
            }
        } else if motion == Motion::Drag {
            // The thumb gives where the page should be: a new aim, from
            // where the list is now.
            delta - self.carry
        } else if wheel_to_touchpad {
            // Match the running Wheel velocity in Touchpad's exponential model
            // (`(target - current) / tau_tp`) so the newest device takes over smoothly.
            self.velocity * Motion::Touchpad.tau_ms() + delta
        } else if touchpad_to_wheel && left * delta < 0.0 {
            delta - self.carry
        } else {
            left + delta
        };
        self.motion = motion;
        let lo = min_delta - self.carry;
        let hi = (max_delta - self.carry).max(lo);
        let remaining = wanted.clamp(lo, hi);
        self.target = self.current + remaining;
        if remaining + self.carry == 0.0 {
            self.stop();
            return;
        }
        if !was_active || motion != Motion::Wheel || self.outline {
            self.aim = self.target;
            self.wheel_tau = Motion::Wheel.tau_ms();
            self.wheel_rate = 0.0;
            self.notch_age = 0.0;
            self.notch_gap = 0.0;
        } else if touchpad_to_wheel {
            self.aim = self.target;
            self.wheel_rate = 0.0;
            self.notch_age = 0.0;
            self.notch_gap = 0.0;
            self.wheel_tau = if self.velocity != 0.0 && remaining * self.velocity > 0.0 {
                (remaining / self.velocity).clamp(Motion::Touchpad.tau_ms(), Motion::Wheel.tau_ms())
            } else {
                Motion::Wheel.tau_ms()
            };
        } else {
            self.aim = self.aim.clamp(self.current + lo, self.current + hi);
            let same_dir = (self.target - self.aim) * delta > 0.0
                && self.velocity * delta >= 0.0
                && (self.wheel_rate == 0.0 || self.wheel_rate * delta > 0.0);
            let in_train = same_dir
                && ((self.notch_age > 0.0 && self.notch_age <= WHEEL_TRAIN_MAX_GAP_MS)
                    || (self.notch_age == 0.0 && self.notch_gap > 0.0));
            if in_train {
                if self.notch_age > 0.0 {
                    self.notch_gap = if self.notch_gap == 0.0 {
                        self.notch_age
                    } else {
                        (1.0 - WHEEL_TRAIN_GAP_ALPHA) * self.notch_gap
                            + WHEEL_TRAIN_GAP_ALPHA * self.notch_age
                    };
                    self.notch_age = 0.0;
                }
                self.wheel_tau = WHEEL_TRAIN_TAU_MS;
                let want_rate = (self.target - self.aim) / (WHEEL_TRAIN_HEADROOM * self.notch_gap);
                self.wheel_rate = if self.wheel_rate == 0.0 {
                    want_rate
                } else {
                    (1.0 - WHEEL_TRAIN_RATE_ALPHA) * self.wheel_rate
                        + WHEEL_TRAIN_RATE_ALPHA * want_rate
                };
            } else {
                self.aim = self.target;
                self.wheel_tau = Motion::Wheel.tau_ms();
                self.wheel_rate = 0.0;
                self.notch_age = 0.0;
                self.notch_gap = 0.0;
            }
        }
        self.sync_touchpad_glide();
    }

    /// Re-aims an active outline glide to `remaining` pixels from `current`
    /// without reversing direction or overshooting the critically damped spring.
    fn retarget_outline(&mut self, remaining: f64) {
        if !self.active || !self.outline || !remaining.is_finite() {
            return;
        }
        if self.outline_dir == 0.0 || remaining * self.outline_dir <= 0.0 {
            self.target = self.current;
            self.carry = 0.0;
            self.velocity = 0.0;
            return;
        }
        let applied = self.current - self.carry;
        self.target = applied + remaining;
        let from_cur = self.target - self.current;
        if from_cur * self.outline_dir <= 0.0 {
            self.current = self.target;
            self.velocity = 0.0;
            return;
        }
        let max_speed = from_cur.abs() / self.motion.tau_ms();
        self.velocity = if self.outline_dir > 0.0 {
            self.velocity.clamp(0.0, max_speed)
        } else {
            self.velocity.clamp(-max_speed, 0.0)
        };
    }

    /// When this frame runs. A test that sets the refresh period has its frames
    /// one refresh apart, however long the machine takes over each.
    fn frame_time(&self) -> Instant {
        #[cfg(test)]
        if let Some(ms) = TEST_REFRESH_PERIOD_MS.with(|c| c.get())
            && let Some(last) = self.last
        {
            return last + Duration::from_secs_f64(ms / 1000.0);
        }
        Instant::now()
    }

    /// The time since the last frame, in whole refreshes of `period_ms`:
    /// frame callbacks run a few milliseconds early or late, frames reach the
    /// screen one refresh apart (Electron steps by `requestAnimationFrame`'s
    /// frame times, which are). The first frame counts as one refresh.
    fn frame_dt(&mut self, now: Instant, period_ms: f64) -> f64 {
        let refreshes = frame_step_refreshes(&mut self.last, now, period_ms);
        self.steps[(refreshes as usize - 1).min(2)] += 1;
        (refreshes * period_ms).min(MAX_FRAME_DT_MS)
    }

    fn record_frame(
        &mut self,
        now: Instant,
        enabled: bool,
        reason: FrameReason,
        step: f64,
        present_now: u32,
    ) {
        self.frames.push(now);
        let inputs = std::mem::take(&mut self.pending_inputs);
        if !enabled {
            return;
        }
        if let Some(prev) = self.frame_log.last_mut()
            && present_now != prev.present_before
        {
            prev.present_count = Some(present_now);
        }
        let ms = (now - self.frames[0]).as_secs_f64() * 1000.0;
        self.frame_log.push(FrameRecord {
            ms,
            reason,
            motion: self.motion,
            pos: self.current,
            step,
            target: self.target,
            inputs,
            present_before: present_now,
            present_count: None,
            shown_refresh: None,
        });
    }

    /// Exact closed-form step over `dt` ms: during a `Wheel` notch train, `aim`
    /// ramps linearly at `wheel_rate` until it reaches `target` and the spring
    /// follows `(aim, wheel_rate)` with `wheel_tau`; all other cases reduce to
    /// `aim == target`, `wheel_rate == 0`. Returns false once at rest on `target`.
    fn step(&mut self, dt: f64) -> bool {
        let before = self.current;
        match self.motion {
            Motion::Wheel | Motion::Drag => {
                if self.motion == Motion::Drag || self.outline {
                    self.aim = self.target;
                    self.wheel_rate = 0.0;
                }
                let tau = if self.motion == Motion::Wheel && !self.outline {
                    self.wheel_tau
                } else {
                    self.motion.tau_ms()
                };
                let w = 1.0 / tau;
                let mut rem = dt;
                if self.wheel_rate != 0.0 {
                    let dist = self.target - self.aim;
                    if dist * self.wheel_rate > 0.0 {
                        let t_hit = dist / self.wheel_rate;
                        let seg = t_hit.min(rem);
                        let decay = (-w * seg).exp();
                        let lag = 2.0 * self.wheel_rate / w;
                        let a = self.current - (self.aim - lag);
                        let b = (self.velocity - self.wheel_rate) + w * a;
                        self.aim += self.wheel_rate * seg;
                        self.current = (self.aim - lag) + (a + b * seg) * decay;
                        self.velocity = self.wheel_rate + (b - w * (a + b * seg)) * decay;
                        rem -= seg;
                        if t_hit <= dt {
                            self.aim = self.target;
                            self.wheel_rate = 0.0;
                        }
                    } else {
                        self.aim = self.target;
                        self.wheel_rate = 0.0;
                    }
                }
                if rem > 0.0 {
                    let decay = (-w * rem).exp();
                    let e = self.current - self.target;
                    let drive = self.velocity + w * e;
                    self.current = self.target + (e + drive * rem) * decay;
                    self.velocity = (self.velocity - w * drive * rem) * decay;
                    self.aim = self.target;
                }
                if self.motion == Motion::Wheel && !self.outline {
                    self.notch_age += dt;
                }
            }
            Motion::Touchpad => {
                let tau = Motion::Touchpad.tau_ms();
                self.current += (self.target - self.current) * (1.0 - (-dt / tau).exp());
                self.velocity = (self.target - self.current) / tau;
                self.aim = self.target;
            }
            Motion::Caret => {
                let tau = Motion::Caret.tau_ms();
                self.current += (self.target - self.current) * (1.0 - (-dt / tau).exp());
                self.velocity = if dt > 0.0 { (self.current - before) / dt } else { 0.0 };
                self.aim = self.target;
            }
        }
        if (self.target - self.current).abs() < 0.25
            && (self.target - self.aim).abs() < 0.25
            && self.velocity.abs() < 0.02
        {
            self.current = self.target;
            self.aim = self.target;
            self.velocity = 0.0;
            self.wheel_rate = 0.0;
            self.wheel_tau = Motion::Wheel.tau_ms();
            self.touchpad_glide = None;
            return false;
        }
        true
    }
}

/// Drives the glide from frame callbacks, outside rendering: each frame
/// moves the list as its own wheel listener would
/// ([`ListState::scroll_by_as_wheel`]), so gpui-fast takes the frame for one
/// that only scrolled and composites the rows its scroll layer holds instead
/// of rendering and painting them again. (Requesting animation frames from
/// the editor's paint marks the editor as animating, which keeps the list
/// off its layer: every glide frame then repainted the whole note.)
pub struct SmoothScroller {
    inner: RefCell<State>,
    list: ListState,
    editor: Option<WeakEntity<Editor>>,
    view_id: Option<EntityId>,
    /// Drops what a view without an editor still waits to scroll to.
    end_waiting: Option<Rc<dyn Fn(&mut App)>>,
    prefetch: RefCell<crate::scroll_prefetch::ScrollPrefetch>,
}

static STARTUP_SETTLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Defers the post-first-frame background pre-shape pass while startup settle
/// is running so it does not contend with Frame 0 font/math layout.
pub(crate) fn set_startup_settling(active: bool) {
    STARTUP_SETTLING.store(active, std::sync::atomic::Ordering::Release);
}

impl SmoothScroller {
    pub fn new(list: ListState, editor: WeakEntity<Editor>) -> Self {
        // The editor takes the wheel over its page (`editor/render.rs`).
        list.own_wheel(|_, _, _| {});
        Self {
            inner: RefCell::new(State::new()),
            list,
            editor: Some(editor),
            view_id: None,
            end_waiting: None,
            prefetch: RefCell::new(crate::scroll_prefetch::ScrollPrefetch::default()),
        }
    }

    pub fn for_view(list: ListState, view_id: EntityId) -> Self {
        Self {
            inner: RefCell::new(State::new()),
            list,
            editor: None,
            view_id: Some(view_id),
            end_waiting: None,
            prefetch: RefCell::new(crate::scroll_prefetch::ScrollPrefetch::default()),
        }
    }

    /// `end` drops the places the view still waits to scroll to; it runs before
    /// a hand scrolls the page ([`Self::end_jumps`]).
    pub(crate) fn ending_jumps_with(mut self, end: impl Fn(&mut App) + 'static) -> Self {
        self.end_waiting = Some(Rc::new(end));
        self
    }

    pub(crate) fn scrolled_view_id(&self) -> Option<EntityId> {
        self.editor.as_ref().map(|e| e.entity_id()).or(self.view_id)
    }

    pub fn is_animating(&self) -> bool {
        let s = self.inner.borrow();
        s.active && !s.outlived()
    }

    /// A glide following the caret is under way (the next arrow key carries
    /// it on rather than stopping it).
    pub fn following_caret(&self) -> bool {
        let s = self.inner.borrow();
        s.active && s.motion == Motion::Caret
    }

    #[cfg(all(test, feature = "shot"))]
    pub(crate) fn caret_remaining(&self) -> Option<f64> {
        let s = self.inner.borrow();
        (s.active && s.motion == Motion::Caret).then_some(s.target - s.current + s.carry)
    }

    pub(crate) fn is_animating_request(&self, id: u64) -> bool {
        let s = self.inner.borrow();
        s.active && s.reveal_id == Some(id)
    }

    pub(crate) fn has_reveal_id(&self) -> bool {
        self.inner.borrow().reveal_id.is_some()
    }



    /// A hand takes the page: every older jump ends before it moves, the one
    /// the view still waits for as well as the one already gliding. Not
    /// callable while the view is being updated.
    pub(crate) fn end_jumps(&self, cx: &mut App) {
        if let Some(ed) = self.editor.as_ref().and_then(WeakEntity::upgrade) {
            ed.update(cx, |e, _| e.end_navigation_before_scroll());
        }
        if let Some(end) = &self.end_waiting {
            end(cx);
        }
        self.end_own_jump();
    }

    fn end_own_jump(&self) {
        let jumping = {
            let s = self.inner.borrow();
            s.active && s.is_jump()
        };
        if jumping {
            self.cancel();
        }
    }

    /// The scroll bar is pressed.
    pub(crate) fn taken_by_hand(&self, cx: &mut App) {
        self.end_jumps(cx);
        if let Some(ed) = self.editor.as_ref().and_then(WeakEntity::upgrade) {
            ed.update(cx, |e, cx| e.note_manual_scroll(cx));
        }
    }

    /// The window was hidden during the glide: it is over.
    fn stop_outlived(&self) {
        if self.inner.borrow_mut().stop_outlived() {
            self.list.pause_idle_measure(false);
        }
    }

    /// Monotonic glide generation, bumped on every cancel or new scroll start.
    pub fn generation(&self) -> u64 {
        self.inner.borrow().epoch
    }

    fn defer_prefetch(self: &Rc<Self>, down: bool, epoch: u64, window: &Window, cx: &mut App) {
        if self.editor.is_none() {
            return;
        }
        let me = self.clone();
        let shaper = window.text_system().background_shaper();
        let preraster = window.glyph_preraster_hint();
        cx.defer(move |cx| {
            if me.inner.borrow().epoch == epoch
                && let Some(editor) = &me.editor
            {
                me.prefetch
                    .borrow_mut()
                    .prefetch_ahead(&me.list, editor, down, &shaper, preraster, cx);
            }
        });
    }

    /// Triggers a one-time off-thread pre-shape and pre-raster pass after the
    /// first frame of a note paints, so early wheel scroll frames avoid cold
    /// glyph and code-block stalls without running during typing or startup.
    pub(crate) fn warm_ahead_if_idle(self: &Rc<Self>, window: &mut Window) {
        if self.editor.is_none()
            || self.inner.borrow().active
            || STARTUP_SETTLING.load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        if !self.prefetch.borrow_mut().mark_initial_warm_once() {
            return;
        }
        let me = self.clone();
        window.on_next_frame(move |window, cx| {
            if me.inner.borrow().active {
                return;
            }
            if let Some(ed_weak) = &me.editor {
                let shaper = window.text_system().background_shaper();
                let hint = window.glyph_preraster_hint();
                me.prefetch
                    .borrow_mut()
                    .prefetch_ahead(&me.list, ed_weak, true, &shaper, hint, cx);
            }
        });
    }

    pub fn cancel(&self) {
        let mut s = self.inner.borrow_mut();
        s.epoch = s.epoch.wrapping_add(1);
        s.stop();
        s.drag = None;
        drop(s);
        self.prefetch.borrow_mut().cancel();
        self.list.pause_idle_measure(false);
    }

    /// A wheel or touchpad event over a page of size `page`, in both note panes
    /// and every other page with a scroller. `None`: it goes sideways, which is
    /// not the page's.
    pub(crate) fn wheel(
        self: &Rc<Self>,
        ev: &gpui::ScrollEvent,
        page: Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<WheelOutcome> {
        let Some(WheelStep::Vertical { delta, motion }) = resolve_wheel_step(ev, page, window, cx) else {
            return None;
        };
        Some(self.scroll_wheel(delta, motion, window, cx))
    }

    /// Routes a `wheel_dy` event through touchpad stickiness and logs its input kind.
    /// Reports whether the event was consumed and whether the list actually moved or started gliding.
    pub fn scroll_wheel(
        self: &Rc<Self>,
        delta: f32,
        raw_motion: Motion,
        window: &mut Window,
        cx: &mut App,
    ) -> WheelOutcome {
        self.end_jumps(cx);
        let now = cx.background_executor().now();
        let (motion, tag) = self.inner.borrow_mut().classify_wheel(raw_motion, now);
        self.start_inner(delta, motion, None, false, Some(tag), window, cx)
    }

    /// Starts or extends a spring glide by `delta` pixels (`> 0`: down):
    /// a page or line by key. A view with jumps of its own ends them first.
    pub fn scroll_by(self: &Rc<Self>, delta: f32, window: &mut Window, cx: &mut App) {
        self.end_own_jump();
        self.start(delta, Motion::Wheel, None, window, cx);
    }

    /// Starts a spring glide owned by reveal request `reveal_id`.
    pub(crate) fn scroll_by_for_request(
        self: &Rc<Self>,
        delta: f32,
        reveal_id: Option<u64>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.start(delta, Motion::Wheel, reveal_id, window, cx);
    }

    /// Starts an isolated glide for an outline jump: short jumps keep the
    /// normal wheel spring; far jumps use the faster `Drag` spring so they
    /// settle quickly before final heading alignment.
    pub fn scroll_for_outline(
        self: &Rc<Self>,
        delta: f32,
        fast: bool,
        reveal_id: Option<u64>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let motion = if fast { Motion::Drag } else { Motion::Wheel };
        let _ = self.start_inner(delta, motion, reveal_id, true, None, window, cx);
    }

    /// Smoothly reveals a far-off caret jump (`> 0`: down) and wakes
    /// `reveal_id` when the glide settles. Callable from paint.
    pub fn scroll_by_reveal(
        self: &Rc<Self>,
        delta: f32,
        reveal_id: Option<u64>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.start(delta, Motion::Wheel, reveal_id, window, cx);
    }

    /// The scrollbar's thumb is taken hold of: `thumb` is the position, 0 (top)
    /// to 1 (end), that belongs to where the page is.
    pub(crate) fn hold_thumb(&self, thumb: f32) {
        self.cancel();
        self.list.hold_place();
        if thumb >= 1.0 {
            self.list.hold_end();
        }
        self.inner.borrow_mut().drag = Some(Drag::at(thumb.into()));
    }

    /// The track is pressed beside the thumb, which comes to `thumb`, from
    /// `page`, the position that belongs to where the page is. The press names
    /// the place that is there now, whatever is measured on the way to it.
    pub(crate) fn hold_track(&self, thumb: f32, page: f32) {
        self.cancel();
        let (_, content, view) = estimated_metrics(&self.list);
        self.list.hold_place_at((content - view).max(px(0.0)) * thumb);
        self.inner.borrow_mut().drag = Some(Drag { press: thumb.into(), page: page.into(), to: page.into() });
    }

    /// The held thumb goes to `thumb`, and the page after it with Electron's
    /// scrollbar spring.
    pub(crate) fn drag_thumb(self: &Rc<Self>, thumb: f32, window: &mut Window, cx: &mut App) {
        let thumb = f64::from(thumb);
        let Some(mut drag) = self.inner.borrow().drag.filter(|d| d.to != thumb || at_an_end(thumb)) else {
            return;
        };
        if self.list.held_offset().is_none() {
            // In a list with other rows than at the press, the place at the
            // press is where the page is now.
            self.list.hold_place();
            drag = Drag::at(drag.to);
        }
        drag.to = thumb;
        let Some(left) = drag.left(&self.list) else {
            return;
        };
        if left == 0.0 || is_instant(Motion::Drag, cx) {
            self.cancel();
        } else {
            self.start(left, Motion::Drag, None, window, cx);
        }
        if !self.is_animating() {
            drag.go(thumb, &self.list, |step| apply_scroll_step(&self.list, step));
            self.defer_prefetch(left > 0.0, self.generation(), window, cx);
            self.redraw(window, cx);
        }
        self.inner.borrow_mut().drag = Some(drag);
    }

    /// Follows the caret past the edge of the view by `delta` pixels
    /// (`> 0`: down), smoothed, then wakes `reveal_id`. Callable from paint.
    pub fn scroll_by_caret(
        self: &Rc<Self>,
        delta: f32,
        reveal_id: Option<u64>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.start(delta, Motion::Caret, reveal_id, window, cx);
    }

    fn start(self: &Rc<Self>, delta: f32, motion: Motion, reveal_id: Option<u64>, window: &mut Window, cx: &mut App) {
        let _ = self.start_inner(delta, motion, reveal_id, false, None, window, cx);
    }

    fn start_inner(
        self: &Rc<Self>,
        delta: f32,
        motion: Motion,
        reveal_id: Option<u64>,
        outline: bool,
        input: Option<InputTag>,
        window: &mut Window,
        cx: &mut App,
    ) -> WheelOutcome {
        self.stop_outlived();
        let was_active = {
            let mut s = self.inner.borrow_mut();
            s.epoch = s.epoch.wrapping_add(1);
            if !outline && s.outline && (!delta.is_finite() || delta == 0.0) {
                s.stop();
                drop(s);
                self.list.pause_idle_measure(false);
                return WheelOutcome::IGNORED;
            }
            s.active && !s.outline
        };
        if delta == 0.0 || !delta.is_finite() {
            return WheelOutcome::IGNORED;
        }
        let (est_offset, est_content, view) = estimated_metrics(&self.list);
        let max_scroll = f32::from((est_content - view).max(px(0.0)));
        let (min_delta, max_delta, clamped) = clamp_delta(f32::from(est_offset), max_scroll, delta);
        if clamped == 0.0 && (!self.inner.borrow().active || self.inner.borrow().outline) {
            if self.inner.borrow().outline {
                self.inner.borrow_mut().stop();
                self.list.pause_idle_measure(false);
            }
            return WheelOutcome::IGNORED;
        }
        if is_instant(motion, cx) {
            self.cancel();
            if clamped == 0.0 {
                return WheelOutcome::of(was_active, false);
            }
            apply_scroll_step(&self.list, clamped);
            if let Some(view) = self.scrolled_view_id() {
                note_view_scroll(view, cx);
            }
            let epoch = self.inner.borrow().epoch;
            self.defer_prefetch(clamped > 0.0, epoch, window, cx);
            if let Some(id) = reveal_id
                && let Some(editor) = self.editor.as_ref().and_then(WeakEntity::upgrade)
            {
                // Deferred: this can run while the editor paints.
                cx.defer(move |cx| editor.update(cx, |e, cx| {
                    e.on_reveal_glide_done(id, cx);
                }));
            }
            self.redraw(window, cx);
            return WheelOutcome::MOVED;
        }
        let mut s = self.inner.borrow_mut();
        if outline || s.outline {
            s.stop();
        }
        s.outline = outline;
        s.outline_dir = if outline { f64::from(delta.signum()) } else { 0.0 };
        s.reveal_id = reveal_id;
        // Bounds are from where the list is now, which `current - carry` stands for.
        s.by_in(f64::from(delta), motion, f64::from(min_delta), f64::from(max_delta), Some(window.window_handle().window_id()));
        if !s.active {
            drop(s);
            self.list.pause_idle_measure(false);
            return WheelOutcome::of(was_active, false);
        }
        if let Some(tag) = input {
            s.note_input(tag);
        }
        let epoch = s.epoch;
        if !s.scheduled {
            s.scheduled = true;
            drop(s);
            // Glide frames only move the page; blocks not yet measured wait.
            self.list.pause_idle_measure(true);
            self.schedule(window);
        } else {
            drop(s);
        }
        if let Some(view) = self.scrolled_view_id() {
            note_view_scroll(view, cx);
        }
        self.defer_prefetch(clamped > 0.0, epoch, window, cx);
        WheelOutcome::MOVED
    }

    /// A reveal can start in an action or continue after the list has painted.
    /// Refresh now for actions. During paint GPUI ignores refresh, so notify
    /// the scrolled view on the next frame without looking up a drawing view.
    pub(crate) fn request_reveal_frame(self: &Rc<Self>, window: &mut Window) {
        window.refresh();
        let me = Rc::downgrade(self);
        window.on_next_frame(move |window, cx| {
            if let Some(me) = me.upgrade() {
                me.redraw(window, cx);
            }
        });
    }

    /// Draws the page again after it moved without a glide.
    fn redraw(&self, window: &mut Window, cx: &mut App) {
        if let Some(view) = self.scrolled_view_id() {
            cx.notify(view);
        } else {
            window.refresh();
        }
    }

    fn schedule(self: &Rc<Self>, window: &mut Window) {
        // A scroller whose page or dialog is gone does not go on scrolling it.
        let me = Rc::downgrade(self);
        window.on_next_frame(move |window, cx| {
            if let Some(me) = me.upgrade() {
                me.tick(window, cx);
            }
        });
    }

    /// One frame of the glide: steps the motion by the frame's time and
    /// moves the list by the difference.
    fn tick(self: &Rc<Self>, window: &mut Window, cx: &mut App) {
        self.stop_outlived();
        let (active, outline, epoch) = {
            let s = self.inner.borrow();
            (s.active, s.outline, s.epoch)
        };
        if !active {
            self.inner.borrow_mut().scheduled = false;
            return;
        }
        let editor = match &self.editor {
            Some(weak) => match weak.upgrade() {
                Some(ed) => Some(ed),
                None => {
                    let mut s = self.inner.borrow_mut();
                    s.scheduled = false;
                    s.stop();
                    return;
                }
            },
            None => None,
        };
        let Some(view) = self.scrolled_view_id() else {
            return;
        };
        let live_outline = if outline {
            editor.as_ref().and_then(|e| e.read(cx).outline_live_remaining(epoch))
        } else {
            None
        };
        let mut s = self.inner.borrow_mut();
        s.scheduled = false;
        if !s.active || s.epoch != epoch {
            return;
        }
        if let Some((live_rem, _, _)) = live_outline {
            s.retarget_outline(f64::from(live_rem));
        }
        if s.drag.is_some() && self.list.held_offset().is_none() {
            // The rows the thumb was pressed among are gone.
            s.stop();
            self.list.pause_idle_measure(false);
            return;
        }
        let here = self.list.logical_scroll_top();
        // A step that the list's offset could tell did not move the list: it
        // is at an end, so the glide stops without jumping or redrawing again.
        let at_end = s.before == Some(here);
        let now = s.frame_time();
        let mut animating = false;
        // What this frame asks the list to go, of all that is left of the way.
        let (mut ask, mut left) = (0.0f64, 0.0f64);
        if !at_end {
            let dt = s.frame_dt(now, refresh_period_ms());
            let prev = s.current;
            let applied = prev - s.carry;
            left = s.target - applied;
            animating = s.step(dt);
            if let Some((live_rem, target_measured, view_h)) = live_outline
                && !target_measured
            {
                let margin = (view_h * 0.6).clamp(200.0, 450.0);
                let raw_step = (s.current - prev) as f32;
                if live_rem.abs() > margin + 1.0 && raw_step.abs() > live_rem.abs() - margin {
                    let capped = live_rem.signum() * (live_rem.abs() - margin);
                    s.current = prev + f64::from(capped);
                    animating = true;
                }
            }
            ask = s.current - applied;
        }
        let mut drag = s.drag;
        drop(s);
        let mut scroll = |step: f32| {
            if step.abs() >= 400.0 && live_outline.is_none() {
                apply_scroll_step(&self.list, step);
                cx.notify(view);
            } else if step.abs() >= 400.0
                || !animating && editor.as_ref().is_some_and(|e| e.read(cx).has_outline_target())
            {
                self.list.scroll_by(px(step));
                cx.notify(view);
            } else {
                self.list.scroll_by_as_wheel(px(step), view, window, cx);
            }
        };
        let (moved, went) = if let Some(drag) = drag.as_mut() {
            // A page after a thumb goes the same share of the way there, never back
            // from it nor beyond, whatever speed a turn of the thumb finds it at.
            let share = if animating && left != 0.0 {
                (ask / left).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let (from, to) = (drag.page, drag.to);
            let next = if share < 1.0 { from + (to - from) * share } else { to };
            if drag.go(next, &self.list, scroll) {
                cx.notify(view);
            }
            let went = if to == from { left } else { left * ((drag.page - from) / (to - from)) };
            (drag.page != from, went)
        } else {
            let offset = estimated_metrics(&self.list).0;
            let moved = offset + px(ask as f32) != offset;
            if moved {
                scroll(ask as f32);
            }
            (moved, f64::from(f32::from(estimated_metrics(&self.list).0 - offset)))
        };
        let step_px = if moved { ask as f32 } else { 0.0 };
        let mut s = self.inner.borrow_mut();
        // The list's offset may not tell the whole step, or round it up: the
        // next one makes up for it.
        s.carry = ask - went;
        s.before = moved.then_some(here);
        s.drag = drag;
        let detailed = frame_log_enabled();
        s.record_frame(
            now,
            detailed,
            if detailed { current_frame_reason() } else { FrameReason::Other },
            f64::from(step_px),
            if detailed { current_present_count() } else { 0 },
        );
        let finish_id = if animating {
            s.scheduled = true;
            None
        } else {
            let finish_id = s.reveal_id;
            let frames = std::mem::take(&mut s.frames);
            let frame_log = std::mem::take(&mut s.frame_log);
            let steps = s.steps;
            let motion = s.motion;
            s.stop();
            log_glide(&frames, frame_log, steps, motion);
            finish_id
        };
        drop(s);
        if step_px != 0.0
            && let Some(ed) = &editor
            && ed.read(cx).dragging
        {
            ed.update(cx, |e, cx| e.drag_after_scroll(cx));
        }
        if step_px != 0.0 && editor.as_ref().is_some_and(|e| e.read(cx).is_moving_image()) {
            // The drop line is the editor's to draw.
            cx.notify(view);
        }
        if step_px != 0.0
            && let Some(ed_weak) = &self.editor
        {
            let shaper = window.text_system().background_shaper();
            let preraster = window.glyph_preraster_hint();
            self.prefetch
                .borrow_mut()
                .prefetch_ahead(&self.list, ed_weak, step_px > 0.0, &shaper, preraster, cx);
        }
        if animating {
            self.schedule(window);
        } else {
            self.list.pause_idle_measure(false);
            if self.list.idle_unmeasured() > 0 || self.list.has_idle_lookahead() {
                cx.notify(view);
            }
            if let Some(id) = finish_id {
                if let Some(editor) = &editor {
                    editor.update(cx, |e, cx| {
                        e.on_reveal_glide_done(id, cx);
                    });
                }
            } else if editor.as_ref().is_some_and(|e| e.read(cx).sel().is_some() || e.read(cx).has_outline_target()) {
                cx.notify(view);
            }
        }
    }
}

fn apply_scroll_step(list: &ListState, step_px: f32) {
    if step_px.abs() < 400.0 {
        list.scroll_by(px(step_px));
    } else {
        let (est_offset, est_content, view) = estimated_metrics(list);
        let max_scroll = (est_content - view).max(px(0.0));
        let next = (est_offset + px(step_px)).max(px(0.0));
        if step_px > 0.0 && next >= max_scroll {
            list.scroll_to_end();
        } else {
            scroll_to_estimated(list, next);
        }
    }
}

/// A wheel or touchpad event in pixels, `line` px a line. With "one screen at
/// a time" chosen in the Windows mouse settings a notch is one `page`.
pub(crate) fn wheel_px(delta: gpui::ScrollDelta, line: Pixels, page: Size<Pixels>) -> gpui::Point<Pixels> {
    delta.pixel_delta_for_viewport(line, page)
}

/// Chromium scrolls 100 px a notch (3 lines) on Windows.
pub(crate) const WHEEL_LINE_PX: f32 = 100.0 / 3.0;

/// The vertical part of a wheel or touchpad event over a view of size `page`
/// in pixels (`> 0`: down) and how to follow it, if vertical dominates:
/// lines and pages are wheel notches (the gate's Windows platform reports a
/// precision touchpad's deltas, which are not whole notches, as `Pixels`, as
/// Electron's `isNotch` tells them apart).
#[cfg(test)]
pub(crate) fn wheel_dy(delta: gpui::ScrollDelta, page: Size<Pixels>) -> Option<(f32, Motion)> {
    let motion = if delta.precise() { Motion::Touchpad } else { Motion::Wheel };
    let pd = wheel_px(delta, px(WHEEL_LINE_PX), page);
    let (dx, dy) = (f32::from(pd.x), f32::from(pd.y));
    (dy != 0.0 && dy.abs() >= dx.abs()).then_some((-dy, motion))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WheelStep {
    Vertical { delta: f32, motion: Motion },
    Horizontal { delta: f32 },
}

/// Decides the direction of `ev` once per event for `window` so an inner
/// sideways box, an outer card and the page all see the same answer.
fn resolve_wheel_step(ev: &gpui::ScrollEvent, page: Size<Pixels>, window: &Window, cx: &mut App) -> Option<WheelStep> {
    let motion = if ev.delta.precise() { Motion::Touchpad } else { Motion::Wheel };
    let raw = wheel_px(ev.delta, px(WHEEL_LINE_PX), page);
    let by = if ev.delta.precise() {
        let wid = window.window_handle().window_id();
        WINDOW_GESTURE_AXIS.with(|m| {
            let mut m = m.borrow_mut();
            let axis = m.entry(wid).or_default();
            if let Some(by) = axis.this_event {
                return by;
            }
            let mut by = raw;
            axis.scroll.filter(&mut by, ev.touch_phase);
            axis.this_event = Some(by);
            cx.defer(move |_| {
                WINDOW_GESTURE_AXIS.with(|m| {
                    if let Some(axis) = m.borrow_mut().get_mut(&wid) {
                        axis.this_event = None;
                    }
                });
            });
            by
        })
    } else {
        raw
    };
    let (dx, dy) = (f32::from(by.x), f32::from(by.y));
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    if dy != 0.0 && dy.abs() >= dx.abs() {
        Some(WheelStep::Vertical { delta: -dy, motion })
    } else if dx != 0.0 && dx.abs() > dy.abs() {
        Some(WheelStep::Horizontal { delta: dx })
    } else {
        None
    }
}

/// What a wheel or touchpad event means for Ctrl+wheel zooming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CtrlWheel {
    /// Ctrl is not held: normal scrolling proceeds.
    Pass,
    /// Ctrl is held, but the delta is not a vertical wheel notch (e.g. touchpad
    /// `Pixels`, horizontal wheel, or zero delta): swallow without zooming or
    /// closing floating popups.
    Swallow,
    /// Ctrl is held with a vertical wheel notch: zoom by one step (`+1` or `-1`).
    Zoom(i16),
}

/// Decides from a scroll event at `now` whether to pass it on, swallow it, or
/// zoom by one step (`+1` / `-1`). Touchpad `Pixels` events refresh the shared
/// stickiness window whether or not Ctrl is held, so trailing `Lines` events
/// during touchpad coasting or while a touchpad glide is still running are
/// swallowed instead of zooming.
pub(crate) fn ctrl_wheel_action_at(ev: &gpui::ScrollEvent, now: Instant) -> CtrlWheel {
    if ev.delta.precise() {
        record_touchpad_pixels(now);
    }
    if !crate::keys::primary_or_ctrl(&ev.modifiers) {
        return CtrlWheel::Pass;
    }
    if ev.delta.precise() || is_touchpad_sticky(now) || is_touchpad_gliding() {
        return CtrlWheel::Swallow;
    }
    let dy = f32::from(ev.delta.pixel_delta(px(1.0)).y);
    if dy != 0.0 {
        CtrlWheel::Zoom(if dy > 0.0 { 1 } else { -1 })
    } else {
        CtrlWheel::Swallow
    }
}

/// Phase-aware handler helper so `DispatchPhase::Capture` filters cleanly.
pub(crate) fn is_capture(phase: DispatchPhase) -> bool {
    phase == DispatchPhase::Capture
}

/// Captures Ctrl+wheel notches over `hit` before a child list scrolls them.
pub(crate) fn on_ctrl_wheel_zoom(
    window: &mut Window,
    hit: gpui::Hitbox,
    on_step: impl Fn(i16, &mut Window, &mut App) + 'static,
) {
    window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
        if !is_capture(phase) || !hit.should_handle_scroll(window) {
            return;
        }
        match ctrl_wheel_action_at(ev, cx.background_executor().now()) {
            CtrlWheel::Pass => {}
            CtrlWheel::Swallow => cx.stop_propagation(),
            CtrlWheel::Zoom(step) => {
                cx.stop_propagation();
                on_step(step, window, cx);
            }
        }
    });
}

/// Returns whether `motion` should jump immediately given `smooth_scroll` and OS reduced motion.
pub(crate) fn is_instant(motion: Motion, cx: &App) -> bool {
    let mode = crate::settings::current().smooth_scroll;
    is_instant_for(mode, cx.reduce_motion(), motion)
}

fn is_instant_for(
    mode: crate::settings::SmoothScrollMode,
    reduce_motion: bool,
    motion: Motion,
) -> bool {
    reduce_motion
        || matches!(mode, crate::settings::SmoothScrollMode::Off)
        || (matches!(mode, crate::settings::SmoothScrollMode::Touchpad)
            && matches!(motion, Motion::Wheel | Motion::Drag))
}

pub(crate) fn clamp_delta(offset: f32, max_scroll: f32, delta: f32) -> (f32, f32, f32) {
    let min_delta = -offset;
    let max_delta = (max_scroll - offset).max(0.0);
    let clamped = delta.clamp(min_delta, max_delta);
    (min_delta, max_delta, clamped)
}

pub(crate) fn frame_step_refreshes(last: &mut Option<Instant>, now: Instant, period_ms: f64) -> f64 {
    let refreshes = match *last {
        None => 1.0,
        Some(prev) => ((now - prev).as_secs_f64() * 1000.0 / period_ms).round().max(1.0),
    };
    *last = Some(now);
    refreshes
}

pub(crate) fn frame_step_dt(last: &mut Option<Instant>, now: Instant, period_ms: f64) -> f64 {
    (frame_step_refreshes(last, now, period_ms) * period_ms).min(MAX_FRAME_DT_MS)
}

pub(crate) fn external_scroll_changed(scroll_top: f32, last_placed: f32) -> bool {
    (scroll_top - last_placed).abs() > 0.5
}

pub(crate) type OnScrollHook = Rc<dyn Fn(&mut Window, &mut App)>;

/// What a wheel over a surface moves. Every surface that scrolls has one of
/// these: the vendored element under it hands the event over and moves nothing
/// by itself (`ScrollHandle::own_wheel`), so what is not used here moves
/// nothing, and an inner surface is asked before the one around it.
#[derive(Clone)]
enum ScrollTarget {
    Handle(ScrollHandle),
    List(ListState),
    Scroller(ListState, Rc<SmoothScroller>),
    /// A box that scrolls sideways within a page: wide tables, formulas, code
    /// and diagrams.
    Sideways(ScrollHandle),
    /// The tab strip, which goes sideways on a vertical wheel too.
    Strip(ScrollHandle, TabStripGlide),
}

impl ScrollTarget {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        match self {
            Self::Handle(handle) | Self::Sideways(handle) | Self::Strip(handle, _) => handle.bounds(),
            Self::List(list) | Self::Scroller(list, _) => list.viewport_bounds(),
        }
    }

    /// The gate takes every wheel over it from the vendored element.
    fn own_wheel(&self, wheel: WeakEntity<PanelScroller>) {
        let take = move |ev: &gpui::ScrollEvent, window: &mut Window, cx: &mut App| {
            PanelScroller::take(&wheel, ev, window, cx);
        };
        match self {
            Self::Handle(handle) | Self::Sideways(handle) | Self::Strip(handle, _) => handle.own_wheel(take),
            Self::List(list) | Self::Scroller(list, _) => list.own_wheel(take),
        }
    }
}

/// A surface as last drawn: what a wheel moves, in which view, and whom it tells.
#[derive(Clone)]
struct Surface {
    target: ScrollTarget,
    view_id: EntityId,
    on_scroll: Option<OnScrollHook>,
    content: u64,
}

/// Beside the entity that moves it: writing it, or reading that entity, as the
/// surface is drawn would have every wheel event draw the surface anew.
type DrawnSurface = Rc<RefCell<Option<Surface>>>;

/// How far `handle` is scrolled to the right, and how far it can be.
fn sideways_place(handle: &ScrollHandle) -> (f32, f32) {
    let max_x = f32::from(handle.max_offset().x).max(0.0);
    ((-f32::from(handle.offset().x)).clamp(0.0, max_x), max_x)
}

/// Puts `handle` at `left`; whether that is another place.
pub(crate) fn place_sideways(handle: &ScrollHandle, left: f32) -> bool {
    let off = handle.offset();
    let moved = (left + f32::from(off.x)).abs() > 1e-4;
    if moved {
        handle.set_offset(point(px(-left), off.y));
    }
    moved
}

/// Scrolls the tab strip by `delta` px (`> 0`: right), gliding when `smooth`.
/// `touchpad` counts the glide among the touchpad's.
fn scroll_strip(
    handle: &ScrollHandle,
    glide: &TabStripGlide,
    delta: f32,
    smooth: bool,
    touchpad: bool,
    view_id: EntityId,
    window: &mut Window,
    cx: &mut App,
) -> WheelOutcome {
    let (left, max_x) = sideways_place(handle);
    let was_gliding = glide.follow(left, max_x);
    if !delta.is_finite() || delta == 0.0 {
        return WheelOutcome::IGNORED;
    }
    if !smooth || tab_glide_instant(cx) {
        let next = glide.place(left, max_x, delta);
        let moved = place_sideways(handle, next);
        if moved {
            cx.notify(view_id);
        }
        return WheelOutcome::of(was_gliding, moved);
    }
    let moves = glide.aim(left, max_x, delta, touchpad, window.window_handle().window_id());
    if moves && glide.wants_frame() {
        schedule_strip_tick(handle.clone(), glide.clone(), view_id, window);
    }
    WheelOutcome::of(was_gliding, moves)
}

fn schedule_strip_tick(handle: ScrollHandle, glide: TabStripGlide, view_id: EntityId, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let (left, max_x) = sideways_place(&handle);
        let instant = tab_glide_instant(cx);
        let Some((next, more)) = glide.frame(left, max_x, instant) else {
            return;
        };
        if place_sideways(&handle, next) {
            cx.notify(view_id);
        }
        if more && glide.wants_frame() {
            schedule_strip_tick(handle, glide, view_id, window);
        }
    });
}

/// An arrow of the tab strip is pressed: the strip glides by `delta` px, and
/// whoever has something open over it is told as by a wheel.
pub(crate) fn browse_strip(
    handle: &ScrollHandle,
    glide: &TabStripGlide,
    delta: f32,
    view_id: EntityId,
    on_scroll: &OnScrollHook,
    window: &mut Window,
    cx: &mut App,
) {
    let outcome = scroll_strip(handle, glide, delta, true, false, view_id, window, cx);
    report_move(outcome, Some(view_id), Some(on_scroll), window, cx);
}

/// The one way in for a wheel or touchpad event over anything that scrolls, but
/// for the note's page, whose editor asks the same [`SmoothScroller::wheel`].
struct PanelScroller {
    state: State,
    surface: DrawnSurface,
    last_placed: Option<f32>,
}

impl PanelScroller {
    fn new(surface: DrawnSurface) -> Self {
        Self {
            state: State::new(),
            surface,
            last_placed: None,
        }
    }

    /// A wheel or touchpad event over the surface of `weak`.
    fn take(weak: &WeakEntity<Self>, ev: &gpui::ScrollEvent, window: &mut Window, cx: &mut App) {
        let Ok(Some(Surface { target, view_id, on_scroll, .. })) =
            weak.read_with(cx, |s, _| s.surface.borrow().clone())
        else {
            return;
        };
        if ctrl_wheel_action_at(ev, cx.background_executor().now()) != CtrlWheel::Pass {
            cx.stop_propagation();
            return;
        }
        // A scroller tells of its movements itself, also of those by key.
        let reports_itself = matches!(target, ScrollTarget::Scroller(..));
        let outcome = weak
            .update(cx, |s, cx| s.on_wheel(ev, view_id, target, weak.clone(), window, cx))
            .unwrap_or(WheelOutcome::IGNORED);
        if outcome.used {
            cx.stop_propagation();
        }
        let view = (!reports_itself).then_some(view_id);
        report_move(outcome, view, on_scroll.as_ref(), window, cx);
    }

    fn on_wheel(
        &mut self,
        ev: &gpui::ScrollEvent,
        view_id: EntityId,
        target: ScrollTarget,
        weak: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> WheelOutcome {
        self.state.stop_outlived();
        let page = target.viewport_bounds().size;
        match target {
            ScrollTarget::Scroller(_, smooth) => {
                smooth.wheel(ev, page, window, cx).unwrap_or(WheelOutcome::IGNORED)
            }
            ScrollTarget::Sideways(handle) => self.on_sideways_wheel(ev, page, &handle, view_id, window, cx),
            ScrollTarget::Strip(handle, glide) => match classify_tab_wheel(ev.delta, page.width) {
                Some(TabWheelAction::Browse { delta, smooth }) => {
                    let raw = if ev.delta.precise() { Motion::Touchpad } else { Motion::Wheel };
                    let (motion, _) = self.state.classify_wheel(raw, cx.background_executor().now());
                    let touchpad = motion == Motion::Touchpad;
                    scroll_strip(&handle, &glide, delta, smooth, touchpad, view_id, window, cx)
                }
                Some(TabWheelAction::HorizontalDirect { delta }) => {
                    let (left, max_x) = sideways_place(&handle);
                    let was_gliding = glide.follow(left, max_x);
                    glide.stop();
                    let moved = place_sideways(&handle, (left + delta).clamp(0.0, max_x));
                    if moved {
                        cx.notify(view_id);
                    }
                    WheelOutcome::of(was_gliding, moved)
                }
                None => WheelOutcome::IGNORED,
            },
            ScrollTarget::Handle(handle) => {
                let cur = handle.offset();
                let max_y = f32::from(handle.max_offset().y).max(0.0);
                let scroll_top = (-f32::from(cur.y)).clamp(0.0, max_y);
                if self.state.active
                    && self.last_placed.is_some_and(|p| external_scroll_changed(scroll_top, p))
                {
                    self.state.stop();
                }
                self.last_placed = None;
                let outcome = self.wheel_down(ev, page, (scroll_top, max_y), weak, window, cx, |by, _, cx| {
                    handle.set_offset(point(cur.x, px(-(scroll_top + by).clamp(0.0, max_y))));
                    cx.notify(view_id);
                });
                if self.state.active {
                    self.last_placed = Some(scroll_top);
                }
                outcome
            }
            ScrollTarget::List(list) => {
                let (offset, content, view) = estimated_metrics(&list);
                let max_y = f32::from((content - view).max(px(0.0)));
                self.wheel_down(ev, page, (f32::from(offset), max_y), weak, window, cx, |by, _, cx| {
                    apply_scroll_step(&list, by);
                    cx.notify(view_id);
                })
            }
        }
    }

    /// The up and down part of an event over a surface at `top` of `max`:
    /// starts or re-aims the glide, or moves at once with `jump`.
    fn wheel_down(
        &mut self,
        ev: &gpui::ScrollEvent,
        page: Size<Pixels>,
        (top, max): (f32, f32),
        weak: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
        jump: impl FnOnce(f32, &mut Window, &mut App),
    ) -> WheelOutcome {
        let Some(WheelStep::Vertical { delta, motion }) = resolve_wheel_step(ev, page, window, cx) else {
            return WheelOutcome::IGNORED;
        };
        let (min_delta, max_delta, clamped) = clamp_delta(top, max, delta);
        let was_gliding = self.state.active;
        if clamped == 0.0 && !was_gliding {
            return WheelOutcome::IGNORED;
        }
        let (motion, _tag) = self.state.classify_wheel(motion, cx.background_executor().now());
        if is_instant(motion, cx) {
            self.state.stop();
            if clamped != 0.0 {
                jump(clamped, window, cx);
            }
            return WheelOutcome::of(was_gliding, clamped != 0.0);
        }
        self.state.by_in(
            f64::from(delta),
            motion,
            f64::from(min_delta),
            f64::from(max_delta),
            Some(window.window_handle().window_id()),
        );
        if self.state.active && !self.state.scheduled {
            self.state.scheduled = true;
            schedule_panel_tick(weak, window);
        }
        WheelOutcome::of(was_gliding, self.state.active)
    }

    /// The sideways part of an event over a box that goes sideways only. What
    /// goes up or down is the page's around it.
    fn on_sideways_wheel(
        &mut self,
        ev: &gpui::ScrollEvent,
        page: Size<Pixels>,
        handle: &ScrollHandle,
        view_id: EntityId,
        window: &Window,
        cx: &mut App,
    ) -> WheelOutcome {
        let Some(WheelStep::Horizontal { delta: dx }) = resolve_wheel_step(ev, page, window, cx) else {
            return WheelOutcome::IGNORED;
        };
        let (left, max_x) = sideways_place(handle);
        let moved = place_sideways(handle, (left - dx).clamp(0.0, max_x));
        if moved {
            cx.notify(view_id);
        }
        WheelOutcome::of(false, moved)
    }

    fn tick(weak: WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        let Some(entity) = weak.upgrade() else {
            return;
        };
        let step = entity.update(cx, |this, cx| {
            this.state.scheduled = false;
            this.state.stop_outlived();
            if !this.state.active {
                return None;
            }
            let Surface { target, view_id, .. } = this.surface.borrow().clone()?;
            let handle_pos = if let ScrollTarget::Handle(handle) = &target {
                let cur = handle.offset();
                let max_y = f32::from(handle.max_offset().y).max(0.0);
                let scroll_top = (-f32::from(cur.y)).clamp(0.0, max_y);
                if this.last_placed.is_some_and(|p| external_scroll_changed(scroll_top, p)) {
                    this.state.stop();
                    this.last_placed = None;
                    return None;
                }
                Some((scroll_top, max_y))
            } else {
                None
            };

            let (step_px, mut animating) = if is_instant(this.state.motion, cx) {
                let rem = (this.state.target - this.state.current) as f32;
                (rem, false)
            } else {
                let now = this.state.frame_time();
                let dt = this.state.frame_dt(now, refresh_period_ms());
                let prev = this.state.current;
                let anim = this.state.step(dt);
                ((this.state.current - prev) as f32, anim)
            };

            if let Some((scroll_top, max_y)) = handle_pos {
                let next_top = (scroll_top + step_px).clamp(0.0, max_y);
                if (next_top - scroll_top).abs() < 1e-4 && (next_top <= 0.0 || next_top >= max_y) {
                    animating = false;
                }
                this.last_placed = animating.then_some(next_top);
            } else {
                this.last_placed = None;
            }

            if animating {
                this.state.scheduled = true;
            } else {
                this.state.stop();
                this.last_placed = None;
            }
            Some((step_px, animating, target, view_id))
        });

        let Some((step_px, animating, target, view_id)) = step else {
            return;
        };
        let is_list = matches!(target, ScrollTarget::List(_));
        match target {
            ScrollTarget::Handle(handle) => {
                let cur = handle.offset();
                let max_y = f32::from(handle.max_offset().y).max(0.0);
                let scroll_top = (-f32::from(cur.y)).clamp(0.0, max_y);
                let next_top = (scroll_top + step_px).clamp(0.0, max_y);
                if (next_top - scroll_top).abs() > 0.0 {
                    handle.set_offset(point(cur.x, px(-next_top)));
                    cx.notify(view_id);
                }
            }
            ScrollTarget::List(list) => {
                if step_px.abs() >= 400.0 {
                    apply_scroll_step(&list, step_px);
                    cx.notify(view_id);
                } else if step_px != 0.0 {
                    list.scroll_by_as_wheel(px(step_px), view_id, window, cx);
                }
            }
            // These move at once, or have frames of their own.
            ScrollTarget::Scroller(..) | ScrollTarget::Sideways(_) | ScrollTarget::Strip(..) => {}
        }
        if animating {
            schedule_panel_tick(weak, window);
        } else if is_list {
            // The rows are painted afresh once at rest: what a press hits is
            // recorded as they are painted, not while a layer holds them.
            cx.notify(view_id);
        }
    }
}

fn schedule_panel_tick(weak: WeakEntity<PanelScroller>, window: &mut Window) {
    window.on_next_frame(move |window, cx| PanelScroller::tick(weak, window, cx));
}

#[derive(IntoElement)]
pub(crate) struct SmoothWheel {
    id: ElementId,
    target: ScrollTarget,
    /// The motion shared with the other wheels of the surface; without it the
    /// wheel keeps one of its own.
    shared: Option<PanelMotion>,
    on_scroll: Option<OnScrollHook>,
    use_own_bounds: bool,
    content: u64,
}

/// What moves a surface, and the surface as last drawn.
#[derive(Clone)]
struct PanelMotion {
    scroller: Entity<PanelScroller>,
    surface: DrawnSurface,
}

impl PanelMotion {
    fn new(cx: &mut App) -> Self {
        let surface = DrawnSurface::default();
        let scroller = cx.new(|_| PanelScroller::new(surface.clone()));
        Self { scroller, surface }
    }
}

/// One scroll motion for a surface whose rows are scrolled from several places.
#[derive(Clone)]
pub(crate) struct SharedWheel {
    handle: ScrollHandle,
    motion: PanelMotion,
}

impl SharedWheel {
    pub(crate) fn new(handle: ScrollHandle, cx: &mut App) -> Self {
        Self { handle, motion: PanelMotion::new(cx) }
    }

    pub(crate) fn wheel(&self, id: impl Into<ElementId>, on_scroll: Option<OnScrollHook>) -> SmoothWheel {
        SmoothWheel {
            shared: Some(self.motion.clone()),
            ..wheel_for_handle(id, self.handle.clone(), on_scroll)
        }
    }
}

impl SmoothWheel {
    /// Over an element beside the surface that scrolls: a wheel there moves it too.
    pub(crate) fn over_element(mut self) -> Self {
        self.use_own_bounds = true;
        self
    }

    /// Binds a running glide to the content currently shown; when this changes,
    /// the old glide ends while an ordinary redraw with the same value keeps it.
    pub(crate) fn for_content(mut self, content: u64) -> Self {
        self.content = content;
        self
    }
}

impl RenderOnce for SmoothWheel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let motion = match self.shared {
            Some(motion) => motion,
            None => window
                .use_keyed_state((self.id, "panel-smooth"), cx, |_, cx| PanelMotion::new(cx))
                .read(cx)
                .clone(),
        };
        let weak = motion.scroller.downgrade();
        if !self.use_own_bounds {
            self.target.own_wheel(weak.clone());
        }
        let content_changed = motion
            .surface
            .borrow()
            .as_ref()
            .is_some_and(|prev| prev.content != self.content);
        if content_changed {
            motion.scroller.update(cx, |s, _| {
                s.state.stop();
                s.last_placed = None;
            });
        }
        *motion.surface.borrow_mut() = Some(Surface {
            target: self.target,
            view_id: window.current_view(),
            on_scroll: self.on_scroll,
            content: self.content,
        });
        if !self.use_own_bounds {
            // Without an inset it lies in the padding box's content area: every child
            // counts as content to scroll, and one pinned to the corner would let a box
            // that shows everything scroll by its padding.
            return gpui::div().absolute().size_0().into_any_element();
        }
        gpui::canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |ev: &gpui::ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                        PanelScroller::take(&weak, ev, window, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}

#[derive(IntoElement)]
pub(crate) struct SmoothScrollDiv {
    id: ElementId,
    inner: Stateful<Div>,
}

impl RenderOnce for SmoothScrollDiv {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state((self.id.clone(), "smooth-handle"), cx, |_, _| {
                ScrollHandle::new()
            })
            .read(cx)
            .clone();
        self.inner
            .track_scroll(&handle)
            .child(wheel_for_handle(self.id, handle, None))
    }
}

/// `on_scroll` is called when the surface really moved.
fn wheel_for(id: ElementId, target: ScrollTarget, on_scroll: Option<OnScrollHook>) -> SmoothWheel {
    SmoothWheel { id, target, shared: None, on_scroll, use_own_bounds: false, content: 0 }
}

pub(crate) fn wheel_for_handle(
    id: impl Into<ElementId>,
    handle: ScrollHandle,
    on_scroll: Option<OnScrollHook>,
) -> SmoothWheel {
    wheel_for(id.into(), ScrollTarget::Handle(handle), on_scroll)
}

pub(crate) fn wheel_for_strip(
    id: impl Into<ElementId>,
    handle: ScrollHandle,
    glide: TabStripGlide,
    on_scroll: OnScrollHook,
) -> SmoothWheel {
    wheel_for(id.into(), ScrollTarget::Strip(handle, glide), Some(on_scroll))
}

/// Makes `inner` a box that scrolls sideways within a page and leaves what goes
/// up or down to the page. A sideways box of a page is made here and nowhere
/// else: without the wheel in it, its movements would go untold.
pub(crate) fn scroll_sideways(inner: Stateful<Div>, handle: &ScrollHandle) -> Stateful<Div> {
    inner
        .overflow_hidden()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .track_scroll(handle)
        .child(wheel_for("sideways-wheel".into(), ScrollTarget::Sideways(handle.clone()), None))
}

pub(crate) fn wheel_for_list(
    id: impl Into<ElementId>,
    list: ListState,
    on_scroll: Option<OnScrollHook>,
) -> SmoothWheel {
    wheel_for(id.into(), ScrollTarget::List(list), on_scroll)
}

pub(crate) fn wheel_for_scroller(
    id: impl Into<ElementId>,
    list: ListState,
    scroller: Rc<SmoothScroller>,
    on_scroll: Option<OnScrollHook>,
) -> SmoothWheel {
    wheel_for(id.into(), ScrollTarget::Scroller(list, scroller), on_scroll)
}

pub(crate) fn smooth_div(id: impl Into<ElementId>, inner: Stateful<Div>) -> SmoothScrollDiv {
    SmoothScrollDiv {
        id: id.into(),
        inner,
    }
}

#[cfg(all(test, feature = "shot"))]
#[path = "smooth_scroll_tests.rs"]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::{
        CtrlWheel, FrameInputs, FrameReason, FrameRecord, InputKind, InputTag, Motion, State,
        bring_into_view_shift, clear_touchpad_memory_for_test, ctrl_wheel_action_at,
        format_frame_record, way, wheel_dy,
    };
    use gpui::{Modifiers, Pixels, ScrollDelta, ScrollEvent, point, px, size};

    #[test]
    fn ctrl_wheel_rule_table() {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/ctrl-wheel.tsv");
        for line in table.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            let [case, ctrl, kind, dx, dy, want] = cols[..] else {
                panic!("bad row: {line}");
            };
            let dx: f32 = dx.parse().unwrap();
            let dy: f32 = dy.parse().unwrap();
            let delta = match kind {
                "lines" => ScrollDelta::Lines(point(dx, dy)),
                "pages" => ScrollDelta::Pages(point(dx, dy)),
                "pixels" => ScrollDelta::Pixels(point(px(dx), px(dy))),
                other => panic!("{case}: unknown kind {other}"),
            };
            let want = match want {
                "pass" => CtrlWheel::Pass,
                "swallow" => CtrlWheel::Swallow,
                "zoom:+1" => CtrlWheel::Zoom(1),
                "zoom:-1" => CtrlWheel::Zoom(-1),
                other => panic!("{case}: unknown action {other}"),
            };
            let ev = ScrollEvent {
                delta,
                modifiers: Modifiers {
                    control: ctrl == "yes",
                    ..Default::default()
                },
                ..Default::default()
            };
            clear_touchpad_memory_for_test();
            assert_eq!(ctrl_wheel_action_at(&ev, std::time::Instant::now()), want, "{case}");
        }
        clear_touchpad_memory_for_test();
    }

    const FRAME: f64 = 1000.0 / 60.0;

    #[test]
    fn spring_is_electrons_exact_step() {
        // From rest toward 100 px a critically damped spring covers
        // 1 - (1 + t/tau) e^(-t/tau) of the way, whatever the frame times.
        let mut s = State::new();
        s.by(100.0, Motion::Wheel, -1e4, 1e4);
        let mut t = 0.0;
        for dt in [FRAME, FRAME, 2.0 * FRAME, FRAME, 3.0 * FRAME] {
            s.step(dt);
            t += dt;
            let x = t / 70.0;
            let exact = 100.0 * (1.0 - (1.0 + x) * (-x).exp());
            assert!((s.current - exact).abs() < 1e-9, "{t} ms: {} vs {exact}", s.current);
        }
    }

    #[test]
    fn notches_keep_the_speed_and_converge() {
        let mut s = State::new();
        s.by(100.0, Motion::Wheel, -1e4, 1e4);
        for _ in 0..5 {
            s.step(FRAME);
        }
        let v = s.velocity;
        s.by(100.0, Motion::Wheel, -1e4, 1e4);
        assert_eq!(s.velocity, v);
        let mut frames = 0;
        while s.step(FRAME) {
            frames += 1;
            assert!(frames < 200);
        }
        assert_eq!(s.current, 200.0);
    }

    #[test]
    fn wheel_single_notch_settles_without_overshoot() {
        let mut s = State::new();
        s.by(100.0, Motion::Wheel, -1e4, 1e4);
        let mut last = 0.0;
        let mut frames = 0;
        loop {
            frames += 1;
            let anim = s.step(FRAME);
            assert!(s.current > last && s.current <= 100.0, "frame {frames}: {}", s.current);
            last = s.current;
            if !anim {
                break;
            }
            assert!(frames < 200);
        }
        assert_eq!(s.current, 100.0);
        assert_eq!(frames, 35);
    }

    #[test]
    fn wheel_steady_notches_match_start_lag_and_cut_ripple() {
        let max_rel_change = |steps: &[f64]| -> f64 {
            steps
                .windows(2)
                .map(|win| (win[1] - win[0]).abs() / win[1].abs())
                .fold(0.0_f64, f64::max)
        };

        for gap in [125.0_f64, 80.0_f64] {
            let mut s = State::new();
            let mut old_cur = 0.0_f64;
            let mut old_vel = 0.0_f64;
            let mut old_target = 0.0_f64;
            let w = 1.0 / 70.0;
            let decay = (-w * FRAME).exp();

            let mut new_steps = Vec::with_capacity(120);
            let mut old_steps = Vec::with_capacity(120);
            let mut new_lags = Vec::with_capacity(102);
            let mut old_lags = Vec::with_capacity(102);
            let mut new_100 = 0.0_f64;
            let mut old_100 = 0.0_f64;
            let mut new_250 = 0.0_f64;
            let mut old_250 = 0.0_f64;
            let mut new_lag_1s = 0.0_f64;
            let mut old_lag_1s = 0.0_f64;
            let mut t_in = 0.0_f64;
            let mut notches = 0_usize;

            for frame in 1..=120 {
                let t = frame as f64 * FRAME;
                while t_in <= t {
                    s.by(100.0, Motion::Wheel, -1e5, 1e5);
                    old_target += 100.0;
                    notches += 1;
                    t_in += gap;
                }
                let prev_new = s.current;
                s.step(FRAME);
                new_steps.push(s.current - prev_new);

                let prev_old = old_cur;
                let e = old_cur - old_target;
                let drive = old_vel + w * e;
                old_cur = old_target + (e + drive * FRAME) * decay;
                old_vel = (old_vel - w * drive * FRAME) * decay;
                old_steps.push(old_cur - prev_old);

                if frame == 6 {
                    new_100 = s.current;
                    old_100 = old_cur;
                } else if frame == 15 {
                    new_250 = s.current;
                    old_250 = old_cur;
                } else if frame == 60 {
                    new_lag_1s = s.target - s.current;
                    old_lag_1s = old_target - old_cur;
                }
                if frame > 18 {
                    new_lags.push(s.target - s.current);
                    old_lags.push(old_target - old_cur);
                }
            }

            assert!(new_100 >= old_100, "gap {gap}: @100ms {new_100:.2} vs old {old_100:.2}");
            assert!(new_250 >= old_250, "gap {gap}: @250ms {new_250:.2} vs old {old_250:.2}");
            assert!(
                new_lag_1s <= old_lag_1s,
                "gap {gap}: lag@1s {new_lag_1s:.2} vs old {old_lag_1s:.2}"
            );
            let new_mean_lag = new_lags.iter().sum::<f64>() / new_lags.len() as f64;
            let old_mean_lag = old_lags.iter().sum::<f64>() / old_lags.len() as f64;
            assert!(
                new_mean_lag <= old_mean_lag,
                "gap {gap}: mean lag {new_mean_lag:.2} vs old {old_mean_lag:.2}"
            );

            // After the first 300 ms (18 frames at 60 Hz).
            let old_ripple = max_rel_change(&old_steps[18..]);
            let new_ripple = max_rel_change(&new_steps[18..]);
            assert!(
                new_ripple <= old_ripple * 0.6,
                "gap {gap}: new ripple {new_ripple:.4} vs old {old_ripple:.4}"
            );

            let total_target = notches as f64 * 100.0;
            let mut tail_frames = 0;
            while s.step(FRAME) {
                assert!(s.current <= total_target + 1e-9);
                tail_frames += 1;
                assert!(tail_frames < 200);
            }
            assert_eq!(s.current, total_target);
        }
    }

    #[test]
    fn wheel_mid_glide_step_is_exact_for_any_dt() {
        let make = || {
            let mut s = State::new();
            s.by(100.0, Motion::Wheel, -1e4, 1e4);
            for _ in 0..5 {
                s.step(FRAME);
            }
            s.by(100.0, Motion::Wheel, -1e4, 1e4);
            s
        };
        let mut a = make();
        let mut b = make();
        for dt in [FRAME, FRAME, 2.0 * FRAME, FRAME, 3.0 * FRAME] {
            a.step(dt);
        }
        b.step(8.0 * FRAME);
        assert!((a.current - b.current).abs() < 1e-9);
        assert!((a.velocity - b.velocity).abs() < 1e-9);
        assert!((a.aim - b.aim).abs() < 1e-9);
        assert!((a.wheel_rate - b.wheel_rate).abs() < 1e-9);

        let mut frames = 0;
        while a.step(FRAME) {
            assert!(a.current <= 200.0 + 1e-9);
            frames += 1;
            assert!(frames < 200);
        }
        assert_eq!(a.current, 200.0);
    }

    #[test]
    fn touchpad_stickiness_reclassifies_lines_within_window() {
        use std::time::{Duration, Instant};
        clear_touchpad_memory_for_test();
        let t0 = Instant::now();
        let mut s = State::new();

        assert_eq!(
            s.classify_wheel(Motion::Wheel, t0),
            (
                Motion::Wheel,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: false,
                }
            )
        );
        assert_eq!(
            s.classify_wheel(Motion::Touchpad, t0),
            (
                Motion::Touchpad,
                InputTag {
                    kind: InputKind::Pixels,
                    reclassified: false,
                }
            )
        );
        assert_eq!(
            s.classify_wheel(Motion::Wheel, t0 + Duration::from_millis(40)),
            (
                Motion::Touchpad,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: true,
                }
            )
        );
        // At the 80 ms boundary, still sticky; reclassified Lines do not extend the window.
        assert_eq!(
            s.classify_wheel(Motion::Wheel, t0 + Duration::from_millis(80)),
            (
                Motion::Touchpad,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: true,
                }
            )
        );
        assert_eq!(
            s.classify_wheel(Motion::Wheel, t0 + Duration::from_millis(81)),
            (
                Motion::Wheel,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: false,
                }
            )
        );

        // Stickiness persists after a glide finishes so trailing inertia Lines stay Touchpad.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(s.classify_wheel(Motion::Touchpad, t1).0, Motion::Touchpad);
        s.stop();
        assert_eq!(
            s.classify_wheel(Motion::Wheel, t1 + Duration::from_millis(40)),
            (
                Motion::Touchpad,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: true,
                }
            )
        );
        clear_touchpad_memory_for_test();
    }

    #[test]
    fn touchpad_coasting_shared_between_ctrl_wheel_and_plain_wheel() {
        use std::time::{Duration, Instant};
        clear_touchpad_memory_for_test();
        let t0 = Instant::now();
        let ctrl = Modifiers { control: true, ..Default::default() };
        let plain_px = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            ..Default::default()
        };
        let ctrl_px = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: ctrl,
            ..Default::default()
        };
        let ctrl_line = ScrollEvent {
            delta: ScrollDelta::Lines(point(0.0, 1.0)),
            modifiers: ctrl,
            ..Default::default()
        };

        assert_eq!(ctrl_wheel_action_at(&plain_px, t0), CtrlWheel::Pass);
        assert_eq!(ctrl_wheel_action_at(&ctrl_line, t0 + Duration::from_millis(40)), CtrlWheel::Swallow);
        assert_eq!(ctrl_wheel_action_at(&ctrl_line, t0 + Duration::from_millis(80)), CtrlWheel::Swallow);
        assert_eq!(ctrl_wheel_action_at(&ctrl_line, t0 + Duration::from_millis(81)), CtrlWheel::Zoom(1));

        let t1 = t0 + Duration::from_millis(200);
        let mut s = State::new();
        assert_eq!(ctrl_wheel_action_at(&ctrl_px, t1), CtrlWheel::Swallow);
        assert_eq!(
            s.classify_wheel(Motion::Wheel, t1 + Duration::from_millis(40)),
            (
                Motion::Touchpad,
                InputTag {
                    kind: InputKind::Lines,
                    reclassified: true,
                }
            )
        );
        clear_touchpad_memory_for_test();
    }

    #[test]
    fn device_switch_keeps_speed_continuous() {
        // Wheel -> Touchpad during an active wheel notch train: speed stays within 25% of prior frame.
        let mut s = State::new();
        let mut t_in = 0.0_f64;
        let mut step_before = 0.0_f64;
        for frame in 1..=16 {
            let t = frame as f64 * FRAME;
            while t_in <= t {
                s.by(100.0, Motion::Wheel, -1e5, 1e5);
                t_in += 125.0;
            }
            let prev = s.current;
            s.step(FRAME);
            step_before = s.current - prev;
        }
        let v_before = s.velocity;
        s.by(4.0, Motion::Touchpad, -1e5, 1e5);
        let prev = s.current;
        s.step(FRAME);
        let step_after = s.current - prev;
        assert!(step_after > 0.0);
        assert!(
            (step_after - step_before).abs() / step_before < 0.25,
            "W->T step {step_before:.2} -> {step_after:.2}"
        );
        assert!(
            ((step_after / FRAME) - v_before).abs() / v_before < 0.25,
            "W->T speed {v_before:.3} -> {:.3}",
            step_after / FRAME
        );
        let target = s.target;
        let mut frames = 0;
        while s.step(FRAME) {
            frames += 1;
            assert!(frames < 200);
        }
        assert_eq!(s.current, target);

        // Touchpad -> Wheel across moderate (15 px/frame), fast (50), and flick (200) speeds:
        // initial spring speed stays within 25% of touchpad velocity and settles without overshoot.
        for tp_step in [15.0_f64, 50.0_f64, 200.0_f64] {
            let mut s = State::new();
            for _ in 0..6 {
                s.by(tp_step, Motion::Touchpad, -1e5, 1e5);
                s.step(FRAME);
            }
            let v_before = s.velocity;
            s.by(100.0, Motion::Wheel, -1e5, 1e5);
            let target = s.target;
            let prev = s.current;
            s.step(FRAME);
            let step_after = s.current - prev;
            assert!(
                ((step_after / FRAME) - v_before).abs() / v_before < 0.25,
                "T->W({tp_step}) speed {v_before:.3} -> {:.3}",
                step_after / FRAME
            );
            let mut frames = 0;
            while s.step(FRAME) {
                assert!(s.current <= target + 1e-9, "T->W({tp_step}) overshot {target}");
                frames += 1;
                assert!(frames < 200);
            }
            assert_eq!(s.current, target);
        }
    }

    #[test]
    fn touchpad_is_smoothed_evenly() {
        // Inputs every 8 ms on a 60 Hz display: two in some frames, one in
        // others. Steadily fed, the frame steps settle to the input's pace.
        let mut s = State::new();
        let mut steps = Vec::new();
        let mut t_in = 0.0;
        for frame in 1..=60 {
            let t = frame as f64 * FRAME;
            while t_in + 8.0 <= t {
                t_in += 8.0;
                s.by(2.0, Motion::Touchpad, -1e4, 1e4);
            }
            let before = s.current;
            s.step(FRAME);
            steps.push(s.current - before);
        }
        let tail = &steps[30..];
        let (lo, hi) = tail.iter().fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        // Raw input moves 2 or 4 px a frame; smoothed it stays near 4.17.
        assert!(hi - lo < 1.0, "frame steps {lo:.2}..{hi:.2}");
    }

    #[test]
    fn caret_follow_is_smooth_and_exact() {
        // One line past the edge: spread over frames, never past the line.
        let mut s = State::new();
        s.by(32.4, Motion::Caret, -1e4, 1e4);
        let mut last = 0.0;
        let mut frames = 0;
        while s.step(FRAME) {
            assert!(s.current > last && s.current <= 32.4);
            last = s.current;
            frames += 1;
        }
        assert_eq!(s.current, 32.4);
        assert!((4..30).contains(&frames), "{frames} frames");
    }

    #[test]
    fn held_arrow_reaims_the_caret_glide() {
        // Shifts are measured from where the list is: a nearer one in the
        // same direction keeps the target, a farther one moves it there.
        let mut s = State::new();
        s.by(30.0, Motion::Caret, -1e4, 1e4);
        s.step(FRAME);
        let at = s.current;
        s.by(10.0, Motion::Caret, -1e4, 1e4);
        assert_eq!(s.target, 30.0);
        s.by(50.0, Motion::Caret, -1e4, 1e4);
        assert_eq!(s.target, at + 50.0);
        s.by(-5.0, Motion::Caret, -1e4, 1e4);
        assert_eq!(s.target, at - 5.0);
        // Over a held key the motion never stalls.
        let mut s = State::new();
        let mut last = 0.0;
        for frame in 0..60 {
            if frame % 2 == 0 {
                // Each repeat puts the caret a 24 px line farther down.
                let shift = 24.0 * (frame / 2 + 1) as f64 - s.current;
                s.by(shift, Motion::Caret, -1e4, 1e4);
            }
            s.step(FRAME);
            assert!(s.current > last, "frame {frame} stood still");
            last = s.current;
        }
    }

    #[test]
    fn drag_reaims_and_springs_fast() {
        // Each move gives the page's new aim from where it is now; the
        // spring (tau 30) keeps its speed and lands without overshoot.
        let mut s = State::new();
        s.by(300.0, Motion::Drag, -1e4, 1e4);
        s.step(FRAME);
        let at = s.current;
        s.by(400.0 - at, Motion::Drag, -1e4, 1e4);
        assert_eq!(s.target, 400.0);
        let mut frames = 1;
        while s.step(FRAME) {
            assert!(s.current <= 400.0 + 1e-9);
            frames += 1;
        }
        assert!(frames < 20, "{frames} frames");
    }

    /// The scroll offset [`way`] leads to.
    fn offset_at(thumb: f64, page: (f64, Pixels), press: (f64, Pixels), end: Pixels) -> Pixels {
        let (from, step) = way(thumb, page, press, end);
        from + step
    }

    #[test]
    fn a_held_thumb_takes_the_page_with_it() {
        let (top, end) = ((0.0, px(0.0)), px(10_000.0));
        assert_eq!(offset_at(1.0, top, top, end), end);
        assert_eq!(offset_at(0.5, top, top, end), px(5_000.0));
    }

    /// Rows measured since have set the thumb and the page apart.
    #[test]
    fn a_thumb_taken_hold_of_moves_the_page_from_where_it_is() {
        let (press, end) = ((0.25, px(5_000.0)), px(10_000.0));
        let at = |thumb: f64| offset_at(thumb, press, press, end);
        assert_eq!(at(0.25), px(5_000.0), "not moved yet");
        assert_eq!(at(0.125), px(2_500.0));
        assert_eq!(at(0.0), px(0.0), "the top");
        assert_eq!(at(0.625), px(7_500.0));
        assert_eq!(at(1.0), end, "the end");
    }

    /// Pressed 20000 px down a page of 80000; until it moves, idle frames find
    /// 2000 px more above it and 28000 below.
    #[test]
    fn a_small_move_goes_its_way_whatever_was_measured_since_the_press() {
        let (view, start) = (px(600.0), px(22_000.0));
        let pressed = f64::from(px(20_000.0) / (px(80_000.0) - view));
        let press = (pressed, start);
        let at = |thumb: f64| offset_at(thumb, press, press, px(110_000.0) - view);
        assert_eq!(at(pressed), start, "back where it was pressed");
        assert!(at(pressed - 0.001) < start && at(pressed - 0.001) > start - px(200.0), "{:?}", at(pressed - 0.001));
        assert!(at(pressed + 0.001) > start && at(pressed + 0.001) < start + px(200.0), "{:?}", at(pressed + 0.001));
    }

    /// The page is at 2000 px with the thumb at 0.125, pressed at 0.5 and
    /// 6000 px: a move goes on from the page up to the press, beyond it from
    /// the press.
    #[test]
    fn a_move_goes_toward_the_next_fixed_place() {
        let (page, press, end) = ((0.125, px(2_000.0)), (0.5, px(6_000.0)), px(10_000.0));
        assert_eq!(offset_at(0.0625, page, press, end), px(1_000.0), "toward the top");
        assert_eq!(offset_at(0.3125, page, press, end), px(4_000.0), "toward the press");
        assert_eq!(way(0.5, page, press, end), (px(6_000.0), px(0.0)), "at the press");
        assert_eq!(offset_at(0.75, page, press, end), px(8_000.0), "past the press");
        assert_eq!(offset_at(1.0, page, press, end), end);
    }

    #[test]
    fn a_wheel_or_key_takes_over_from_a_dragged_thumb_where_the_page_is() {
        for motion in [Motion::Wheel, Motion::Touchpad, Motion::Caret] {
            let mut s = State::new();
            s.by(5000.0, Motion::Drag, -1e4, 1e4);
            s.step(FRAME);
            assert!(s.current > 0.0);
            // The page is short of the thumb: up means up from here.
            s.by(-600.0, motion, -1e4, 1e4);
            assert_eq!((s.target - s.current, s.velocity), (-600.0, 0.0), "{motion:?}");
            let from = s.current;
            while s.step(FRAME) {
                assert!(s.current <= from, "{motion:?} went on down");
            }
            assert_eq!(s.current, from - 600.0, "{motion:?}");
        }
    }

    #[test]
    fn frame_clock_counts_whole_refreshes() {
        use std::time::{Duration, Instant};
        let mut s = State::new();
        let t0 = Instant::now();
        assert_eq!(s.frame_dt(t0, FRAME), FRAME);
        let late = t0 + Duration::from_micros(19_400);
        assert_eq!(s.frame_dt(late, FRAME), FRAME);
        let skipped = late + Duration::from_micros(32_000);
        assert_eq!(s.frame_dt(skipped, FRAME), 2.0 * FRAME);
    }

    #[test]
    fn bring_into_view_shift_matches_bounds() {
        let (vt, vb, m) = (px(100.0), px(700.0), px(12.0));
        assert_eq!(bring_into_view_shift(px(200.0), px(224.0), vt, vb, m), px(0.0));
        assert_eq!(bring_into_view_shift(px(90.0), px(114.0), vt, vb, m), px(-22.0));
        assert_eq!(bring_into_view_shift(px(680.0), px(704.0), vt, vb, m), px(16.0));
    }

    #[test]
    fn wheel_notches_spring_and_touchpad_pixels_smooth() {
        let page = size(px(400.0), px(600.0));
        let (notch, m) = wheel_dy(ScrollDelta::Lines(point(0.0, -3.0)), page).unwrap();
        assert!((notch - 100.0).abs() < 0.01, "{notch}");
        assert_eq!(m, Motion::Wheel);
        assert_eq!(wheel_dy(ScrollDelta::Lines(point(5.0, -1.0)), page), None);
        assert_eq!(wheel_dy(ScrollDelta::Pixels(point(px(0.0), px(-6.0))), page), Some((6.0, Motion::Touchpad)));
        let notch = ScrollDelta::Pages(point(0.0, -1.0));
        assert_eq!(wheel_dy(notch, page), Some((600.0, Motion::Wheel)), "a screen a notch");
        clear_touchpad_memory_for_test();
        assert_eq!(
            ctrl_wheel_action_at(
                &ScrollEvent {
                    delta: notch,
                    modifiers: Modifiers {
                        control: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                std::time::Instant::now(),
            ),
            CtrlWheel::Zoom(-1),
        );
    }

    #[test]
    fn outline_drag_settles_far_jump_fast_and_does_not_merge() {
        let mut s = State::new();
        s.outline = true;
        s.by(180_000.0, Motion::Drag, -1e6, 1e6);
        let mut frames = 0;
        while s.step(FRAME) {
            frames += 1;
            assert!(frames < 100, "stuck");
        }
        let elapsed_ms = frames as f64 * FRAME;
        assert!(elapsed_ms < 550.0, "far jump took {elapsed_ms:.1} ms ({frames} frames)");
        assert_eq!(s.current, 180_000.0);

        // Interrupting an active outline glide with a new scroll must stop first
        // rather than summing remaining `left` onto the new delta.
        let mut s = State::new();
        s.outline = true;
        s.epoch = s.epoch.wrapping_add(1);
        s.by(50_000.0, Motion::Drag, -1e6, 1e6);
        s.step(FRAME);
        assert!(s.target - s.current > 40_000.0);
        // Simulate user scroll / new outline jump cancelling the prior outline glide:
        s.epoch = s.epoch.wrapping_add(1);
        s.stop();
        assert!(!s.outline);
        s.by(120.0, Motion::Wheel, -1e6, 1e6);
        assert_eq!(s.target, 120.0);
        assert_eq!(s.epoch, 2);
    }

    #[test]
    fn panel_scroll_policy_respects_mode_and_reduced_motion() {
        use super::{clamp_delta, external_scroll_changed, is_instant_for};
        use crate::settings::SmoothScrollMode;

        assert!(is_instant_for(SmoothScrollMode::Off, false, Motion::Wheel));
        assert!(is_instant_for(SmoothScrollMode::Off, false, Motion::Touchpad));
        assert!(is_instant_for(SmoothScrollMode::Touchpad, false, Motion::Wheel));
        assert!(!is_instant_for(SmoothScrollMode::Touchpad, false, Motion::Touchpad));
        assert!(!is_instant_for(SmoothScrollMode::All, false, Motion::Wheel));
        assert!(!is_instant_for(SmoothScrollMode::All, false, Motion::Touchpad));
        assert!(is_instant_for(SmoothScrollMode::All, true, Motion::Wheel));
        assert!(is_instant_for(SmoothScrollMode::All, true, Motion::Touchpad));

        // At top/bottom boundaries with no active glide, clamped delta is 0 so wheel chains out.
        assert_eq!(clamp_delta(0.0, 200.0, -50.0).2, 0.0);
        assert_eq!(clamp_delta(200.0, 200.0, 50.0).2, 0.0);
        assert_eq!(clamp_delta(50.0, 200.0, 200.0).2, 150.0);

        // External scroll (e.g., keyboard paging or scroll_to_item) > 0.5 px cancels glide.
        assert!(!external_scroll_changed(40.2, 40.0));
        assert!(external_scroll_changed(68.0, 40.0));
    }

    #[test]
    fn outline_retarget_clamps_velocity_extends_and_stops_without_overshoot() {
        // Downward glide whose remaining target shrinks (overestimated list):
        // velocity clamps to remaining/tau so the spring never overshoots or reverses.
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = 1.0;
        s.by(4000.0, Motion::Drag, -1e6, 1e6);
        for _ in 0..4 {
            assert!(s.step(FRAME));
        }
        let before = s.current;
        s.retarget_outline(120.0);
        assert_eq!(s.target, before + 120.0);
        assert!(s.velocity <= 120.0 / Motion::Drag.tau_ms() + 1e-9);
        let mut last = before;
        while s.step(FRAME) {
            assert!(s.current >= last, "downward retarget moved backward");
            assert!(s.current <= before + 120.0 + 1e-9, "downward retarget overshot");
            last = s.current;
        }
        assert!((s.current - (before + 120.0)).abs() < 1e-6);

        // Downward glide whose target expands (underestimated list): extends smoothly.
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = 1.0;
        s.by(1000.0, Motion::Drag, -1e6, 1e6);
        s.step(FRAME);
        let at = s.current;
        s.retarget_outline(2500.0);
        assert_eq!(s.target, at + 2500.0);
        let mut prev = at;
        while s.step(FRAME) {
            assert!(s.current >= prev);
            assert!(s.current <= at + 2500.0 + 1e-9);
            prev = s.current;
        }
        assert!((s.current - (at + 2500.0)).abs() < 1e-6);

        // Zero or opposite-sign remaining stops immediately without reversing.
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = 1.0;
        s.by(1000.0, Motion::Drag, -1e6, 1e6);
        s.step(FRAME);
        let pos = s.current;
        s.retarget_outline(-20.0);
        assert_eq!(s.target, pos);
        assert_eq!(s.velocity, 0.0);
        assert!(!s.step(FRAME));
        assert_eq!(s.current, pos);

        // Upward glide mirrors downward behavior.
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = -1.0;
        s.by(-4000.0, Motion::Drag, -1e6, 1e6);
        for _ in 0..4 {
            assert!(s.step(FRAME));
        }
        let before = s.current;
        s.retarget_outline(-150.0);
        assert_eq!(s.target, before - 150.0);
        assert!(s.velocity >= -150.0 / Motion::Drag.tau_ms() - 1e-9);
        let mut last = before;
        while s.step(FRAME) {
            assert!(s.current <= last, "upward retarget moved backward");
            assert!(s.current >= before - 150.0 - 1e-9, "upward retarget overshot");
            last = s.current;
        }
        assert!((s.current - (before - 150.0)).abs() < 1e-6);
    }

    #[test]
    fn frame_log_formats_paced_immediate_and_refresh_records() {
        let immediate = FrameRecord {
            ms: 0.0,
            reason: FrameReason::Immediate,
            motion: Motion::Wheel,
            pos: 12.5,
            step: 12.5,
            target: 100.0,
            inputs: FrameInputs {
                lines: true,
                pixels: false,
                reclassified_lines: false,
            },
            present_before: 41,
            present_count: Some(42),
            shown_refresh: Some(1000),
        };
        assert_eq!(
            format_frame_record(0, &immediate),
            "  frame #0: t=0.0ms reason=immediate motion=wheel pos=12.50 step=+12.50 target=100.00 in=Lines present=42 refresh=1000"
        );

        let paced = FrameRecord {
            ms: 16.7,
            reason: FrameReason::Paced,
            motion: Motion::Touchpad,
            pos: 31.25,
            step: 18.75,
            target: 100.0,
            inputs: FrameInputs {
                lines: false,
                pixels: true,
                reclassified_lines: true,
            },
            present_before: 42,
            present_count: Some(43),
            shown_refresh: Some(1001),
        };
        assert_eq!(
            format_frame_record(1, &paced),
            "  frame #1: t=16.7ms reason=paced motion=touchpad pos=31.25 step=+18.75 target=100.00 in=Pixels+Lines(reclassified) present=43 refresh=1001"
        );

        let refresh = FrameRecord {
            ms: 22.0,
            reason: FrameReason::Refresh,
            motion: Motion::Caret,
            pos: 26.25,
            step: -5.0,
            target: 0.0,
            inputs: FrameInputs::default(),
            present_before: 43,
            present_count: Some(44),
            shown_refresh: None,
        };
        assert_eq!(
            format_frame_record(2, &refresh),
            "  frame #2: t=22.0ms reason=refresh motion=caret pos=26.25 step=-5.00 target=0.00 present=44"
        );

        let other = FrameRecord {
            ms: 27.5,
            reason: FrameReason::Other,
            motion: Motion::Drag,
            pos: 20.0,
            step: -6.25,
            target: 0.0,
            inputs: FrameInputs {
                lines: false,
                pixels: false,
                reclassified_lines: true,
            },
            present_before: 44,
            present_count: None,
            shown_refresh: None,
        };
        assert_eq!(
            format_frame_record(3, &other),
            "  frame #3: t=27.5ms reason=other motion=drag pos=20.00 step=-6.25 target=0.00 in=Lines(reclassified)"
        );
    }

    #[test]
    fn frame_log_records_only_when_switch_is_on() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();

        let mut off = State::new();
        off.by(100.0, Motion::Wheel, -1e4, 1e4);
        off.note_input(InputTag {
            kind: InputKind::Lines,
            reclassified: false,
        });
        off.step(FRAME);
        off.record_frame(t0, false, FrameReason::Immediate, off.current, 1);
        assert!(off.pending_inputs.is_empty());
        off.step(FRAME);
        off.record_frame(t0 + Duration::from_millis(16), false, FrameReason::Paced, 10.0, 2);
        assert_eq!(off.frames.len(), 2);
        assert!(off.frame_log.is_empty());

        let mut on = State::new();
        on.by(100.0, Motion::Wheel, -1e4, 1e4);
        on.note_input(InputTag {
            kind: InputKind::Lines,
            reclassified: false,
        });
        let prev0 = on.current;
        on.step(FRAME);
        let step0 = on.current - prev0;
        on.record_frame(t0, true, FrameReason::Immediate, step0, 10);

        let prev1 = on.current;
        on.step(FRAME);
        let step1 = on.current - prev1;
        on.record_frame(t0 + Duration::from_millis(16), true, FrameReason::Paced, step1, 11);

        on.by(4.0, Motion::Touchpad, -1e4, 1e4);
        on.note_input(InputTag {
            kind: InputKind::Lines,
            reclassified: true,
        });
        let prev2 = on.current;
        on.step(FRAME);
        let step2 = on.current - prev2;
        on.record_frame(t0 + Duration::from_millis(21), true, FrameReason::Other, step2, 11);

        assert_eq!(on.frame_log.len(), 3);
        assert_eq!(on.frame_log[0].ms, 0.0);
        assert_eq!(on.frame_log[0].reason, FrameReason::Immediate);
        assert_eq!(on.frame_log[0].motion, Motion::Wheel);
        assert!(on.frame_log[0].inputs.lines);
        assert_eq!(on.frame_log[0].step, step0);
        assert_eq!(on.frame_log[0].target, 100.0);
        assert_eq!(on.frame_log[0].present_count, Some(11));

        assert!((on.frame_log[1].ms - 16.0).abs() < 1e-6);
        assert_eq!(on.frame_log[1].reason, FrameReason::Paced);
        assert_eq!(on.frame_log[1].motion, Motion::Wheel);
        assert!(on.frame_log[1].inputs.is_empty());
        assert_eq!(on.frame_log[1].step, step1);
        assert_eq!(on.frame_log[1].present_count, None);

        assert!((on.frame_log[2].ms - 21.0).abs() < 1e-6);
        assert_eq!(on.frame_log[2].reason, FrameReason::Other);
        assert_eq!(on.frame_log[2].motion, Motion::Touchpad);
        assert!(on.frame_log[2].inputs.reclassified_lines);
        assert_eq!(on.frame_log[2].step, step2);
        assert_eq!(on.frame_log[2].present_count, None);

        on.stop();
        assert!(on.frame_log.is_empty());
    }

    #[test]
    fn clamped_zero_remaining_ends_glide_and_clears_velocity() {
        let mut s = State::new();
        s.by(500.0, Motion::Drag, -1000.0, 1000.0);
        s.step(FRAME);
        assert!(s.active && s.velocity > 0.0);
        // Bounds say the page is already at the end: the old aim is clamped to 0.
        s.by(200.0, Motion::Drag, -500.0, 0.0);
        assert!(!s.active);
        assert_eq!(s.target, s.current);
        assert_eq!(s.velocity, 0.0);
        assert_eq!(s.carry, 0.0);
    }

    #[test]
    fn outline_retarget_with_carry_does_not_drift() {
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = 1.0;
        s.by(100.0, Motion::Wheel, -1000.0, 1000.0);
        s.step(FRAME);
        // Simulate a small first step kept as carry (nothing applied to list yet).
        let carried = s.current;
        s.carry = carried;
        s.retarget_outline(50.0);
        assert_eq!(s.target, 50.0);
        assert!(s.velocity >= 0.0);
        // When remaining is already less than carry, target drops to applied + remaining
        // and velocity clears without going backward.
        let mut s = State::new();
        s.outline = true;
        s.outline_dir = 1.0;
        s.by(100.0, Motion::Wheel, -1000.0, 1000.0);
        s.step(FRAME);
        s.carry = s.current;
        let less = s.carry * 0.5;
        s.retarget_outline(less);
        assert_eq!(s.current, less);
        assert_eq!(s.target, less);
        assert_eq!(s.velocity, 0.0);
    }
}

fn frame_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MARKLORE_FRAME_LOG").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
fn current_frame_reason() -> FrameReason {
    match gpui_fast_windows::present_stats::active_draw_reason() {
        gpui_fast_windows::present_stats::DrawReason::Paced => FrameReason::Paced,
        gpui_fast_windows::present_stats::DrawReason::Immediate => FrameReason::Immediate,
        gpui_fast_windows::present_stats::DrawReason::Refresh => FrameReason::Refresh,
        gpui_fast_windows::present_stats::DrawReason::Other => FrameReason::Other,
    }
}

#[cfg(not(windows))]
fn current_frame_reason() -> FrameReason {
    FrameReason::Other
}

#[cfg(windows)]
fn current_present_count() -> u32 {
    gpui_fast_windows::present_stats::last_present_count()
}

#[cfg(not(windows))]
fn current_present_count() -> u32 {
    0
}

#[cfg(windows)]
fn attach_present_refreshes(
    records: &mut [FrameRecord],
    samples: &[gpui_fast_windows::present_stats::PresentSample],
) {
    let mut shown_by_present = std::collections::HashMap::new();
    for s in samples {
        if s.ok && s.shown_refresh != 0 {
            shown_by_present
                .entry(s.shown_present_count)
                .or_insert(s.shown_refresh);
        }
    }
    for rec in records {
        if let Some(pc) = rec.present_count {
            rec.shown_refresh = shown_by_present.get(&pc).copied();
        }
    }
}

#[cfg(not(windows))]
fn attach_present_refreshes(_records: &mut [FrameRecord], _samples: &[()]) {}

fn format_frame_record(index: usize, rec: &FrameRecord) -> String {
    use std::fmt::Write as _;
    let mut line = format!(
        "  frame #{index}: t={:.1}ms reason={} motion={} pos={:.2} step={:+.2} target={:.2}",
        rec.ms,
        rec.reason.as_str(),
        rec.motion.as_str(),
        rec.pos,
        rec.step,
        rec.target,
    );
    if !rec.inputs.is_empty() {
        line.push_str(" in=");
        rec.inputs.write_to(&mut line);
    }
    if let Some(present) = rec.present_count {
        let _ = write!(line, " present={present}");
    }
    if let Some(refresh) = rec.shown_refresh {
        let _ = write!(line, " refresh={refresh}");
    }
    line
}

/// One line in `marklore-gate.log` per finished glide (the first 30 of a
/// session, or all glides when `MARKLORE_FRAME_LOG=1`): how many frames it
/// drew, the time between them, how many refreshes each frame stepped, and
/// how the presents reached the screen.
fn log_glide(frames: &[Instant], mut frame_log: Vec<FrameRecord>, steps: [u32; 3], motion: Motion) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LOGGED: AtomicUsize = AtomicUsize::new(0);
    let detailed = frame_log_enabled();
    if frames.len() < 3 || (!detailed && LOGGED.fetch_add(1, Ordering::Relaxed) >= 30) {
        return;
    }
    let samples = present_samples();
    if detailed {
        attach_present_refreshes(&mut frame_log, &samples);
    }
    let shown = present_summary(samples);
    let mut gaps: Vec<f64> = frames.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    gaps.sort_by(f64::total_cmp);
    let pick = |q: f64| gaps[((gaps.len() - 1) as f64 * q).round() as usize];
    let mut out = format!(
        "glide ({motion:?}): {} frames over {:.0} ms; frame gap ms mean {mean:.1} median {:.1} p95 {:.1} max {:.1}; refresh {:.2} ms, frames stepped 1/2/3+ refreshes: {}/{}/{}; {shown}",
        frames.len(),
        (frames[frames.len() - 1] - frames[0]).as_secs_f64() * 1000.0,
        pick(0.5),
        pick(0.95),
        pick(1.0),
        refresh_period_ms(),
        steps[0],
        steps[1],
        steps[2],
    );
    if detailed {
        for (ix, rec) in frame_log.iter().enumerate() {
            out.push('\n');
            out.push_str(&format_frame_record(ix, rec));
        }
    }
    crate::log(&out);
}

#[cfg(test)]
thread_local! {
    static TEST_REFRESH_PERIOD_MS: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, feature = "shot"))]
pub(crate) fn with_refresh_period_ms<R>(period_ms: f64, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<f64>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_REFRESH_PERIOD_MS.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(TEST_REFRESH_PERIOD_MS.with(|c| c.replace(Some(period_ms))));
    f()
}

/// The display's refresh period in ms (DWM on Windows), else 60 Hz.
pub(crate) fn refresh_period_ms() -> f64 {
    #[cfg(test)]
    if let Some(ms) = TEST_REFRESH_PERIOD_MS.with(|c| c.get()) {
        return ms;
    }
    crate::motion::refresh_period().as_secs_f64() * 1000.0
}

/// The swap chain's present samples since the last call (Windows, gpui-fast).
#[cfg(windows)]
pub(crate) fn present_samples() -> Vec<gpui_fast_windows::present_stats::PresentSample> {
    gpui_fast_windows::present_stats::take()
}

#[cfg(not(windows))]
pub(crate) fn present_samples() -> Vec<()> {
    Vec::new()
}

/// How the glide's presents reached the screen: frames shown, refreshes they
/// spanned (more refreshes than frames: a frame stayed up twice, a stutter),
/// and how many presents were queued behind the one on screen. Frames shown
/// before the glide are left out (the gap after them is idle time).
#[cfg(windows)]
pub(crate) fn present_summary(samples: Vec<gpui_fast_windows::present_stats::PresentSample>) -> String {
    // Only frames presented during the glide (the first sample's own present
    // onwards): earlier ones were shown before it, after the idle time.
    let first_own = samples.first().map_or(0, |s| s.last_present_count);
    let ok: Vec<_> = samples
        .iter()
        .filter(|s| s.ok && s.shown_refresh != 0 && s.shown_present_count.wrapping_sub(first_own) < u32::MAX / 2)
        .collect();
    if ok.len() < 2 {
        return format!("present stats unavailable ({} presents)", samples.len());
    }
    let (first, last) = (ok[0], ok[ok.len() - 1]);
    let frames = last.shown_present_count.wrapping_sub(first.shown_present_count);
    let refreshes = last.shown_refresh.wrapping_sub(first.shown_refresh);
    // Refresh steps between consecutive shown presents: 1 is smooth.
    let mut longest = 0u32;
    let mut held = 0u32;
    for w in ok.windows(2) {
        let dp = w[1].shown_present_count.wrapping_sub(w[0].shown_present_count);
        let dr = w[1].shown_refresh.wrapping_sub(w[0].shown_refresh);
        if dp > 0 && dr > dp {
            held += dr - dp;
            longest = longest.max(dr / dp.max(1));
        }
    }
    let queued: Vec<u32> = ok.iter().map(|s| s.last_present_count.wrapping_sub(s.shown_present_count)).collect();
    let q_max = queued.iter().copied().max().unwrap_or(0);
    let q_mean = queued.iter().map(|&q| q as f64).sum::<f64>() / queued.len() as f64;
    format!(
        "present sync {}: shown {frames} frames over {refreshes} refreshes ({held} refreshes held a frame again, longest step {longest}); queued behind screen mean {q_mean:.1} max {q_max}",
        gpui_fast_windows::present_stats::sync_interval()
    )
}

#[cfg(not(windows))]
pub(crate) fn present_summary(_: Vec<()>) -> String {
    String::new()
}
