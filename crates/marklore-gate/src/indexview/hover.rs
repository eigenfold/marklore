use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, EntityId, Font, FontWeight, ListState,
    MouseMoveEvent, Pixels, Point, Render, RenderOnce, SharedString, StyleRefinement, Task,
    Transformation, WeakEntity, Window, canvas, div, px, radians,
};

use crate::icons::{self, Icon};
use crate::indexrow;
use crate::motion;
use crate::shell_style::{motion as motion_style, sidebar};

#[derive(Clone, Copy)]
struct TwistyPaint {
    slot_ix: usize,
    bounds: Bounds<Pixels>,
    closed: bool,
}

#[derive(Clone, Copy)]
struct RailPaint {
    slot_ix: usize,
    x: Pixels,
    y: Pixels,
    h: Pixels,
}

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
    pub(crate) hover_fold_key: Option<String>,
    pub(crate) hover_fold_from_rail: bool,
    pub(crate) fold_moving: bool,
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
    twisties: HashMap<String, TwistyPaint>,
    rails: HashMap<String, HashMap<(String, usize), RailPaint>>,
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
        self.twisties.clear();
        self.rails.clear();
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

    pub(crate) fn record_twisty(
        &mut self,
        slot_ix: usize,
        fold_key: String,
        bounds: Bounds<Pixels>,
        closed: bool,
    ) {
        if fold_key.is_empty() {
            return;
        }
        self.twisties.insert(
            fold_key,
            TwistyPaint {
                slot_ix,
                bounds,
                closed,
            },
        );
    }

    pub(crate) fn record_row_rails(
        &mut self,
        slot_ix: usize,
        row_id: &str,
        ancestor_rails: &[(usize, String)],
        row_bounds: Bounds<Pixels>,
    ) {
        if ancestor_rails.is_empty() {
            return;
        }
        for (anc_depth, anc_key) in ancestor_rails {
            if anc_key.is_empty() {
                continue;
            }
            let x = row_bounds.origin.x + px(indexrow::rail_axis_x_px(*anc_depth));
            self.rails
                .entry(anc_key.clone())
                .or_default()
                .insert(
                    (row_id.to_string(), *anc_depth),
                    RailPaint {
                        slot_ix,
                        x,
                        y: row_bounds.origin.y,
                        h: row_bounds.size.height,
                    },
                );
        }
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

    pub(crate) fn set_fold_moving(&mut self, moving: bool) {
        if self.fold_moving == moving {
            return;
        }
        self.fold_moving = moving;
        if moving {
            self.rails.clear();
            self.twisties.clear();
        }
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

    pub(crate) fn apply_fold_hover(
        &mut self,
        fold_key: &str,
        on: bool,
        from_rail: bool,
    ) -> Option<EntityId> {
        let next = on.then(|| fold_key.to_string());
        if !(on || self.hover_fold_key.as_deref() == Some(fold_key)) {
            return None;
        }
        let next_from_rail = on && from_rail;
        if self.hover_fold_key == next && self.hover_fold_from_rail == next_from_rail {
            return None;
        }
        self.hover_fold_key = next;
        self.hover_fold_from_rail = next_from_rail;
        self.overlay_id()
    }

    pub(crate) fn set_fold_hover(
        state: &Rc<RefCell<Self>>,
        fold_key: &str,
        on: bool,
        from_rail: bool,
        cx: &mut App,
    ) {
        if let Some(id) = state.borrow_mut().apply_fold_hover(fold_key, on, from_rail) {
            cx.notify(id);
        }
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
            let had_fold = st.hover_fold_key.take().is_some();
            st.hover_fold_from_rail = false;
            st.hover_row_ix_id = None;
            st.hover_excerpt_timer = None;
            (had_excerpt || had_fold).then(|| st.overlay_id()).flatten()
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
        let (hover, list, prop_moving, toolbar_cover) = {
            let pr = self.props.borrow();
            (pr.hover.clone(), pr.list.clone(), pr.fold_moving, pr.toolbar_cover)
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
        let (overlay_origin, rail_hits, twisty_hit, excerpt_hit) = {
            let mut st = hover.borrow_mut();
            st.overlay_view = Some(cx.weak_entity());
            if vp.size.width <= px(0.0) || vp.size.height <= px(0.0) {
                (st.overlay_origin.get(), None, None, None)
            } else {
                let live_origin = |slot_ix: usize| -> Option<(Point<Pixels>, Point<Pixels>)> {
                    let painted = st.slot_origins.get(&slot_ix).copied()?;
                    let live = list.bounds_for_item(slot_ix)?;
                    Some((painted, live.origin))
                };
                let suppress_fold_chrome = prop_moving || st.fold_moving;
                let fold_key = (!suppress_fold_chrome).then(|| st.hover_fold_key.clone()).flatten();
                let rails = fold_key.as_ref().and_then(|fk| {
                    let entries = st.rails.get(fk)?;
                    let shifted: Vec<RailPaint> = entries
                        .values()
                        .filter_map(|r| {
                            let (po, lo) = live_origin(r.slot_ix)?;
                            let origin = shift_point(gpui::point(r.x, r.y), po, lo);
                            if origin.y + r.h <= vp.top() || origin.y >= vp.bottom() {
                                return None;
                            }
                            Some(RailPaint {
                                slot_ix: r.slot_ix,
                                x: origin.x,
                                y: origin.y,
                                h: r.h,
                            })
                        })
                        .collect();
                    (!shifted.is_empty()).then_some(shifted)
                });
                let twisty = if st.hover_fold_from_rail {
                    fold_key.as_ref().and_then(|fk| {
                        let tw = st.twisties.get(fk).copied()?;
                        let (po, lo) = live_origin(tw.slot_ix)?;
                        let bounds = shift_bounds(tw.bounds, po, lo);
                        if bounds.bottom() <= vp.top() || bounds.top() >= vp.bottom() {
                            return None;
                        }
                        Some(TwistyPaint { bounds, ..tw })
                    })
                } else {
                    None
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
                (st.overlay_origin.get(), rails, twisty, excerpt)
            }
        };

        let has_content = rail_hits.is_some() || twisty_hit.is_some() || excerpt_hit.is_some();
        let mut root = div().size_full().child(origin_el);
        if !has_content {
            return root.into_any_element();
        }

        let p = crate::theme::palette();
        let ox = overlay_origin.x;
        let oy = overlay_origin.y;
        let mut clip = div()
            .debug_selector(|| "ix-hover-clip".into())
            .absolute()
            .left(vp.origin.x - ox)
            .top(vp.origin.y - oy)
            .w(vp.size.width)
            .h(vp.size.height)
            .overflow_hidden();

        if let Some(rails) = rail_hits {
            for r in rails {
                clip = clip.child(
                    div()
                        .absolute()
                        .left(r.x - vp.origin.x)
                        .top(r.y - vp.origin.y)
                        .w(px(sidebar::GUIDE))
                        .h(r.h)
                        .bg(p.accent),
                );
            }
        }

        if let Some(tw) = twisty_hit {
            let glyph = icons::icon(Icon::ChevronRight, sidebar::ARROW_SIZE, p.ink)
                .with_transformation(if !tw.closed {
                    Transformation::rotate(radians(std::f32::consts::FRAC_PI_2))
                } else {
                    Transformation::default()
                });
            clip = clip.child(
                div()
                    .absolute()
                    .left(tw.bounds.origin.x - vp.origin.x)
                    .top(tw.bounds.origin.y - vp.origin.y)
                    .w(tw.bounds.size.width)
                    .h(tw.bounds.size.height)
                    .pl(px(sidebar::ROW_LEFT))
                    .pr(px(sidebar::ARROW_GAP))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(glyph),
            );
        }

        if let Some((ix_id, slot)) = excerpt_hit {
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
            clip = clip.child(
                div()
                    .debug_selector(|| "ix-hover-excerpt".into())
                    .absolute()
                    .left(slot.bounds.origin.x - vp.origin.x)
                    .top(slot.bounds.origin.y - vp.origin.y)
                    .w(slot.bounds.size.width)
                    .h(slot.bounds.size.height)
                    .child(faded),
            );
        }

        root = root.child(clip);
        root.into_any_element()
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
