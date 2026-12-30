// Copyright (c) 2026 Ely GPUI Component contributors (Ely-GPUI-Components, MIT)
// Copy-adapted from Ely-GPUI-Components/crates/ely-core/src/primitives/tooltip.rs.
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

//! Reusable tooltip surface, delayed trigger, and viewport-flipped placement,
//! adapted from Ely's `Tooltip` / `TooltipTrigger` with Electron's rest delay
//! (`700 ms`, `250 ms` with Ctrl) and window-edge flipping (`link-preview.js`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, AnchoredPositionMode, AnyElement, AnyView, App, AppContext, Bounds, Context,
    DispatchPhase, Div, ElementId, HoverListenerMode, InteractiveElement, IntoElement,
    ParentElement, Pixels, Point, Render, RenderOnce, ScrollEvent, SharedString, Size,
    StatefulInteractiveElement, Styled, Subscription, Task, TextRun, Window, anchored, canvas,
    deferred, div, point, px, size,
};

type Content = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Electron's `REST_DELAY` before a hover preview opens on rest.
pub const DEFAULT_DELAY: Duration =
    Duration::from_millis(crate::shell_style::motion::LINK_PREVIEW_REST_MS);
/// Electron's `CTRL_DELAY` when Ctrl is held over a link.
pub const CTRL_DELAY: Duration =
    Duration::from_millis(crate::shell_style::motion::LINK_PREVIEW_CTRL_MS);
/// Pointer rest slop in logical pixels (`REST_SLOP` in `link-preview.js`).
pub const REST_SLOP: f32 = crate::shell_style::motion::LINK_PREVIEW_REST_SLOP_PX;
/// Minimum margin from any window edge (`12 px` in `DESIGN.md` §11).
pub const EDGE_MARGIN: f32 = crate::shell_style::layout::TOOLTIP_CLAMP_MARGIN;
/// Vertical gap between the anchor element and the tooltip (`8 px` in `DESIGN.md` §11).
pub const ANCHOR_GAP: f32 = crate::shell_style::space::S2;
/// Maximum tooltip width in logical pixels (`DESIGN.md` §11).
pub const MAX_WIDTH: f32 = 360.0;

/// Shared floating tooltip surface styled to match `DESIGN.md` §11.
pub fn surface(content: AnyElement, cx: &App) -> Div {
    let theme = crate::theme::current();
    let p = crate::theme::palette_for(theme);
    let sm = crate::shell_style::ui_scale().sm;
    let d = crate::shell_style::elevation::apply_depth(
        div()
            .relative()
            .max_w(px(MAX_WIDTH))
            .px(px(crate::shell_style::space::S2))
            .py(px(crate::shell_style::space::S1))
            .rounded(px(crate::shell_style::radius::MD))
            .bg(p.paper)
            .text_color(p.ink)
            .font(crate::shell_style::ui_font(cx))
            .text_size(px(sm.size))
            .line_height(px(sm.line_height)),
        crate::shell_style::elevation::Elevation::L1,
        theme,
    )
    .child(content);
    #[cfg(feature = "shot")]
    let d = d.child(crate::chromefont::probe("tooltip"));
    d
}

/// Places a tooltip below `anchor` (flipped above when it would cross the
/// bottom edge) and aligned to `anchor.left()` (shifted left when it would
/// cross the right edge), clamped within `EDGE_MARGIN` of `viewport`.
pub fn place_tooltip(
    anchor: Bounds<Pixels>,
    tip_size: Size<Pixels>,
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let vw = f32::from(viewport.width);
    let vh = f32::from(viewport.height);
    let tw = f32::from(tip_size.width);
    let th = f32::from(tip_size.height);

    let below_y = f32::from(anchor.bottom()) + ANCHOR_GAP;
    let above_y = f32::from(anchor.top()) - th - ANCHOR_GAP;
    let raw_y = if below_y + th + EDGE_MARGIN <= vh || below_y <= above_y {
        below_y
    } else {
        above_y
    };

    let raw_x = f32::from(anchor.left());
    let shifted_x = if raw_x + tw + EDGE_MARGIN <= vw {
        raw_x
    } else {
        vw - tw - EDGE_MARGIN
    };

    let max_x = (vw - tw - EDGE_MARGIN).max(EDGE_MARGIN);
    let max_y = (vh - th - EDGE_MARGIN).max(EDGE_MARGIN);
    point(
        px(shifted_x.clamp(EDGE_MARGIN, max_x)),
        px(raw_y.clamp(EDGE_MARGIN, max_y)),
    )
}

/// Tooltip body for GPUI's built-in `.tooltip()`.
pub struct Tooltip {
    content: Content,
}

impl Tooltip {
    /// A plain text tooltip reading `title`.
    #[allow(dead_code)]
    pub fn text(title: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
        let raw = title.into();
        let title: SharedString = match crate::keys::adapt_shortcuts_in_text(raw.as_ref()) {
            std::borrow::Cow::Borrowed(_) => raw,
            std::borrow::Cow::Owned(s) => s.into(),
        };
        Self::rich(move |_, _| title.clone().into_any_element())
    }

    /// Title plus a quiet trailing hint, such as a shortcut or path.
    #[allow(dead_code)]
    pub fn with_meta(
        title: impl Into<SharedString>,
        meta: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        let (raw_title, raw_meta) = (title.into(), meta.into());
        let title: SharedString = match crate::keys::adapt_shortcuts_in_text(raw_title.as_ref()) {
            std::borrow::Cow::Borrowed(_) => raw_title,
            std::borrow::Cow::Owned(s) => s.into(),
        };
        let meta: SharedString = match crate::keys::adapt_shortcuts_in_text(raw_meta.as_ref()) {
            std::borrow::Cow::Borrowed(_) => raw_meta,
            std::borrow::Cow::Owned(s) => s.into(),
        };
        Self::rich(move |_, _| meta_row(title.clone(), meta.clone()).into_any_element())
    }

    /// A tooltip that draws `content`.
    pub fn rich(
        content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView {
        let content: Content = Rc::new(content);
        move |_, cx| {
            let content = content.clone();
            cx.new(|_| Tooltip { content }).into()
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = (self.content)(window, cx);
        div()
            .pt(px(crate::shell_style::space::S2))
            .child(surface(content, cx))
    }
}

fn meta_row(title: SharedString, meta: SharedString) -> Div {
    let xs = crate::shell_style::ui_scale().xs;
    div()
        .flex()
        .items_center()
        .gap(px(crate::shell_style::space::S2))
        .child(title)
        .child(
            div()
                .text_size(px(xs.size))
                .line_height(px(xs.line_height))
                .text_color(crate::theme::palette().muted)
                .child(meta),
        )
}

#[derive(Default)]
#[allow(dead_code)]
struct TriggerState {
    visible: bool,
    mouse: Point<Pixels>,
    anchor_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    _pending: Option<Task<()>>,
    _keystroke_sub: Option<Subscription>,
}

/// Reusable delayed tooltip trigger for truncated labels and interactive items
/// (such as tab titles or sidebar entries). Dismissed on pointer leave,
/// mouse press, scroll, or key press.
#[derive(IntoElement)]
#[allow(dead_code)]
pub struct TooltipTrigger {
    id: ElementId,
    child: AnyElement,
    content: Content,
    delay: Duration,
    follow: bool,
    forced: bool,
    gate: Option<Rc<dyn Fn(&App) -> bool>>,
}

#[allow(dead_code)]
impl TooltipTrigger {
    /// Shows `content` beside `child` after `DEFAULT_DELAY`.
    pub fn new(
        id: impl Into<ElementId>,
        child: impl IntoElement,
        content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            child: child.into_any_element(),
            content: Rc::new(content),
            delay: DEFAULT_DELAY,
            follow: false,
            forced: false,
            gate: None,
        }
    }

    /// Convenience constructor for a plain text tooltip.
    pub fn text(
        id: impl Into<ElementId>,
        child: impl IntoElement,
        text: impl Into<SharedString>,
    ) -> Self {
        let text = text.into();
        Self::new(id, child, move |_, _| text.clone().into_any_element())
    }

    /// Convenience constructor for a title + quiet meta tooltip.
    pub fn with_meta(
        id: impl Into<ElementId>,
        child: impl IntoElement,
        title: impl Into<SharedString>,
        meta: impl Into<SharedString>,
    ) -> Self {
        let (title, meta) = (title.into(), meta.into());
        Self::new(id, child, move |_, _| {
            meta_row(title.clone(), meta.clone()).into_any_element()
        })
    }

    /// Overrides the hover rest delay before the tooltip appears.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Positions the tooltip from the pointer instead of the trigger bounds.
    pub fn follow_mouse(mut self) -> Self {
        self.follow = true;
        self
    }

    /// Shows the tooltip only if `gate` holds when the delay has passed
    /// (a label that is actually clipped).
    pub fn shown_if(mut self, gate: impl Fn(&App) -> bool + 'static) -> Self {
        self.gate = Some(Rc::new(gate));
        self
    }

    /// Shows the tooltip immediately (e.g. on keyboard focus) while `open` is true.
    pub fn open_now(mut self, open: bool) -> Self {
        self.forced = open;
        self
    }
}

impl RenderOnce for TooltipTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, cx| {
            let sub = cx.observe_keystrokes(|trigger, _, _, cx| {
                hide(trigger, cx);
            });
            TriggerState {
                _keystroke_sub: Some(sub),
                ..Default::default()
            }
        });
        let (visible, mouse, anchor_cell, has_pending) = {
            let read = state.read(cx);
            (
                read.visible,
                read.mouse,
                read.anchor_bounds.clone(),
                read._pending.is_some(),
            )
        };
        let (hover, track, press, dismiss_state) =
            (state.clone(), state.clone(), state.clone(), state.clone());
        let (delay, follow, forced, gate) = (self.delay, self.follow, self.forced, self.gate);
        let show = visible || (forced && gate.as_ref().is_none_or(|g| g(cx)));
        let content = self.content;

        let mut root = div()
            .id(self.id)
            .relative()
            .child(self.child)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _cx| {
                        let had = anchor_cell.replace(Some(bounds)).is_some();
                        if show && !had {
                            window.request_animation_frame();
                        }
                        if visible || has_pending {
                            let s1 = dismiss_state.clone();
                            let view_id = window.current_view();
                            window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
                                if phase == DispatchPhase::Capture {
                                    let before = crate::smooth_scroll::view_scroll_epoch(view_id);
                                    let s1 = s1.downgrade();
                                    window.defer(cx, move |_, cx| {
                                        if crate::smooth_scroll::view_scroll_epoch(view_id) != before
                                            && let Some(s1) = s1.upgrade()
                                        {
                                            s1.update(cx, hide);
                                        }
                                    });
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(move |hovered, window, cx| {
                if !*hovered {
                    hover.update(cx, hide);
                    return;
                }
                let weak = hover.downgrade();
                let gate = gate.clone();
                let task = window.spawn(cx, async move |cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = cx.update(|window, cx| {
                        if gate.as_ref().is_some_and(|gate| !gate(cx)) {
                            let _ = weak.update(cx, |trigger, _| {
                                trigger._pending = None;
                            });
                            return;
                        }
                        let _ = weak.update(cx, |trigger, cx| {
                            trigger.visible = true;
                            trigger.mouse = window.mouse_position();
                            trigger._pending = None;
                            cx.notify();
                        });
                    });
                });
                hover.update(cx, |trigger, _| trigger._pending = Some(task));
            })
            .on_mouse_move(move |event, _, cx| {
                track.update(cx, |trigger, cx| {
                    trigger.mouse = event.position;
                    if follow && trigger.visible {
                        cx.notify();
                    }
                })
            })
            .on_any_mouse_down(move |_, _, cx| press.update(cx, hide));

        if show {
            let body = content(window, cx);
            let anchor = if follow && visible {
                Bounds::new(mouse, size(px(1.0), px(16.0)))
            } else {
                state
                    .read(cx)
                    .anchor_bounds
                    .get()
                    .unwrap_or_else(|| Bounds::new(mouse, size(px(1.0), px(16.0))))
            };
            let tip_size = size(px(260.0), px(44.0));
            let origin = place_tooltip(anchor, tip_size, window.viewport_size());
            root = root.child(
                deferred(
                    anchored()
                        .position_mode(AnchoredPositionMode::Window)
                        .position(origin)
                        .anchor(Anchor::TopLeft)
                        .snap_to_window_with_margin(px(EDGE_MARGIN))
                        .child(surface(body, cx)),
                )
                .with_priority(crate::shell_style::elevation::z::FLOAT_MENU),
            );
        }
        root
    }
}

#[allow(dead_code)]
fn hide(trigger: &mut TriggerState, cx: &mut Context<TriggerState>) {
    if trigger.visible || trigger._pending.is_some() {
        let was_visible = trigger.visible;
        trigger.visible = false;
        trigger._pending = None;
        if was_visible {
            cx.notify();
        }
    }
}

/// Builds the content element for a link tooltip (`title`, `target`, and action `hint`).
pub fn link_tip_content(
    title: Option<&str>,
    target: &str,
    hint: &str,
    danger: bool,
    cx: &App,
) -> AnyElement {
    let p = crate::theme::palette();
    let sm = crate::shell_style::ui_scale().sm;
    let xs = crate::shell_style::ui_scale().xs;
    let gap = crate::shell_style::space::INSET_HAIR;
    let mut col = div().flex().flex_col().gap(px(gap));
    if let Some(title) = title.filter(|s| !s.is_empty()) {
        col = col.child(
            div()
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .font_weight(sm.weight_strong)
                .text_color(if danger { p.danger } else { p.ink })
                .child(title.to_string()),
        );
    }
    col = col.child(
        div()
            .font(crate::shell_style::mono_font(cx))
            .text_size(px(xs.size))
            .line_height(px(xs.line_height))
            .text_color(if title.is_none() { p.ink } else { p.muted })
            .child(target.to_string()),
    );
    if !hint.is_empty() {
        col = col.child(
            div()
                .pt(px(gap))
                .text_size(px(xs.size))
                .line_height(px(xs.line_height))
                .text_color(if danger { p.danger } else { p.muted })
                .child(hint.to_string()),
        );
    }
    col.into_any_element()
}

/// Estimates the rendered dimensions of `link_tip_content` so edge-flipping
/// places the tooltip accurately before deferred layout runs.
pub fn estimate_tip_size(
    title: Option<&str>,
    target: &str,
    hint: &str,
    window: &mut Window,
    cx: &App,
) -> Size<Pixels> {
    let h_chrome = crate::shell_style::space::S2 * 2.0 + 2.0;
    let v_chrome = crate::shell_style::space::S1 * 2.0 + 2.0;
    let max_inner = MAX_WIDTH - h_chrome;
    let ui_font = crate::shell_style::ui_font(cx);
    let mono_font = crate::shell_style::mono_font(cx);
    let sm = crate::shell_style::ui_scale().sm;
    let xs = crate::shell_style::ui_scale().xs;
    let gap = crate::shell_style::space::INSET_HAIR;
    let measure_line =
        |text: &str, font: gpui::Font, step: crate::shell_style::typography::TypeStep, window: &mut Window| -> (f32, f32) {
            if text.is_empty() {
                return (0.0, 0.0);
            }
            let run = TextRun {
                len: text.len(),
                font,
                color: crate::theme::palette().ink,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(text.to_string().into(), px(step.size), &[run], None);
            let w = f32::from(shaped.width);
            let line_h = step.line_height.max(f32::from(shaped.ascent + shaped.descent));
            let lines = (w / max_inner).ceil().max(1.0);
            (w.min(max_inner), lines * line_h)
        };

    let mut w = 0.0f32;
    let mut h = v_chrome;
    if let Some(title) = title.filter(|s| !s.is_empty()) {
        let mut bold = ui_font.clone();
        bold.weight = sm.weight_strong;
        let (lw, lh) = measure_line(title, bold, sm, window);
        w = w.max(lw);
        h += lh + gap;
    }
    let (tw, th) = measure_line(target, mono_font, xs, window);
    w = w.max(tw);
    h += th;
    if !hint.is_empty() {
        let (hw, hh) = measure_line(hint, ui_font, xs, window);
        w = w.max(hw);
        h += hh + gap * 2.0;
    }
    size(px((w + h_chrome).min(MAX_WIDTH)), px(h))
}

/// Renders a floating tooltip at `origin` above other editor layers.
pub fn render_floating(origin: Point<Pixels>, content: AnyElement, cx: &App) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .child(
            deferred(
                anchored()
                    .position_mode(AnchoredPositionMode::Window)
                    .position(origin)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(EDGE_MARGIN))
                    .child(surface(content, cx)),
            )
            .with_priority(crate::shell_style::elevation::z::FLOAT_MENU),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_constants_match_design_section_11() {
        assert_eq!(MAX_WIDTH, 360.0);
        assert_eq!(EDGE_MARGIN, 12.0);
        assert_eq!(ANCHOR_GAP, 8.0);
    }

    #[test]
    fn placement_places_below_and_flips_at_edges() {
        let vp = size(px(1000.0), px(780.0));
        let tip = size(px(260.0), px(64.0));

        // Interior: directly below the anchor, left-aligned.
        let interior = Bounds::new(point(px(200.0), px(150.0)), size(px(80.0), px(24.0)));
        assert_eq!(
            place_tooltip(interior, tip, vp),
            point(px(200.0), px(150.0 + 24.0 + ANCHOR_GAP))
        );

        // Near bottom edge: flips above the anchor.
        let bottom = Bounds::new(point(px(200.0), px(740.0)), size(px(80.0), px(24.0)));
        assert_eq!(
            place_tooltip(bottom, tip, vp),
            point(px(200.0), px(740.0 - 64.0 - ANCHOR_GAP))
        );

        // Near right edge: shifts left to stay within EDGE_MARGIN.
        let right = Bounds::new(point(px(880.0), px(150.0)), size(px(90.0), px(24.0)));
        assert_eq!(
            place_tooltip(right, tip, vp),
            point(px(1000.0 - 260.0 - EDGE_MARGIN), px(150.0 + 24.0 + ANCHOR_GAP))
        );

        // Near bottom-right corner: flips above and clamps left.
        let corner = Bounds::new(point(px(900.0), px(740.0)), size(px(80.0), px(24.0)));
        assert_eq!(
            place_tooltip(corner, tip, vp),
            point(px(1000.0 - 260.0 - EDGE_MARGIN), px(740.0 - 64.0 - ANCHOR_GAP))
        );

        // Tiny viewport clamps to EDGE_MARGIN.
        let tiny = size(px(120.0), px(80.0));
        assert_eq!(
            place_tooltip(corner, tip, tiny),
            point(px(EDGE_MARGIN), px(EDGE_MARGIN))
        );
    }
}
