// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
// Copy-adapted from quiet-md/src/design/dialog.rs.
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

//! Reusable modal dialog component (adapted from Quiet.md `design/dialog.rs`)
//! styled in Marklore's paper palette. Supports title, wrapping message,
//! buttons with default (Enter) and cancel (Escape) actions, and focus trap
//! restoration.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, CursorStyle, Div, ElementId, Entity, EntityId,
    FocusHandle, GlobalElementId, Hsla, InspectorElementId, KeyBinding, KeyDownEvent, Keystroke,
    LayoutId, MouseButton, Pixels, Point, SharedString, Stateful, WeakEntity, Window, WindowId,
    actions, deferred, div, fill, px,
};

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::floating::{BoundsCell, record_bounds};
use crate::shell_style::space;
use crate::smooth_scroll::{SmoothScroller, bring_into_view_shift, wheel_for_scroller};

actions!(
    dialog,
    [
        DialogAccept,
        DialogCancel,
        DialogSpace,
        DialogNext,
        DialogPrev,
        DialogRight,
        DialogLeft
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", DialogAccept, Some("Dialog")),
        KeyBinding::new("space", DialogSpace, Some("Dialog")),
        KeyBinding::new("escape", DialogCancel, Some("Dialog")),
        KeyBinding::new("tab", DialogNext, Some("Dialog")),
        KeyBinding::new("shift-tab", DialogPrev, Some("Dialog")),
        KeyBinding::new("right", DialogRight, Some("Dialog")),
        KeyBinding::new("left", DialogLeft, Some("Dialog")),
    ]);
}

/// Steps a button/control focus index across `len` items with wraparound.
pub(crate) fn step_dialog_index(current: usize, len: usize, delta: isize) -> usize {
    step_list_cursor(Some(current), ListStep::By(delta), len, |_| true, ListEdge::Wrap).unwrap_or(0)
}

/// Steps `cur` across available `stops` with wraparound (falling back to the first).
pub(crate) fn step_focus_stops<T: Copy + PartialEq>(
    stops: &[T],
    cur: T,
    backward: bool,
    is_available: impl Fn(T) -> bool,
) -> T {
    let pos = stops
        .iter()
        .position(|&s| s == cur && is_available(s))
        .or_else(|| stops.iter().position(|&s| is_available(s)));
    let step = ListStep::By(if backward { -1 } else { 1 });
    pos.and_then(|p| step_list_cursor(Some(p), step, stops.len(), |i| is_available(stops[i]), ListEdge::Wrap))
        .map_or(cur, |i| stops[i])
}

/// Steps `cur` through a typed focus order (only the controls a dialog shows)
/// with wraparound. A value missing from `order` steps from its first stop;
/// an empty order keeps `cur`.
pub(crate) fn step_focus_order<T: Copy + PartialEq>(order: &[T], cur: T, backward: bool) -> T {
    step_focus_stops(order, cur, backward, |_| true)
}

/// The focus ring of a dialog button (`DESIGN.md` §10): `focus::ring`.
pub(crate) fn dialog_focus_ring() -> Div {
    use crate::shell_style::focus::{Kind, ring};
    ring(crate::shell_style::radius::SM, Kind::Button)
}

/// Where a `ModalFrame` puts its card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ModalPlacement {
    /// Centred in a scrim that covers the frame's parent (alert, tree, repair,
    /// group, Settings and Export dialogs).
    Centered,
    /// Centred in a scrim that covers the window, when mounted inside a pane
    /// (the full-window diagram viewer).
    Window,
    /// In a scrim that covers the window, the card's top pinned at
    /// `max(16 px, 20%` of the window height`)` so it grows downward
    /// (insert and anchor forms, `DESIGN.md` §7 "Modals").
    Pinned,
}

/// Modal enter/exit (`DESIGN.md` §9): `180 ms`, opacity only, so a settled
/// frame is laid out exactly as without motion. None with reduced motion.
pub(crate) const MODAL_MOTION: std::time::Duration = crate::shell_style::motion::SLOW;

/// The timing of the modal motion: `MODAL_MOTION` eased out (`DESIGN.md` §9
/// "ease-out for opacity").
pub(crate) fn modal_motion_timing() -> (std::time::Duration, fn(f32) -> f32) {
    (MODAL_MOTION, crate::motion::EASE_OUT)
}

/// The opacity a frame applies at motion progress `t` (0 = hidden, 1 = in
/// place): none once settled, so the settled frame keeps its style unchanged.
pub(crate) fn modal_frame_opacity(t: f32) -> Option<f32> {
    (t < 1.0).then(|| t.max(0.0))
}

#[cfg(test)]
thread_local! {
    /// Every opacity a frame applied, in draw order (tests only).
    static FRAME_OPACITY: RefCell<Vec<Option<f32>>> = const { RefCell::new(Vec::new()) };
    /// Every opacity the exit scrim painted, in draw order (`None` when nothing was drawn, tests only).
    static EXIT_SCRIM_OPACITY: RefCell<Vec<Option<f32>>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    static MODAL_SCRIMS: RefCell<HashMap<WindowId, Weak<RefCell<ModalScrimState>>>> =
        RefCell::new(HashMap::new());
}

fn window_scrim(window_id: WindowId) -> Option<Rc<RefCell<ModalScrimState>>> {
    MODAL_SCRIMS.with(|map| map.borrow().get(&window_id).and_then(Weak::upgrade))
}

#[derive(Clone, Copy)]
struct LiveModal {
    owner_view: EntityId,
    opacity: f32,
    bounds: Bounds<Pixels>,
    full_window: bool,
}

#[derive(Clone, Copy)]
struct ExitFade {
    tween: crate::motion::Tween<f32>,
    opacity: f32,
    bounds: Bounds<Pixels>,
    full_window: bool,
    started_wall: Instant,
    first_seq: Option<u64>,
}

impl ExitFade {
    fn new(start_opacity: f32, bounds: Bounds<Pixels>, full_window: bool, now: Instant) -> Self {
        let start = start_opacity.clamp(0.0, 1.0);
        Self {
            tween: crate::motion::Tween::new(start),
            opacity: start,
            bounds,
            full_window,
            started_wall: now,
            first_seq: None,
        }
    }

    fn step(&mut self, tick: crate::motion::FrameTick, now: Instant) -> Option<f32> {
        if self.first_seq.is_some_and(|s| tick.seq > s)
            && now.saturating_duration_since(self.started_wall) >= MODAL_MOTION
        {
            self.opacity = 0.0;
            return None;
        }
        let (value, running) = self.tween.sample(
            0.0,
            tick,
            modal_motion_timing(),
            crate::motion::mix_number,
            || "modal-scrim-exit".to_string(),
        );
        self.first_seq.get_or_insert(tick.seq);
        if value <= 0.0 || !running {
            self.opacity = 0.0;
            None
        } else {
            self.opacity = value;
            Some(value)
        }
    }

    fn live_opacity(&self, now: Instant) -> f32 {
        if now.saturating_duration_since(self.started_wall) >= MODAL_MOTION {
            0.0
        } else {
            self.opacity
        }
    }
}

struct ModalScrimState {
    view: WeakEntity<ModalScrimExitView>,
    pulse: Entity<u64>,
    root_gen: u64,
    last_eval_root_gen: u64,
    eval_gen: u64,
    seen_gen: u64,
    armed: bool,
    expect_modal: bool,
    live: Option<LiveModal>,
    exit: Option<ExitFade>,
}

impl ModalScrimState {
    fn new(pulse: Entity<u64>) -> Self {
        Self {
            view: WeakEntity::new_invalid(),
            pulse,
            root_gen: 0,
            last_eval_root_gen: 0,
            eval_gen: 0,
            seen_gen: 0,
            armed: false,
            expect_modal: false,
            live: None,
            exit: None,
        }
    }

    fn handoff_opacity(&self, now: Instant) -> f32 {
        if let Some(live) = self.live {
            live.opacity.clamp(0.0, 1.0)
        } else if let Some(exit) = self.exit {
            exit.live_opacity(now).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn note_modal_frame(
        &mut self,
        owner_view: EntityId,
        opacity: f32,
        bounds: Bounds<Pixels>,
        full_window: bool,
    ) {
        let already_seen = self.seen_gen == self.eval_gen;
        self.seen_gen = self.eval_gen;
        self.armed = true;
        self.expect_modal = false;
        self.exit = None;
        self.live = Some(match (already_seen, self.live) {
            (true, Some(prev)) => LiveModal {
                owner_view,
                opacity: prev.opacity.max(opacity),
                bounds: if full_window { bounds } else { prev.bounds },
                full_window: prev.full_window || full_window,
            },
            _ => LiveModal {
                owner_view,
                opacity,
                bounds,
                full_window,
            },
        });
    }
}

struct ModalScrimHost {
    window_id: WindowId,
    view: Entity<ModalScrimExitView>,
    state: Rc<RefCell<ModalScrimState>>,
}

impl Drop for ModalScrimHost {
    fn drop(&mut self) {
        let ours = Rc::downgrade(&self.state);
        MODAL_SCRIMS.with(|map| {
            let mut map = map.borrow_mut();
            if map.get(&self.window_id).is_some_and(|cur| Weak::ptr_eq(cur, &ours)) {
                map.remove(&self.window_id);
            }
        });
    }
}

struct ModalScrimExitView {
    wakes: u64,
    state: Rc<RefCell<ModalScrimState>>,
}

impl gpui::Render for ModalScrimExitView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let should_defer = {
            let mut st = self.state.borrow_mut();
            let expect_modal = std::mem::replace(&mut st.expect_modal, false);
            if expect_modal {
                st.last_eval_root_gen = st.root_gen;
                st.eval_gen = st.eval_gen.wrapping_add(1);
                st.armed = true;
                true
            } else if st.live.is_some() {
                // Only test for modal absence when the root rebuilt; ignore a
                // stale `on_next_frame` firing after a new dialog opened.
                if st.root_gen != st.last_eval_root_gen {
                    st.last_eval_root_gen = st.root_gen;
                    st.eval_gen = st.eval_gen.wrapping_add(1);
                }
                st.armed = true;
                true
            } else if let Some(exit) = st.exit {
                if !crate::motion::enabled(cx) {
                    st.exit = None;
                    st.armed = false;
                    #[cfg(test)]
                    EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(None));
                    false
                } else {
                    let tick = crate::motion::frame_tick(window, cx);
                    let mut probe = exit;
                    if probe.step(tick, now).is_none() {
                        st.exit = None;
                        st.armed = false;
                        #[cfg(test)]
                        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(None));
                        false
                    } else {
                        st.eval_gen = st.eval_gen.wrapping_add(1);
                        st.armed = true;
                        true
                    }
                }
            } else {
                st.armed = false;
                false
            }
        };
        if should_defer {
            deferred(ModalScrimExitElement { state: self.state.clone() })
                .with_priority(crate::shell_style::elevation::z::MODAL)
                .into_any_element()
        } else {
            div().into_any_element()
        }
    }
}

struct ModalFramePresence {
    child: AnyElement,
    window_scrim: Option<Rc<RefCell<ModalScrimState>>>,
    opacity: f32,
    full_window_hint: bool,
}

impl Element for ModalFramePresence {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(scrim) = &self.window_scrim {
            let viewport = window.viewport_size();
            let full_window = self.full_window_hint
                || (bounds.origin == Point::default() && bounds.size == viewport);
            scrim
                .borrow_mut()
                .note_modal_frame(window.current_view(), self.opacity, bounds, full_window);
        }
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

struct ModalScrimExitElement {
    state: Rc<RefCell<ModalScrimState>>,
}

impl Element for ModalScrimExitElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = gpui::Style::default();
        style.refine(&gpui::StyleRefinement::default().absolute().size_0());
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        // Inert: no hitbox, occlusion, focus or event listener.
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut st = self.state.borrow_mut();
        if st.seen_gen == st.eval_gen {
            #[cfg(test)]
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(None));
            return;
        }
        let now = Instant::now();
        if let Some(live) = st.live.take() {
            st.exit = if crate::motion::enabled(cx) && live.opacity > 0.0 {
                Some(ExitFade::new(live.opacity, live.bounds, live.full_window, now))
            } else {
                None
            };
        }
        if !crate::motion::enabled(cx) {
            st.exit = None;
            st.armed = false;
            #[cfg(test)]
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(None));
            return;
        }
        let painted = if let Some(exit) = st.exit.as_mut() {
            let tick = crate::motion::frame_tick(window, cx);
            exit.step(tick, now).map(|alpha| {
                let paint_bounds = if exit.full_window {
                    Bounds::new(Point::default(), window.viewport_size())
                } else {
                    exit.bounds
                };
                (alpha, paint_bounds)
            })
        } else {
            None
        };
        if let Some((alpha, paint_bounds)) = painted {
            window.paint_quad(fill(paint_bounds, crate::theme::palette().scrim.opacity(alpha)));
            #[cfg(test)]
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(Some(alpha)));
            window.request_animation_frame();
        } else {
            st.exit = None;
            st.armed = false;
            #[cfg(test)]
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().push(None));
        }
    }
}

/// Mounts the per-window inert scrim that fades out when the last `ModalFrame` closes.
pub(crate) fn modal_scrim_exit(window: &mut Window, cx: &mut App) -> AnyElement {
    let (view, state) = window.with_global_id(
        ElementId::from("modal-scrim-exit-state"),
        |global_id, window| {
            window.with_element_state(global_id, |prev: Option<ModalScrimHost>, window| {
                let host = prev.unwrap_or_else(|| {
                    let window_id = window.window_handle().window_id();
                    let pulse = cx.new(|_| 0u64);
                    let state = Rc::new(RefCell::new(ModalScrimState::new(pulse)));
                    let view = cx.new(|_| ModalScrimExitView {
                        wakes: 0,
                        state: state.clone(),
                    });
                    state.borrow_mut().view = view.downgrade();
                    MODAL_SCRIMS.with(|map| {
                        map.borrow_mut().insert(window_id, Rc::downgrade(&state));
                    });
                    ModalScrimHost {
                        window_id,
                        view,
                        state,
                    }
                });
                let out = (host.view.clone(), host.state.clone());
                (out, host)
            })
        },
    );
    let root_view = window.current_view();
    let (wake_view, bump_pulse) = {
        let mut st = state.borrow_mut();
        st.root_gen = st.root_gen.wrapping_add(1);
        let wake = st.live.is_some() || st.exit.is_some() || st.armed;
        let pulse = st
            .live
            .as_ref()
            .is_some_and(|live| live.owner_view != root_view)
            .then(|| st.pulse.clone());
        (wake, pulse)
    };
    if wake_view {
        view.update(cx, |v, _| v.wakes = v.wakes.wrapping_add(1));
    }
    if let Some(pulse) = bump_pulse {
        pulse.update(cx, |n, _| *n = n.wrapping_add(1));
    }
    div().absolute().size_0().child(view).into_any_element()
}

/// The one modal frame: scrim (occluding, swallowing presses unless the owner
/// attaches a backdrop handler), placement, optional overlay children above the
/// card (selects, info tips), the `L3` overlay slot (`z::MODAL`) and the enter
/// motion.
#[derive(IntoElement)]
pub(crate) struct ModalFrame {
    id: &'static str,
    placement: ModalPlacement,
    scrim: Stateful<Div>,
    card: AnyElement,
    overlays: Vec<AnyElement>,
}

impl InteractiveElement for ModalFrame {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.scrim.interactivity()
    }
}

impl StatefulInteractiveElement for ModalFrame {}

impl ParentElement for ModalFrame {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.overlays.extend(elements);
    }
}

impl ModalFrame {
    /// `id` keys the motion: a frame that stays mounted keeps its state, and
    /// one mounted afresh enters again.
    pub(crate) fn new(id: &'static str, placement: ModalPlacement, card: impl IntoElement) -> Self {
        Self {
            id,
            placement,
            scrim: scrim(),
            card: card.into_any_element(),
            overlays: Vec::new(),
        }
    }
}

impl RenderOnce for ModalFrame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let window_scrim = window_scrim(window.window_handle().window_id());
        let (seed, pulse, wake_view) = if let Some(scrim) = &window_scrim {
            let mut st = scrim.borrow_mut();
            let seed = st.handoff_opacity(Instant::now());
            let need_wake = !st.armed || st.exit.is_some();
            st.expect_modal = true;
            st.armed = true;
            (
                seed,
                Some(st.pulse.clone()),
                need_wake.then(|| st.view.upgrade()).flatten(),
            )
        } else {
            (0.0, None, None)
        };
        if let Some(pulse) = pulse {
            let _ = pulse.read(cx);
        }
        if let Some(view) = wake_view {
            view.update(cx, |v, _| v.wakes = v.wakes.wrapping_add(1));
        }
        let (t, _) = crate::motion::enter_progress_from(
            (self.id, 0usize),
            seed,
            modal_motion_timing(),
            window,
            cx,
        );
        let opacity = modal_frame_opacity(t);
        #[cfg(test)]
        FRAME_OPACITY.with(|seen| seen.borrow_mut().push(opacity));
        let fade = |d: Stateful<Div>| match opacity {
            Some(o) => d.opacity(o),
            None => d,
        };
        let z = crate::shell_style::elevation::z::MODAL;
        let viewport = window.viewport_size();
        let scrim = match self.placement {
            ModalPlacement::Centered | ModalPlacement::Window => self.scrim,
            ModalPlacement::Pinned => {
                use crate::shell_style::layout;
                let top = (f32::from(viewport.height) * layout::MODAL_TOP_SHARE)
                    .max(layout::MODAL_VIEWPORT_INSET);
                self.scrim.items_start().pt(px(top))
            }
        };
        let layer = ModalFramePresence {
            child: fade(scrim).child(self.card).children(self.overlays).into_any_element(),
            window_scrim,
            opacity: opacity.unwrap_or(1.0),
            full_window_hint: !matches!(self.placement, ModalPlacement::Centered),
        };
        match self.placement {
            ModalPlacement::Centered => deferred(layer).with_priority(z),
            ModalPlacement::Window | ModalPlacement::Pinned => deferred(
                gpui::anchored()
                    .position_mode(gpui::AnchoredPositionMode::Window)
                    .position(gpui::point(px(0.0), px(0.0)))
                    .anchor(gpui::Anchor::TopLeft)
                    .child(div().relative().w(viewport.width).h(viewport.height).child(layer)),
            )
            .with_priority(z),
        }
    }
}

/// A dialog footer button (`DESIGN.md` §11): its tone, the focus ring when
/// keyboard focus is on it, and dimmed and inert when `disabled`.
pub(crate) fn modal_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: ButtonTone,
    focused: bool,
    disabled: bool,
    on_press: Rc<dyn Fn(&mut Window, &mut App)>,
) -> Stateful<Div> {
    let on_press: Rc<dyn Fn(&mut Window, &mut App)> = if disabled { Rc::new(|_, _| {}) } else { on_press };
    let el = render_dialog_button(id, label, tone, false, on_press).relative();
    if disabled {
        el.opacity(0.45).cursor(CursorStyle::Arrow)
    } else if focused {
        el.child(dialog_focus_ring())
    } else {
        el
    }
}

/// The quiet destructive footer action at the left of a split footer
/// (`从目录中移除`, `移除链接`): `danger` text, `danger-soft` hover.
pub(crate) fn modal_danger_text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    focused: bool,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let p = crate::theme::palette();
    let md = crate::shell_style::typography::CHROME_MD;
    div()
        .id(id)
        .relative()
        .h(px(crate::shell_style::layout::CONTROL_H))
        .px(px(crate::shell_style::space::S3))
        .rounded(px(crate::shell_style::radius::SM))
        .text_size(px(md.size))
        .line_height(px(md.line_height))
        .text_color(p.danger)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(p.danger_soft))
        .when(focused, |d| d.child(dialog_focus_ring()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_press(window, cx);
        })
        .child(label.into())
}

/// A right-aligned footer row (`8 px` gap).
pub(crate) fn modal_footer() -> Div {
    div().flex().flex_row().justify_end().gap(px(crate::shell_style::space::S2))
}

/// A footer with a destructive text action on the left and `right` (a row
/// of buttons) on the right; English labels may wrap.
pub(crate) fn modal_split_footer(left: impl IntoElement, right: Vec<Stateful<Div>>) -> Div {
    let en = marklore_core::i18n::is_en();
    let gap = px(crate::shell_style::space::S2);
    div()
        .w_full()
        .flex()
        .flex_row()
        .when(en, |d| d.flex_wrap())
        .items_center()
        .justify_between()
        .gap(gap)
        .child(left)
        .child(div().flex().flex_row().when(en, |d| d.flex_wrap()).items_center().gap(gap).children(right))
}

/// Full-window modal backdrop matching Electron's `dialog::backdrop { background: #0005; }`.
fn scrim() -> Stateful<Div> {
    div()
        .id("dialog-scrim")
        .debug_selector(|| "dialog-scrim".into())
        .absolute()
        .inset_0()
        .p(px(crate::shell_style::space::S4))
        .occlude()
        .bg(crate::theme::palette().scrim)
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Breaks long unbroken strings (such as URLs or file paths) into lines of at
/// most `max_cols` characters, preferring URL delimiters (`/`, `?`, `&`, `=`,
/// `-`, `_`, ` `) so descriptions wrap cleanly inside the 440 px card.
pub fn wrap_long_message(message: &str, max_cols: usize) -> Vec<String> {
    let max_cols = max_cols.max(16);
    let mut lines = Vec::new();
    for raw in message.split('\n') {
        if raw.chars().count() <= max_cols {
            lines.push(raw.to_string());
            continue;
        }
        let mut cur = String::new();
        let mut cur_len = 0usize;
        let mut last_break_byte: Option<usize> = None;
        for ch in raw.chars() {
            cur.push(ch);
            cur_len += 1;
            if matches!(ch, '/' | '?' | '&' | '=' | '-' | '_' | ' ') {
                last_break_byte = Some(cur.len());
            }
            if cur_len >= max_cols {
                if let Some(split_at) = last_break_byte.filter(|&i| i > 0 && i < cur.len()) {
                    let tail = cur[split_at..].to_string();
                    cur.truncate(split_at);
                    lines.push(std::mem::replace(&mut cur, tail));
                    cur_len = cur.chars().count();
                } else {
                    lines.push(std::mem::take(&mut cur));
                    cur_len = 0;
                }
                last_break_byte = None;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Focus trap for a modal dialog: captures focus on open and restores the
/// previous focus handle (or `fallback`) when closed.
pub struct DialogFocus {
    pub handle: FocusHandle,
    prev: Option<FocusHandle>,
    open: bool,
    focused_ix: Rc<Cell<Option<usize>>>,
    dialog_key: Rc<Cell<u64>>,
}

impl DialogFocus {
    pub fn new(cx: &mut App) -> Self {
        Self {
            handle: cx.focus_handle(),
            prev: None,
            open: false,
            focused_ix: Rc::new(Cell::new(None)),
            dialog_key: Rc::new(Cell::new(0)),
        }
    }

    pub fn sync(&mut self, open: bool, fallback: &FocusHandle, window: &mut Window, cx: &mut App) {
        if open == self.open {
            if open && !self.handle.contains_focused(window, cx) {
                window.focus(&self.handle, cx);
            }
            return;
        }
        self.open = open;
        self.focused_ix.set(None);
        self.dialog_key.set(0);
        if open {
            self.prev = window.focused(cx);
            window.focus(&self.handle, cx);
        } else {
            let prev = self.prev.take();
            if self.handle.is_focused(window) || window.focused(cx).is_none() {
                if let Some(p) = prev {
                    window.focus(&p, cx);
                } else {
                    window.focus(fallback, cx);
                }
            }
        }
    }

    pub(crate) fn resolve_button(&self, key: u64, default_ix: usize, len: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        if self.dialog_key.get() != key {
            self.dialog_key.set(key);
            self.focused_ix.set(None);
        }
        Some(
            self.focused_ix
                .get()
                .filter(|&i| i < len)
                .unwrap_or_else(|| default_ix.min(len - 1)),
        )
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn focused_button_index(&self, default_ix: usize, len: usize) -> Option<usize> {
        if len == 0 {
            return None;
        }
        Some(
            self.focused_ix
                .get()
                .filter(|&i| i < len)
                .unwrap_or_else(|| default_ix.min(len - 1)),
        )
    }
}

/// Low-level modal card adapted from Quiet.md `design::Dialog`.
#[derive(IntoElement)]
pub struct Dialog {
    base: Stateful<Div>,
    title: Option<AnyElement>,
    description: Option<SharedString>,
    footer: Option<AnyElement>,
    bounds: Option<BoundsCell>,
    children: Vec<AnyElement>,
    close: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    escape: Option<Box<dyn Fn(&mut Window, &mut App)>>,
    enter: Option<Box<dyn Fn(&mut Window, &mut App)>>,
    alert: bool,
}

impl Styled for Dialog {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        gpui::Styled::style(&mut self.base)
    }
}

impl InteractiveElement for Dialog {
    fn interactivity(&mut self) -> &mut gpui::Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Dialog {}

fn fixed_row(el: AnyElement) -> Div {
    div().flex_none().flex().flex_col().child(el)
}

impl ParentElement for Dialog {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements.into_iter().map(|el| fixed_row(el).into_any_element()));
    }
}

impl Dialog {
    pub fn new(id: impl Into<ElementId>) -> Self {
        let id = id.into();
        let sel = id.to_string();
        Self {
            base: div().id(id).debug_selector(move || sel),
            title: None,
            description: None,
            footer: None,
            bounds: None,
            children: Vec::new(),
            close: None,
            escape: None,
            enter: None,
            alert: false,
        }
    }

    pub fn alert(id: impl Into<ElementId>) -> Self {
        let mut d = Self::new(id);
        d.alert = true;
        d
    }

    pub fn title(self, s: impl Into<SharedString>) -> Self {
        let title: SharedString = s.into();
        let lg = crate::shell_style::typography::CHROME_LG;
        self.header(div().text_size(px(lg.size)).line_height(px(lg.line_height))
            .font_weight(lg.weight_strong).child(title))
    }

    pub(crate) fn header(mut self, el: impl IntoElement) -> Self {
        self.title = Some(el.into_any_element());
        self
    }

    /// Stores where the card was painted in `cell`. A child cannot do this: it
    /// is laid out in a row of its own.
    pub(crate) fn record_bounds(mut self, cell: BoundsCell) -> Self {
        self.bounds = Some(cell);
        self
    }

    pub(crate) fn shrink_child(mut self, el: impl IntoElement) -> Self {
        self.children.push(el.into_any_element());
        self
    }

    pub fn description(mut self, s: impl Into<SharedString>) -> Self {
        self.description = Some(s.into());
        self
    }

    pub fn footer(mut self, el: impl IntoElement) -> Self {
        self.footer = Some(el.into_any_element());
        self
    }

    #[allow(dead_code)]
    pub fn closable(mut self, on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.close = Some(Box::new(on_close));
        self
    }

    pub fn keys(
        mut self,
        focus: &DialogFocus,
        escape: impl Fn(&mut Window, &mut App) + 'static,
        enter: Option<impl Fn(&mut Window, &mut App) + 'static>,
    ) -> Self {
        self.base = self.base.track_focus(&focus.handle).key_context("Dialog");
        self.escape = Some(Box::new(escape));
        self.enter = enter.map(|f| Box::new(f) as Box<dyn Fn(&mut Window, &mut App)>);
        self
    }

    /// Focus movement whose order the dialog's owner keeps: Tab and Shift+Tab
    /// call `step(backward, false)`, Right and Left `step(backward, true)`,
    /// Space `activate`. Each key stops there.
    pub(crate) fn focus_keys(
        self,
        step: impl Fn(bool, bool, &mut Window, &mut App) + 'static,
        activate: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let step = Rc::new(step);
        let key = |backward: bool, arrow: bool| {
            let step = step.clone();
            move |window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                step(backward, arrow, window, cx);
            }
        };
        let (next, prev, right, left) = (key(false, false), key(true, false), key(false, true), key(true, true));
        self.on_action(move |_: &DialogNext, window, cx| next(window, cx))
            .on_action(move |_: &DialogPrev, window, cx| prev(window, cx))
            .on_action(move |_: &DialogRight, window, cx| right(window, cx))
            .on_action(move |_: &DialogLeft, window, cx| left(window, cx))
            .on_action(move |_: &DialogSpace, window, cx| {
                cx.stop_propagation();
                activate(window, cx);
            })
    }
}

/// A control's absolute child lives only while that control has focus. The
/// parent id distinguishes stops that share the card's GPUI focus handle.
pub(crate) fn focus_target(focused: bool) -> Option<impl IntoElement> {
    focus_target_for(focused, Some(()))
}

/// A choice can change or a popup reopen without leaving its control. A
/// closed popup (None) must not pull its anchor back after a wheel turn.
pub(crate) fn focus_target_for<T: PartialEq + 'static>(
    focused: bool,
    value: Option<T>,
) -> Option<impl IntoElement> {
    focused.then(|| focus_marker(value, |bounds, _, _| bounds))
}

/// Keep the cursor on the well: a virtual row can disappear and reappear
/// under the wheel without a focus move. Read the offset after the inner
/// list has revealed its row. On entry show the whole list if it fits.
pub(crate) fn list_focus_target(
    cursor: usize,
    scroll: gpui::UniformListScrollHandle,
    row_height: Pixels,
) -> impl IntoElement {
    focus_marker(Some(cursor), move |well, entered, window| {
        if entered && well.size.height <= window.content_mask().bounds.size.height {
            return well;
        }
        let state = scroll.0.borrow();
        let mut row = state.base_handle.bounds();
        row.origin.y += state.base_handle.offset().y + row_height * cursor;
        row.size.height = row_height;
        row
    })
}

fn focus_marker<T: PartialEq + 'static>(
    value: Option<T>,
    target: impl FnOnce(Bounds<Pixels>, bool, &Window) -> Bounds<Pixels> + 'static,
) -> impl IntoElement {
    gpui::canvas(move |bounds, window, _| {
        window.with_global_id("dialog-focus".into(), |id, w| {
            w.with_element_state(id, |previous: Option<Option<T>>, w| {
                let entered = previous.is_none();
                if w.last_input_was_keyboard()
                    && (entered || (value.is_some() && previous.as_ref() != Some(&value)))
                {
                    // A picker's initial selection must not displace its
                    // newly focused filter. Later arrows move only the row.
                    let reveal = w.take_autoscroll().unwrap_or_else(|| target(bounds, entered, w));
                    w.request_autoscroll(reveal);
                }
                ((), value)
            });
        });
    }, |_, _, _, _| {}).absolute().inset_0()
}

// Let flex size the controls first. The scrollbar and smooth wheel share one ListState
// for the resulting column, including any overflow below the last flexible row.
struct DialogBody {
    children: Vec<AnyElement>,
}

impl Element for DialogBody {
    type RequestLayoutState = LayoutId;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        window: &mut Window, cx: &mut App) -> (LayoutId, LayoutId) {
        let ids: Vec<_> = self.children.iter_mut().map(|c| c.request_layout(window, cx)).collect();
        let mut style = gpui::Style::default();
        style.refine(&gpui::StyleRefinement::default().flex().flex_col().min_h_0()
            .gap(px(space::S4)).mx(px(-space::S5)).px(px(space::S5)));
        (window.request_layout(style, ids.iter().copied(), cx), *ids.last().unwrap())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>, last: &mut LayoutId, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let height = window.layout_bounds(*last).bottom() - bounds.top();
        if height <= bounds.size.height {
            for el in &mut self.children { el.prepaint(window, cx); }
            window.take_autoscroll();
            return None;
        }
        let state = window.use_state(cx, |w, _| {
            let list = gpui::ListState::new(1, gpui::ListAlignment::Top, Pixels::ZERO);
            let smooth = Rc::new(SmoothScroller::for_view(list.clone(), w.current_view()));
            (list, smooth, Rc::new(crate::scrollbar::Scrollbar::default()))
        });
        let (list, smooth, bar) = state.read(cx).clone();
        // The single row gives ListState the exact extent of the laid-out column.
        // Register its wheel before the controls so a nested list gets the event first.
        let mut viewport = div().w(bounds.size.width).h(bounds.size.height)
            .debug_selector(|| "dialog-body".into())
            .child(gpui::list(list.clone(), move |_, _, _| div().h(height).into_any_element()).absolute().inset_0())
            .child(wheel_for_scroller("dialog-wheel", list.clone(), smooth.clone(), None))
            .child(bar.render(list.clone(), crate::theme::palette().ink, smooth.clone()))
            .into_any_element();
        viewport.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        let (offset, _, _) = crate::scrollbar::estimated_metrics(&list);
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |w| {
            w.with_element_offset(gpui::point(Pixels::ZERO, -offset), |w| {
                for el in &mut self.children { el.prepaint(w, cx); }
            });
        });
        if let Some(target) = window.take_autoscroll() {
            let margin = px(space::S1).min(((bounds.size.height - target.size.height) / 2.0).max(Pixels::ZERO));
            let dy = bring_into_view_shift(target.top(), target.bottom(), bounds.top(), bounds.bottom(), margin);
            let next = (offset + dy).clamp(Pixels::ZERO, height - bounds.size.height);
            smooth.cancel();
            if next != offset {
                crate::scrollbar::scroll_to_estimated(&list, next);
                window.request_animation_frame();
            }
        }
        Some(viewport)
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>, _: &mut LayoutId, viewport: &mut Option<AnyElement>, window: &mut Window, cx: &mut App) {
        if let Some(viewport) = viewport { viewport.paint(window, cx); }
        window.with_content_mask(viewport.is_some().then_some(gpui::ContentMask { bounds }), |w| {
            for el in &mut self.children { el.paint(w, cx); }
        });
    }
}

impl RenderOnce for Dialog {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Dialog {
            mut base,
            title,
            description,
            footer,
            bounds,
            mut children,
            close,
            escape,
            enter,
            alert,
        } = self;
        let close = close.filter(|_| !alert);
        let caller = std::mem::take(base.style());
        let p = crate::theme::palette();
        let md = crate::shell_style::typography::CHROME_MD;
        let header = title.map(|el| fixed_row(el).when(description.is_some(), |d| d.mb(px(space::S2 - space::S4))));
        if let Some(desc) = description {
            let mut lines_div = div().flex().flex_col().gap(px(space::INSET_HAIR)).text_color(p.muted);
            for line in wrap_long_message(desc.as_ref(), 48) {
                lines_div = lines_div.child(div().child(line));
            }
            children.insert(0, lines_div.flex_none().into_any_element());
        }

        let mut card = crate::shell_style::elevation::apply_depth(
            base.occlude()
                .w(px(crate::shell_style::layout::DIALOG_W))
                .max_w_full()
                .max_h_full()
                .bg(p.paper)
                .rounded(px(crate::shell_style::radius::LG)),
            crate::shell_style::elevation::Elevation::L3,
            crate::theme::current(),
        )
        .p(px(crate::shell_style::space::S5))
        .flex()
        .flex_col()
        .gap(px(crate::shell_style::space::S4))
        .font(crate::shell_style::ui_font(cx))
        .text_size(px(md.size))
        .line_height(px(md.line_height))
        .text_color(p.ink)
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(header)
        .when(!children.is_empty(), |d| d.child(DialogBody { children }))
        .children(footer.map(fixed_row))
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("dialog"))
            }
            #[cfg(not(feature = "shot"))]
            d
        });

        if let Some(cell) = bounds {
            card = card.relative().child(record_bounds(cell, None));
        }

        if let Some(on_close) = close {
            let hover_bg = p.hover;
            card = card.relative().child(
                crate::icons::standard_icon_box("dialog-close", crate::icons::Icon::Close, p.muted)
                    .absolute()
                    .top(px(crate::shell_style::space::S3))
                    .right(px(crate::shell_style::space::S3))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |e, window, cx| on_close(e, window, cx)),
            );
        }

        if escape.is_some() || enter.is_some() {
            // Dialog bindings take precedence over Enter and Escape in the editor.
            card = card
                .on_action(move |_: &DialogCancel, window, cx| {
                    cx.stop_propagation();
                    if let Some(cancel) = &escape {
                        cancel(window, cx);
                    }
                })
                .on_action(move |_: &DialogAccept, window, cx| {
                    cx.stop_propagation();
                    if let Some(accept) = &enter {
                        accept(window, cx);
                    }
                })
                .on_key_down(keep_commands_inside);
        }

        card.style().refine(&caller);
        card
    }
}

/// Whether pressing `key` types text into a focused field.
fn types_text(key: &Keystroke) -> bool {
    let m = &key.modifiers;
    // Ctrl with Alt is AltGr on Windows.
    let command = m.platform || m.function || (m.control && !m.alt);
    !command && key.key_char.as_ref().is_some_and(|c| !c.is_empty() && !c.chars().any(char::is_control))
}

/// Key listener of a surface over the page: keys do not reach the page below,
/// except those that type. macOS hands a key to the focused text field only
/// after every listener let it pass, so stopping those would lose the text.
pub(crate) fn keep_commands_inside(ev: &KeyDownEvent, _: &mut Window, cx: &mut App) {
    if !types_text(&ev.keystroke) {
        cx.stop_propagation();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum ButtonTone {
    Secondary,
    Primary,
    Danger,
}

#[derive(Clone)]
pub struct DialogButton {
    pub id: SharedString,
    pub label: SharedString,
    pub tone: ButtonTone,
    pub on_press: Rc<dyn Fn(&mut Window, &mut App)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DialogButtonRole {
    Cancel,
    Open,
    Save,
    Discard,
}

impl DialogButtonRole {
    pub fn from_id(id: &str) -> Option<Self> {
        let low = id.to_ascii_lowercase();
        if low == "cancel" || low.ends_with("-cancel") {
            Some(Self::Cancel)
        } else if low == "open" || low.ends_with("-open") {
            Some(Self::Open)
        } else if low == "save" || low.ends_with("-save") {
            Some(Self::Save)
        } else if low == "discard" || low.ends_with("-discard") {
            Some(Self::Discard)
        } else {
            None
        }
    }

    pub fn from_query(query: &str) -> Option<Self> {
        let lower = query.to_ascii_lowercase();
        match lower.as_str() {
            "cancel" => Some(Self::Cancel),
            "open" => Some(Self::Open),
            "save" => Some(Self::Save),
            "discard" => Some(Self::Discard),
            _ => match query {
                "取消" => Some(Self::Cancel), // i18n-ignore
                "打开" => Some(Self::Open), // i18n-ignore
                "保存" => Some(Self::Save), // i18n-ignore
                "不保存" | "放弃修改" => Some(Self::Discard), // i18n-ignore
                _ => None,
            },
        }
    }
}

/// High-level reusable modal alert/confirmation dialog (usable for link
/// confirmations, unsaved-tab prompts, etc.).
#[derive(Clone)]
pub struct ModalDialog {
    pub title: SharedString,
    pub message: SharedString,
    pub buttons: Vec<DialogButton>,
    pub default_ix: usize,
    pub cancel_ix: usize,
}

impl ModalDialog {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn press_index(&self, ix: usize, window: &mut Window, cx: &mut App) -> bool {
        let Some(btn) = self.buttons.get(ix) else {
            return false;
        };
        (btn.on_press)(window, cx);
        true
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn find_button(&self, name: &str) -> Option<usize> {
        let needle = name.trim();
        if let Ok(ix) = needle.parse::<usize>() {
            if ix < self.buttons.len() {
                return Some(ix);
            }
        }
        if let Some(role) = DialogButtonRole::from_query(needle) {
            if let Some(ix) = self
                .buttons
                .iter()
                .position(|b| DialogButtonRole::from_id(b.id.as_ref()) == Some(role))
            {
                return Some(ix);
            }
            if role == DialogButtonRole::Cancel && self.cancel_ix < self.buttons.len() {
                return Some(self.cancel_ix);
            }
        }
        self.buttons.iter().position(|b| {
            let lbl = b.label.as_ref();
            b.id.as_ref().eq_ignore_ascii_case(needle)
                || lbl == needle
                || lbl.eq_ignore_ascii_case(needle)
        })
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn debug_state(&self) -> String {
        let labels: Vec<&str> = self.buttons.iter().map(|b| b.label.as_ref()).collect();
        format!(
            "open title={:?} message={:?} buttons=[{}] default={} cancel={}",
            self.title.as_ref(),
            self.message.as_ref(),
            labels.join(","),
            self.default_ix,
            self.cancel_ix
        )
    }

    pub fn render(&self, focus: &DialogFocus) -> AnyElement {
        ModalFrame::new("modal-dialog", ModalPlacement::Centered, self.card(focus)).into_any_element()
    }

    /// The alert card alone, for an owner that mounts it in its own frame.
    pub(crate) fn card(&self, focus: &DialogFocus) -> Dialog {
        let cancel_cb = self
            .buttons
            .get(self.cancel_ix)
            .map(|b| b.on_press.clone())
            .unwrap_or_else(|| Rc::new(|_, _| {}));

        let mut hasher = DefaultHasher::new();
        self.title.as_ref().hash(&mut hasher);
        self.default_ix.hash(&mut hasher);
        self.buttons.len().hash(&mut hasher);
        for b in &self.buttons {
            b.id.as_ref().hash(&mut hasher);
        }
        let dialog_key = hasher.finish();
        let active_ix = focus.resolve_button(dialog_key, self.default_ix, self.buttons.len());

        let has_danger = self.buttons.iter().any(|b| b.tone == ButtonTone::Danger);
        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_end()
            .gap(px(crate::shell_style::space::S2));
        for (ix, btn) in self.buttons.iter().enumerate() {
            let mut el = render_dialog_button(
                btn.id.clone(),
                btn.label.clone(),
                btn.tone,
                ix == self.default_ix && !has_danger,
                btn.on_press.clone(),
            )
            .relative();
            // The default button is marked by its tone; the ring follows the keys.
            if active_ix == Some(ix) && focus.focused_ix.get().is_some() {
                el = el.child(dialog_focus_ring());
            }
            actions = actions.child(el);
        }

        let cbs: Rc<Vec<Rc<dyn Fn(&mut Window, &mut App)>>> =
            Rc::new(self.buttons.iter().map(|b| b.on_press.clone()).collect());
        let len = self.buttons.len();
        let default_ix = self.default_ix;
        let activate = {
            let focused_cell = focus.focused_ix.clone();
            let cbs = cbs.clone();
            move |window: &mut Window, cx: &mut App| {
                if len == 0 {
                    return;
                }
                let ix = focused_cell
                    .get()
                    .filter(|&i| i < len)
                    .unwrap_or_else(|| default_ix.min(len - 1));
                if let Some(cb) = cbs.get(ix) {
                    cb(window, cx);
                }
            }
        };
        let activate_enter = activate.clone();
        let activate_space = activate;
        let cell = focus.focused_ix.clone();
        let step = move |backward: bool, _arrow: bool, window: &mut Window, _: &mut App| {
            if len == 0 {
                return;
            }
            let cur = cell
                .get()
                .filter(|&i| i < len)
                .unwrap_or_else(|| default_ix.min(len - 1));
            cell.set(Some(step_dialog_index(cur, len, if backward { -1 } else { 1 })));
            window.refresh();
        };

        Dialog::alert("modal-dialog")
            .title(self.title.clone())
            .description(self.message.clone())
            .footer(actions)
            .keys(
                focus,
                move |window, cx| cancel_cb(window, cx),
                (len > 0).then_some(move |window: &mut Window, cx: &mut App| activate_enter(window, cx)),
            )
            .focus_keys(step, move |window, cx| activate_space(window, cx))
    }
}

pub(crate) fn render_dialog_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: ButtonTone,
    default_accent: bool,
    on_press: Rc<dyn Fn(&mut Window, &mut App)>,
) -> Stateful<Div> {
    let p = crate::theme::palette();
    let (bg, fg, border, hover_bg): (Hsla, Hsla, Hsla, Hsla) = match tone {
        ButtonTone::Primary => (p.accent, p.paper, p.accent, p.primary_hover),
        ButtonTone::Danger => (p.danger, p.paper, p.danger, p.danger_hover),
        ButtonTone::Secondary if default_accent => (p.panel, p.ink, p.accent, p.hover),
        ButtonTone::Secondary => (p.paper, p.ink, p.line, p.hover),
    };
    let md = crate::shell_style::typography::CHROME_MD;
    let id = id.into();
    div()
        .debug_selector(|| id.to_string())
        .id(id)
        .h(px(crate::shell_style::layout::CONTROL_H))
        .px(px(crate::shell_style::space::S3))
        .rounded(px(crate::shell_style::radius::SM))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(md.size))
        .line_height(px(md.line_height))
        .text_color(fg)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_press(window, cx);
        })
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_keys_that_type_pass_a_surface() {
        let key = |text: &'static str, key_char: Option<&str>| {
            let mut k = Keystroke::parse(text).unwrap();
            k.key_char = key_char.map(str::to_string);
            types_text(&k)
        };
        assert!(key("a", Some("a")));
        assert!(key("shift-a", Some("A")));
        assert!(key("space", Some(" ")));
        assert!(key("alt-e", Some("é")));
        assert!(key("ctrl-alt-q", Some("@")));
        assert!(!key("down", None));
        assert!(!key("enter", Some("\n")));
        assert!(!key("tab", Some("\t")));
        assert!(!key("ctrl-b", Some("b")));
        assert!(!key("cmd-b", Some("b")));
    }

    fn sample_dialog() -> ModalDialog {
        ModalDialog {
            title: "在系统浏览器打开外部链接？".into(),
            message: "https://example.com".into(),
            buttons: vec![
                DialogButton {
                    id: "cancel".into(),
                    label: "取消".into(),
                    tone: ButtonTone::Secondary,
                    on_press: Rc::new(|_, _| {}),
                },
                DialogButton {
                    id: "open".into(),
                    label: "打开".into(),
                    tone: ButtonTone::Primary,
                    on_press: Rc::new(|_, _| {}),
                },
            ],
            default_ix: 0,
            cancel_ix: 0,
        }
    }

    #[test]
    fn find_button_matches_chinese_english_aliases_and_indices() {
        let d = sample_dialog();
        assert_eq!(d.find_button("取消"), Some(0));
        assert_eq!(d.find_button("cancel"), Some(0));
        assert_eq!(d.find_button("打开"), Some(1));
        assert_eq!(d.find_button("Open"), Some(1));
        assert_eq!(d.find_button("0"), Some(0));
        assert_eq!(d.find_button("1"), Some(1));
        assert_eq!(d.find_button("nope"), None);
    }

    #[test]
    fn find_button_matches_typed_role_with_english_labels() {
        let d = ModalDialog {
            title: "Save changes?".into(),
            message: "note.md".into(),
            buttons: vec![
                DialogButton {
                    id: "save-cancel".into(),
                    label: "Cancel".into(),
                    tone: ButtonTone::Secondary,
                    on_press: Rc::new(|_, _| {}),
                },
                DialogButton {
                    id: "save-discard".into(),
                    label: "Discard changes".into(),
                    tone: ButtonTone::Secondary,
                    on_press: Rc::new(|_, _| {}),
                },
                DialogButton {
                    id: "save-save".into(),
                    label: "Save".into(),
                    tone: ButtonTone::Primary,
                    on_press: Rc::new(|_, _| {}),
                },
            ],
            default_ix: 2,
            cancel_ix: 0,
        };
        assert_eq!(d.find_button("cancel"), Some(0));
        assert_eq!(d.find_button("取消"), Some(0));
        assert_eq!(d.find_button("discard"), Some(1));
        assert_eq!(d.find_button("不保存"), Some(1));
        assert_eq!(d.find_button("放弃修改"), Some(1));
        assert_eq!(d.find_button("save"), Some(2));
        assert_eq!(d.find_button("保存"), Some(2));
        assert_eq!(d.find_button("Discard changes"), Some(1));
    }

    #[test]
    fn wrap_long_message_breaks_long_urls_cleanly() {
        let url = "https://example.com/very/long/path/segment/alpha/beta/gamma?foo=bar&baz=qux";
        let lines = wrap_long_message(url, 32);
        assert!(lines.len() >= 2);
        assert_eq!(lines.concat(), url);
        assert!(lines.iter().all(|l| l.chars().count() <= 32));
    }

    #[test]
    fn step_dialog_index_wraps_forward_backward_and_empty() {
        assert_eq!(step_dialog_index(0, 0, 1), 0);
        assert_eq!(step_dialog_index(0, 0, -1), 0);
        assert_eq!(step_dialog_index(0, 2, 1), 1);
        assert_eq!(step_dialog_index(1, 2, 1), 0);
        assert_eq!(step_dialog_index(0, 2, -1), 1);
        assert_eq!(step_dialog_index(2, 3, 1), 0);
        assert_eq!(step_dialog_index(0, 3, -1), 2);
    }

    #[test]
    fn resolve_button_resets_when_dialog_key_changes() {
        let key_cell = Rc::new(Cell::new(0u64));
        let focus_cell = Rc::new(Cell::new(None::<usize>));
        let resolve = |key: u64, default_ix: usize, len: usize| -> Option<usize> {
            if len == 0 {
                return None;
            }
            if key_cell.get() != key {
                key_cell.set(key);
                focus_cell.set(None);
            }
            Some(focus_cell.get().filter(|&i| i < len).unwrap_or_else(|| default_ix.min(len - 1)))
        };

        assert_eq!(resolve(10, 0, 2), Some(0));
        focus_cell.set(Some(1));
        assert_eq!(resolve(10, 0, 2), Some(1));
        // New dialog key resets focus back to its default_ix.
        assert_eq!(resolve(20, 2, 3), Some(2));
        assert_eq!(focus_cell.get(), None);
        assert_eq!(resolve(20, 2, 0), None);
    }

    #[test]
    fn step_focus_order_wraps_typed_stops_and_keeps_an_empty_order() {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Stop {
            A,
            B,
            C,
            Gone,
        }
        use Stop::*;
        let order = [A, B, C];
        assert_eq!(step_focus_order(&order, A, false), B);
        assert_eq!(step_focus_order(&order, C, false), A);
        assert_eq!(step_focus_order(&order, A, true), C);
        // A stop the dialog no longer shows steps from the first one.
        assert_eq!(step_focus_order(&order, Gone, false), B);
        assert_eq!(step_focus_order(&order, Gone, true), C);
        assert_eq!(step_focus_order(&[], Gone, false), Gone);
    }

    #[test]
    fn characterize_dialog_index_and_focus_order_policies() {
        assert_eq!(step_dialog_index(0, 0, 1), 0);
        assert_eq!(step_dialog_index(3, 0, -1), 0);
        assert_eq!(step_dialog_index(0, 1, 1), 0);
        assert_eq!(step_dialog_index(0, 1, -1), 0);
        assert_eq!(step_dialog_index(9, 1, 1), 0);
        assert_eq!(step_dialog_index(9, 3, 1), 0);
        assert_eq!(step_dialog_index(9, 3, -1), 1);

        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Stop {
            Only,
            Gone,
        }
        assert_eq!(step_focus_order(&[], Stop::Only, true), Stop::Only);
        assert_eq!(step_focus_order(&[Stop::Only], Stop::Only, false), Stop::Only);
        assert_eq!(step_focus_order(&[Stop::Only], Stop::Only, true), Stop::Only);
        assert_eq!(step_focus_order(&[Stop::Only], Stop::Gone, false), Stop::Only);
        assert_eq!(step_focus_order(&[Stop::Only], Stop::Gone, true), Stop::Only);
    }

    /// The enter motion is `180 ms`: still moving one refresh before it,
    /// settled on the first refresh at or past it, opacity rising all along.
    #[test]
    fn modal_motion_runs_for_180_ms() {
        use crate::motion::{FrameTick, Tween, mix_number};
        use std::time::Duration;
        assert_eq!(MODAL_MOTION, Duration::from_millis(180));
        let period = Duration::from_secs_f64(1.0 / 60.0);
        let tick = |n: u64| FrameTick { seq: n, time: period.mul_f64(n as f64), period };
        let mut tween = Tween::new(0.0f32);
        // The first frame shows the card hidden; the clock starts one refresh before the next.
        let (first, running) = tween.sample(1.0, tick(1), modal_motion_timing(), mix_number, String::new);
        assert_eq!((first, running), (0.0, true));
        assert_eq!(modal_frame_opacity(first), Some(0.0));
        let mut last = first;
        let mut settled_at = None;
        for n in 2..40u64 {
            let (t, running) = tween.sample(1.0, tick(n), modal_motion_timing(), mix_number, String::new);
            let elapsed = period.mul_f64((n - 1) as f64);
            if !running {
                assert_eq!(t, 1.0);
                assert_eq!(modal_frame_opacity(t), None, "a settled frame applies no opacity");
                settled_at = Some(elapsed);
                break;
            }
            assert!(t > last && t < 1.0, "t={t} after {elapsed:?}");
            last = t;
        }
        let settled_at = settled_at.expect("the motion settles");
        assert!(settled_at >= MODAL_MOTION, "settled after {settled_at:?}");
        assert!(settled_at < MODAL_MOTION + period, "settled after {settled_at:?}");
    }

    #[test]
    fn exit_scrim_fade_runs_for_180_ms_and_finishes_after_missed_frames() {
        use crate::motion::FrameTick;
        use std::time::Duration;

        let period = Duration::from_secs_f64(1.0 / 60.0);
        let tick = |n: u64| FrameTick { seq: n, time: period.mul_f64(n as f64), period };
        let start = Instant::now();

        for initial in [1.0f32, 0.6] {
            let mut fade = ExitFade::new(initial, Bounds::default(), true, start);
            let first = fade.step(tick(1), start).expect("starts visible");
            assert_eq!(first, initial);
            let mut last = first;
            let mut ended_at = None;
            for n in 2..40u64 {
                let elapsed = period.mul_f64((n - 1) as f64);
                let now = start + elapsed;
                match fade.step(tick(n), now) {
                    Some(alpha) => {
                        assert!(alpha < last && alpha > 0.0, "initial={initial} alpha={alpha} at {elapsed:?}");
                        last = alpha;
                    }
                    None => {
                        ended_at = Some(elapsed);
                        break;
                    }
                }
            }
            let ended_at = ended_at.expect("exit fade ends");
            assert!(ended_at >= MODAL_MOTION, "ended after {ended_at:?}");
            assert!(ended_at < MODAL_MOTION + period, "ended after {ended_at:?}");
        }

        // A stalled or minimised window past the duration clears the scrim at once.
        let mut stalled = ExitFade::new(1.0, Bounds::default(), true, start);
        assert_eq!(stalled.step(tick(1), start), Some(1.0));
        assert_eq!(stalled.step(tick(2), start + MODAL_MOTION), None);
        assert_eq!(stalled.live_opacity(start + MODAL_MOTION), 0.0);
    }

    #[test]
    fn modal_frame_opacity_is_dropped_once_in_place() {
        assert_eq!(modal_frame_opacity(0.0), Some(0.0));
        assert_eq!(modal_frame_opacity(0.5), Some(0.5));
        assert_eq!(modal_frame_opacity(1.0), None);
    }

    #[cfg(feature = "shot")]
    struct FrameHost {
        focus: DialogFocus,
        dialog: ModalDialog,
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for FrameHost {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div().relative().size_full().child(self.dialog.render(&self.focus))
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_short_alert_keeps_its_height_and_a_long_description_leaves_the_footer_in_view() {
        struct Alert(usize);
        impl gpui::Render for Alert {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let card = Dialog::alert("test-alert").title("Title")
                    .description(vec!["Line"; self.0].join("\n"))
                    .footer(div().debug_selector(|| "test-footer".into()).h(px(32.0)));
                div().relative().size_full().child(ModalFrame::new("alert", ModalPlacement::Centered, card))
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, vcx) = cx.add_window_view(|_, _| Alert(1));
        vcx.simulate_resize(gpui::size(px(800.0), px(400.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let edge = if crate::theme::current().is_dark() { 21.0 } else { 20.0 };
        let short = vcx.debug_bounds("test-alert").unwrap();
        assert_eq!(short.size.height, px(2.0 * edge + 24.0 + 8.0 + 20.0 + 16.0 + 32.0));
        vcx.update(|_, cx| host.update(cx, |d, cx| {
            d.0 = 40;
            cx.notify();
        }));
        vcx.run_until_parked();
        let card = vcx.debug_bounds("test-alert").unwrap();
        let footer = vcx.debug_bounds("test-footer").unwrap();
        assert_eq!(card.size.height, px(368.0));
        assert_eq!(footer.size.height, px(32.0));
        assert_eq!(footer.bottom(), card.bottom() - px(edge));
    }

    #[cfg(feature = "shot")]
    mod short_window {
        use super::*;
        use crate::editor::{Editor, state_tests::test_style};
        use crate::treedialogs::{PickFolderFocus, TreeDialog};
        use gpui::{Focusable, Modifiers, ScrollDelta, ScrollEvent, VisualTestContext, point, size};
        use std::path::PathBuf;

        // Deliver only requested frames. A forced refresh here would hide
        // both a missing repaint after scrolling and an endless redraw.
        fn settle(vcx: &mut VisualTestContext) {
            for _ in 0..8 {
                vcx.run_until_parked();
                if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                    return;
                }
            }
            panic!("the dialog kept requesting frames");
        }

        fn resize(vcx: &mut VisualTestContext, height: f32) {
            vcx.simulate_resize(size(px(1000.0), px(height)));
            vcx.update(|w, _| w.refresh());
            settle(vcx);
        }

        fn visible(vcx: &mut VisualTestContext, area: Bounds<Pixels>, id: &'static str) {
            let control = vcx.debug_bounds(id).unwrap();
            assert!(control.size.height > Pixels::ZERO);
            assert_eq!(area.intersect(&control), control, "{id} outside {area:?}");
        }

        #[test]
        fn tab_in_both_directions_reveals_fields_and_checks_only_on_focus_changes() {
            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| {
                cx.set_reduce_motion(true);
                crate::bind_all(cx);
            });
            let (editor, vcx) = cx.add_window_view(|_, cx| {
                Editor::from_text("Note.md".into(), "Text".into(), None, test_style(),
                    "test", 100, PathBuf::new(), cx)
            });
            vcx.update(|w, cx| editor.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
            let focus = |vcx: &mut VisualTestContext| {
                vcx.update(|w, cx| editor.read(cx).toolbar_form_focus_state(w, cx))
            };
            for kind in ["link", "table"] {
                resize(vcx, 280.0);
                vcx.update(|w, cx| editor.update(cx, |e, cx| {
                    e.open_toolbar_form_by_name(kind, w, cx).unwrap();
                }));
                settle(vcx);
                let card = vcx.debug_bounds("toolbar-form").unwrap();
                let body = vcx.debug_bounds("dialog-body").unwrap();
                let first = vcx.debug_bounds("toolbar-first").unwrap();
                let mut stops = vec![("first", "toolbar-first"), ("second", "toolbar-second")];
                if kind == "table" {
                    stops.extend([("header", "toolbar-table-header"), ("row-header", "toolbar-table-row-header")]);
                }
                stops.extend([("cancel", "toolbar-cancel"), ("submit", "toolbar-insert")]);
                // The link form starts in the destination, the table in the first field.
                let mut ix = usize::from(kind == "link");
                for key in ["tab", "shift-tab"] {
                    for _ in 0..stops.len() {
                        vcx.simulate_keystrokes(key);
                        settle(vcx);
                        ix = step_dialog_index(ix, stops.len(), if key == "tab" { 1 } else { -1 });
                        let (name, id) = stops[ix];
                        assert!(focus(vcx).starts_with(&format!("open focus={name} ")));
                        let area = if ix < stops.len() - 2 { body } else { card };
                        visible(vcx, area, id);
                    }
                }
                if kind == "link" {
                    let second = vcx.debug_bounds("toolbar-second").unwrap();
                    assert!(vcx.debug_bounds("toolbar-first").unwrap().top() < first.top());
                    vcx.simulate_mouse_move(body.center(), None, Modifiers::none());
                    vcx.simulate_event(ScrollEvent {
                        position: body.center(),
                        delta: ScrollDelta::Pixels(point(px(0.0), px(360.0))),
                        ..Default::default()
                    });
                    settle(vcx);
                    let moved = vcx.debug_bounds("toolbar-second").unwrap();
                    assert!(moved.top() > second.top() && moved.bottom() > body.bottom());
                    vcx.simulate_keystrokes("left");
                    settle(vcx);
                    assert!(focus(vcx).starts_with("open focus=second "));
                    assert_eq!(vcx.debug_bounds("toolbar-second"), Some(moved));
                    vcx.simulate_click(first.center(), Modifiers::none());
                    settle(vcx);
                    assert!(focus(vcx).starts_with("open focus=first "));
                    assert_eq!(vcx.debug_bounds("toolbar-second"), Some(moved));
                }
                resize(vcx, 800.0);
                let at_rest = vcx.debug_bounds("toolbar-first").unwrap();
                for _ in 0..stops.len() {
                    vcx.simulate_keystrokes("tab");
                    settle(vcx);
                    assert!(vcx.debug_bounds("dialog-body").is_none());
                    assert_eq!(vcx.debug_bounds("toolbar-first"), Some(at_rest));
                }
                vcx.simulate_keystrokes("escape");
                settle(vcx);
                assert_eq!(focus(vcx), "closed");
            }
        }

        #[test]
        fn folder_arrows_reveal_the_row_and_tab_returns_to_the_filter_from_either_side() {
            use PickFolderFocus::{Cancel, Input, Move};
            use marklore_core::treeops::FolderOption;

            let mut cx = gpui::TestAppContext::single();
            cx.update(|cx| {
                cx.set_reduce_motion(true);
                crate::bind_all(cx);
            });
            let (shell, vcx) = cx.add_window_view(|w, cx| {
                crate::shell::Shell::new(None, Default::default(), test_style(), "test", 100,
                    PathBuf::new(), w, cx)
            });
            resize(vcx, 280.0);
            let folders: Vec<_> = (0..30).map(|i| {
                let name = format!("Folder-{i}");
                FolderOption { path: PathBuf::from(&name), rel: name.clone(), name }
            }).collect();
            let scroll = gpui::ScrollHandle::new();
            vcx.update(|w, cx| shell.update(cx, |s, cx| {
                s.tree_dialog = Some(TreeDialog::PickFolder {
                    source_path: "Note.md".into(), source_name: "Note.md".into(),
                    filtered: folders.clone(), all_folders: folders, selected_ix: 0,
                    scroll: scroll.clone(), last_query: String::new(), kb_focus: Input,
                });
                let focus = s.tree_input.read(cx).focus_handle(cx);
                w.focus(&focus, cx);
                cx.notify();
            }));
            settle(vcx);
            let card = vcx.debug_bounds("folder-picker-dialog").unwrap();
            let body = vcx.debug_bounds("dialog-body").unwrap();
            for reverse in [false, true] {
                for _ in 0..12 {
                    vcx.simulate_keystrokes("down");
                    settle(vcx);
                    visible(vcx, body.intersect(&scroll.bounds()), "tree-active-row");
                }
                assert!(scroll.offset().y < Pixels::ZERO);
                assert!(vcx.debug_bounds("pick-folder-filter-box").unwrap().top() < body.top());
                let inner = scroll.offset();
                let mut order = vec![("tab", Cancel), ("tab", Move)];
                if reverse {
                    order.extend([("shift-tab", Cancel), ("shift-tab", Input)]);
                } else {
                    order.push(("tab", Input));
                }
                for (key, stop) in order {
                    vcx.simulate_keystrokes(key);
                    settle(vcx);
                    vcx.update(|w, cx| {
                        let s = shell.read(cx);
                        assert!(matches!(&s.tree_dialog, Some(TreeDialog::PickFolder { kb_focus, .. }) if *kb_focus == stop));
                        assert_eq!(s.tree_input.read(cx).is_focused(w), stop == Input);
                    });
                    match stop {
                        Input => visible(vcx, body, "pick-folder-filter-box"),
                        Cancel => visible(vcx, card, "tree-dlg-cancel"),
                        Move => visible(vcx, card, "tree-dlg-ok"),
                    }
                    assert_eq!(scroll.offset(), inner);
                }
            }
        }
    }

    /// The opacities the alert frame applies from opening until it settles
    /// (at most about `800 ms` of redraws).
    #[cfg(feature = "shot")]
    fn frame_opacities_after_open(reduced: bool) -> Vec<Option<f32>> {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(reduced));
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        let (_host, vcx) = cx.add_window_view(|_, cx| FrameHost { focus: DialogFocus::new(cx), dialog: sample_dialog() });
        vcx.run_until_parked();
        for _ in 0..40 {
            if FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        FRAME_OPACITY.with(|seen| seen.borrow().clone())
    }

    #[cfg(feature = "shot")]
    #[test]
    fn alert_frame_fades_in_then_draws_unchanged_and_reduced_motion_skips_the_fade() {
        let seen = frame_opacities_after_open(false);
        assert_eq!(seen.first(), Some(&Some(0.0)), "the first frame starts hidden: {seen:?}");
        assert_eq!(seen.last(), Some(&None), "the frame settles: {seen:?}");
        let moving: Vec<f32> = seen.iter().flatten().copied().collect();
        assert!(moving.windows(2).all(|w| w[0] <= w[1]), "opacity only rises: {seen:?}");
        assert!(moving.len() >= 2, "it fades over several frames: {seen:?}");

        let reduced = frame_opacities_after_open(true);
        assert!(!reduced.is_empty() && reduced.iter().all(Option::is_none), "no fade: {reduced:?}");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn group_settings_export_and_diagram_viewer_fade_in_and_respect_reduced_motion() {
        use marklore_core::edit::TextPath;
        use crate::settings_ui::PageId;
        use crate::tabbar_ext::GroupDialogMode;

        for kind in 0..4usize {
            for reduced in [false, true] {
                let mut cx = gpui::TestAppContext::single();
                cx.update(|cx| cx.set_reduce_motion(reduced));
                let font = gpui::font("sans");
                let style = crate::textblock::TextStyle {
                    font: font.clone(),
                    mono: font,
                    size: px(16.0),
                    color: gpui::Hsla::default(),
                    muted: gpui::Hsla::default(),
                    link: gpui::Hsla::default(),
                    code_bg: gpui::Hsla::default(),
                    caret: gpui::Hsla::default(),
                    selection: gpui::Hsla::default(),
                    line_height: 1.7,
                    cjk: "".into(),
                    dpr: 1.0,
                };
                let settings_path = std::env::temp_dir().join(format!(
                    "marklore-modal-motion-{kind}-{reduced}-{}.cfg",
                    std::process::id()
                ));
                let (shell, vcx) = cx.add_window_view(move |window, cx| {
                    crate::shell::Shell::new(
                        None,
                        Default::default(),
                        style,
                        "test",
                        100,
                        settings_path,
                        window,
                        cx,
                    )
                });
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| s.new_note(w, cx));
                });
                vcx.run_until_parked();

                FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
                vcx.update(|w, cx| {
                    shell.update(cx, |s, cx| match kind {
                        0 => {
                            let tid = s.tabs[0].id;
                            s.open_group_dialog(GroupDialogMode::CreateForTab(tid), w, cx);
                        }
                        1 => s.open_settings(Some(PageId::Appearance), w, cx),
                        2 => s.open_export_dialog(w, cx),
                        _ => {
                            let ed = s.tabs[0].editor().cloned().unwrap();
                            ed.update(cx, |e, cx| {
                                e.apply_document_text(
                                    "```mermaid\ngraph TD\nA-->B\n```\n".into(),
                                    true,
                                    cx,
                                );
                                e.open_diagram_viewer(
                                    &TextPath { block: 0, steps: Vec::new(), cell: None },
                                    w,
                                    cx,
                                )
                                .expect("open diagram viewer");
                            });
                        }
                    });
                });
                vcx.run_until_parked();
                for _ in 0..40 {
                    if FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none)) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    vcx.update(|w, _| w.refresh());
                    vcx.run_until_parked();
                }
                let seen = FRAME_OPACITY.with(|seen| seen.borrow().clone());
                if reduced {
                    assert!(
                        !seen.is_empty() && seen.iter().all(Option::is_none),
                        "kind={kind} reduced motion should skip fade: {seen:?}"
                    );
                } else {
                    assert_eq!(seen.first(), Some(&Some(0.0)), "kind={kind} starts hidden: {seen:?}");
                    assert_eq!(seen.last(), Some(&None), "kind={kind} settles: {seen:?}");
                    let moving: Vec<f32> = seen.iter().flatten().copied().collect();
                    assert!(moving.windows(2).all(|w| w[0] <= w[1]), "kind={kind} rises: {seen:?}");
                    assert!(moving.len() >= 2, "kind={kind} fades over frames: {seen:?}");
                }
            }
        }
    }

    #[cfg(feature = "shot")]
    struct ExitFadeHost {
        focus: DialogFocus,
        dialog: Option<(&'static str, ModalDialog)>,
        clicks: Rc<Cell<usize>>,
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for ExitFadeHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("under-scrim-target")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                            clicks.set(clicks.get() + 1);
                        }),
                )
                .children(
                    self.dialog
                        .as_ref()
                        .map(|(id, d)| ModalFrame::new(*id, ModalPlacement::Centered, d.card(&self.focus))),
                )
                .child(modal_scrim_exit(window, cx))
        }
    }

    #[cfg(feature = "shot")]
    fn drive_frames_until(
        vcx: &mut gpui::VisualTestContext,
        mut done: impl FnMut() -> bool,
    ) -> usize {
        let mut ticks = 0usize;
        for _ in 0..40 {
            if done() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            if ran == 0 {
                break;
            }
            ticks += ran;
        }
        ticks
    }

    #[cfg(feature = "shot")]
    #[test]
    fn modal_exit_scrim_fades_out_over_several_frames_then_stops_requesting_frames() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let clicks = Rc::new(Cell::new(0));
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        let (host, vcx) = cx.add_window_view(|_, cx| ExitFadeHost {
            focus: DialogFocus::new(cx),
            dialog: None,
            clicks,
        });
        vcx.run_until_parked();
        let window_id = vcx.update(|w, _| w.window_handle().window_id());
        assert_eq!(
            vcx.update(|w, cx| w.simulate_next_frame(cx)),
            0,
            "no frame requested before any dialog opened"
        );

        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = Some(("exit-test-dialog", sample_dialog()));
                cx.notify();
            });
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });

        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });
        let exit_seen = EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().clone());
        assert_eq!(exit_seen.first(), Some(&Some(1.0)), "starts from open opacity: {exit_seen:?}");
        assert_eq!(exit_seen.last(), Some(&None), "ends drawing nothing: {exit_seen:?}");
        let moving: Vec<f32> = exit_seen.iter().flatten().copied().collect();
        assert!(moving.len() >= 2, "fades over several frames: {exit_seen:?}");
        assert!(moving.windows(2).all(|w| w[0] > w[1]), "opacity falls monotonically: {exit_seen:?}");
        assert_eq!(
            vcx.update(|w, cx| w.simulate_next_frame(cx)),
            0,
            "no frame requested after exit fade ends"
        );

        assert!(window_scrim(window_id).is_some());
        vcx.update(|w, _| w.remove_window());
        assert!(window_scrim(window_id).is_none(), "window-close removes scrim state");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn click_during_exit_scrim_fade_reaches_underlying_content() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let clicks = Rc::new(Cell::new(0));
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        let (host, vcx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, cx| ExitFadeHost {
                focus: DialogFocus::new(cx),
                dialog: Some(("click-through-dialog", sample_dialog())),
                clicks,
            }
        });
        vcx.simulate_resize(gpui::size(px(800.0), px(600.0)));
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });

        let pt = gpui::point(px(40.0), px(40.0));
        vcx.simulate_click(pt, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(clicks.get(), 0, "open scrim blocks clicks");

        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        assert!(
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().last().is_some_and(|o| o.is_some_and(|v| v > 0.0))),
            "exit scrim is actively fading"
        );
        vcx.simulate_click(pt, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(clicks.get(), 1, "click during exit fade reaches underlying content");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn reduced_motion_skips_exit_scrim_fade() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let clicks = Rc::new(Cell::new(0));
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        let (host, vcx) = cx.add_window_view(|_, cx| ExitFadeHost {
            focus: DialogFocus::new(cx),
            dialog: Some(("reduced-exit-dialog", sample_dialog())),
            clicks,
        });
        vcx.run_until_parked();
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let exit_seen = EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().clone());
        assert!(
            exit_seen.iter().all(Option::is_none),
            "reduced motion draws no exit scrim: {exit_seen:?}"
        );
        assert_eq!(
            vcx.update(|w, cx| w.simulate_next_frame(cx)),
            0,
            "reduced motion requests no frame"
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn second_dialog_during_exit_fade_and_same_frame_replacement_keep_scrim_without_flash() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let clicks = Rc::new(Cell::new(0));
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        let (host, vcx) = cx.add_window_view(|_, cx| ExitFadeHost {
            focus: DialogFocus::new(cx),
            dialog: Some(("first-dialog", sample_dialog())),
            clicks,
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });

        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = None;
                cx.notify();
            });
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            EXIT_SCRIM_OPACITY.with(|seen| {
                seen.borrow()
                    .last()
                    .is_some_and(|o| o.is_some_and(|v| v > 0.0 && v < 1.0))
            })
        });
        let mid = EXIT_SCRIM_OPACITY
            .with(|seen| seen.borrow().last().copied().flatten())
            .expect("exit fade in progress");
        assert!(mid > 0.0 && mid < 1.0, "mid={mid}");

        // Opening a second dialog while the scrim fades continues from `mid`.
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = Some(("second-dialog", sample_dialog()));
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let first_enter = FRAME_OPACITY
            .with(|seen| seen.borrow().first().copied().flatten())
            .expect("second dialog starts partially visible");
        assert!(
            (first_enter - mid).abs() < 0.05,
            "second dialog continues from exit opacity: first_enter={first_enter} mid={mid}"
        );
        assert!(
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().iter().all(Option::is_none)),
            "exit scrim yields immediately to second dialog"
        );
        drive_frames_until(vcx, || {
            FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });
        let enter_seen = FRAME_OPACITY.with(|seen| seen.borrow().clone());
        let rising: Vec<f32> = enter_seen.iter().flatten().copied().collect();
        assert!(rising.windows(2).all(|w| w[0] <= w[1]), "opacity rises: {enter_seen:?}");
        assert_eq!(enter_seen.last(), Some(&None), "second dialog settles: {enter_seen:?}");

        // Replacing a settled dialog in the same frame keeps opacity at 1.0 with no flash.
        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|_, cx| {
            host.update(cx, |h, cx| {
                h.dialog = Some(("third-dialog", sample_dialog()));
                cx.notify();
            });
        });
        vcx.run_until_parked();
        assert_eq!(FRAME_OPACITY.with(|seen| seen.borrow().clone()), vec![None]);
        assert!(EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().iter().all(Option::is_none)));
        assert_eq!(vcx.update(|w, cx| w.simulate_next_frame(cx)), 0);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn shell_child_modal_close_fades_exit_scrim() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(false));
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-modal-exit-shell-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                100,
                settings_path,
                window,
                cx,
            )
        });
        let ed = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.tabs[0].editor().cloned().unwrap()
            })
        });
        vcx.run_until_parked();

        FRAME_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_dialog(sample_dialog(), w, cx));
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            FRAME_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });

        EXIT_SCRIM_OPACITY.with(|seen| seen.borrow_mut().clear());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.close_dialog(w, cx));
        });
        vcx.run_until_parked();
        drive_frames_until(vcx, || {
            EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().last().is_some_and(Option::is_none))
        });
        let exit_seen = EXIT_SCRIM_OPACITY.with(|seen| seen.borrow().clone());
        assert_eq!(exit_seen.first(), Some(&Some(1.0)), "starts from open opacity: {exit_seen:?}");
        assert_eq!(exit_seen.last(), Some(&None), "ends drawing nothing: {exit_seen:?}");
        let moving: Vec<f32> = exit_seen.iter().flatten().copied().collect();
        assert!(moving.len() >= 2, "fades over several frames: {exit_seen:?}");
        assert!(moving.windows(2).all(|w| w[0] > w[1]), "opacity falls monotonically: {exit_seen:?}");
        assert_eq!(vcx.update(|w, cx| w.simulate_next_frame(cx)), 0);
    }
}
