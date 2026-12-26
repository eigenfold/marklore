use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, EntityId, Font, FontWeight, ListState,
    MouseMoveEvent, Pixels, Point, Render, RenderOnce, SharedString, StyleRefinement, Task,
    WeakEntity, Window, canvas, div, px,
};

use crate::motion;
use crate::shell_style::{motion as motion_style, sidebar};

#[derive(Clone)]
struct ExcerptPaint {
    slot_ix: usize,
    bounds: Bounds<Pixels>,
    text: String,
    font: Font,
}

pub(crate) fn shift_point(
    pt: Point<Pixels>,
    painted_slot_origin: Point<Pixels>,
    live_slot_origin: Point<Pixels>,
) -> Point<Pixels> {
    pt + (live_slot_origin - painted_slot_origin)
}

pub(crate) fn shift_bounds(
    bounds: Bounds<Pixels>,
    painted_slot_origin: Point<Pixels>,
    live_slot_origin: Point<Pixels>,
) -> Bounds<Pixels> {
    Bounds::new(
        shift_point(bounds.origin, painted_slot_origin, live_slot_origin),
        bounds.size,
    )
}

#[derive(Default)]
pub(crate) struct IndexHoverState {
    pub(crate) hover_row_ix_id: Option<String>,
    pointer_row_ix_id: Option<String>,
    pub(crate) hover_excerpt_ix_id: Option<String>,
    hover_excerpt_timer: Option<Task<()>>,
    overlay_view: Option<WeakEntity<IndexHoverOverlayView>>,
    pub(crate) overlay_origin: Cell<Point<Pixels>>,
    geometry_sig: Option<(u64, u64, usize)>,
    slot_origins: HashMap<usize, Point<Pixels>>,
    /// The row of each slot, or its focused control, where it was painted.
    rows: HashMap<usize, Bounds<Pixels>>,
    excerpts: HashMap<String, ExcerptPaint>,
}

impl IndexHoverState {
    /// Forgets the painted geometry when the slots change. The excerpt shown
    /// for the hovered row is kept, moved to the row's new slot (`slot_of`):
    /// the overlay is drawn before the rows record their bounds again, and a
    /// row whose own fold starts or ends moving would otherwise lose its
    /// excerpt for a frame or two.
    pub(crate) fn sync_geometry_sig(&mut self, sig: (u64, u64, usize), slot_of: impl Fn(&str) -> Option<usize>) {
        if self.geometry_sig == Some(sig) {
            return;
        }
        self.geometry_sig = Some(sig);
        let shown = self.hover_excerpt_ix_id.as_ref().and_then(|id| {
            let mut ex = self.excerpts.remove(id)?;
            let origin = self.slot_origins.get(&ex.slot_ix).copied()?;
            ex.slot_ix = slot_of(id)?;
            Some((id.clone(), ex, origin))
        });
        self.slot_origins.clear();
        self.rows.clear();
        self.excerpts.clear();
        if let Some((id, ex, origin)) = shown {
            self.slot_origins.insert(ex.slot_ix, origin);
            self.excerpts.insert(id, ex);
        }
    }

    #[cfg(test)]
    pub(crate) fn excerpt_slot(&self, ix_id: &str) -> Option<(usize, Option<Point<Pixels>>, usize)> {
        let slot_ix = self.excerpts.get(ix_id)?.slot_ix;
        Some((slot_ix, self.slot_origins.get(&slot_ix).copied(), self.slot_origins.len()))
    }

    /// Where the row painted in slot `slot_ix` is now that the slot is at
    /// `live`; `None` when the slots were not painted as `sig` has them.
    pub(super) fn row_at(&self, sig: (u64, u64, usize), slot_ix: usize, live: Point<Pixels>) -> Option<Bounds<Pixels>> {
        let origin = self.slot_origins.get(&slot_ix).filter(|_| self.geometry_sig == Some(sig))?;
        Some(shift_bounds(*self.rows.get(&slot_ix)?, *origin, live))
    }

    pub(super) fn record_row(&mut self, slot_ix: usize, bounds: Bounds<Pixels>) {
        self.rows.insert(slot_ix, bounds);
    }

    pub(crate) fn record_slot_origin(&mut self, slot_ix: usize, origin: Point<Pixels>) {
        self.slot_origins.insert(slot_ix, origin);
    }

    pub(crate) fn record_excerpt(
        &mut self,
        slot_ix: usize,
        ix_id: String,
        bounds: Bounds<Pixels>,
        text: String,
        font: Font,
    ) {
        self.excerpts.insert(
            ix_id,
            ExcerptPaint {
                slot_ix,
                bounds,
                text,
                font,
            },
        );
    }

    pub(crate) fn clear_row_hover_quiet(&mut self) {
        self.hover_row_ix_id = None;
        self.pointer_row_ix_id = None;
        self.hover_excerpt_ix_id = None;
        self.hover_excerpt_timer = None;
    }

    pub(crate) fn clear_row_hover(&mut self, cx: &mut App) {
        self.hover_row_ix_id = None;
        self.pointer_row_ix_id = None;
        self.hover_excerpt_timer = None;
        if self.hover_excerpt_ix_id.take().is_some()
            && let Some(id) = self.overlay_id()
        {
            cx.notify(id);
        }
    }

    fn overlay_id(&self) -> Option<EntityId> {
        self.overlay_view
            .as_ref()
            .and_then(|w| w.upgrade())
            .map(|e| e.entity_id())
    }

    pub(crate) fn set_row_pointer_hover(
        state: &Rc<RefCell<Self>>,
        ix_id: &str,
        on: bool,
        under_cover: bool,
        cx: &mut App,
    ) {
        {
            let mut st = state.borrow_mut();
            if on {
                st.pointer_row_ix_id = Some(ix_id.to_string());
            } else if st.pointer_row_ix_id.as_deref() == Some(ix_id) {
                st.pointer_row_ix_id = None;
            }
        }
        Self::set_row_hover(state, ix_id, on && !under_cover, cx);
    }

    fn suppress_under_toolbar(state: &Rc<RefCell<Self>>, cx: &mut App) {
        let notify_id = {
            let mut st = state.borrow_mut();
            let had_excerpt = st.hover_excerpt_ix_id.take().is_some();
            st.hover_row_ix_id = None;
            st.hover_excerpt_timer = None;
            had_excerpt.then(|| st.overlay_id()).flatten()
        };
        if let Some(id) = notify_id {
            cx.notify(id);
        }
    }

    pub(crate) fn set_row_hover(
        state: &Rc<RefCell<Self>>,
        ix_id: &str,
        on: bool,
        cx: &mut App,
    ) {
        let mut notify_id: Option<EntityId> = None;
        let mut spawn_target: Option<String> = None;
        {
            let mut st = state.borrow_mut();
            if on {
                if st.hover_row_ix_id.as_deref() == Some(ix_id) {
                    return;
                }
                st.hover_row_ix_id = Some(ix_id.to_string());
                st.hover_excerpt_timer = None;
                if st.hover_excerpt_ix_id.as_deref() == Some(ix_id) {
                    return;
                }
                if st.hover_excerpt_ix_id.take().is_some() {
                    notify_id = st.overlay_id();
                }
                spawn_target = Some(ix_id.to_string());
            } else if st.hover_row_ix_id.as_deref() == Some(ix_id) {
                st.hover_row_ix_id = None;
                st.hover_excerpt_timer = None;
                if st.hover_excerpt_ix_id.as_deref() == Some(ix_id) {
                    st.hover_excerpt_ix_id = None;
                    notify_id = st.overlay_id();
                }
            }
        }
        if let Some(id) = notify_id {
            cx.notify(id);
        }
        if let Some(target) = spawn_target {
            let weak: Weak<RefCell<Self>> = Rc::downgrade(state);
            let task = cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(motion_style::INDEX_EXCERPT_HOVER)
                    .await;
                let _ = cx.update(|cx| {
                    let Some(state) = weak.upgrade() else { return };
                    let id = {
                        let mut st = state.borrow_mut();
                        if st.hover_row_ix_id.as_deref() == Some(target.as_str()) {
                            st.hover_excerpt_ix_id = Some(target);
                            st.hover_excerpt_timer = None;
                            st.overlay_id()
                        } else {
                            None
                        }
                    };
                    if let Some(id) = id {
                        cx.notify(id);
                    }
                });
            });
            let mut st = state.borrow_mut();
            if st.hover_row_ix_id.as_deref() == Some(ix_id) && st.hover_excerpt_ix_id.is_none() {
                st.hover_excerpt_timer = Some(task);
            }
        }
    }
}

struct OverlayProps {
    hover: Rc<RefCell<IndexHoverState>>,
    list: ListState,
    list_gen: u64,
    excerpt_size: f32,
    theme: crate::theme::Theme,
    /// Not read by the view: it renders again, and places the excerpt anew,
    /// when a fold starts and when it stops moving.
    fold_moving: bool,
    toolbar_cover: Pixels,
}

impl PartialEq for OverlayProps {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.hover, &other.hover)
            && self.list_gen == other.list_gen
            && self.excerpt_size == other.excerpt_size
            && self.theme == other.theme
            && self.fold_moving == other.fold_moving
            && self.toolbar_cover == other.toolbar_cover
    }
}

pub(crate) struct IndexHoverOverlayView {
    props: Rc<RefCell<OverlayProps>>,
}

impl IndexHoverOverlayView {
    fn new(props: Rc<RefCell<OverlayProps>>) -> Self {
        Self { props }
    }
}

impl Render for IndexHoverOverlayView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (hover, list, toolbar_cover) = {
            let pr = self.props.borrow();
            (pr.hover.clone(), pr.list.clone(), pr.toolbar_cover)
        };
        let origin_hover = hover.clone();
        let list_mv = list.clone();
        let hover_mv = hover.clone();
        let origin_el = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                origin_hover.borrow().overlay_origin.set(bounds.origin);
                if toolbar_cover <= px(0.0) {
                    return;
                }
                let list_mv = list_mv.clone();
                let hover_mv = hover_mv.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    if motion::pointer_under_toolbar_cover(
                        ev.position,
                        list_mv.viewport_bounds(),
                        toolbar_cover,
                    ) {
                        IndexHoverState::suppress_under_toolbar(&hover_mv, cx);
                    } else if !window.last_input_was_touch() {
                        let restore = {
                            let st = hover_mv.borrow();
                            if st.hover_row_ix_id.is_none() {
                                st.pointer_row_ix_id.clone()
                            } else {
                                None
                            }
                        };
                        if let Some(id) = restore {
                            IndexHoverState::set_row_hover(&hover_mv, &id, true, cx);
                        }
                    }
                });
            },
        )
        .absolute()
        .inset_0();

        let vp = motion::uncovered_viewport(list.viewport_bounds(), toolbar_cover);
        let (overlay_origin, excerpt_hit) = {
            let mut st = hover.borrow_mut();
            st.overlay_view = Some(cx.weak_entity());
            if vp.size.width <= px(0.0) || vp.size.height <= px(0.0) {
                (st.overlay_origin.get(), None)
            } else {
                let live_origin = |slot_ix: usize| -> Option<(Point<Pixels>, Point<Pixels>)> {
                    let painted = st.slot_origins.get(&slot_ix).copied()?;
                    let live = list.bounds_for_item(slot_ix)?;
                    Some((painted, live.origin))
                };
                let excerpt = st.hover_excerpt_ix_id.as_ref().and_then(|id| {
                    let ex = st.excerpts.get(id)?;
                    let (po, lo) = live_origin(ex.slot_ix)?;
                    let bounds = shift_bounds(ex.bounds, po, lo);
                    if bounds.bottom() <= vp.top() || bounds.top() >= vp.bottom() {
                        return None;
                    }
                    Some((id.clone(), ExcerptPaint { bounds, ..ex.clone() }))
                });
                (st.overlay_origin.get(), excerpt)
            }
        };

        let root = div().size_full().child(origin_el);
        let Some((ix_id, slot)) = excerpt_hit else {
            return root.into_any_element();
        };

        let p = crate::theme::palette();
        let ox = overlay_origin.x;
        let oy = overlay_origin.y;
        let ex_el = div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font(slot.font)
            .text_size(px(self.props.borrow().excerpt_size))
            .line_height(px(crate::shell_style::ui_scale().md.line_height))
            .font_weight(FontWeight::NORMAL)
            .text_color(p.muted)
            .child(slot.text);
        let faded = motion::fade(
            SharedString::from(format!("ix-ex-fade:{ix_id}")),
            ex_el,
            motion_style::FAST,
            cx,
        );
        let clip = div()
            .debug_selector(|| "ix-hover-clip".into())
            .absolute()
            .left(vp.origin.x - ox)
            .top(vp.origin.y - oy)
            .w(vp.size.width)
            .h(vp.size.height)
            .overflow_hidden()
            .child(
                div()
                    .debug_selector(|| "ix-hover-excerpt".into())
                    .absolute()
                    .left(slot.bounds.origin.x - vp.origin.x)
                    .top(slot.bounds.origin.y - vp.origin.y)
                    .w(slot.bounds.size.width)
                    .h(slot.bounds.size.height)
                    .child(faded),
            );
        root.child(clip).into_any_element()
    }
}

#[derive(IntoElement)]
struct HoverOverlayElement {
    props: OverlayProps,
}

impl RenderOnce for HoverOverlayElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = Rc::as_ptr(&self.props.hover) as usize;
        motion::keyed_view(
            ("ix-hover-overlay", key).into(),
            window,
            cx,
            IndexHoverOverlayView::new,
            self.props,
        )
        .cached(StyleRefinement::default().absolute().inset_0())
    }
}

pub(crate) fn render_hover_overlay(
    hover: Rc<RefCell<IndexHoverState>>,
    list: ListState,
    list_gen: u64,
    fold_moving: bool,
    toolbar_cover: Pixels,
    excerpt_size: f32,
) -> AnyElement {
    HoverOverlayElement {
        props: OverlayProps {
            hover,
            list,
            list_gen,
            excerpt_size,
            theme: crate::theme::current(),
            fold_moving,
            toolbar_cover,
        },
    }
    .into_any_element()
}
