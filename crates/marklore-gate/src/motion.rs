//! Timings for chrome transitions. Content layout and scrolling own their clocks.
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, rc::Rc, sync::OnceLock, time::{Duration, Instant}};

use gpui::{Animation, AnimationExt, AnyElement, App, Bounds, ContentMask,
    Corners, DispatchPhase, Div, Edges, Element, ElementId, Entity, EntityId, GlobalElementId,
    HitboxBehavior, HitboxId, Hsla, InspectorElementId, IntoElement, LayoutId, ListState,
    MouseButton, MouseExitEvent, MouseMoveEvent, Pixels, Point, RenderOnce, Rgba, SharedString,
    Stateful, Window, WindowId, canvas, div, fill, point, prelude::*, px, relative, size};
use marklore_core::edit::TextPath;

const DEFAULT_REFRESH_HZ: f64 = 60.0;
const SETTLE_EPS_SECS: f64 = 0.0005;
const TAB_PREVIEW_MS: u64 = 120;
const SWITCH_MS: u64 = 150;
pub const SEGMENT_MS: u64 = 160;
const DOCK_SLIDE_MS: u64 = 160;
const TAB_FOLD_MS: u64 = 220;
const DOCK_TRAVEL: f32 = 14.0;
pub(crate) const FOLD_MIN_MS: u64 = 180;
pub(crate) const FOLD_MAX_MS: u64 = 260;
pub(crate) const FOLD_SHORT_PX: f32 = 120.0;
pub(crate) const FOLD_BULK_LIMIT: usize = 8;
const FOLD_HEIGHT_CACHE_LIMIT: usize = 256;
pub const BUTTON_TINT: Duration = crate::shell_style::motion::FAST;
pub const CHEVRON: Duration = crate::shell_style::motion::BASE;
pub const TAB_PREVIEW: Duration = Duration::from_millis(TAB_PREVIEW_MS);
/// tab-bar.css `.tab-group-lines`: opacity 140ms ease-out.
pub const GROUP_LINES: Duration = crate::shell_style::motion::BASE;
pub const SWITCH: Duration = Duration::from_millis(SWITCH_MS);
pub const GROUP_TINT: Duration = crate::shell_style::motion::SLOW;
pub const DOCK_SLIDE: Duration = Duration::from_millis(DOCK_SLIDE_MS);
pub const TAB_FOLD: Duration = Duration::from_millis(TAB_FOLD_MS);

/// Live reduced-motion state: gpui-fast-windows mirrors the Windows
/// "Show animations" setting into `cx.reduce_motion()` at window creation and
/// on WM_SETTINGCHANGE, so a change applies without a restart.
pub(crate) fn reduced_motion(cx: &App) -> bool {
    cx.reduce_motion()
}

pub fn enabled(cx: &App) -> bool {
    static SCRIPT_ALLOWS: OnceLock<bool> = OnceLock::new();
    !cx.reduce_motion() && *SCRIPT_ALLOWS.get_or_init(|| {
        if std::env::args_os().any(|arg| arg == "--script") {
            // Keep the existing regression screenshots on the original, settled frame.
            return cfg!(feature = "shot")
                && std::env::var_os("MARKLORE_CHROME_MOTION").is_some_and(|v| v == "on");
        }
        true
    })
}

type Easing = fn(f32) -> f32;

pub const EASE: Easing = |t| cubic_bezier(t, 0.25, 0.1, 0.25, 1.0);
pub const EASE_OUT: Easing = |t| cubic_bezier(t, 0.0, 0.0, 0.58, 1.0);
pub const EASE_GEOMETRY: Easing = |t| cubic_bezier(t, 0.22, 1.0, 0.36, 1.0);

fn cubic_bezier(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    if t <= 0.0 || t >= 1.0 {
        return t;
    }
    let at = |u: f32, a: f32, b: f32| {
        let v = 1.0 - u;
        3.0 * v * v * u * a + 3.0 * v * u * u * b + u * u * u
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..16 {
        let u = (low + high) * 0.5;
        if at(u, x1, x2) < t { low = u; } else { high = u; }
    }
    at((low + high) * 0.5, y1, y2)
}

pub fn fade<D: Styled + IntoElement + 'static>(
    id: impl Into<ElementId>,
    element: D,
    duration: Duration,
    cx: &App,
) -> AnyElement {
    if !enabled(cx) {
        return element.into_any_element();
    }
    let id = id.into();
    #[cfg(feature = "shot")]
    let trace = fade_trace(&id);
    element
        .with_animation(id, Animation::new(duration).with_easing(EASE_OUT), move |element, opacity| {
            #[cfg(feature = "shot")]
            if let Some(id) = &trace {
                crate::log(&format!("motion {id} at={:?} opacity={opacity:.4}", Instant::now()));
            }
            element.opacity(opacity)
        })
        .into_any_element()
}

#[cfg(feature = "shot")]
fn fade_trace(id: &ElementId) -> Option<String> {
    tracing().then(|| id.to_string())
}

#[cfg(feature = "shot")]
fn tracing() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("MARKLORE_CHROME_MOTION_TRACE").is_some())
}

/// The display's refresh period (DWM on Windows), else 60 Hz.
pub(crate) fn refresh_period() -> Duration {
    #[cfg(windows)]
    if let Some(period) = gpui_fast_windows::present_stats::refresh_period() {
        return period;
    }
    let period_secs = 1.0 / DEFAULT_REFRESH_HZ;
    Duration::from_secs_f64(period_secs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameTick {
    pub(crate) seq: u64,
    pub(crate) time: Duration,
    pub(crate) period: Duration,
}

#[derive(Default)]
struct FrameClock {
    seq: u64,
    time: Duration,
    last_wall: Option<Instant>,
    current: Option<FrameTick>,
}

impl FrameClock {
    fn advance(&mut self, wall_now: Instant, period: Duration) -> FrameTick {
        let refreshes = match self.last_wall {
            None => 1.0,
            Some(prev) => {
                (wall_now.saturating_duration_since(prev).as_secs_f64() / period.as_secs_f64())
                    .round()
                    .clamp(1.0, 4.0)
            }
        };
        let step = Duration::from_secs_f64(refreshes * period.as_secs_f64());
        self.seq += 1;
        self.time = self.time.saturating_add(step);
        self.last_wall = Some(wall_now);
        FrameTick { seq: self.seq, time: self.time, period }
    }
}

thread_local! {
    static FRAME_CLOCKS: RefCell<HashMap<WindowId, FrameClock>> = RefCell::new(HashMap::new());
}

fn finish_frame_tick(window_id: WindowId) {
    FRAME_CLOCKS.with(|clocks| {
        if let Some(clock) = clocks.borrow_mut().get_mut(&window_id) {
            clock.current = None;
        }
    });
}

/// One refresh-quantised clock reading per window draw, shared by all tweens.
pub(crate) fn frame_tick(window: &Window, cx: &mut App) -> FrameTick {
    let window_id = window.window_handle().window_id();
    let mut need_defer = false;
    let tick = FRAME_CLOCKS.with(|clocks| {
        let mut clocks = clocks.borrow_mut();
        let clock = clocks.entry(window_id).or_default();
        if let Some(tick) = clock.current {
            return tick;
        }
        let tick = clock.advance(Instant::now(), refresh_period());
        clock.current = Some(tick);
        need_defer = true;
        tick
    });
    if need_defer {
        cx.defer(move |_| finish_frame_tick(window_id));
    }
    tick
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TweenState {
    Idle,
    Pending(u64),
    Running(Duration),
}

#[derive(Clone, Copy)]
pub(crate) struct Tween<T> {
    from: T,
    target: T,
    state: TweenState,
    #[cfg(feature = "shot")]
    frames: u32,
    #[cfg(feature = "shot")]
    nonzero: u32,
    #[cfg(feature = "shot")]
    last_seq: u64,
    #[cfg(feature = "shot")]
    last_step_time: Option<Duration>,
    #[cfg(feature = "shot")]
    dt_min_ms: f64,
    #[cfg(feature = "shot")]
    dt_max_ms: f64,
}

impl<T: Copy + PartialEq> Tween<T> {
    pub(crate) fn new(seed: T) -> Self {
        Self {
            from: seed,
            target: seed,
            state: TweenState::Idle,
            #[cfg(feature = "shot")]
            frames: 0,
            #[cfg(feature = "shot")]
            nonzero: 0,
            #[cfg(feature = "shot")]
            last_seq: 0,
            #[cfg(feature = "shot")]
            last_step_time: None,
            #[cfg(feature = "shot")]
            dt_min_ms: f64::INFINITY,
            #[cfg(feature = "shot")]
            dt_max_ms: 0.0,
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        matches!(self.state, TweenState::Idle)
    }

    pub(crate) fn settled(&self, target: T) -> bool {
        self.is_idle() && self.target == target
    }

    pub(crate) fn sample(
        &mut self,
        target: T,
        tick: FrameTick,
        timing: (Duration, Easing),
        mix: impl Fn(T, T, f32) -> T,
        label: impl FnOnce() -> String,
    ) -> (T, bool) {
        self.sample_with(target, tick, timing, mix, label, true)
    }

    pub(crate) fn sample_immediate(
        &mut self,
        target: T,
        tick: FrameTick,
        timing: (Duration, Easing),
        mix: impl Fn(T, T, f32) -> T,
        label: impl FnOnce() -> String,
    ) -> (T, bool) {
        self.sample_with(target, tick, timing, mix, label, false)
    }

    fn sample_with(
        &mut self,
        target: T,
        tick: FrameTick,
        timing: (Duration, Easing),
        mix: impl Fn(T, T, f32) -> T,
        _label: impl FnOnce() -> String,
        defer_first: bool,
    ) -> (T, bool) {
        #[cfg(feature = "shot")]
        let before = self.state;
        let value = self.value_with(target, tick, timing, mix, defer_first);
        #[cfg(feature = "shot")]
        if tracing() {
            let new_frame = self.last_seq != tick.seq;
            self.last_seq = tick.seq;
            if before != self.state {
                let label = _label();
                match (before, self.state) {
                    (TweenState::Running(start), TweenState::Idle | TweenState::Pending(_)) => {
                        if new_frame && let Some(prev) = self.last_step_time {
                            let dt = tick.time.saturating_sub(prev).as_secs_f64() * 1000.0;
                            self.dt_min_ms = self.dt_min_ms.min(dt);
                            self.dt_max_ms = self.dt_max_ms.max(dt);
                        }
                        let dt_min = if self.dt_min_ms.is_finite() { self.dt_min_ms } else { 0.0 };
                        crate::log(&format!(
                            "motion {label} end={:?} elapsed_ms={:.1} frames={} nonzero={} dt_min={dt_min:.2} dt_max={:.2}",
                            tick.time,
                            tick.time.saturating_sub(start).as_secs_f64() * 1000.0,
                            self.frames + u32::from(new_frame),
                            self.nonzero + u32::from(new_frame),
                            self.dt_max_ms,
                        ));
                    }
                    (TweenState::Pending(_), TweenState::Idle) => {
                        let dt_min = if self.dt_min_ms.is_finite() { self.dt_min_ms } else { 0.0 };
                        crate::log(&format!(
                            "motion {label} end={:?} elapsed_ms={:.1} frames={} nonzero={} dt_min={dt_min:.2} dt_max={:.2}",
                            tick.time,
                            tick.period.as_secs_f64() * 1000.0,
                            self.frames + u32::from(new_frame),
                            self.nonzero + u32::from(new_frame),
                            self.dt_max_ms,
                        ));
                    }
                    _ => {}
                }
                if !matches!(self.state, TweenState::Idle)
                    && (matches!(before, TweenState::Idle) || matches!(self.state, TweenState::Pending(_)))
                {
                    if matches!(self.state, TweenState::Pending(_)) {
                        self.frames = 0;
                        self.nonzero = 0;
                        self.last_step_time = None;
                        self.dt_min_ms = f64::INFINITY;
                        self.dt_max_ms = 0.0;
                        crate::log(&format!("motion {label} start={:?}", tick.time));
                    }
                } else if matches!(self.state, TweenState::Idle) {
                    self.frames = 0;
                    self.nonzero = 0;
                    self.last_step_time = None;
                    self.dt_min_ms = f64::INFINITY;
                    self.dt_max_ms = 0.0;
                }
            }
            if !matches!(self.state, TweenState::Idle) && new_frame {
                self.frames += 1;
                if matches!(self.state, TweenState::Running(_)) {
                    self.nonzero += 1;
                    if let Some(prev) = self.last_step_time {
                        let dt = tick.time.saturating_sub(prev).as_secs_f64() * 1000.0;
                        self.dt_min_ms = self.dt_min_ms.min(dt);
                        self.dt_max_ms = self.dt_max_ms.max(dt);
                    }
                    self.last_step_time = Some(tick.time);
                }
            }
        }
        (value, !matches!(self.state, TweenState::Idle))
    }

    #[cfg(test)]
    fn value(
        &mut self,
        target: T,
        tick: FrameTick,
        timing: (Duration, Easing),
        mix: impl Fn(T, T, f32) -> T,
    ) -> T {
        self.value_with(target, tick, timing, mix, true)
    }

    fn value_with(
        &mut self,
        target: T,
        tick: FrameTick,
        (duration, ease): (Duration, Easing),
        mix: impl Fn(T, T, f32) -> T,
        defer_first: bool,
    ) -> T {
        let eps = Duration::from_secs_f64(SETTLE_EPS_SECS);
        let value = match self.state {
            TweenState::Idle => self.target,
            TweenState::Pending(start_seq) => {
                if tick.seq <= start_seq {
                    self.from
                } else {
                    // Start on the frame after Frame 0 so a Frame-0 reflow never eats the budget.
                    let start = tick.time.saturating_sub(tick.period);
                    let elapsed = tick.time.saturating_sub(start);
                    if elapsed.saturating_add(eps) < duration {
                        self.state = TweenState::Running(start);
                        mix(self.from, self.target, ease(elapsed.as_secs_f32() / duration.as_secs_f32()))
                    } else {
                        self.state = TweenState::Idle;
                        self.target
                    }
                }
            }
            TweenState::Running(start) => {
                let elapsed = tick.time.saturating_sub(start);
                if elapsed.saturating_add(eps) < duration {
                    mix(self.from, self.target, ease(elapsed.as_secs_f32() / duration.as_secs_f32()))
                } else {
                    self.state = TweenState::Idle;
                    self.target
                }
            }
        };
        if self.target != target {
            self.from = value;
            self.target = target;
            if value != target && !duration.is_zero() {
                if defer_first {
                    self.state = TweenState::Pending(tick.seq);
                } else if tick.period.saturating_add(eps) < duration {
                    let start = tick.time.saturating_sub(tick.period);
                    self.state = TweenState::Running(start);
                    return mix(self.from, self.target, ease(tick.period.as_secs_f32() / duration.as_secs_f32()));
                } else {
                    self.state = TweenState::Idle;
                    return target;
                }
            } else {
                self.state = TweenState::Idle;
                return target;
            }
        }
        value
    }
}

/// Looks up or creates a small keyed child view without subscribing the parent
/// via `observe_keyed_state` or `read`/`update` during render. When `props`
/// changes, updates the shared `Rc<RefCell<P>>` and notifies only the child.
pub(crate) fn keyed_view<V: gpui::Render + 'static, P: PartialEq + 'static>(
    id: ElementId,
    window: &mut Window,
    cx: &mut App,
    init: impl FnOnce(Rc<RefCell<P>>) -> V,
    props: P,
) -> Entity<V> {
    window.with_global_id(id, |global_id, window| {
        window.with_element_state(global_id, |state: Option<(Entity<V>, Rc<RefCell<P>>)>, _window| {
            if let Some((view, slot)) = state {
                let changed = {
                    let mut cur = slot.borrow_mut();
                    if *cur != props {
                        *cur = props;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    cx.notify(view.entity_id());
                }
                (view.clone(), (view, slot))
            } else {
                let slot = Rc::new(RefCell::new(props));
                let view = cx.new(|_| init(slot.clone()));
                (view.clone(), (view, slot))
            }
        })
    })
}

// GPUI's one-shot animation has a fixed start per mount. Keep the sampled
// value for a CSS-style transition that may reverse while still moving.
fn sample<T: Copy + PartialEq + 'static>(
    id: ElementId,
    target: T,
    initial: Option<T>,
    timing: (Duration, Easing),
    mix: impl Fn(T, T, f32) -> T,
    window: &mut Window,
    cx: &mut App,
) -> (T, bool) {
    let state = window.use_keyed_state(id.clone(), cx, |_, _| Cell::new(Tween::new(initial.unwrap_or(target))));
    let mut tween = state.read(cx).get();
    if tween.settled(target) {
        return (target, false);
    }
    let tick = frame_tick(window, cx);
    let (value, running) = tween.sample(target, tick, timing, mix, || id.to_string());
    state.read(cx).set(tween);
    if running {
        window.request_animation_frame();
    }
    (value, running)
}

pub(crate) fn mix_number(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn progress(
    id: impl Into<ElementId>, target: bool, timing: (Duration, Easing), window: &mut Window, cx: &mut App,
) -> f32 {
    let target = if target { 1.0 } else { 0.0 };
    if enabled(cx) {
        sample(id.into(), target, None, timing, mix_number, window, cx).0
    } else {
        target
    }
}

pub fn enter_progress(
    id: impl Into<ElementId>, timing: (Duration, Easing), window: &mut Window, cx: &mut App,
) -> (f32, bool) {
    if enabled(cx) {
        sample(id.into(), 1.0, Some(0.0), timing, mix_number, window, cx)
    } else {
        (1.0, false)
    }
}

pub fn mix_color(a: Hsla, b: Hsla, t: f32) -> Hsla {
    if t == 0.0 { return a; }
    if t == 1.0 { return b; }
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let alpha = mix_number(a.a, b.a, t);
    if alpha == 0.0 {
        return gpui::transparent_black();
    }
    Hsla::from(Rgba {
        r: mix_number(a.r * a.a, b.r * b.a, t) / alpha,
        g: mix_number(a.g * a.a, b.g * b.a, t) / alpha,
        b: mix_number(a.b * a.a, b.b * b.a, t) / alpha,
        a: alpha,
    })
}

#[derive(IntoElement)]
pub struct Transition<F: FnOnce(f32) -> AnyElement + 'static> {
    pub id: ElementId,
    pub target: f32,
    pub duration: Duration,
    pub draw: F,
}

/// Left edge and width of the pill at `index` in a row of segments; between two
/// segments it takes on the width of the next as it reaches it.
fn segment_pill(index: f32, widths: &[f32]) -> (f32, f32) {
    let at = (index.max(0.0) as usize).min(widths.len().saturating_sub(1));
    let width = widths.get(at).copied().unwrap_or(0.0);
    let next = widths.get(at + 1).copied().unwrap_or(width);
    let part = index - at as f32;
    (widths.iter().take(at).sum::<f32>() + part * width, mix_number(width, next, part))
}

pub fn segment_indicator(index: usize, widths: Vec<f32>, fill: Hsla) -> impl IntoElement {
    Transition {
        id: "mode-indicator".into(),
        target: index as f32,
        duration: Duration::from_millis(SEGMENT_MS),
        draw: move |index| {
            let inset = crate::shell_style::space::INSET_HAIR;
            let (left, width) = segment_pill(index, &widths);
            gpui::div()
                .absolute()
                .left(gpui::px(inset + left))
                .top(gpui::px(inset))
                .bottom(gpui::px(inset))
                .w(gpui::px(width))
                .rounded(gpui::px(crate::shell_style::radius::SM))
                .bg(fill)
                .into_any_element()
        },
    }
}

#[derive(IntoElement)]
struct Disclosure<F: FnOnce(f32) -> AnyElement + 'static> {
    id: ElementId,
    target: f32,
    draw: F,
}

impl<F: FnOnce(f32) -> AnyElement + 'static> RenderOnce for Disclosure<F> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let value = if enabled(cx) {
            sample(self.id, self.target, None, (CHEVRON, EASE_GEOMETRY), mix_number, window, cx).0
        } else {
            self.target
        };
        (self.draw)(value)
    }
}

/// Disclosure glyphs rotate from right to down about their own centre.
pub fn disclosure(
    id: impl Into<ElementId>, expanded: bool, glyph: impl FnOnce(f32) -> gpui::Svg + 'static,
) -> impl IntoElement {
    Disclosure {
        id: id.into(),
        target: if expanded { 1.0 } else { 0.0 },
        draw: move |turn| {
            glyph(turn)
                .with_transformation(gpui::Transformation::rotate(gpui::radians(turn * std::f32::consts::FRAC_PI_2)))
                .into_any_element()
        },
    }
}

/// Whether folding `targets` sections or groups at once is a bulk fold, done
/// at once (`DESIGN.md` §9). Fewer animate however long they are: each clip
/// is capped at one viewport. The outline's fold buttons fold a whole level.
pub(crate) fn fold_is_bulk(targets: usize) -> bool {
    targets > FOLD_BULK_LIMIT
}

/// Scales fold duration from 180 ms (<= 120 px) to 260 ms at one viewport, capping distance at one viewport.
pub(crate) fn fold_duration(distance_px: f32, viewport_h: f32) -> Duration {
    let vp = viewport_h.max(FOLD_SHORT_PX);
    let d = distance_px.abs().min(vp);
    if d <= FOLD_SHORT_PX || vp <= FOLD_SHORT_PX + 1.0 {
        Duration::from_millis(FOLD_MIN_MS)
    } else if d >= vp {
        Duration::from_millis(FOLD_MAX_MS)
    } else {
        let frac = ((d - FOLD_SHORT_PX) / (vp - FOLD_SHORT_PX)).clamp(0.0, 1.0);
        Duration::from_secs_f32((FOLD_MIN_MS as f32 + (FOLD_MAX_MS - FOLD_MIN_MS) as f32 * frac) / 1000.0)
    }
}

/// Curtain folds keep content at full opacity and reveal/hide only via the moving clip edge.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn fold_opacity(_raw_t: f32, _expanding: bool, _start_opacity: f32) -> f32 {
    0.0
}

/// Plans `(start_h, end_h, duration)` clamped to one viewport above `collapsed_h`.
pub(crate) fn fold_height_plan(
    cur_h: f32,
    target_expanded: bool,
    collapsed_h: f32,
    natural_h: f32,
    viewport_h: f32,
) -> (f32, f32, Duration) {
    let max_nat = natural_h.max(collapsed_h);
    let cap_h = (collapsed_h + viewport_h.max(FOLD_SHORT_PX)).min(max_nat);
    let start_h = cur_h.clamp(collapsed_h, cap_h);
    let end_h = if target_expanded { cap_h } else { collapsed_h };
    (start_h, end_h, fold_duration((end_h - start_h).abs(), viewport_h))
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FoldKey {
    Section(String),
    Details(TextPath),
    Code(TextPath),
    IndexGroup(String),
    IndexUnlisted,
    StartGroup(String),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FoldFrame {
    pub(crate) target_expanded: bool,
    pub(crate) cur_h: f32,
    pub(crate) cur_opacity: f32,
    #[allow(dead_code)]
    pub(crate) raw_t: f32,
    #[allow(dead_code)]
    pub(crate) start_opacity: f32,
    pub(crate) need_measure: bool,
    pub(crate) viewport_h: f32,
}

#[derive(Default)]
pub(crate) struct FoldStepResult {
    pub(crate) remeasure: Vec<std::ops::Range<usize>>,
    pub(crate) settled: Vec<FoldKey>,
    pub(crate) scroll_adjust: f32,
    pub(crate) sections_settled: bool,
    pub(crate) any_running: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FoldPhase {
    Pending(Option<u64>),
    Running(Duration),
    Done,
}

#[derive(Clone)]
struct FoldAnim {
    target_expanded: bool,
    block_ix: usize,
    settle_range: std::ops::Range<usize>,
    collapsed_h: f32,
    viewport_h: f32,
    natural_h: Option<f32>,
    start_h: f32,
    end_h: f32,
    cur_h: f32,
    start_opacity: f32,
    cur_opacity: f32,
    raw_t: f32,
    duration: Duration,
    phase: FoldPhase,
}

impl FoldAnim {
    fn frame(&self) -> FoldFrame {
        FoldFrame {
            target_expanded: self.target_expanded,
            cur_h: self.cur_h,
            cur_opacity: self.cur_opacity,
            raw_t: self.raw_t,
            start_opacity: self.start_opacity,
            need_measure: self.natural_h.is_none(),
            viewport_h: self.viewport_h,
        }
    }

    fn seed_natural(&mut self, natural_h: f32) {
        if self.natural_h.is_some() && matches!(self.phase, FoldPhase::Running(_) | FoldPhase::Done) {
            return;
        }
        let base_cur = if self.natural_h.is_none() && !self.target_expanded {
            natural_h
        } else {
            self.cur_h
        };
        let (start_h, end_h, duration) = fold_height_plan(
            base_cur,
            self.target_expanded,
            self.collapsed_h,
            natural_h,
            self.viewport_h,
        );
        self.natural_h = Some(natural_h);
        self.start_h = start_h;
        self.end_h = end_h;
        self.cur_h = start_h;
        self.duration = duration;
        if (end_h - start_h).abs() <= 0.5 || duration.is_zero() {
            self.cur_h = end_h;
            self.cur_opacity = 1.0;
            self.raw_t = 1.0;
            self.phase = FoldPhase::Done;
        }
    }

    fn step(&mut self, tick: FrameTick) -> bool {
        let eps = Duration::from_secs_f64(SETTLE_EPS_SECS);
        match self.phase {
            FoldPhase::Pending(None) => {
                self.phase = FoldPhase::Pending(Some(tick.seq));
                self.raw_t = 0.0;
                false
            }
            FoldPhase::Pending(Some(seq0)) => {
                if tick.seq <= seq0 {
                    return false;
                }
                if self.natural_h.is_none() || (self.end_h - self.start_h).abs() <= 0.5 || self.duration.is_zero() {
                    self.phase = FoldPhase::Done;
                    return false;
                }
                let start = tick.time.saturating_sub(tick.period);
                let elapsed = tick.time.saturating_sub(start);
                if elapsed.saturating_add(eps) >= self.duration {
                    self.cur_h = self.end_h;
                    self.cur_opacity = 1.0;
                    self.raw_t = 1.0;
                    self.phase = FoldPhase::Done;
                    false
                } else {
                    self.phase = FoldPhase::Running(start);
                    self.eval(elapsed);
                    true
                }
            }
            FoldPhase::Running(start) => {
                let elapsed = tick.time.saturating_sub(start);
                if elapsed.saturating_add(eps) >= self.duration {
                    self.cur_h = self.end_h;
                    self.cur_opacity = 1.0;
                    self.raw_t = 1.0;
                    self.phase = FoldPhase::Done;
                    false
                } else {
                    self.eval(elapsed);
                    true
                }
            }
            FoldPhase::Done => false,
        }
    }

    fn eval(&mut self, elapsed: Duration) {
        let raw_t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        self.raw_t = raw_t;
        self.cur_h = mix_number(self.start_h, self.end_h, EASE_GEOMETRY(raw_t));
        self.cur_opacity = 1.0;
    }
}

#[derive(Default)]
struct OwnerFolds {
    doc_rev: u64,
    mode_tag: u8,
    last_heights_rev: u64,
    active: HashMap<FoldKey, FoldAnim>,
    last_heights: HashMap<FoldKey, f32>,
    just_finished: HashMap<FoldKey, (f32, f32, Option<f32>)>,
    anchor_block: Option<usize>,
}

impl OwnerFolds {
    fn record_height(&mut self, doc_rev: u64, key: FoldKey, height: f32) {
        if height <= 0.0 {
            return;
        }
        if self.last_heights_rev != doc_rev {
            self.last_heights.clear();
            self.last_heights_rev = doc_rev;
        }
        if self.last_heights.len() >= FOLD_HEIGHT_CACHE_LIMIT && !self.last_heights.contains_key(&key) {
            self.last_heights.clear();
        }
        self.last_heights.insert(key, height);
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        doc_rev: u64,
        mode_tag: u8,
        key: FoldKey,
        target_expanded: bool,
        block_ix: usize,
        settle_range: std::ops::Range<usize>,
        collapsed_h: f32,
        known_open_h: Option<f32>,
        viewport_h: f32,
        animate: bool,
    ) -> bool {
        if !animate {
            self.active.remove(&key);
            self.just_finished.remove(&key);
            return false;
        }
        if self.last_heights_rev != doc_rev {
            self.last_heights.clear();
            self.last_heights_rev = doc_rev;
        }
        if self.active.is_empty() || self.doc_rev != doc_rev || self.mode_tag != mode_tag {
            self.doc_rev = doc_rev;
            self.mode_tag = mode_tag;
        }
        let prior = self
            .active
            .remove(&key)
            .map(|a| (a.cur_h, a.cur_opacity, a.natural_h))
            .or_else(|| self.just_finished.remove(&key));
        let (cur_h, start_opacity, natural_h) = if let Some((h, _, nat)) = prior {
            (h.max(collapsed_h), 1.0, nat.or(known_open_h))
        } else if target_expanded {
            // A fold's rows can reflow (font size, width, reading style) while
            // collapsed without changing the document revision. Measure the
            // rebuilt body on a fresh expansion, not on reversal.
            (collapsed_h, 1.0, known_open_h)
        } else {
            let open_h = known_open_h.or_else(|| self.last_heights.get(&key).copied());
            if let Some(open_h) = open_h {
                if open_h <= collapsed_h + 0.5 {
                    return false;
                }
                if self.last_heights.len() >= FOLD_HEIGHT_CACHE_LIMIT && !self.last_heights.contains_key(&key) {
                    self.last_heights.clear();
                }
                self.last_heights.insert(key.clone(), open_h);
                (open_h, 1.0, Some(open_h))
            } else if matches!(key, FoldKey::IndexGroup(_) | FoldKey::IndexUnlisted) {
                (collapsed_h, 1.0, None)
            } else {
                return false;
            }
        };
        let (start_h, end_h, duration) = if let Some(nat) = natural_h {
            if nat <= collapsed_h + 0.5 {
                return false;
            }
            fold_height_plan(cur_h, target_expanded, collapsed_h, nat, viewport_h)
        } else {
            (cur_h, cur_h, Duration::from_millis(FOLD_MIN_MS))
        };
        if natural_h.is_some() && (end_h - start_h).abs() <= 0.5 {
            return false;
        }
        self.active.insert(
            key,
            FoldAnim {
                target_expanded,
                block_ix,
                settle_range,
                collapsed_h,
                viewport_h: viewport_h.max(FOLD_SHORT_PX),
                natural_h,
                start_h,
                end_h,
                cur_h: start_h,
                start_opacity,
                cur_opacity: start_opacity,
                raw_t: 0.0,
                duration,
                phase: FoldPhase::Pending(None),
            },
        );
        true
    }

    /// An index fold's row moved to `item_ix` in its rebuilt list.
    fn retarget(&mut self, key: &FoldKey, item_ix: usize) {
        if let Some(anim) = self.active.get_mut(key)
            && matches!(key, FoldKey::IndexGroup(_) | FoldKey::IndexUnlisted | FoldKey::Section(_))
        {
            anim.block_ix = item_ix;
            anim.settle_range = item_ix..item_ix + 1;
        }
    }

    fn seed_natural(&mut self, key: &FoldKey, natural_h: f32) {
        let rev = self.doc_rev;
        self.record_height(rev, key.clone(), natural_h);
        if let Some(anim) = self.active.get_mut(key) {
            anim.seed_natural(natural_h);
        }
    }

    fn finish_all(&mut self, save_for_reversal: bool) -> (Vec<std::ops::Range<usize>>, bool) {
        self.anchor_block = None;
        self.just_finished.clear();
        if self.active.is_empty() {
            return (Vec::new(), false);
        }
        let mut ranges = Vec::with_capacity(self.active.len());
        let mut had_sections = false;
        for (k, a) in self.active.drain() {
            if matches!(k, FoldKey::Section(_)) {
                had_sections = true;
            }
            ranges.push(a.settle_range);
            if save_for_reversal {
                self.just_finished.insert(k, (a.cur_h, a.cur_opacity, a.natural_h));
            }
        }
        (ranges, had_sections)
    }

    fn step(
        &mut self,
        doc_rev: u64,
        mode_tag: u8,
        scroll_top_ix: usize,
        animate: bool,
        tick: Option<FrameTick>,
    ) -> FoldStepResult {
        self.just_finished.clear();
        if self.active.is_empty() {
            return FoldStepResult::default();
        }
        if !animate || self.doc_rev != doc_rev || self.mode_tag != mode_tag {
            if self.doc_rev != doc_rev {
                self.last_heights.clear();
            }
            // Cut short folds settle like finished ones, so an index group's
            // rows held out of the list come back (#T329).
            let settled: Vec<FoldKey> = self.active.keys().cloned().collect();
            let (remeasure, sections_settled) = self.finish_all(false);
            return FoldStepResult {
                remeasure,
                settled,
                scroll_adjust: 0.0,
                sections_settled,
                any_running: false,
            };
        }
        let tick = tick.expect("active fold tick");
        let anchor = self.anchor_block;
        let mut out = FoldStepResult::default();
        let mut done_keys = Vec::new();
        for (k, anim) in self.active.iter_mut() {
            let prev_h = anim.cur_h;
            let running = anim.step(tick);
            if let Some(a) = anchor && anim.block_ix >= scroll_top_ix && anim.block_ix < a {
                out.scroll_adjust += anim.cur_h - prev_h;
            }
            if matches!(anim.phase, FoldPhase::Done) {
                if matches!(k, FoldKey::Section(_)) {
                    out.sections_settled = true;
                }
                out.remeasure.push(anim.settle_range.clone());
                done_keys.push(k.clone());
            } else if running {
                out.remeasure.push(anim.block_ix..anim.block_ix + 1);
            }
        }
        for k in done_keys {
            self.active.remove(&k);
            out.settled.push(k);
        }
        if self.active.is_empty() {
            self.anchor_block = None;
        } else {
            out.any_running = true;
        }
        out
    }
}

thread_local! {
    static FOLD_MOTIONS: RefCell<HashMap<EntityId, OwnerFolds>> = RefCell::new(HashMap::new());
}

pub(crate) fn fold_record_open_height(owner: EntityId, doc_rev: u64, key: FoldKey, height: f32) {
    FOLD_MOTIONS.with(|m| {
        m.borrow_mut().entry(owner).or_default().record_height(doc_rev, key, height);
    });
}

pub(crate) fn fold_clear_open_height(owner: EntityId, key: &FoldKey) {
    FOLD_MOTIONS.with(|m| {
        if let Some(o) = m.borrow_mut().get_mut(&owner) {
            o.last_heights.remove(key);
        }
    });
}

pub(crate) fn fold_set_anchor(owner: EntityId, block_ix: usize) {
    FOLD_MOTIONS.with(|m| {
        m.borrow_mut().entry(owner).or_default().anchor_block = Some(block_ix);
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fold_start(
    owner: EntityId,
    doc_rev: u64,
    mode_tag: u8,
    key: FoldKey,
    target_expanded: bool,
    block_ix: usize,
    settle_range: std::ops::Range<usize>,
    collapsed_h: f32,
    known_open_h: Option<f32>,
    viewport_h: f32,
    animate: bool,
) -> bool {
    FOLD_MOTIONS.with(|m| {
        m.borrow_mut().entry(owner).or_default().start(
            doc_rev,
            mode_tag,
            key,
            target_expanded,
            block_ix,
            settle_range,
            collapsed_h,
            known_open_h,
            viewport_h,
            animate,
        )
    })
}

/// Moves a running index fold (a group, the unlisted tray or a section on an
/// index page) to its row's place in the rebuilt list (rows above it can come
/// and go while it moves).
pub(crate) fn fold_retarget(owner: EntityId, key: &FoldKey, item_ix: usize) {
    FOLD_MOTIONS.with(|m| {
        if let Some(o) = m.borrow_mut().get_mut(&owner) {
            o.retarget(key, item_ix);
        }
    });
}

pub(crate) fn fold_seed_natural_height(owner: EntityId, key: &FoldKey, natural_h: f32) {
    FOLD_MOTIONS.with(|m| {
        m.borrow_mut().entry(owner).or_default().seed_natural(key, natural_h);
    });
}

pub(crate) fn fold_step(
    owner: EntityId,
    doc_rev: u64,
    mode_tag: u8,
    scroll_top_ix: usize,
    window: &mut Window,
    cx: &mut App,
) -> FoldStepResult {
    let has_active = FOLD_MOTIONS.with(|m| m.borrow().get(&owner).is_some_and(|o| !o.active.is_empty()));
    if !has_active {
        FOLD_MOTIONS.with(|m| {
            if let Some(o) = m.borrow_mut().get_mut(&owner) {
                o.just_finished.clear();
            }
        });
        return FoldStepResult::default();
    }
    let animate = enabled(cx);
    let tick = animate.then(|| frame_tick(window, cx));
    let out = FOLD_MOTIONS.with(|m| {
        m.borrow_mut()
            .get_mut(&owner)
            .map(|o| o.step(doc_rev, mode_tag, scroll_top_ix, animate, tick))
            .unwrap_or_default()
    });
    if out.any_running {
        window.request_animation_frame();
    }
    out
}

pub(crate) fn fold_cancel(owner: EntityId, key: &FoldKey) -> Option<std::ops::Range<usize>> {
    FOLD_MOTIONS.with(|m| {
        let mut map = m.borrow_mut();
        let o = map.get_mut(&owner)?;
        o.just_finished.remove(key);
        let removed = o.active.remove(key).map(|a| a.settle_range);
        if o.active.is_empty() {
            o.anchor_block = None;
        }
        removed
    })
}

pub(crate) fn fold_finish_all(owner: EntityId, save_for_reversal: bool) -> (Vec<std::ops::Range<usize>>, bool) {
    FOLD_MOTIONS.with(|m| {
        m.borrow_mut()
            .get_mut(&owner)
            .map_or((Vec::new(), false), |o| o.finish_all(save_for_reversal))
    })
}

pub(crate) fn fold_state(owner: EntityId, key: &FoldKey) -> Option<FoldFrame> {
    FOLD_MOTIONS.with(|m| m.borrow().get(&owner)?.active.get(key).map(FoldAnim::frame))
}

/// A running fold's list row and the row the view stays put on.
#[cfg(test)]
pub(crate) fn fold_rows(owner: EntityId, key: &FoldKey) -> Option<(usize, std::ops::Range<usize>, Option<usize>)> {
    FOLD_MOTIONS.with(|m| {
        let map = m.borrow();
        let o = map.get(&owner)?;
        o.active.get(key).map(|a| (a.block_ix, a.settle_range.clone(), o.anchor_block))
    })
}

pub(crate) fn fold_has_active(owner: EntityId) -> bool {
    FOLD_MOTIONS.with(|m| m.borrow().get(&owner).is_some_and(|o| !o.active.is_empty()))
}

/// Painted in a view whose folds move: a press, a wheel turn or a key ends
/// their motion before anything else sees it, so that it meets the rows where
/// they come to rest. `finish` is told whether a click may turn a fold back
/// from the height it had.
pub(crate) fn fold_input_guard<T: 'static>(
    view: &Entity<T>,
    finish: fn(&mut T, bool, &mut gpui::Context<T>),
    window: &mut Window,
) {
    if !fold_has_active(view.entity_id()) {
        return;
    }
    let pressed = view.clone();
    window.on_mouse_event(move |_: &gpui::MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            pressed.update(cx, |v, cx| finish(v, true, cx));
        }
    });
    let scrolled = view.clone();
    window.on_mouse_event(move |_: &gpui::ScrollEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            scrolled.update(cx, |v, cx| finish(v, false, cx));
        }
    });
    let typed = view.clone();
    window.on_key_event(move |_: &gpui::KeyDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            typed.update(cx, |v, cx| finish(v, false, cx));
        }
    });
}

/// `fold_input_guard` as an element that paints nothing.
pub(crate) fn fold_input_guard_element<T: 'static>(
    view: Entity<T>,
    finish: fn(&mut T, bool, &mut gpui::Context<T>),
) -> AnyElement {
    canvas(|_, _, _| {}, move |_, _, window, _| fold_input_guard(&view, finish, window))
        .absolute()
        .size_0()
        .into_any_element()
}

pub(crate) fn fold_animating_sections(owner: EntityId) -> HashSet<String> {
    FOLD_MOTIONS.with(|m| {
        let map = m.borrow();
        let Some(o) = map.get(&owner) else {
            return HashSet::new();
        };
        o.active
            .keys()
            .filter_map(|k| match k {
                FoldKey::Section(key) => Some(key.clone()),
                _ => None,
            })
            .collect()
    })
}

/// Clips an animating fold's content to `clip_height`, measures natural height during prepaint, and omits hidden hitboxes at 0.
pub(crate) struct FoldClip {
    owner: EntityId,
    key: FoldKey,
    clip_height: f32,
    measure_collapse_max_h: Option<f32>,
    paint_child: bool,
    need_measure: bool,
    child: Option<AnyElement>,
}

impl FoldClip {
    pub(crate) fn new(owner: EntityId, key: FoldKey, frame: FoldFrame, content: AnyElement) -> Self {
        let measure_collapse = frame.need_measure && !frame.target_expanded;
        let wrapped = if measure_collapse {
            div().w_full().flex_shrink_0().child(content).into_any_element()
        } else {
            div().absolute().top_0().left_0().right_0().child(content).into_any_element()
        };
        Self {
            owner,
            key,
            clip_height: frame.cur_h,
            measure_collapse_max_h: measure_collapse.then_some(frame.viewport_h.max(FOLD_SHORT_PX)),
            paint_child: frame.cur_h > 0.5 || measure_collapse,
            need_measure: frame.need_measure,
            child: Some(wrapped),
        }
    }

    pub(crate) fn new_opaque(owner: EntityId, key: FoldKey, frame: FoldFrame, content: AnyElement) -> Self {
        Self::new(owner, key, frame, content)
    }
}

impl Element for FoldClip {
    type RequestLayoutState = Option<LayoutId>;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Option<LayoutId>) {
        let mut style = gpui::Style::default();
        style.position = gpui::Position::Relative;
        style.size.width = relative(1.0).into();
        if let Some(max_h) = self.measure_collapse_max_h {
            style.display = gpui::Display::Flex;
            style.flex_direction = gpui::FlexDirection::Column;
            style.overflow.y = gpui::Overflow::Hidden;
            style.max_size.height = px(max_h).into();
        } else {
            style.size.height = px(self.clip_height.max(0.0)).into();
        }
        if (self.need_measure || self.paint_child)
            && let Some(child) = self.child.as_mut()
        {
            let child_id = child.request_layout(window, cx);
            return (window.request_layout(style, [child_id], cx), Some(child_id));
        }
        (window.request_layout(style, [], cx), None)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Option<LayoutId>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let child_id = (*request_layout)?;
        let mut child = self.child.take()?;
        if self.need_measure {
            let natural = window.layout_bounds(child_id).size;
            fold_seed_natural_height(self.owner, &self.key, f32::from(natural.height));
        }
        if self.paint_child {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                child.prepaint(window, cx);
            });
            Some(child)
        } else {
            None
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Option<LayoutId>,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = prepaint {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                child.paint(window, cx);
            });
        }
    }
}

/// Paints a child with a horizontal `prepaint` offset so dock slides never alter Taffy layout.
pub(crate) struct SlideOffset {
    offset: Pixels,
    child: AnyElement,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockSlide {
    pub(crate) visible: bool,
    pub(crate) sliding: bool,
    pub(crate) docked_flow: bool,
    pub(crate) show_lib: bool,
    pub(crate) show_out: bool,
    pub(crate) shift: f32,
    pub(crate) opacity: f32,
}

#[derive(Clone, Copy)]
struct DockSlideState {
    tween: Tween<f32>,
    flow_reserved: bool,
    panels: (bool, bool),
}

impl DockSlideState {
    fn new(want_lib: bool, want_out: bool, base_overlay: bool) -> Self {
        let want_open = want_lib || want_out;
        Self {
            tween: Tween::new(if want_open { 1.0 } else { 0.0 }),
            flow_reserved: want_open && !base_overlay,
            panels: (want_lib, want_out),
        }
    }

    fn step(
        &mut self,
        want_lib: bool,
        want_out: bool,
        base_overlay: bool,
        enabled: bool,
        tick: Option<FrameTick>,
        label: impl FnOnce() -> String,
    ) -> (DockSlide, bool) {
        let want_open = want_lib || want_out;
        let target = if want_open { 1.0 } else { 0.0 };
        if !enabled || self.tween.settled(target) {
            self.tween = Tween::new(target);
            self.flow_reserved = want_open && !base_overlay;
            self.panels = (want_lib, want_out);
            return (
                DockSlide {
                    visible: want_open,
                    sliding: false,
                    docked_flow: self.flow_reserved,
                    show_lib: want_lib,
                    show_out: want_out,
                    shift: 0.0,
                    opacity: 1.0,
                },
                false,
            );
        }
        if want_open {
            self.panels = (want_lib, want_out);
        }
        let tick = tick.expect("active dock slide tick");
        let (value, running) = self.tween.sample(target, tick, (DOCK_SLIDE, EASE_GEOMETRY), mix_number, label);
        if running {
            let alpha = value.clamp(0.0, 1.0);
            (
                DockSlide {
                    visible: true,
                    sliding: true,
                    docked_flow: self.flow_reserved && !base_overlay,
                    show_lib: self.panels.0,
                    show_out: self.panels.1,
                    shift: DOCK_TRAVEL * (1.0 - alpha),
                    opacity: alpha,
                },
                true,
            )
        } else {
            self.flow_reserved = want_open && !base_overlay;
            self.panels = (want_lib, want_out);
            (
                DockSlide {
                    visible: want_open,
                    sliding: false,
                    docked_flow: self.flow_reserved,
                    show_lib: want_lib,
                    show_out: want_out,
                    shift: 0.0,
                    opacity: 1.0,
                },
                false,
            )
        }
    }
}

/// Animates a dock as a sliding + fading overlay while keeping the note's
/// flow width fixed until the slide settles.
pub(crate) fn dock_slide(
    id: &'static str,
    want_lib: bool,
    want_out: bool,
    base_overlay: bool,
    window: &mut Window,
    cx: &mut App,
) -> DockSlide {
    let cell = window.use_keyed_state(ElementId::from(id), cx, |_, _| {
        Cell::new(DockSlideState::new(want_lib, want_out, base_overlay))
    });
    let mut state = cell.read(cx).get();
    let on = enabled(cx);
    let target = if want_lib || want_out { 1.0 } else { 0.0 };
    let tick = (on && !state.tween.settled(target)).then(|| frame_tick(window, cx));
    let (slide, running) = state.step(want_lib, want_out, base_overlay, on, tick, || id.to_string());
    cell.read(cx).set(state);
    if running {
        window.request_animation_frame();
    }
    slide
}

impl SlideOffset {
    pub(crate) fn new(offset: Pixels, child: impl IntoElement) -> Self {
        Self { offset, child: child.into_any_element() }
    }
}

impl Element for SlideOffset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        window.with_element_offset(point(self.offset, px(0.0)), |window| self.child.prepaint(window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
    }
}

impl<F> RenderOnce for Transition<F>
where
    F: FnOnce(f32) -> AnyElement + 'static,
{
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let value = if enabled(cx) {
            sample(self.id, self.target, None, (self.duration, EASE), mix_number, window, cx).0
        } else {
            self.target
        };
        (self.draw)(value)
    }
}

#[derive(Clone)]
struct TintProps {
    idle: Hsla,
    hover: Hsla,
    pressed: Option<Hsla>,
    icon: Option<(crate::icons::Icon, f32, Hsla, Hsla)>,
    corner_radii: gpui::CornersRefinement<gpui::AbsoluteLength>,
    duration: Duration,
    fill_ease: Easing,
    label: SharedString,
}

impl PartialEq for TintProps {
    fn eq(&self, other: &Self) -> bool {
        self.idle == other.idle
            && self.hover == other.hover
            && self.pressed == other.pressed
            && self.icon == other.icon
            && self.corner_radii == other.corner_radii
            && self.duration == other.duration
            && std::ptr::fn_addr_eq(self.fill_ease, other.fill_ease)
            && self.label == other.label
    }
}

#[cfg(feature = "shot")]
static LAST_TINT_CHANGE_QPC: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[cfg(feature = "shot")]
pub(crate) fn last_tint_change_qpc() -> i64 {
    LAST_TINT_CHANGE_QPC.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) struct TintFace {
    props: Rc<RefCell<TintProps>>,
    hovered: bool,
    pressed: bool,
    last_idle: Hsla,
    tween: Tween<Hsla>,
    #[cfg(feature = "shot")]
    last_painted_fill: Option<Hsla>,
}

impl TintFace {
    fn new(props: Rc<RefCell<TintProps>>) -> Self {
        let idle = props.borrow().idle;
        Self {
            props,
            hovered: false,
            pressed: false,
            last_idle: idle,
            tween: Tween::new(idle),
            #[cfg(feature = "shot")]
            last_painted_fill: Some(idle),
        }
    }

    fn snap_for_idle_change(hovered: bool, pressed: bool, prev_idle: Hsla, next_idle: Hsla) -> bool {
        !hovered && !pressed && prev_idle != next_idle
    }

    fn set_hovered(&mut self, on: bool, cx: &mut gpui::Context<Self>) {
        if self.hovered != on {
            self.hovered = on;
            cx.notify();
        }
    }

    fn set_pressed(&mut self, on: bool, cx: &mut gpui::Context<Self>) {
        if self.pressed != on {
            self.pressed = on;
            cx.notify();
        }
    }
}

impl gpui::Render for TintFace {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let props = self.props.borrow().clone();
        let idle_snap = Self::snap_for_idle_change(self.hovered, self.pressed, self.last_idle, props.idle);
        self.last_idle = props.idle;
        let target = if self.pressed {
            props.pressed.unwrap_or(props.hover)
        } else if self.hovered {
            props.hover
        } else {
            props.idle
        };
        let fill = if !enabled(cx) || self.pressed || idle_snap {
            self.tween = Tween::new(target);
            target
        } else if self.tween.settled(target) {
            target
        } else {
            let tick = frame_tick(window, cx);
            let (fill, running) = self.tween.sample_immediate(
                target,
                tick,
                (props.duration, props.fill_ease),
                mix_color,
                || props.label.to_string(),
            );
            if running {
                window.request_animation_frame();
            }
            fill
        };
        #[cfg(all(feature = "shot", windows))]
        if self.last_painted_fill != Some(fill) {
            self.last_painted_fill = Some(fill);
            LAST_TINT_CHANGE_QPC.store(
                gpui_fast_windows::present_stats::qpc_now(),
                std::sync::atomic::Ordering::Release,
            );
        }
        let mut el = div().size_full().bg(fill);
        el.style().corner_radii = props.corner_radii;
        if let Some((ic, size, idle_fg, hover_fg)) = props.icon {
            let fg = if self.hovered { hover_fg } else { idle_fg };
            el = el.flex().items_center().justify_center().child(crate::icons::icon(ic, size, fg));
        }
        el
    }
}

/// Adds a reversible hover tint while keeping the control's original ID,
/// hitbox, focus, gesture handlers and tooltip.
#[derive(IntoElement)]
pub struct HoverTint<H: Fn(&bool, &mut Window, &mut App) + 'static> {
    pub id: ElementId,
    pub element: Stateful<Div>,
    pub idle: Hsla,
    pub hover: Hsla,
    pub pressed: Option<Hsla>,
    pub text: Option<(Hsla, Hsla)>,
    /// Electron fades a label colour only where its CSS says so (tab groups); elsewhere it snaps.
    pub text_fade: bool,
    pub timing: (Duration, Easing, Easing),
    pub on_hover: H,
}

fn wrap_tint_face(mut element: Stateful<Div>, face: Entity<TintFace>) -> AnyElement {
    let mut outer = div().relative();
    {
        let inner = element.style();
        let out = outer.style();
        out.flex_grow = inner.flex_grow.take();
        out.flex_shrink = inner.flex_shrink.take();
        out.flex_basis = inner.flex_basis.take();
        out.size = inner.size.clone();
        out.min_size = inner.min_size.clone();
        out.max_size = inner.max_size.clone();
        out.margin = std::mem::take(&mut inner.margin);
        if out.size.width.is_some() {
            inner.size.width = Some(gpui::relative(1.0).into());
        }
        if out.size.height.is_some() {
            inner.size.height = Some(gpui::relative(1.0).into());
        }
    }
    outer
        .child(div().absolute().inset_0().child(face))
        .child(element)
        .into_any_element()
}

impl<H> RenderOnce for HoverTint<H>
where
    H: Fn(&bool, &mut Window, &mut App) + 'static,
{
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (element, face) = self.control_with_face(window, cx);
        let Some(face) = face else {
            return element.into_any_element();
        };
        wrap_tint_face(element, face)
    }
}

impl<H: Fn(&bool, &mut Window, &mut App) + 'static> HoverTint<H> {
    pub(crate) fn control_with_face(
        self,
        window: &mut Window,
        cx: &mut App,
    ) -> (Stateful<Div>, Option<Entity<TintFace>>) {
        self.control_with_face_icon(None, window, cx)
    }

    fn control_with_face_icon(
        self,
        icon: Option<(crate::icons::Icon, f32, Hsla, Hsla)>,
        window: &mut Window,
        cx: &mut App,
    ) -> (Stateful<Div>, Option<Entity<TintFace>>) {
        let Self {
            id,
            mut element,
            idle,
            hover,
            pressed,
            text,
            text_fade,
            timing: (duration, fill_ease, _),
            on_hover,
        } = self;
        let _ = text_fade;
        if !enabled(cx) {
            if let Some((ic, size, idle_fg, hover_fg)) = icon {
                let group = SharedString::from(id.to_string());
                element = element.group(group.clone()).child(
                    crate::icons::icon(ic, size, idle_fg).group_hover(group, move |s| s.text_color(hover_fg)),
                );
            }
            let el = element
                .hover(move |style| {
                    let style = style.bg(hover);
                    if let Some((_, fg)) = text { style.text_color(fg) } else { style }
                })
                .when_some(pressed, |el, fill| el.active(move |style| style.bg(fill)))
                .on_hover(on_hover);
            return (el, None);
        }
        let corner_radii = element.style().corner_radii.clone();
        element.style().background = None;
        let props = TintProps {
            idle,
            hover,
            pressed,
            icon,
            corner_radii,
            duration,
            fill_ease,
            label: format!("{id}-hover-fill").into(),
        };
        let face = keyed_view((id, "tint-face").into(), window, cx, TintFace::new, props);
        let face_hover = face.clone();
        let mut element = element.on_hover(move |on, window, cx| {
            face_hover.update(cx, |f, cx| f.set_hovered(*on, cx));
            on_hover(on, window, cx);
        });
        if let Some((idle_fg, hover_fg)) = text {
            element = element.text_color(idle_fg);
            if idle_fg != hover_fg {
                element = element.hover(move |s| s.text_color(hover_fg));
            }
        }
        if pressed.is_some() {
            let down = face.clone();
            let up = face.clone();
            let release = move |event: &gpui::MouseUpEvent, _: &mut Window, cx: &mut App| {
                if event.button == MouseButton::Left {
                    up.update(cx, |f, cx| f.set_pressed(false, cx));
                }
            };
            element = element
                .capture_any_mouse_down(move |event, _, cx| {
                    if event.button == MouseButton::Left {
                        down.update(cx, |f, cx| f.set_pressed(true, cx));
                    }
                })
                .capture_any_mouse_up(release.clone())
                .on_mouse_up_out(MouseButton::Left, release);
        }
        (element, Some(face))
    }
}

pub fn button_tint(element: Stateful<Div>, id: &'static str, hover: Hsla, pressed: Hsla) -> impl IntoElement {
    HoverTint {
        id: id.into(), element, idle: gpui::transparent_black(), hover,
        pressed: Some(pressed), text: None, text_fade: false,
        timing: (BUTTON_TINT, EASE_OUT, EASE_OUT),
        on_hover: |_: &bool, _: &mut Window, _: &mut App| {},
    }
}

#[derive(IntoElement)]
pub(crate) struct IconButtonTint {
    id: &'static str,
    element: Stateful<Div>,
    icon: crate::icons::Icon,
    icon_size: f32,
    idle_fg: Hsla,
    hover_fg: Hsla,
    hover: Hsla,
    pressed: Hsla,
}

impl RenderOnce for IconButtonTint {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tint = HoverTint {
            id: self.id.into(),
            element: self.element,
            idle: gpui::transparent_black(),
            hover: self.hover,
            pressed: Some(self.pressed),
            text: None,
            text_fade: false,
            timing: (BUTTON_TINT, EASE_OUT, EASE_OUT),
            on_hover: |_: &bool, _: &mut Window, _: &mut App| {},
        };
        let (el, face) = tint.control_with_face_icon(
            Some((self.icon, self.icon_size, self.idle_fg, self.hover_fg)),
            window,
            cx,
        );
        match face {
            Some(face) => wrap_tint_face(el, face),
            None => el.into_any_element(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn icon_button_tint(
    element: Stateful<Div>,
    id: &'static str,
    icon: crate::icons::Icon,
    icon_size: f32,
    idle_fg: Hsla,
    hover_fg: Hsla,
    hover: Hsla,
    pressed: Hsla,
) -> impl IntoElement {
    IconButtonTint { id, element, icon, icon_size, idle_fg, hover_fg, hover, pressed }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OverlayKey {
    Id(ElementId),
    Tag(ElementId, &'static str),
}

impl std::fmt::Display for OverlayKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OverlayKey::Id(id) => write!(f, "{id}"),
            OverlayKey::Tag(id, tag) => write!(f, "{id}-{tag}"),
        }
    }
}

#[derive(Clone)]
pub(crate) enum HoverVisual {
    Wash { color: Hsla, max_alpha: f32, radius: f32, expand_x: f32, inset: f32 },
    Frame { idle_border: Hsla, hover_border: Hsla, radius: f32, plain_tb: bool, soft_shadow: bool, details_shadow: bool },
    Outline { color: Hsla, max_alpha: f32, dilate: f32, shadow: bool },
}

struct OverlayEntry<Id = HitboxId> {
    visual: HoverVisual,
    bounds_hitbox: Option<Id>,
    trigger_hitbox: Option<Id>,
    clip_to_mask: bool,
    snap_bounds: bool,
    hovered: bool,
    tween: Tween<f32>,
    duration: Duration,
    label: String,
    #[cfg(feature = "shot")]
    last_amount: f32,
}

pub(crate) fn uncovered_viewport(viewport: Bounds<Pixels>, toolbar_cover: Pixels) -> Bounds<Pixels> {
    let top = (viewport.top() + toolbar_cover.max(px(0.0))).min(viewport.bottom());
    Bounds::new(
        point(viewport.left(), top),
        size(viewport.size.width, (viewport.bottom() - top).max(px(0.0))),
    )
}

pub(crate) fn pointer_under_toolbar_cover(
    pos: Point<Pixels>,
    viewport: Bounds<Pixels>,
    toolbar_cover: Pixels,
) -> bool {
    pointer_y_under_toolbar_cover(Some(pos.y), viewport, toolbar_cover)
}

fn pointer_y_under_toolbar_cover(
    pos_y: Option<Pixels>,
    viewport: Bounds<Pixels>,
    toolbar_cover: Pixels,
) -> bool {
    let Some(y) = pos_y else {
        return false;
    };
    if toolbar_cover <= px(0.0) || viewport.size.height <= px(0.0) {
        return false;
    }
    y < (viewport.top() + toolbar_cover).min(viewport.bottom())
}

struct OverlayStore<Id = HitboxId> {
    list: Option<ListState>,
    toolbar_cover: Pixels,
    last_mouse_y: Option<Pixels>,
    items: HashMap<OverlayKey, OverlayEntry<Id>>,
    hitbox_index: HashMap<Id, (Bounds<Pixels>, Bounds<Pixels>)>,
    #[cfg(feature = "shot")]
    last_viewport: Option<Bounds<Pixels>>,
    #[cfg(feature = "shot")]
    last_painted: Vec<(String, Bounds<Pixels>)>,
}

impl<Id> Default for OverlayStore<Id> {
    fn default() -> Self {
        Self {
            list: None,
            toolbar_cover: px(0.0),
            last_mouse_y: None,
            items: HashMap::new(),
            hitbox_index: HashMap::new(),
            #[cfg(feature = "shot")]
            last_viewport: None,
            #[cfg(feature = "shot")]
            last_painted: Vec::new(),
        }
    }
}

impl<Id: Copy + Eq + std::hash::Hash> OverlayStore<Id> {
    /// Drops entries no longer present in the current frame's hitboxes and
    /// recomputes every live entry's `hovered` state from `hovered_ids`.
    fn resolve_ids(
        &mut self,
        frame_hitboxes: impl Iterator<Item = (Id, Bounds<Pixels>, Bounds<Pixels>)>,
        hovered_ids: &[Id],
    ) {
        self.hitbox_index.clear();
        for (id, bounds, mask) in frame_hitboxes {
            self.hitbox_index.insert(id, (bounds, mask));
        }
        let index = &self.hitbox_index;
        self.items.retain(|_, entry| entry.bounds_hitbox.is_some_and(|id| index.contains_key(&id)));
        for entry in self.items.values_mut() {
            entry.hovered = entry
                .trigger_hitbox
                .is_some_and(|id| index.contains_key(&id) && hovered_ids.contains(&id));
        }
    }
}

#[derive(Clone)]
pub(crate) struct HoverOverlayHandle {
    store: Rc<RefCell<OverlayStore>>,
}

thread_local! {
    static ACTIVE_OVERLAYS: RefCell<HashMap<EntityId, HoverOverlayHandle>> = RefCell::new(HashMap::new());
    static SCOPED_OVERLAY: RefCell<Vec<HoverOverlayHandle>> = const { RefCell::new(Vec::new()) };
    static PREVIEW_OVERLAYS: RefCell<HashMap<EntityId, HoverOverlayHandle>> = RefCell::new(HashMap::new());
}

pub(crate) fn current_hover_overlay(window: &Window) -> Option<HoverOverlayHandle> {
    if let Some(scoped) = SCOPED_OVERLAY.with(|stack| stack.borrow().last().cloned()) {
        return Some(scoped);
    }
    let owner = window.current_view();
    ACTIVE_OVERLAYS.with(|map| map.borrow().get(&owner).cloned())
}

impl HoverOverlayHandle {
    pub(crate) fn upsert(
        &self,
        key: &OverlayKey,
        visual: HoverVisual,
        duration: Duration,
        clip_to_mask: bool,
        snap_bounds: bool,
    ) {
        let mut store = self.store.borrow_mut();
        if let Some(entry) = store.items.get_mut(key) {
            entry.visual = visual;
            entry.duration = duration;
            entry.clip_to_mask = clip_to_mask;
            entry.snap_bounds = snap_bounds;
        } else {
            store.items.insert(key.clone(), OverlayEntry {
                visual,
                bounds_hitbox: None,
                trigger_hitbox: None,
                clip_to_mask,
                snap_bounds,
                hovered: false,
                tween: Tween::new(0.0),
                duration,
                label: key.to_string(),
                #[cfg(feature = "shot")]
                last_amount: 0.0,
            });
        }
    }

    pub(crate) fn record_hitbox(&self, key: &OverlayKey, hitbox_id: HitboxId) {
        let mut store = self.store.borrow_mut();
        if let Some(entry) = store.items.get_mut(key) {
            entry.bounds_hitbox = Some(hitbox_id);
            entry.trigger_hitbox = Some(hitbox_id);
        }
    }
}

pub(crate) fn attach_note_hover(
    element: Stateful<Div>,
    handle: &HoverOverlayHandle,
    key: OverlayKey,
    visual: HoverVisual,
    duration: Duration,
    clip_to_mask: bool,
    snap_bounds: bool,
) -> Stateful<Div> {
    handle.upsert(&key, visual, duration, clip_to_mask, snap_bounds);
    let rec_handle = handle.clone();
    element.child(
        canvas(
            move |bounds, window, _| {
                let hb = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                rec_handle.record_hitbox(&key, hb.id);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

pub(crate) struct NoteHoverOverlay {
    owner: EntityId,
    registered_in_active: bool,
    preview_owner: Option<EntityId>,
    allow_hover: Box<dyn Fn(&App) -> bool>,
    store: Rc<RefCell<OverlayStore>>,
}

impl Drop for NoteHoverOverlay {
    fn drop(&mut self) {
        if self.registered_in_active {
            ACTIVE_OVERLAYS.with(|map| {
                map.borrow_mut().remove(&self.owner);
            });
        }
        if let Some(preview_owner) = self.preview_owner {
            PREVIEW_OVERLAYS.with(|map| {
                map.borrow_mut().remove(&preview_owner);
            });
        }
    }
}

pub(crate) fn register_note_hover_owner(owner: EntityId, list: ListState, toolbar_cover: Pixels) {
    ACTIVE_OVERLAYS.with(|map| {
        if let Some(handle) = map.borrow().get(&owner) {
            let mut s = handle.store.borrow_mut();
            s.list = Some(list);
            s.toolbar_cover = toolbar_cover;
        }
    });
}

pub(crate) fn note_hover_overlay(
    owner: &Entity<crate::editor::Editor>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<NoteHoverOverlay> {
    let owner_id = owner.entity_id();
    let weak = owner.downgrade();
    let (view, store) = window.with_global_id(("note-hover-overlay", owner_id).into(), |global_id, window| {
        window.with_element_state(
            global_id,
            |state: Option<(Entity<NoteHoverOverlay>, Rc<RefCell<OverlayStore>>)>, _| {
                let pair = state.unwrap_or_else(|| {
                    let store = Rc::new(RefCell::new(OverlayStore::default()));
                    let view = cx.new(|_| NoteHoverOverlay {
                        owner: owner_id,
                        registered_in_active: true,
                        preview_owner: None,
                        allow_hover: Box::new(move |cx| weak.upgrade().is_some_and(|e| !e.read(cx).dragging)),
                        store: store.clone(),
                    });
                    (view, store)
                });
                (pair.clone(), pair)
            },
        )
    });
    let handle = HoverOverlayHandle { store };
    ACTIVE_OVERLAYS.with(|map| {
        map.borrow_mut().insert(owner_id, handle);
    });
    view
}

struct ScopeGuard;

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        SCOPED_OVERLAY.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

struct HoverOverlayScope {
    handle: HoverOverlayHandle,
    child: AnyElement,
}

impl Element for HoverOverlayScope {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        SCOPED_OVERLAY.with(|stack| stack.borrow_mut().push(self.handle.clone()));
        let _guard = ScopeGuard;
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        SCOPED_OVERLAY.with(|stack| stack.borrow_mut().push(self.handle.clone()));
        let _guard = ScopeGuard;
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        SCOPED_OVERLAY.with(|stack| stack.borrow_mut().push(self.handle.clone()));
        let _guard = ScopeGuard;
        self.child.paint(window, cx);
    }
}

pub(crate) fn clear_preview_hover_overlay(owner: EntityId) {
    PREVIEW_OVERLAYS.with(|map| {
        if let Some(handle) = map.borrow_mut().remove(&owner) {
            let mut s = handle.store.borrow_mut();
            s.items.clear();
            s.hitbox_index.clear();
            #[cfg(feature = "shot")]
            {
                s.last_viewport = None;
                s.last_painted.clear();
            }
        }
    });
}

pub(crate) fn preview_hover_host<V: 'static>(
    owner: &Entity<V>,
    list: ListState,
    body: AnyElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let owner_id = owner.entity_id();
    let weak = owner.downgrade();
    let (view, store) = window.with_global_id(("preview-hover-overlay", owner_id).into(), |global_id, window| {
        window.with_element_state(
            global_id,
            |state: Option<(Entity<NoteHoverOverlay>, Rc<RefCell<OverlayStore>>)>, _| {
                let pair = state.unwrap_or_else(|| {
                    let store = Rc::new(RefCell::new(OverlayStore::default()));
                    let view = cx.new(|_| NoteHoverOverlay {
                        owner: owner_id,
                        registered_in_active: false,
                        preview_owner: Some(owner_id),
                        allow_hover: Box::new(move |cx| {
                            if let Some(e) = weak.upgrade() {
                                let _ = e.read(cx);
                                return true;
                            }
                            false
                        }),
                        store: store.clone(),
                    });
                    (view, store)
                });
                (pair.clone(), pair)
            },
        )
    });
    store.borrow_mut().list = Some(list);
    let handle = HoverOverlayHandle { store };
    PREVIEW_OVERLAYS.with(|map| {
        map.borrow_mut().insert(owner_id, handle.clone());
    });
    div()
        .relative()
        .size_full()
        .child(HoverOverlayScope { handle, child: body })
        .child(div().absolute().inset_0().child(view))
        .into_any_element()
}

pub(crate) fn note_hover_overlay_layer(
    owner: &Entity<crate::editor::Editor>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    div().absolute().inset_0().child(note_hover_overlay(owner, window, cx)).into_any_element()
}

#[cfg(feature = "shot")]
pub(crate) fn note_hover_overlay_clip(owner: EntityId) -> Option<Bounds<Pixels>> {
    ACTIVE_OVERLAYS.with(|map| map.borrow().get(&owner)?.store.borrow().last_viewport)
}

#[cfg(feature = "shot")]
pub(crate) fn hover_overlay_snapshot(owner: EntityId, window: &Window, cx: &App) -> String {
    let pos = window.mouse_position();
    ACTIVE_OVERLAYS.with(|map| {
        let map = map.borrow();
        let Some(handle) = map.get(&owner) else {
            return format!(
                "mouse=({:.1},{:.1}) entries=0 hovered=[] lit=[] under=[] table_frames=0 table_rows=0 mismatch=0",
                f32::from(pos.x),
                f32::from(pos.y),
            );
        };
        let s = handle.store.borrow();
        let hovered_ids = overlay_hover_ids(&s, s.last_mouse_y.or(Some(pos.y)), window, cx);
        let mut hovered = Vec::new();
        let mut lit = Vec::new();
        let mut under = Vec::new();
        let mut table_frames = 0usize;
        let mut table_rows = 0usize;
        for entry in s.items.values() {
            if entry.hovered {
                hovered.push(entry.label.clone());
                if entry.label.starts_with("table:") {
                    match entry.visual {
                        HoverVisual::Frame { .. } => table_frames += 1,
                        HoverVisual::Wash { .. } => table_rows += 1,
                        HoverVisual::Outline { .. } => {}
                    }
                }
            }
            if entry.last_amount > 0.0 {
                lit.push(format!("{}={:.2}", entry.label, entry.last_amount));
            }
            if entry.trigger_hitbox.is_some_and(|id| hovered_ids.contains(&id)) {
                under.push(entry.label.clone());
            }
        }
        hovered.sort();
        lit.sort();
        under.sort();
        let mismatch = usize::from(hovered != under);
        format!(
            "mouse=({:.1},{:.1}) entries={} hovered=[{}] lit=[{}] under=[{}] table_frames={} table_rows={} mismatch={}",
            f32::from(pos.x),
            f32::from(pos.y),
            s.items.len(),
            hovered.join(","),
            lit.join(","),
            under.join(","),
            table_frames,
            table_rows,
            mismatch,
        )
    })
}

#[cfg(feature = "shot")]
pub(crate) struct PreviewHoverSnapshot {
    pub(crate) editor_lit: Vec<String>,
    pub(crate) preview_entries: usize,
    pub(crate) preview_hovered: Vec<String>,
    pub(crate) preview_lit: Vec<String>,
    pub(crate) preview_clip: Option<Bounds<Pixels>>,
    pub(crate) preview_painted: Vec<(String, Bounds<Pixels>)>,
}

#[cfg(feature = "shot")]
pub(crate) fn preview_hover_overlay_snapshot(owner: EntityId) -> PreviewHoverSnapshot {
    let mut editor_lit = ACTIVE_OVERLAYS.with(|map| {
        let map = map.borrow();
        let Some(handle) = map.get(&owner) else { return Vec::new() };
        let s = handle.store.borrow();
        s.items
            .values()
            .filter(|e| e.last_amount > 0.0)
            .map(|e| format!("{}={:.2}", e.label, e.last_amount))
            .collect::<Vec<_>>()
    });
    editor_lit.sort();

    let (preview_entries, mut preview_hovered, mut preview_lit, preview_clip, preview_painted) =
        PREVIEW_OVERLAYS.with(|map| {
            let map = map.borrow();
            let Some(handle) = map.get(&owner) else {
                return (0, Vec::new(), Vec::new(), None, Vec::new());
            };
            let s = handle.store.borrow();
            let hovered = s
                .items
                .values()
                .filter(|e| e.hovered)
                .map(|e| e.label.clone())
                .collect::<Vec<_>>();
            let lit = s
                .items
                .values()
                .filter(|e| e.last_amount > 0.0)
                .map(|e| format!("{}={:.2}", e.label, e.last_amount))
                .collect::<Vec<_>>();
            let clip = s
                .last_viewport
                .or_else(|| s.list.as_ref().map(|l| uncovered_viewport(l.viewport_bounds(), s.toolbar_cover)));
            (s.items.len(), hovered, lit, clip, s.last_painted.clone())
        });
    preview_hovered.sort();
    preview_lit.sort();
    PreviewHoverSnapshot {
        editor_lit,
        preview_entries,
        preview_hovered,
        preview_lit,
        preview_clip,
        preview_painted,
    }
}

fn active_hover_ids<'a>(window: &'a Window, cx: &App) -> &'a [HitboxId] {
    if cx.has_active_drag() || window.last_input_was_touch() {
        &[]
    } else {
        window.mouse_hit_test_hover_ids()
    }
}

fn overlay_hover_ids<'a>(
    store: &OverlayStore,
    pos_y: Option<Pixels>,
    window: &'a Window,
    cx: &App,
) -> &'a [HitboxId] {
    if let Some(list) = &store.list
        && pointer_y_under_toolbar_cover(pos_y, list.viewport_bounds(), store.toolbar_cover)
    {
        return &[];
    }
    active_hover_ids(window, cx)
}

fn overlay_hover_changed(store: &Rc<RefCell<OverlayStore>>, window: &Window, cx: &App) -> bool {
    let s = store.borrow();
    let hovered_ids = overlay_hover_ids(&s, s.last_mouse_y, window, cx);
    s.items
        .values()
        .any(|e| e.trigger_hitbox.is_some_and(|id| hovered_ids.contains(&id)) != e.hovered)
}

fn paint_overlay_entry(
    entry: &OverlayEntry,
    bounds: Bounds<Pixels>,
    clip: Option<Bounds<Pixels>>,
    amount: f32,
    window: &mut Window,
) {
    let paint = |window: &mut Window| match &entry.visual {
        HoverVisual::Wash { color, max_alpha, radius, expand_x, inset } => {
            let r = Bounds::new(
                point(bounds.origin.x - px(*expand_x) + px(*inset), bounds.origin.y + px(*inset)),
                size(
                    (bounds.size.width + px(2.0 * (*expand_x - *inset))).max(px(0.0)),
                    (bounds.size.height - px(2.0 * *inset)).max(px(0.0)),
                ),
            );
            window.paint_quad(fill(r, color.opacity(*max_alpha * amount)).corner_radii(px(*radius)));
        }
        HoverVisual::Frame { idle_border, hover_border, radius, plain_tb, soft_shadow, details_shadow } => {
            if *soft_shadow {
                window.paint_drop_shadows(
                    bounds,
                    Corners::all(px(*radius)),
                    &crate::rawdraw::prose_shadow(amount, 8.0, 2.0, 8.0),
                );
            } else if *details_shadow {
                window.paint_drop_shadows(
                    bounds,
                    Corners::all(px(*radius)),
                    &crate::detailsedit::details_shadow(amount),
                );
            }
            let border_color = mix_color(*idle_border, *hover_border, amount);
            let edges = if *plain_tb {
                Edges { top: px(1.0), bottom: px(1.0), left: px(0.0), right: px(0.0) }
            } else {
                Edges::all(px(1.0))
            };
            window.paint_quad(gpui::quad(
                bounds,
                Corners::all(px(*radius)),
                gpui::transparent_black(),
                edges,
                border_color,
                gpui::BorderStyle::Solid,
            ));
        }
        HoverVisual::Outline { color, max_alpha, dilate, shadow } => {
            let shadows = if *shadow {
                crate::rawdraw::prose_shadow(amount, 0.0, 3.0, 12.0)
            } else {
                crate::rawdraw::prose_shadow(amount, 0.0, 0.0, 0.0)
            };
            window.paint_drop_shadows(bounds, Corners::default(), &shadows);
            window.paint_quad(gpui::outline(
                bounds.dilate(px(*dilate)),
                color.opacity(*max_alpha * amount),
                gpui::BorderStyle::Solid,
            ));
        }
    };
    if let Some(clip_bounds) = clip {
        window.with_content_mask(Some(ContentMask { bounds: clip_bounds }), paint);
    } else {
        paint(window);
    }
}

impl gpui::Render for NoteHoverOverlay {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let allow_hover = (self.allow_hover)(cx);
        let view_id = cx.entity_id();
        let store_prepaint = self.store.clone();
        let store = self.store.clone();
        canvas(
            move |_, _, _| {
                if let Some(list) = store_prepaint.borrow().list.clone() {
                    let _ = list.logical_scroll_top();
                }
            },
            move |_, _, window, cx| {
                let store_move = store.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        store_move.borrow_mut().last_mouse_y = Some(ev.position.y);
                        if allow_hover && overlay_hover_changed(&store_move, window, cx) {
                            cx.notify(view_id);
                        }
                    }
                });
                let store_exit = store.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        store_exit.borrow_mut().last_mouse_y = None;
                        if allow_hover && overlay_hover_changed(&store_exit, window, cx) {
                            cx.notify(view_id);
                        }
                    }
                });

                let (list, toolbar_cover, last_mouse_y, empty) = {
                    let s = store.borrow();
                    (s.list.clone(), s.toolbar_cover, s.last_mouse_y, s.items.is_empty())
                };
                let Some(list) = list else { return };
                if empty {
                    return;
                }

                let raw_viewport = list.viewport_bounds();
                let viewport = uncovered_viewport(raw_viewport, toolbar_cover);
                let sf = window.scale_factor();
                // A selection replaces hover feedback immediately, including
                // any wash still fading on a row the pointer just left.
                let animate = allow_hover && enabled(cx);
                let mut any_running = false;
                let (tick, mut s) = {
                    let hovered_ids: &[HitboxId] = if allow_hover {
                        overlay_hover_ids(&store.borrow(), last_mouse_y, window, cx)
                    } else {
                        &[]
                    };
                    let hitboxes = window.current_frame_hitboxes();
                    let mut s = store.borrow_mut();
                    s.resolve_ids(
                        hitboxes.iter().map(|hb| (hb.id, hb.bounds, hb.content_mask.bounds)),
                        hovered_ids,
                    );
                    for entry in s.items.values() {
                        if allow_hover && let Some(trigger_hb) = entry.trigger_hitbox {
                            let _ = trigger_hb.is_hovered(window);
                        }
                    }
                    let any_need_tick = animate
                        && s.items.values().any(|e| {
                            let target = if e.hovered { 1.0 } else { 0.0 };
                            !e.tween.settled(target)
                        });
                    drop(s);
                    let tick = any_need_tick.then(|| frame_tick(window, cx));
                    (tick, store.borrow_mut())
                };

                #[cfg(feature = "shot")]
                let mut painted_log: Vec<(String, Bounds<Pixels>)> = Vec::new();
                let OverlayStore { items, hitbox_index, .. } = &mut *s;
                window.with_content_mask(Some(ContentMask { bounds: viewport }), |window| {
                    for entry in items.values_mut() {
                        let target = if entry.hovered { 1.0 } else { 0.0 };
                        let (amount, running) = if animate {
                            if !entry.tween.settled(target) {
                                entry.tween.sample_immediate(
                                    target,
                                    tick.expect("tick computed when any_need_tick"),
                                    (entry.duration, EASE_OUT),
                                    mix_number,
                                    || entry.label.clone(),
                                )
                            } else {
                                (target, false)
                            }
                        } else {
                            entry.tween = Tween::new(target);
                            (target, false)
                        };
                        any_running |= running;
                        #[cfg(feature = "shot")]
                        {
                            entry.last_amount = amount;
                        }
                        if amount > 0.0
                            && let Some(&(raw_bounds, mask_bounds)) =
                                entry.bounds_hitbox.and_then(|id| hitbox_index.get(&id))
                        {
                            let bounds = if entry.snap_bounds {
                                crate::images::snap_image_bounds(raw_bounds, sf)
                            } else {
                                raw_bounds
                            };
                            let clip = entry.clip_to_mask.then_some(mask_bounds);
                            let effective = clip.map_or(viewport, |m| viewport.intersect(&m));
                            if effective.size.width > px(0.0) && effective.size.height > px(0.0) {
                                #[cfg(feature = "shot")]
                                painted_log.push((entry.label.clone(), effective));
                                paint_overlay_entry(entry, bounds, clip, amount, window);
                            }
                        }
                    }
                });
                #[cfg(feature = "shot")]
                {
                    s.last_viewport = Some(viewport);
                    s.last_painted = painted_log;
                }
                if any_running {
                    window.request_animation_frame();
                }
            },
        )
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(seq: u64, refreshes: u64, period: Duration) -> FrameTick {
        FrameTick { seq, time: period.mul_f64(refreshes as f64), period }
    }

    #[test]
    fn the_mode_pill_is_as_wide_as_the_segment_it_is_on() {
        let even = [48.0, 48.0, 48.0];
        assert_eq!(segment_pill(0.0, &even), (0.0, 48.0));
        assert_eq!(segment_pill(1.25, &even), (60.0, 48.0));
        assert_eq!(segment_pill(2.0, &even), (96.0, 48.0));

        let wide_last = [48.0, 48.0, 56.0];
        assert_eq!(segment_pill(1.0, &wide_last), (48.0, 48.0));
        assert_eq!(segment_pill(1.5, &wide_last), (72.0, 52.0));
        assert_eq!(segment_pill(2.0, &wide_last), (96.0, 56.0));
        // The segment it leaves is gone.
        assert_eq!(segment_pill(2.0, &wide_last[..2]), (96.0, 48.0));
    }

    #[test]
    fn a_reversed_transition_starts_where_it_was_and_stops_at_rest() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut tween = Tween::new(0.0);
        let timing = (BUTTON_TINT, EASE);
        assert_eq!(tween.value(1.0, tick(1, 1, period), timing, mix_number), 0.0);
        assert!(matches!(tween.state, TweenState::Pending(1)));
        let step1 = tween.value(1.0, tick(2, 2, period), timing, mix_number);
        assert!(step1 > 0.0 && step1 < 1.0);
        let before = tween.value(1.0, tick(4, 4, period), timing, mix_number);
        assert!(before > step1 && before < 1.0);
        assert_eq!(tween.value(0.0, tick(4, 4, period), timing, mix_number), before);
        assert!(matches!(tween.state, TweenState::Pending(4)));
        let rev1 = tween.value(0.0, tick(5, 5, period), timing, mix_number);
        assert!(rev1 < before && rev1 > 0.0);
        assert_eq!(tween.value(0.0, tick(20, 20, period), timing, mix_number), 0.0);
        assert!(tween.settled(0.0));
    }

    #[test]
    fn frame_zero_reflow_does_not_eat_budget_and_steps_are_even() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut tween = Tween::new(0.0);
        let timing = (DOCK_SLIDE, EASE_GEOMETRY);
        // Frame 0 starts the transition and shows 0%.
        assert_eq!(tween.value(1.0, tick(1, 1, period), timing, mix_number), 0.0);
        // Frame 1 arrives 4 refreshes (66.7 ms) later after a Frame-0 reflow: first step is still 1 refresh.
        let v1 = tween.value(1.0, tick(2, 5, period), timing, mix_number);
        let expected_v1 = EASE_GEOMETRY(period.as_secs_f32() / DOCK_SLIDE.as_secs_f32());
        assert!((v1 - expected_v1).abs() < 1e-6, "v1={v1} expected={expected_v1}");
        let mut nonzero = 1;
        for seq in 3..=20 {
            let v = tween.value(1.0, tick(seq, seq + 3, period), timing, mix_number);
            if tween.settled(1.0) {
                assert_eq!(v, 1.0);
                break;
            }
            nonzero += 1;
        }
        // ceil(160 / 16.67) - 1 = 9 non-zero steps before settling.
        assert!(nonzero >= 9, "nonzero={nonzero}");
    }

    #[test]
    fn frame_clock_quantises_jitter_to_whole_refreshes() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut clock = FrameClock::default();
        let t0 = Instant::now();
        let f1 = clock.advance(t0, period);
        let f2 = clock.advance(t0 + Duration::from_micros(14_200), period);
        let f3 = clock.advance(t0 + Duration::from_micros(14_200 + 19_400), period);
        assert_eq!(f2.time - f1.time, period);
        assert_eq!(f3.time - f2.time, period);
        let f4 = clock.advance(t0 + Duration::from_micros(14_200 + 19_400 + 33_000), period);
        assert_eq!(f4.time - f3.time, period * 2);
    }

    #[test]
    fn dock_slide_holds_flow_width_until_settle_on_open_and_close() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut state = DockSlideState::new(false, false, false);
        let label = || "right-dock-slide".to_string();

        // Opening: Frame 0 and slide frames 1..N-1 keep docked_flow=false, sliding=true.
        let (s0, r0) = state.step(false, true, false, true, Some(tick(1, 1, period)), label);
        assert!(r0 && s0.visible && s0.sliding && !s0.docked_flow);
        assert_eq!((s0.shift, s0.opacity), (DOCK_TRAVEL, 0.0));

        let (s1, r1) = state.step(false, true, false, true, Some(tick(2, 2, period)), label);
        assert!(r1 && s1.visible && s1.sliding && !s1.docked_flow);
        assert!(s1.shift < DOCK_TRAVEL && s1.shift > 0.0);
        assert!(s1.opacity > 0.0 && s1.opacity < 1.0);

        // Settle: docked_flow flips to true once at end.
        let (end_open, r_end) = state.step(false, true, false, true, Some(tick(12, 12, period)), label);
        assert!(!r_end && end_open.visible && !end_open.sliding && end_open.docked_flow);
        assert_eq!((end_open.shift, end_open.opacity), (0.0, 1.0));

        // Closing: Frame 0 and slide frames preserve docked_flow=true and closing panel.
        let (c0, rc0) = state.step(false, false, false, true, Some(tick(13, 13, period)), label);
        assert!(rc0 && c0.visible && c0.sliding && c0.docked_flow && c0.show_out);
        assert_eq!((c0.shift, c0.opacity), (0.0, 1.0));

        let (c1, rc1) = state.step(false, false, false, true, Some(tick(14, 14, period)), label);
        assert!(rc1 && c1.visible && c1.sliding && c1.docked_flow && c1.show_out);
        assert!(c1.shift > 0.0 && c1.opacity < 1.0);

        // Settle close: docked_flow flips to false and dock hides.
        let (end_close, rc_end) = state.step(false, false, false, true, Some(tick(24, 24, period)), label);
        assert!(!rc_end && !end_close.visible && !end_close.sliding && !end_close.docked_flow);
    }

    #[test]
    fn dock_slide_reversal_and_narrow_overlay_and_motion_off() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut state = DockSlideState::new(false, false, false);
        let label = || "left-dock-slide".to_string();

        // Reverse mid-open back to closed: flow_reserved stays false until settle.
        let _ = state.step(true, false, false, true, Some(tick(1, 1, period)), label);
        let (mid, _) = state.step(true, false, false, true, Some(tick(3, 3, period)), label);
        assert!(!mid.docked_flow);
        let (rev, r_rev) = state.step(false, false, false, true, Some(tick(3, 3, period)), label);
        assert!(r_rev && rev.sliding && !rev.docked_flow && rev.show_lib);
        let (rev_f1, r_f1) = state.step(false, false, false, true, Some(tick(4, 4, period)), label);
        assert!(r_f1 && rev_f1.sliding && !rev_f1.docked_flow && rev_f1.show_lib);
        let (rev_end, r_end) = state.step(false, false, false, true, Some(tick(15, 15, period)), label);
        assert!(!r_end && !rev_end.visible && !rev_end.docked_flow);

        // Narrow viewport (base_overlay=true) never reserves flow width.
        let _ = state.step(true, false, true, true, Some(tick(16, 16, period)), label);
        let (narrow_f1, _) = state.step(true, false, true, true, Some(tick(17, 17, period)), label);
        assert!(narrow_f1.visible && narrow_f1.sliding && !narrow_f1.docked_flow);
        let (narrow, _) = state.step(true, false, true, true, Some(tick(28, 28, period)), label);
        assert!(narrow.visible && !narrow.sliding && !narrow.docked_flow);

        // Motion off snaps immediately without ticks.
        let (off, r_off) = state.step(false, false, false, false, None, label);
        assert!(!r_off && !off.visible && !off.sliding && !off.docked_flow);
    }

    #[test]
    fn immediate_tween_advances_on_frame_zero_and_reverses_cleanly() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut tween = Tween::new(0.0);
        let timing = (BUTTON_TINT, EASE_OUT);
        let step0 = tween.value_with(1.0, tick(1, 1, period), timing, mix_number, false);
        assert!(step0 > 0.0 && step0 < 1.0, "step0={step0}");
        let step1 = tween.value_with(1.0, tick(2, 2, period), timing, mix_number, false);
        assert!(step1 > step0 && step1 < 1.0, "step1={step1} step0={step0}");
        let rev0 = tween.value_with(0.0, tick(2, 2, period), timing, mix_number, false);
        assert!(rev0 < step1 && rev0 >= 0.0, "rev0={rev0} step1={step1}");
        assert_eq!(tween.value_with(0.0, tick(20, 20, period), timing, mix_number, false), 0.0);
        assert!(tween.settled(0.0));
    }

    #[test]
    fn overlay_resolve_frame_prunes_missing_hitboxes_and_keeps_carried() {
        let mut store: OverlayStore<u64> = OverlayStore::default();
        let k_live = OverlayKey::Id(("table", 1usize).into());
        let k_row1 = OverlayKey::Id(("row", 1usize).into());
        let k_gone = OverlayKey::Id(("table", 2usize).into());
        let mk = |label: &str, id: u64, hovered: bool| OverlayEntry {
            visual: HoverVisual::Wash {
                color: gpui::transparent_black(),
                max_alpha: 0.06,
                radius: 0.0,
                expand_x: 0.0,
                inset: 0.0,
            },
            bounds_hitbox: Some(id),
            trigger_hitbox: Some(id),
            clip_to_mask: false,
            snap_bounds: false,
            hovered,
            tween: Tween::new(0.0),
            duration: BUTTON_TINT,
            label: label.to_string(),
            #[cfg(feature = "shot")]
            last_amount: 0.0,
        };
        store.items.insert(k_live.clone(), mk("live", 10, false));
        store.items.insert(k_row1.clone(), mk("row1", 11, false));
        store.items.insert(k_gone.clone(), mk("gone", 12, true));

        // Frame drops hitbox 12 (folded / scrolled out) while 10 & 11 are hovered.
        let z = Bounds::default();
        store.resolve_ids([(10, z, z), (11, z, z)].into_iter(), &[10, 11]);
        assert!(!store.items.contains_key(&k_gone), "folded/scrolled-out entry must drop immediately");
        assert!(store.items[&k_live].hovered);
        assert!(store.items[&k_row1].hovered);

        // Carried frame with empty hit test clears hover without dropping live entries.
        store.resolve_ids([(10, z, z), (11, z, z)].into_iter(), &[]);
        assert!(store.items.contains_key(&k_live));
        assert!(!store.items[&k_live].hovered);
        assert!(!store.items[&k_row1].hovered);
    }

    #[test]
    fn fold_duration_and_opacity_follow_design_rule() {
        assert_eq!(fold_duration(0.0, 800.0), Duration::from_millis(FOLD_MIN_MS));
        assert_eq!(fold_duration(120.0, 800.0), Duration::from_millis(FOLD_MIN_MS));
        assert_eq!(fold_duration(800.0, 800.0), Duration::from_millis(FOLD_MAX_MS));
        assert_eq!(fold_duration(2400.0, 800.0), Duration::from_millis(FOLD_MAX_MS));
        let mid = fold_duration(460.0, 800.0).as_secs_f32() * 1000.0;
        assert!((mid - 220.0).abs() < 1.0, "mid={mid}");

        // Curtain folds keep content opaque (no fade during collapse or expand).
        assert_eq!(fold_opacity(0.0, false, 1.0), 0.0);
        assert_eq!(fold_opacity(0.3, false, 1.0), 0.0);
        assert_eq!(fold_opacity(0.6, false, 1.0), 0.0);
        assert_eq!(fold_opacity(0.0, true, 0.0), 0.0);
        assert_eq!(fold_opacity(0.7, true, 0.0), 0.0);
        assert_eq!(fold_opacity(1.0, true, 0.0), 0.0);

        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut owner = OwnerFolds::default();
        let key = FoldKey::Section("curtain".into());
        assert!(owner.start(1, 0, key.clone(), false, 1, 1..4, 0.0, Some(300.0), 800.0, true));
        for seq in 1..15u64 {
            let _ = owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
            if let Some(f) = owner.active.get(&key).map(FoldAnim::frame) {
                assert_eq!(f.cur_opacity, 1.0);
            } else {
                break;
            }
        }
    }

    #[test]
    fn fold_anim_caps_beyond_viewport_is_monotonic_and_snaps_off() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut owner = OwnerFolds::default();
        let key = FoldKey::Section("long".into());
        // Expand >1vp section: starts at 0, measures 2000 px, caps end_h at 800 px over 260 ms.
        assert!(owner.start(1, 0, key.clone(), true, 1, 1..5, 0.0, None, 800.0, true));
        let _ = owner.step(1, 0, 0, true, Some(tick(1, 1, period)));
        owner.seed_natural(&key, 2000.0);
        assert_eq!(owner.active[&key].end_h, 800.0);
        let mut prev = 0.0;
        let mut seq = 2u64;
        while owner.active.contains_key(&key) {
            let res = owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
            if let Some(a) = owner.active.get(&key) {
                assert!(a.cur_h >= prev, "non-monotonic: {} < {}", a.cur_h, prev);
                prev = a.cur_h;
            } else {
                assert!(res.sections_settled);
                break;
            }
            seq += 1;
            assert!(seq < 30);
        }
        assert!(prev > 700.0 && prev <= 800.0);

        // Collapse uses cached 2000 px, clamps start_h to 800 px, collapses monotonically to 0.
        assert!(owner.start(1, 0, key.clone(), false, 1, 1..5, 0.0, None, 800.0, true));
        let _ = owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
        assert_eq!(owner.active[&key].start_h, 800.0);
        let mut prev = 800.0;
        while owner.active.contains_key(&key) {
            seq += 1;
            let _ = owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
            if let Some(a) = owner.active.get(&key) {
                assert!(a.cur_h <= prev, "non-monotonic collapse: {} > {}", a.cur_h, prev);
                prev = a.cur_h;
            } else {
                break;
            }
            assert!(seq < 60);
        }

        // Reduced motion / animate=false never inserts an active animation.
        assert!(!owner.start(1, 0, key.clone(), true, 1, 1..5, 0.0, Some(200.0), 800.0, false));
        assert!(owner.active.is_empty());

        // Unmeasured collapse of IndexGroup measures natural height first, then collapses monotonically.
        let mut ix_owner = OwnerFolds::default();
        let ix_key = FoldKey::IndexGroup("ix:03".into());
        assert!(ix_owner.start(1, 0, ix_key.clone(), false, 5, 5..6, 0.0, None, 800.0, true));
        let f0 = ix_owner.active[&ix_key].frame();
        assert!(f0.need_measure);
        assert!(!f0.target_expanded);
        let _ = ix_owner.step(1, 0, 0, true, Some(tick(1, 1, period)));
        ix_owner.seed_natural(&ix_key, 1400.0);
        assert_eq!(ix_owner.active[&ix_key].start_h, 800.0);
        assert_eq!(ix_owner.active[&ix_key].end_h, 0.0);
        let mut prev_ix = 800.0;
        let mut seq_ix = 2u64;
        while ix_owner.active.contains_key(&ix_key) {
            let _ = ix_owner.step(1, 0, 0, true, Some(tick(seq_ix, seq_ix, period)));
            if let Some(a) = ix_owner.active.get(&ix_key) {
                assert!(a.cur_h <= prev_ix, "non-monotonic unmeasured collapse: {} > {}", a.cur_h, prev_ix);
                prev_ix = a.cur_h;
            } else {
                break;
            }
            seq_ix += 1;
            assert!(seq_ix < 30);
        }
        assert!(prev_ix < 100.0);
    }

    #[test]
    fn expanding_section_never_reveals_more_than_the_rebuilt_body() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let key = FoldKey::Section("last".into());
        let mut owner = OwnerFolds::default();
        // Collapse with a viewport estimate, then reopen the shorter section
        // at the same revision. The index rebuild moves its heading twice.
        assert!(owner.start(1, 0, key.clone(), false, 5, 5..6, 0.0, Some(800.0), 800.0, true));
        for seq in 1..=20 {
            owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
        }
        assert!(owner.active.is_empty());
        assert!(owner.start(1, 0, key.clone(), true, 5, 5..6, 0.0, None, 800.0, true));
        let body = 96.0;
        let mut prev = 0.0;
        let mut frames = 0;
        for seq in 21..=40 {
            if seq == 21 || seq == 24 {
                owner.retarget(&key, if seq == 21 { 4 } else { 2 });
            }
            let result = owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
            let Some(frame) = owner.active.get(&key).map(FoldAnim::frame) else {
                assert!(result.sections_settled);
                assert!(frames > 2 && prev > body - 1.0);
                return;
            };
            // FoldClip::prepaint only reports the child height when asked.
            if frame.need_measure {
                owner.seed_natural(&key, body);
            }
            assert!(frame.cur_h >= prev && frame.cur_h <= body, "frame {seq}: {}", frame.cur_h);
            prev = frame.cur_h;
            frames += 1;
        }
        panic!("section did not settle");
    }

    #[test]
    fn a_rebuilt_index_list_moves_a_group_fold_to_its_row() {
        // A level of groups folds at once: the rows above a later group go.
        let mut o = OwnerFolds::default();
        let group = FoldKey::IndexGroup("ix:b".into());
        let section = FoldKey::Section("s".into());
        assert!(o.start(1, 0, group.clone(), false, 9, 9..10, 0.0, Some(300.0), 800.0, true));
        assert!(o.start(1, 0, section.clone(), false, 4, 4..5, 0.0, Some(300.0), 800.0, true));
        o.retarget(&group, 5);
        o.retarget(&section, 1);
        assert_eq!((o.active[&group].block_ix, o.active[&group].settle_range.clone()), (5, 5..6));
        // On an index page a section's heading is one row of the list too (#T327).
        assert_eq!((o.active[&section].block_ix, o.active[&section].settle_range.clone()), (1, 1..2));
    }

    #[test]
    fn reduced_motion_mid_unfold_settles_the_cut_short_folds() {
        // Outline `+` opens a level of groups; reduced motion turns on mid-way.
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let mut o = OwnerFolds::default();
        let a = FoldKey::IndexGroup("ix:a".into());
        let b = FoldKey::IndexGroup("ix:b".into());
        assert!(o.start(1, 0, a.clone(), true, 2, 2..3, 0.0, Some(300.0), 800.0, true));
        assert!(o.start(1, 0, b.clone(), true, 6, 6..7, 0.0, Some(200.0), 800.0, true));
        let _ = o.step(1, 0, 0, true, Some(tick(1, 1, period)));
        let res = o.step(1, 0, 0, false, None);
        assert!(o.active.is_empty());
        let mut settled = res.settled.clone();
        settled.sort_by_key(|k| format!("{k:?}"));
        assert_eq!(settled, vec![a.clone(), b.clone()]);
        assert!(!res.any_running);
        // A document change cuts them short the same way.
        assert!(o.start(1, 0, a.clone(), true, 2, 2..3, 0.0, Some(300.0), 800.0, true));
        let res = o.step(2, 0, 0, true, Some(tick(2, 2, period)));
        assert_eq!(res.settled, vec![a]);
    }

    #[test]
    fn expanding_details_remeasures_instead_of_reusing_stale_height() {
        let period = Duration::from_secs_f64(1.0 / DEFAULT_REFRESH_HZ);
        let key = FoldKey::Details(marklore_core::edit::TextPath::top(0));
        let mut owner = OwnerFolds::default();
        assert!(owner.start(1, 0, key.clone(), false, 0, 0..1, 0.0, Some(300.0), 800.0, true));
        for seq in 1..=20 {
            owner.step(1, 0, 0, true, Some(tick(seq, seq, period)));
        }
        assert!(owner.active.is_empty());
        assert!(owner.start(1, 0, key.clone(), true, 0, 0..1, 0.0, None, 800.0, true));
        assert!(owner.active[&key].frame().need_measure, "reopening details must remeasure");
    }

    #[test]
    fn scoped_overlay_isolates_preview_store_and_restores() {
        let preview_store = Rc::new(RefCell::new(OverlayStore::default()));
        let preview_handle = HoverOverlayHandle { store: preview_store.clone() };
        assert!(SCOPED_OVERLAY.with(|s| s.borrow().is_empty()));
        {
            SCOPED_OVERLAY.with(|s| s.borrow_mut().push(preview_handle));
            let _guard = ScopeGuard;
            let top = SCOPED_OVERLAY.with(|s| s.borrow().last().cloned());
            assert!(top.is_some());
            assert!(Rc::ptr_eq(&top.unwrap().store, &preview_store));
        }
        assert!(SCOPED_OVERLAY.with(|s| s.borrow().is_empty()));
    }

    #[test]
    fn tint_face_snaps_programmatic_idle_change_without_animating() {
        let off = gpui::transparent_black();
        let on = gpui::hsla(0.0, 0.0, 0.5, 0.12);
        // Programmatic idle update (e.g. outline scroll-spy) snaps when not hovered/pressed.
        assert!(TintFace::snap_for_idle_change(false, false, off, on));
        assert!(TintFace::snap_for_idle_change(false, false, on, off));
        // Unchanged idle (hover enter/leave) does not snap, preserving hover tween.
        assert!(!TintFace::snap_for_idle_change(false, false, off, off));
        assert!(!TintFace::snap_for_idle_change(true, false, off, on));
        assert!(!TintFace::snap_for_idle_change(false, true, off, on));
    }

    #[test]
    fn toolbar_cover_shrinks_hover_viewport_and_blocks_pointer_above_it() {
        let vp = Bounds::new(point(px(100.0), px(40.0)), size(px(800.0), px(500.0)));
        assert_eq!(uncovered_viewport(vp, px(0.0)), vp);
        assert_eq!(uncovered_viewport(vp, px(-8.0)), vp);

        let clipped = uncovered_viewport(vp, px(44.0));
        assert_eq!(clipped.top(), px(84.0));
        assert_eq!(clipped.bottom(), px(540.0));
        assert_eq!(clipped.left(), px(100.0));
        assert_eq!(clipped.size.width, px(800.0));

        let full = uncovered_viewport(vp, px(600.0));
        assert_eq!(full.top(), px(540.0));
        assert_eq!(full.size.height, px(0.0));

        assert!(!pointer_under_toolbar_cover(point(px(120.0), px(50.0)), vp, px(0.0)));
        assert!(pointer_under_toolbar_cover(point(px(120.0), px(83.5)), vp, px(44.0)));
        assert!(!pointer_under_toolbar_cover(point(px(120.0), px(84.0)), vp, px(44.0)));
        assert!(!pointer_under_toolbar_cover(point(px(120.0), px(120.0)), vp, px(44.0)));

        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(400.0), px(0.0)));
        assert!(!pointer_under_toolbar_cover(point(px(10.0), px(-1.0)), empty, px(44.0)));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn note_hover_overlay_excludes_toolbar_cover_for_half_covered_table_row() {
        use gpui::Modifiers;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-note-hover-cover-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let note_path = dir.0.join("table.md");
        let mut md = String::from("# Table Note\n\n| Col A | Col B |\n|---|---|\n");
        for i in 0..20 {
            md.push_str(&format!("| row {i} alpha | row {i} beta |\n"));
        }
        std::fs::write(&note_path, &md).unwrap();
        let settings_path = dir.0.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            let mut s = crate::shell::Shell::new(
                Some(note_path),
                Default::default(),
                style,
                "test-hover-cover",
                18,
                settings_path,
                window,
                cx,
            );
            s.sidebar_visible = false;
            s.outline_visible = false;
            s
        });
        vcx.simulate_resize(size(px(1100.0), px(500.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("editor"));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
        });
        vcx.run_until_parked();

        // Scroll so a table row straddles the bottom edge of toolbar_cover().
        let (raw_vp, cover, table_bounds) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let cover = e.toolbar_cover();
            assert!(cover > px(0.0), "edit mode toolbar_cover must be positive");
            let tb = e
                .painted
                .iter()
                .find(|(p, _)| p.block == 1 && p.cell == Some((3, 0)))
                .map(|(_, (b, _))| *b)
                .expect("table cell (3,0) painted");
            (e.list.viewport_bounds(), cover, tb)
        });
        let uncovered_top = raw_vp.top() + cover;
        let shift = table_bounds.center().y - uncovered_top;
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.list.scroll_by(shift);
                cx.notify();
            });
            w.refresh();
        });
        vcx.run_until_parked();

        let (row_rect, raw_vp, cover) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let b0 = e
                .painted
                .iter()
                .find(|(p, _)| p.block == 1 && p.cell == Some((3, 0)))
                .map(|(_, (b, _))| *b)
                .expect("table cell (3,0) after scroll");
            let b1 = e
                .painted
                .iter()
                .find(|(p, _)| p.block == 1 && p.cell == Some((3, 1)))
                .map(|(_, (b, _))| *b)
                .expect("table cell (3,1) after scroll");
            (b0.union(&b1), e.list.viewport_bounds(), e.toolbar_cover())
        });
        let uncovered_top = raw_vp.top() + cover;
        assert!(
            row_rect.top() < uncovered_top && row_rect.bottom() > uncovered_top,
            "expected row straddling toolbar cover: row={row_rect:?} uncovered_top={uncovered_top:?}"
        );

        // Pointer in the covered top half (near the left edge, outside the centered toolbar pill).
        let covered_pt = point(row_rect.left() + px(4.0), (row_rect.top() + uncovered_top) * 0.5);
        vcx.simulate_mouse_move(covered_pt, None, Modifiers::default());
        vcx.run_until_parked();
        let snap_covered = vcx.update(|w, cx| hover_overlay_snapshot(ed.entity_id(), w, cx));
        assert!(
            snap_covered.contains("hovered=[]") && snap_covered.contains("lit=[]"),
            "covered half must not hover or light: {snap_covered}"
        );

        // Pointer in the visible bottom half below the toolbar cover.
        let visible_pt = point(row_rect.left() + px(4.0), (uncovered_top + row_rect.bottom()) * 0.5);
        vcx.simulate_mouse_move(visible_pt, None, Modifiers::default());
        vcx.run_until_parked();
        let snap_visible = vcx.update(|w, cx| hover_overlay_snapshot(ed.entity_id(), w, cx));
        assert!(
            !snap_visible.contains("hovered=[]") && !snap_visible.contains("lit=[]"),
            "visible half must still hover and light: {snap_visible}"
        );
        let clip = note_hover_overlay_clip(ed.entity_id()).expect("overlay clip recorded");
        assert!(
            f32::from(clip.top() - uncovered_top).abs() <= 0.5,
            "overlay clip top must match toolbar cover: clip={clip:?} uncovered_top={uncovered_top:?}"
        );

        // Moving back up into the covered top half clears hover and light.
        vcx.simulate_mouse_move(covered_pt, None, Modifiers::default());
        vcx.run_until_parked();
        let snap_back = vcx.update(|w, cx| hover_overlay_snapshot(ed.entity_id(), w, cx));
        assert!(
            snap_back.contains("hovered=[]") && snap_back.contains("lit=[]"),
            "moving back under toolbar cover must clear hover and light: {snap_back}"
        );

        let down = vcx.update(|_, cx| {
            let e = ed.read(cx);
            e.painted.iter().find(|(p, _)| p.block == 1 && p.cell == Some((4, 0))).unwrap().1.0.center()
        });
        vcx.simulate_mouse_down(down, gpui::MouseButton::Left, Modifiers::default());
        for pos in [visible_pt, down, visible_pt] {
            vcx.simulate_mouse_move(pos, gpui::MouseButton::Left, Modifiers::default());
            vcx.update(|w, cx| { w.simulate_next_frame(cx); });
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                assert!(ed.read(cx).cells.sel.is_some());
                let snap = hover_overlay_snapshot(ed.entity_id(), w, cx);
                assert!(snap.contains("lit=[]"), "no wash over the selection: {snap}");
            });
        }
        vcx.simulate_mouse_up(visible_pt, gpui::MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        let released = vcx.update(|w, cx| hover_overlay_snapshot(ed.entity_id(), w, cx));
        assert!(!released.contains("lit=[]"), "hover returns on release: {released}");
    }
}
