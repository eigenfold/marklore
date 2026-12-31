//! Full-window diagram viewer (L3 modal overlay, pan, zoom, and detail crop).

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, Entity, FocusHandle, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollEvent,
    WeakEntity, Window, actions, canvas, div, point, px, size,
};
use marklore_core::Block;
use marklore_core::edit::TextPath;

use super::zoom::{
    ZOOM_MAX, ZOOM_MIN, can_zoom_in, can_zoom_out, format_zoom_pct, icon, step_zoom_in,
    step_zoom_out,
};
use super::{
    Compiled, CompileKey, FitInputs, MAX_DIAGRAM_PX, Outcome, STORE, Waiter, diagram_metrics,
    effective_card_width, lookup_any_compiled, measured_card_width, paint_diagram,
    request_compile,
};
use crate::diagram;
use crate::dialog::{ModalFrame, ModalPlacement};
use crate::editor::Editor;
use crate::icons::Icon;

actions!(
    diagram_viewer,
    [
        ViewerClose,
        ViewerReset,
        ViewerZoomIn,
        ViewerZoomOut,
        ViewerPanLeft,
        ViewerPanRight,
        ViewerPanUp,
        ViewerPanDown,
        ViewerFocusNext,
        ViewerFocusPrev,
        ViewerActivate,
        ViewerIgnore,
    ]
);

/// The viewer's keys. Editing keys are swallowed while it is open (the note
/// behind it would otherwise take them, its bindings being an ancestor's).
pub fn bind_keys(cx: &mut App) {
    let c = Some("DiagramViewer");
    let bc = Some("DiagramViewerButton");
    let mut keys = vec![
        KeyBinding::new("escape", ViewerClose, c),
        KeyBinding::new("0", ViewerReset, c),
        KeyBinding::new("=", ViewerZoomIn, c),
        KeyBinding::new("+", ViewerZoomIn, c),
        KeyBinding::new("shift-=", ViewerZoomIn, c),
        KeyBinding::new("-", ViewerZoomOut, c),
        KeyBinding::new("left", ViewerPanLeft, c),
        KeyBinding::new("right", ViewerPanRight, c),
        KeyBinding::new("up", ViewerPanUp, c),
        KeyBinding::new("down", ViewerPanDown, c),
        KeyBinding::new("tab", ViewerFocusNext, c),
        KeyBinding::new("shift-tab", ViewerFocusPrev, c),
        KeyBinding::new("enter", ViewerActivate, bc),
        KeyBinding::new("space", ViewerActivate, bc),
    ];
    for k in [
        "backspace", "delete", "enter", "shift-enter", "ctrl-enter",
        "home", "end", "pageup", "pagedown", "ctrl-a", "ctrl-x", "ctrl-v", "ctrl-z", "ctrl-y", "ctrl-shift-z",
        "ctrl-backspace", "ctrl-delete", "shift-delete", "shift-insert", "ctrl-b", "ctrl-i", "ctrl-k", "ctrl-f",
    ] {
        keys.push(KeyBinding::new(k, ViewerIgnore, c));
    }
    crate::keys::bind_keys(cx, keys);
}

/// Fitting never enlarges past this.
const FIT_MAX: f32 = 2.0;
/// The viewer's margin to the window (DESIGN.md §5) and inner padding.
const VIEWER_MARGIN: f32 = 16.0;
const VIEWER_PAD: f32 = 24.0;
/// Keyboard arrow-key pan step in logical px (4 px grid multiple).
pub(super) const VIEWER_PAN_STEP: f32 = 48.0;
/// A viewer bitmap of the part in view: at most this many device px a side.
const DETAIL_MAX_PX: f32 = 8192.0;

pub(super) fn apply_pan_delta(pan: &mut (f32, f32), dx: f32, dy: f32) {
    pan.0 += dx;
    pan.1 += dy;
}

#[cfg(feature = "shot")]
thread_local! {
    static SHOT_VIEWER_BUTTONS: RefCell<[Option<Bounds<Pixels>>; 4]> = const { RefCell::new([None, None, None, None]) };
}

#[cfg(feature = "shot")]
pub(crate) fn viewer_shot_bounds(ix: usize) -> Option<Bounds<Pixels>> {
    SHOT_VIEWER_BUTTONS.with(|c| c.borrow().get(ix).copied().flatten())
}

pub(super) enum ViewerContent {
    Ready(Rc<Compiled>),
    Loading { key: CompileKey, raw: Arc<str> },
}

pub(super) struct ZoomAnim {
    pub(super) start_time: Option<Instant>,
    pub(super) duration: Duration,
    pub(super) from_zoom: f32,
    pub(super) to_zoom: f32,
    pub(super) from_pan: (f32, f32),
    pub(super) to_pan: (f32, f32),
    pub(super) anchor: Option<((f32, f32), (f32, f32))>,
    pub(super) reset_on_finish: bool,
}

pub(super) fn sample_zoom_anim(anim: &ZoomAnim, eased_t: f32, center: Point<Pixels>) -> (f32, (f32, f32)) {
    let z = anim.from_zoom * (anim.to_zoom / anim.from_zoom).powf(eased_t);
    let pan = if let Some(((ax, ay), (ux, uy))) = anim.anchor {
        (ax - ux * z - f32::from(center.x), ay - uy * z - f32::from(center.y))
    } else {
        (
            anim.from_pan.0 + (anim.to_pan.0 - anim.from_pan.0) * eased_t,
            anim.from_pan.1 + (anim.to_pan.1 - anim.from_pan.1) * eased_t,
        )
    };
    (z, pan)
}

pub struct Viewer {
    pub(super) entity: Entity<ViewerView>,
    pub(super) state: Rc<RefCell<ViewerState>>,
}

pub(super) struct ViewerView {
    state: Rc<RefCell<ViewerState>>,
    editor: WeakEntity<Editor>,
}

pub(super) struct ViewerState {
    content: ViewerContent,
    /// `None`: fitted to the window.
    zoom: Option<f32>,
    /// The diagram's centre, from the view's centre, in px.
    pan: (f32, f32),
    zoom_anim: Option<ZoomAnim>,
    drag: Option<(Point<Pixels>, (f32, f32))>,
    focus: FocusHandle,
    toolbar_focus: [FocusHandle; 4],
    prev_focus: Option<FocusHandle>,
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
}

pub(super) fn step_zoom_state(
    zoom_anim: &mut Option<ZoomAnim>,
    zoom: &mut Option<f32>,
    pan: &mut (f32, f32),
    now: Instant,
    area: Bounds<Pixels>,
) -> bool {
    let Some(mut anim) = zoom_anim.take() else { return false };
    let first_step = crate::motion::refresh_period() / 2;
    let start = *anim
        .start_time
        .get_or_insert_with(|| now.checked_sub(first_step).unwrap_or(now));
    let elapsed = now.saturating_duration_since(start).as_secs_f32();
    let dur = anim.duration.as_secs_f32().max(1e-6);
    let raw_t = (elapsed / dur).clamp(0.0, 1.0);
    if raw_t >= 1.0 {
        *zoom = if anim.reset_on_finish { None } else { Some(anim.to_zoom) };
        *pan = anim.to_pan;
        return false;
    }
    let eased = crate::motion::EASE_GEOMETRY(raw_t);
    let (z, next_pan) = sample_zoom_anim(&anim, eased, area.center());
    *zoom = Some(z);
    *pan = next_pan;
    *zoom_anim = Some(anim);
    true
}

impl ViewerState {
    fn target_zoom(&self, area: Bounds<Pixels>) -> Option<f32> {
        self.zoom_anim.as_ref().map(|a| a.to_zoom).or_else(|| self.zoom_now(area))
    }

    fn step_zoom_anim(&mut self, now: Instant, area: Bounds<Pixels>) -> bool {
        step_zoom_state(&mut self.zoom_anim, &mut self.zoom, &mut self.pan, now, area)
    }

    pub(super) fn compiled(&self) -> Option<&Rc<Compiled>> {
        match &self.content {
            ViewerContent::Ready(c) => Some(c),
            ViewerContent::Loading { .. } => None,
        }
    }

    fn area_or(&self, window: &Window) -> Bounds<Pixels> {
        self.area.get().unwrap_or_else(|| {
            let win = window.viewport_size();
            let m = px(VIEWER_MARGIN);
            Bounds { origin: point(m, m), size: size(win.width - m * 2.0, win.height - m * 2.0) }
        })
    }

    fn fit(&self, area: Bounds<Pixels>) -> Option<f32> {
        let c = self.compiled()?;
        let w = f32::from(area.size.width) - 2.0 * VIEWER_PAD;
        let h = f32::from(area.size.height) - 2.0 * VIEWER_PAD;
        Some((w / c.width.max(1.0)).min(h / c.height.max(1.0)).clamp(ZOOM_MIN, FIT_MAX))
    }

    fn zoom_now(&self, area: Bounds<Pixels>) -> Option<f32> {
        self.zoom.or_else(|| self.fit(area))
    }

    /// The bitmap's size in logical px times scale (`sf`): the drawn size
    /// rounded up to a quarter octave, so zooming re-rasterises only every
    /// few steps, and at most 4096 device px on its longest side.
    fn raster_size(&self, z: f32, sf: f32) -> Option<(f32, f32)> {
        let c = self.compiled()?;
        let r = (z * sf).max(0.05);
        let step = 2f32.powf(((r.log2()) * 4.0).ceil() / 4.0);
        let (w, h) = (c.width * step, c.height * step);
        let cap = (MAX_DIAGRAM_PX / w.max(h)).min(1.0);
        Some((w * cap, h * cap))
    }

    fn zoom_to(&mut self, z: f32, around: Option<Point<Pixels>>, window: &Window, animate: bool) -> bool {
        let area = self.area_or(window);
        if self.zoom_anim.is_some() {
            self.step_zoom_anim(Instant::now(), area);
        }
        let Some(old) = self.zoom_now(area) else { return false };
        let new = z.clamp(ZOOM_MIN, ZOOM_MAX);
        let c = area.center();
        let (cx0, cy0) = (f32::from(c.x) + self.pan.0, f32::from(c.y) + self.pan.1);
        let (ax, ay) = around.map_or((f32::from(c.x), f32::from(c.y)), |p| (f32::from(p.x), f32::from(p.y)));
        // The diagram point under `around`, in natural units from its centre.
        let (ux, uy) = ((ax - cx0) / old, (ay - cy0) / old);
        let to_pan = (ax - ux * new - f32::from(c.x), ay - uy * new - f32::from(c.y));
        if !animate || (new - old).abs() < 1e-4 {
            self.zoom_anim = None;
            self.pan = to_pan;
            self.zoom = Some(new);
            return true;
        }
        self.zoom_anim = Some(ZoomAnim {
            start_time: None,
            duration: crate::shell_style::motion::BASE,
            from_zoom: old,
            to_zoom: new,
            from_pan: self.pan,
            to_pan,
            anchor: Some(((ax, ay), (ux, uy))),
            reset_on_finish: false,
        });
        true
    }

    fn zoom_by(&mut self, factor: f32, around: Option<Point<Pixels>>, window: &Window, animate: bool) -> bool {
        let Some(z) = self.target_zoom(self.area_or(window)) else { return false };
        self.zoom_to(z * factor, around, window, animate)
    }

    fn zoom_immediate(&mut self, factor: f32, around: Option<Point<Pixels>>, window: &Window) -> bool {
        let area = self.area_or(window);
        if self.zoom_anim.is_some() {
            self.step_zoom_anim(Instant::now(), area);
            self.zoom_anim = None;
        }
        let Some(old) = self.zoom_now(area) else { return false };
        let new = (old * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        let c = area.center();
        let (cx0, cy0) = (f32::from(c.x) + self.pan.0, f32::from(c.y) + self.pan.1);
        let (ax, ay) = around.map_or((f32::from(c.x), f32::from(c.y)), |p| (f32::from(p.x), f32::from(p.y)));
        let (ux, uy) = ((ax - cx0) / old, (ay - cy0) / old);
        self.pan = (ax - ux * new - f32::from(c.x), ay - uy * new - f32::from(c.y));
        self.zoom = Some(new);
        true
    }

    fn pan_by(&mut self, dx: f32, dy: f32, window: &Window) -> bool {
        if self.compiled().is_none() {
            return false;
        }
        let area = self.area_or(window);
        if self.zoom_anim.is_some() {
            self.step_zoom_anim(Instant::now(), area);
            self.zoom_anim = None;
        }
        apply_pan_delta(&mut self.pan, dx, dy);
        true
    }

    fn reset(&mut self, window: &Window, animate: bool) {
        let area = self.area_or(window);
        if !animate {
            self.zoom = None;
            self.pan = (0.0, 0.0);
            self.zoom_anim = None;
            return;
        }
        if self.zoom_anim.is_some() {
            self.step_zoom_anim(Instant::now(), area);
        }
        let (Some(old), Some(fit)) = (self.zoom_now(area), self.fit(area)) else {
            self.zoom = None;
            self.pan = (0.0, 0.0);
            self.zoom_anim = None;
            return;
        };
        if (old - fit).abs() < 1e-4 && self.pan.0.abs() < 0.5 && self.pan.1.abs() < 0.5 {
            self.zoom = None;
            self.pan = (0.0, 0.0);
            self.zoom_anim = None;
            return;
        }
        self.zoom_anim = Some(ZoomAnim {
            start_time: None,
            duration: crate::shell_style::motion::BASE,
            from_zoom: old,
            to_zoom: fit,
            from_pan: self.pan,
            to_pan: (0.0, 0.0),
            anchor: None,
            reset_on_finish: true,
        });
    }

    fn focus_step(&self, back: bool, window: &mut Window, cx: &mut App) {
        let z = self.target_zoom(self.area_or(window)).unwrap_or(1.0);
        let mut stops = Vec::with_capacity(4);
        if can_zoom_out(z) { stops.push(&self.toolbar_focus[0]); }
        stops.push(&self.toolbar_focus[1]);
        if can_zoom_in(z) { stops.push(&self.toolbar_focus[2]); }
        stops.push(&self.toolbar_focus[3]);
        let cur = stops.iter().position(|h| h.is_focused(window));
        let next = match cur {
            Some(i) => if back { (i + stops.len() - 1) % stops.len() } else { (i + 1) % stops.len() },
            None => if back { stops.len() - 1 } else { 0 },
        };
        window.focus(stops[next], cx);
    }
}

/// The part of the diagram (drawn in `image`, at zoom `z`) inside `view`,
/// widened to a grid of an eighth of the view, as a crop in user units and
/// where it is drawn.
fn detail_region(c: &Compiled, image: Bounds<Pixels>, view: Bounds<Pixels>, z: f32) -> Option<([f32; 4], Bounds<Pixels>)> {
    let vis = image.intersect(&view);
    if vis.size.width <= px(1.0) || vis.size.height <= px(1.0) {
        return None;
    }
    let g = (f32::from(view.size.width.max(view.size.height)) / z / 8.0).max(16.0);
    let to_n = |v: Pixels, o: Pixels| f32::from(v - o) / z;
    let snap_lo = |v: f32| ((v / g).floor() * g).max(0.0);
    let snap_hi = |v: f32, max: f32| ((v / g).ceil() * g).min(max);
    let x0 = snap_lo(to_n(vis.left(), image.left()));
    let y0 = snap_lo(to_n(vis.top(), image.top()));
    let x1 = snap_hi(to_n(vis.right(), image.left()), c.width);
    let y1 = snap_hi(to_n(vis.bottom(), image.top()), c.height);
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return None;
    }
    // User units per natural px (the viewBox may differ from width/height).
    let (ux, uy) = (c.view_box[2] / c.width.max(1.0), c.view_box[3] / c.height.max(1.0));
    let crop = [c.view_box[0] + x0 * ux, c.view_box[1] + y0 * uy, (x1 - x0) * ux, (y1 - y0) * uy];
    let part = Bounds {
        origin: point(image.left() + px(x0 * z), image.top() + px(y0 * z)),
        size: size(px((x1 - x0) * z), px((y1 - y0) * z)),
    };
    Some((crop, part))
}

fn viewer_toolbar_btn(
    id: impl Into<gpui::ElementId>,
    focus: FocusHandle,
    enabled: bool,
    tip: &'static str,
    min_w: Option<Pixels>,
    content: AnyElement,
    shot_slot: usize,
    window: &Window,
    on_press: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let p = crate::theme::palette();
    let on_press = Rc::new(on_press);
    let focused_vis = enabled && focus.is_focused(window) && window.last_input_was_keyboard();
    let box_sz = crate::shell_style::ui_scale().row_h;
    let btn = div()
        .id(id)
        .relative()
        .key_context("DiagramViewerButton")
        .track_focus(&focus)
        .h(px(box_sz))
        .when_some(min_w, |d, w| d.min_w(w).px(px(crate::shell_style::space::S2)))
        .when(min_w.is_none(), |d| d.w(px(box_sz)))
        .flex_none()
        .rounded(px(crate::shell_style::radius::SM))
        .bg(p.paper)
        .flex()
        .items_center()
        .justify_center()
        .tooltip(crate::tooltip::Tooltip::text(tip))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            let (press_click, press_key) = (on_press.clone(), on_press);
            d.cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .active(move |s| s.bg(p.pressed))
                .on_click(move |_, w, cx| { cx.stop_propagation(); press_click(w, cx); })
                .on_action(move |_: &ViewerActivate, w, cx| {
                    cx.stop_propagation();
                    press_key(w, cx);
                })
        })
        .when(focused_vis, |d| {
            d.child(crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button))
        })
        .child(content);
    #[cfg(feature = "shot")]
    let btn = btn.child(canvas(move |b, _, _| { SHOT_VIEWER_BUTTONS.with(|c| { c.borrow_mut()[shot_slot] = Some(b); }); }, |_, _, _, _| {}).absolute().inset_0());
    #[cfg(not(feature = "shot"))]
    let _ = shot_slot;
    btn.into_any_element()
}

pub(super) fn diagram_viewer_sig(ed: &Editor, window: &Window) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::theme::current().is_dark().hash(&mut h);
    STORE.with(|s| s.borrow().inline_zoom_gen.hash(&mut h));
    if let Some(v) = &ed.diagram_viewer {
        let st = v.state.borrow();
        true.hash(&mut h);
        st.zoom.map(f32::to_bits).hash(&mut h);
        st.pan.0.to_bits().hash(&mut h);
        st.pan.1.to_bits().hash(&mut h);
        window.scale_factor().to_bits().hash(&mut h);
    } else {
        false.hash(&mut h);
    }
    h.finish()
}

pub(super) fn open_diagram_viewer_compiled(ed: &mut Editor, compiled: Rc<Compiled>, window: &mut Window, cx: &mut Context<Editor>) {
    open_diagram_viewer_with_content(ed, ViewerContent::Ready(compiled), window, cx);
}

fn open_diagram_viewer_with_content(ed: &mut Editor, content: ViewerContent, window: &mut Window, cx: &mut Context<Editor>) {
    ed.stop_drag();
    ed.cancel_index_drag(cx);
    ed.stop_source_scrolling(cx);
    ed.clear_pressed_mark();
    let prev_focus = window.focused(cx);
    let editor = cx.weak_entity();
    let mut focus_out = None;
    let mut state_out = None;
    let entity = cx.new(|vcx| {
        let focus = vcx.focus_handle();
        focus_out = Some(focus.clone());
        let state = Rc::new(RefCell::new(ViewerState {
            content,
            zoom: None,
            pan: (0.0, 0.0),
            zoom_anim: None,
            drag: None,
            focus,
            toolbar_focus: [vcx.focus_handle(), vcx.focus_handle(), vcx.focus_handle(), vcx.focus_handle()],
            prev_focus,
            area: Rc::new(Cell::new(None)),
        }));
        state_out = Some(state.clone());
        ViewerView { state, editor }
    });
    if let Some(focus) = focus_out && !ed.shell_modal_open() {
        window.focus(&focus, cx);
    }
    ed.diagram_viewer = Some(Viewer { entity, state: state_out.expect("viewer state") });
    cx.notify();
}

pub(super) fn open_diagram_viewer(ed: &mut Editor, path: &TextPath, window: &mut Window, cx: &mut Context<Editor>) -> Result<(), String> {
    let Some(Block::Raw { source, .. }) = ed.doc.node(path) else { return Err("not a raw block".into()) };
    let col = ed.column_width_for_list(ed.live_list_width(Some(window)));
    let (font_px, inner_w) = diagram_metrics(
        ed.style.size,
        effective_card_width(
            px(col),
            ed.doc.node(path).and_then(Block::id).and_then(|id| measured_card_width(cx.entity_id(), id)).or_else(|| Some(ed.live_column_width(px(col)))),
        ),
    );
    if let Some(compiled) = lookup_any_compiled(source, font_px, inner_w) {
        open_diagram_viewer_compiled(ed, compiled, window, cx);
        return Ok(());
    }
    let Some(text) = diagram::mermaid_source(source) else {
        return Err("not a drawn diagram".into());
    };
    if diagram::too_long(&text) {
        return Err("not a drawn diagram".into());
    }
    let theme = crate::theme::current();
    let key = CompileKey::new(source, theme, font_px, inner_w);
    let raw: Arc<str> = source.as_str().into();
    let fit_inputs = FitInputs {
        inner_w,
        viewport_h: ed.viewport_height(Some(window)),
        font_px,
    };
    open_diagram_viewer_with_content(ed, ViewerContent::Loading { key, raw: raw.clone() }, window, cx);
    let viewer_id = ed.diagram_viewer.as_ref().map_or_else(|| cx.entity_id(), |v| v.entity.entity_id());
    request_compile(key, raw, text, theme, fit_inputs, None, None, ed.style.page_scale, Waiter::entity(viewer_id), window, cx);
    Ok(())
}

pub(super) fn viewer_focus_handle(ed: &Editor) -> Option<FocusHandle> {
    ed.diagram_viewer.as_ref().map(|v| v.state.borrow().focus.clone())
}

pub(super) fn close_diagram_viewer(ed: &mut Editor, window: &mut Window, cx: &mut Context<Editor>) {
    if let Some(v) = ed.diagram_viewer.take() {
        let prev = {
            let st = v.state.borrow();
            st.prev_focus.clone().filter(|f| *f != st.focus)
        };
        ed.restore_focus_after_own_modal(prev, window, cx);
        cx.notify();
    }
}

#[cfg(feature = "shot")]
pub(super) fn viewer_state(ed: &Editor, window: &Window) -> Option<String> {
    let v = ed.diagram_viewer.as_ref()?;
    let st = v.state.borrow();
    let compiled = match st.compiled() {
        Some(c) => c,
        None => return Some("loading".into()),
    };
    let area = st.area_or(window);
    let z = st.zoom_now(area)?;
    let (rw, _) = st.raster_size(z, window.scale_factor())?;
    Some(format!(
        "zoom {:.0}% fit {:.0}% pan {:.0},{:.0} drawn {:.0}x{:.0} bitmap {:.0}px wide",
        z * 100.0,
        st.fit(area)? * 100.0,
        st.pan.0,
        st.pan.1,
        compiled.width * z,
        compiled.height * z,
        rw
    ))
}

#[cfg(feature = "shot")]
pub(super) fn viewer_zoom_to(ed: &mut Editor, z: f32, around: Option<Point<Pixels>>, window: &Window, cx: &mut Context<Editor>) {
    let Some(v) = ed.diagram_viewer.as_ref() else { return };
    let animate = crate::motion::enabled(cx);
    if v.state.borrow_mut().zoom_to(z, around, window, animate) {
        v.entity.update(cx, |_, cx| cx.notify());
    }
}

#[cfg(feature = "shot")]
pub(super) fn viewer_reset(ed: &mut Editor, window: &Window, cx: &mut Context<Editor>) {
    let Some(v) = ed.diagram_viewer.as_ref() else { return };
    let animate = crate::motion::enabled(cx);
    v.state.borrow_mut().reset(window, animate);
    v.entity.update(cx, |_, cx| cx.notify());
}

/// The full-window viewer (an `L3` layer over a scrim).
pub(super) fn render_diagram_viewer(ed: &mut Editor, _window: &mut Window, _cx: &mut Context<Editor>) -> Option<AnyElement> {
    ed.diagram_viewer.as_ref().map(|v| {
        v.entity
            .clone()
            .cached(gpui::StyleRefinement::default().absolute().size_0())
            .into_any_element()
    })
}

impl gpui::Render for ViewerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let resolved = {
            let st = self.state.borrow();
            match &st.content {
                ViewerContent::Ready(_) => None,
                ViewerContent::Loading { key, raw } => STORE.with(|s| s.borrow_mut().hit(key, raw)),
            }
        };
        if let Some(outcome) = resolved {
            match outcome {
                Outcome::Drawn(compiled) => {
                    self.state.borrow_mut().content = ViewerContent::Ready(compiled);
                }
                Outcome::Failed(_) => {
                    let ed = self.editor.clone();
                    window.defer(cx, move |w, cx| {
                        let _ = ed.update(cx, |e, cx| e.close_diagram_viewer(w, cx));
                    });
                    return div().into_any_element();
                }
            }
        }
        let anim_running = {
            let mut st = self.state.borrow_mut();
            if st.zoom_anim.is_some() {
                let area = st.area_or(window);
                st.step_zoom_anim(Instant::now(), area)
            } else {
                false
            }
        };
        if anim_running {
            window.request_animation_frame();
        }
        let p = crate::theme::palette();
        let this = cx.entity();
        let (drawing, label, target_z, is_custom_zoom, dragging, focus, tf) = {
            let st = self.state.borrow();
            let area = st.area_or(window);
            let (drawing, label, target_z, is_custom_zoom) = if let Some(compiled) = st.compiled().cloned() {
                let z = st.zoom_now(area).unwrap_or(1.0);
                let raster_z = st.target_zoom(area).unwrap_or(z);
                let (pan, area_cell) = (st.pan, st.area.clone());
                let (raster_w, _) = st.raster_size(raster_z, window.scale_factor()).unwrap_or((compiled.width, compiled.height));
                let pan_view = this.downgrade();
                let viewer_id = this.entity_id();
                let canvas_el = canvas(
                    move |bounds, _, _| area_cell.set(Some(bounds)),
                    move |bounds, _, window, cx| {
                        let c = bounds.center();
                        let (w, h) = (compiled.width * z, compiled.height * z);
                        let origin = point(c.x + px(pan.0 - w / 2.0), c.y + px(pan.1 - h / 2.0));
                        let image = Bounds { origin, size: size(px(w), px(h)) };
                        paint_diagram(&compiled, None, image, raster_w / window.scale_factor(), Waiter::entity(viewer_id), false, false, None, window, cx);
                        // Past what the whole bitmap holds: the part in view, drawn
                        // sharp on top (its region snapped to a grid, so a small pan
                        // keeps it). Keep the overview visible while the detail crop is pending.
                        let sf = window.scale_factor();
                        if raster_w < compiled.width * z * sf * 0.95 {
                            if let Some((crop, part)) = detail_region(&compiled, image, bounds, z) {
                                let w_px = (f32::from(part.size.width) * sf).min(DETAIL_MAX_PX * f32::from(part.size.width) / f32::from(part.size.width.max(part.size.height)));
                                paint_diagram(&compiled, Some(crop), part, w_px / sf, Waiter::entity(viewer_id), false, false, None, window, cx);
                            }
                        }
                        let move_view = pan_view.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let handled = move_view.update(cx, |v, cx| {
                                let mut st = v.state.borrow_mut();
                                let Some((start, pan)) = st.drag else { return false };
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    st.drag = None;
                                } else {
                                    st.pan = (pan.0 + f32::from(ev.position.x - start.x), pan.1 + f32::from(ev.position.y - start.y));
                                }
                                cx.notify();
                                true
                            }).unwrap_or(false);
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                        let up_view = pan_view.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                                return;
                            }
                            let handled = up_view.update(cx, |v, cx| {
                                if v.state.borrow_mut().drag.take().is_some() {
                                    cx.notify();
                                    return true;
                                }
                                false
                            }).unwrap_or(false);
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .size_full()
                .into_any_element();
                (canvas_el, format_zoom_pct(z), Some(raster_z), st.zoom.is_some() || st.pan.0.abs() >= 0.5 || st.pan.1.abs() >= 0.5)
            } else {
                let area_cell = st.area.clone();
                let placeholder = canvas(move |bounds, _, _| area_cell.set(Some(bounds)), |_, _, _, _| ())
                    .absolute()
                    .size_full()
                    .into_any_element();
                (placeholder, "…".into(), None, false)
            };
            (drawing, label, target_z, is_custom_zoom, st.drag.is_some(), st.focus.clone(), st.toolbar_focus.clone())
        };
        let can_out = target_z.is_some_and(can_zoom_out);
        let can_in = target_z.is_some_and(can_zoom_in);
        let can_reset = target_z.is_some();
        let sm = crate::shell_style::ui_scale().sm;
        let reset_label_el = div()
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .font_features(crate::shell_style::tabular_nums())
            .text_color(if is_custom_zoom { p.ink } else { p.muted })
            .child(label)
            .into_any_element();
        let zoom_step_cb = |dir: i32| {
            let vw = this.clone();
            move |window: &mut Window, cx: &mut App| {
                vw.update(cx, |v, cx| {
                    let animate = crate::motion::enabled(cx);
                    let mut st = v.state.borrow_mut();
                    let Some(z) = st.target_zoom(st.area_or(window)) else { return };
                    let target = if dir > 0 { step_zoom_in(z) } else { step_zoom_out(z) };
                    if st.zoom_to(target, None, window, animate) {
                        cx.notify();
                    }
                });
            }
        };
        let (vw_reset, ed_close) = (this.clone(), self.editor.clone());
        let toolbar = div()
            .absolute()
            .top(px(crate::shell_style::space::S2))
            .right(px(crate::shell_style::space::S2))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(crate::shell_style::space::S1))
            .child(viewer_toolbar_btn("diagram-viewer-zoom-out", tf[0].clone(), can_out, marklore_core::i18n::t("缩小图表 (-)"), None, icon(Icon::Minus).into_any_element(), 0, window, zoom_step_cb(-1)))
            .child(viewer_toolbar_btn("diagram-viewer-zoom-reset", tf[1].clone(), can_reset, marklore_core::i18n::t("重置缩放以适应窗口 (0)"), Some(px(56.0)), reset_label_el, 1, window, move |w, cx| {
                vw_reset.update(cx, |v, cx| {
                    let animate = crate::motion::enabled(cx);
                    v.state.borrow_mut().reset(w, animate);
                    cx.notify();
                });
            }))
            .child(viewer_toolbar_btn("diagram-viewer-zoom-in", tf[2].clone(), can_in, marklore_core::i18n::t("放大图表 (+)"), None, icon(Icon::Plus).into_any_element(), 2, window, zoom_step_cb(1)))
            .child(viewer_toolbar_btn("diagram-viewer-close", tf[3].clone(), true, marklore_core::i18n::t("关闭 (Esc)"), None, icon(Icon::Close).into_any_element(), 3, window, move |w, cx| {
                let _ = ed_close.update(cx, |e, cx| close_diagram_viewer(e, w, cx));
            }));
        let ed_close_act = self.editor.clone();
        let ed_close_scrim = self.editor.clone();
        let mut surface = div()
            .id("diagram-viewer")
            .track_focus(&focus)
            .key_context("DiagramViewer")
            .font(crate::shell_style::ui_font(cx))
            .on_action(cx.listener(move |_, _: &ViewerClose, window, cx| {
                let _ = ed_close_act.update(cx, |e, cx| close_diagram_viewer(e, window, cx));
            }))
            .on_action(cx.listener(|v, _: &ViewerReset, window, cx| {
                let animate = crate::motion::enabled(cx);
                v.state.borrow_mut().reset(window, animate);
                cx.notify();
            }))
            .on_action(cx.listener(|v, _: &ViewerZoomIn, window, cx| {
                let animate = crate::motion::enabled(cx);
                let mut st = v.state.borrow_mut();
                let Some(z) = st.target_zoom(st.area_or(window)) else { return };
                if st.zoom_to(step_zoom_in(z), None, window, animate) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerZoomOut, window, cx| {
                let animate = crate::motion::enabled(cx);
                let mut st = v.state.borrow_mut();
                let Some(z) = st.target_zoom(st.area_or(window)) else { return };
                if st.zoom_to(step_zoom_out(z), None, window, animate) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerPanLeft, window, cx| {
                if v.state.borrow_mut().pan_by(VIEWER_PAN_STEP, 0.0, window) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerPanRight, window, cx| {
                if v.state.borrow_mut().pan_by(-VIEWER_PAN_STEP, 0.0, window) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerPanUp, window, cx| {
                if v.state.borrow_mut().pan_by(0.0, VIEWER_PAN_STEP, window) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerPanDown, window, cx| {
                if v.state.borrow_mut().pan_by(0.0, -VIEWER_PAN_STEP, window) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|v, _: &ViewerFocusNext, window, cx| v.state.borrow().focus_step(false, window, cx)))
            .on_action(cx.listener(|v, _: &ViewerFocusPrev, window, cx| v.state.borrow().focus_step(true, window, cx)))
            .on_action(|_: &ViewerIgnore, _, _| {})
            .size_full()
            .relative()
            .overflow_hidden()
            .rounded(px(crate::shell_style::radius::LG))
            .bg(p.reading_paper)
            .cursor(if dragging { gpui::CursorStyle::ClosedHand } else { gpui::CursorStyle::OpenHand })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let mut st = v.state.borrow_mut();
                    let area = st.area_or(window);
                    if st.zoom_anim.is_some() {
                        st.step_zoom_anim(Instant::now(), area);
                        st.zoom_anim = None;
                    }
                    st.drag = Some((ev.position, st.pan));
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, window, cx| {
                cx.stop_propagation();
                let step = match crate::smooth_scroll::ctrl_wheel_action_at(
                    ev,
                    cx.background_executor().now(),
                ) {
                    crate::smooth_scroll::CtrlWheel::Swallow => return,
                    crate::smooth_scroll::CtrlWheel::Zoom(_) => 0.01,
                    crate::smooth_scroll::CtrlWheel::Pass => 0.0015,
                };
                // Three lines of 20 px a notch, also where a notch is a whole screen.
                let page = size(px(60.0), px(60.0));
                let dy = f32::from(crate::smooth_scroll::wheel_px(ev.delta, px(20.0), page).y);
                if dy != 0.0 {
                    let animate = crate::motion::enabled(cx);
                    if v.state.borrow_mut().zoom_by((dy * step).exp(), Some(ev.position), window, animate) {
                        crate::smooth_scroll::note_view_scroll(cx.entity_id(), cx);
                        cx.notify();
                    }
                }
            }))
            .on_pinch(cx.listener(|v, ev: &PinchEvent, window, cx| {
                if v.state.borrow_mut().zoom_immediate((1.0 + ev.delta).max(0.1), Some(ev.position), window) {
                    cx.notify();
                }
            }))
            .child(drawing)
            .child(toolbar)
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("diagram-viewer"))
                }
                #[cfg(not(feature = "shot"))]
                d
            });
        surface = crate::shell_style::elevation::apply_depth(
            surface,
            crate::shell_style::elevation::Elevation::L3,
            crate::theme::current(),
        );
        ModalFrame::new("diagram-viewer", ModalPlacement::Window, surface)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                let _ = ed_close_scrim.update(cx, |e, cx| close_diagram_viewer(e, window, cx));
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "shot")]
    #[test]
    fn characterize_diagram_viewer_frame_scrim_focus_and_keys() {
        use std::rc::Rc;
        use std::sync::Arc;
        use gpui::{Bounds, Modifiers, MouseButton, ScrollEvent, point, px, size};
        use super::super::{Compiled, CompileKey, DiagramPicture};
        use super::ZOOM_MIN;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            super::bind_keys(cx);
        });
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
            page_scale: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-diagram-viewer-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                18,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        let (tab0_id, ed, ed_focus) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                s.new_note(w, cx);
                let ed = s.tabs[1].editor().cloned().unwrap();
                ed.update(cx, |e, cx| {
                    e.apply_document_text("# Diagram\n".into(), true, cx);
                });
                let fh = ed.read(cx).focus.clone();
                w.focus(&fh, cx);
                (s.tabs[0].id, ed, fh)
            })
        });
        vcx.run_until_parked();
        let tab0_x = vcx.update(|_, cx| {
            shell.read(cx).tab_bounds_of(tab0_id).expect("tab0 bounds").center().x
        });

        let raw = "```mermaid\ngraph TD\nA-->B\n```";
        let key = CompileKey::new(raw, crate::theme::current(), 12.8, 600.0);
        let src: Arc<str> = raw.into();
        let compiled = Rc::new(Compiled {
            id: 77_777,
            compile_key: key,
            picture: DiagramPicture {
                source: src,
                fingerprint: key.source,
                dark: key.dark,
            },
            svg: "<svg viewBox=\"0 0 400 300\"></svg>".into(),
            width: 400.0,
            height: 300.0,
            view_box: [0.0, 0.0, 400.0, 300.0],
        });

        // Open viewer: focus moves from Editor to ViewerState.focus.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_diagram_viewer_compiled(compiled.clone(), w, cx));
        });
        vcx.run_until_parked();
        let (viewer_focus, tf) = vcx.update(|w, cx| {
            let e = ed.read(cx);
            let st = e.diagram_viewer.as_ref().expect("viewer open").state.borrow();
            assert!(st.focus.is_focused(w));
            (st.focus.clone(), st.toolbar_focus.clone())
        });

        // Full-window scrim & 16 px-inset surface geometry across 1280x800, 900x640, and 560x440.
        for (vw, vh) in [(1280.0, 800.0), (900.0, 640.0), (560.0, 440.0)] {
            vcx.simulate_resize(size(px(vw), px(vh)));
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
            let scrim_b = vcx.debug_bounds("dialog-scrim").expect("viewer scrim");
            let surf_b = vcx.update(|_, cx| {
                ed.read(cx).diagram_viewer.as_ref().unwrap().state.borrow().area.get().expect("viewer area")
            });
            assert_eq!(scrim_b, Bounds::new(point(px(0.0), px(0.0)), size(px(vw), px(vh))));
            assert_eq!(
                surf_b,
                Bounds::new(point(px(16.0), px(16.0)), size(px(vw - 32.0), px(vh - 32.0)))
            );
        }

        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Enter on viewer root is swallowed (does not edit note or close viewer).
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(ed.read(cx).diagram_viewer.is_some());
            assert_eq!(ed.read(cx).doc.save(), "# Diagram\n");
            assert!(viewer_focus.is_focused(w));
        });

        // Tab & Shift+Tab order across enabled toolbar controls [0, 1, 2, 3].
        for ix in [0, 1, 2, 3, 0] {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            assert!(vcx.update(|w, _| tf[ix].is_focused(w)), "expected toolbar[{ix}] focused");
        }
        for ix in [3, 2, 1, 0] {
            vcx.simulate_keystrokes("shift-tab");
            vcx.run_until_parked();
            assert!(vcx.update(|w, _| tf[ix].is_focused(w)), "expected toolbar[{ix}] focused backward");
        }

        // At ZOOM_MIN, zoom-out (toolbar[0]) is disabled and skipped by Tab; Enter on Reset (toolbar[1]) resets zoom.
        vcx.update(|w, cx| {
            w.focus(&viewer_focus, cx);
            ed.update(cx, |e, cx| super::viewer_zoom_to(e, ZOOM_MIN, None, w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| ed.read(cx).diagram_viewer.as_ref().unwrap().state.borrow().zoom),
            Some(ZOOM_MIN)
        );
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        assert!(vcx.update(|w, _| tf[1].is_focused(w)));
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| ed.read(cx).diagram_viewer.as_ref().unwrap().state.borrow().zoom),
            None
        );

        // Escape closes viewer and restores focus to Editor.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(ed.read(cx).diagram_viewer.is_none());
            assert!(ed_focus.is_focused(w));
        });

        // Before #3: Ctrl+touchpad is swallowed without zooming; Ctrl+wheel zooms and bumps view epoch.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_diagram_viewer_compiled(compiled.clone(), w, cx));
        });
        vcx.run_until_parked();
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let (viewer_id, center) = vcx.update(|_, cx| {
            let v = ed.read(cx).diagram_viewer.as_ref().unwrap();
            (v.entity.entity_id(), v.state.borrow().area.get().expect("viewer area").center())
        });
        let epoch0 = crate::smooth_scroll::view_scroll_epoch(viewer_id);
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.simulate_mouse_move(center, None, Modifiers::none());
        vcx.update(|w, cx| {
            w.dispatch_event(
                gpui::PlatformInput::Scroll(ScrollEvent {
                    position: center,
                    delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-40.0))),
                    modifiers: Modifiers { control: true, ..Default::default() },
                    touch_phase: gpui::TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).diagram_viewer.as_ref().unwrap().state.borrow().zoom), None, "viewer: Ctrl+touchpad swallowed");
        assert_eq!(crate::smooth_scroll::view_scroll_epoch(viewer_id), epoch0, "viewer: Ctrl+touchpad did not bump epoch");
        crate::smooth_scroll::clear_touchpad_memory_for_test();
        vcx.update(|w, cx| {
            w.dispatch_event(
                gpui::PlatformInput::Scroll(ScrollEvent {
                    position: center,
                    delta: gpui::ScrollDelta::Lines(point(0.0, 2.0)),
                    modifiers: Modifiers { control: true, ..Default::default() },
                    touch_phase: gpui::TouchPhase::Moved,
                    source: Default::default(),
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).diagram_viewer.as_ref().unwrap().state.borrow().zoom.is_some()), "viewer: Ctrl+wheel zooms");
        assert_ne!(crate::smooth_scroll::view_scroll_epoch(viewer_id), epoch0, "viewer: Ctrl+wheel bumps view epoch");
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();

        // Reopen: click inside surface keeps open; right/left click in top 16 px scrim margin over tab0 occludes tab0 and closes on left click.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.open_diagram_viewer_compiled(compiled, w, cx));
        });
        vcx.run_until_parked();

        vcx.simulate_click(point(px(300.0), px(300.0)), Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| ed.read(cx).diagram_viewer.is_some()));

        let scrim_over_tab0 = point(tab0_x, px(8.0));
        vcx.simulate_mouse_down(scrim_over_tab0, MouseButton::Right, Modifiers::none());
        vcx.simulate_mouse_up(scrim_over_tab0, MouseButton::Right, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(ed.read(cx).diagram_viewer.is_some());
            assert!(shell.read(cx).tab_ext.menu.is_none());
            assert_eq!(shell.read(cx).active, Some(1));
        });

        vcx.simulate_click(scrim_over_tab0, Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            assert!(ed.read(cx).diagram_viewer.is_none());
            assert_eq!(shell.read(cx).active, Some(1));
            assert!(ed_focus.is_focused(w));
        });
    }
}
