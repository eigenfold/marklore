//! Inline diagram zoom controls, card framing, and hover/error wrappers.

use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Entity, EntityId, MouseButton, Pixels, Point,
    SharedString, TransformationMatrix, Window, canvas, div, linear_color_stop, linear_gradient,
    point, px,
};
use marklore_core::BlockId;
use marklore_core::edit::TextPath;

use super::{
    Compiled, FitInputs, HOST_PAD, STORE, Waiter, inline_crop, paint_diagram, record_host_width,
    record_paint_state, request_compile,
};
#[cfg(feature = "shot")]
use super::{Outcome, known_or_text};
use crate::diagram::{self, CompileKey, Fit};
use crate::editor::Editor;
use crate::icons::Icon;

/// Zoom range in the viewer and inline zoom controls (natural size = 100 %).
pub(super) const ZOOM_MIN: f32 = 0.25;
pub(super) const ZOOM_MAX: f32 = 4.0;
const ZOOM_STEPS: &[f32] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0];

pub(crate) fn step_zoom_in(current: f32) -> f32 {
    ZOOM_STEPS.iter().copied().find(|&s| s > current + 0.005).unwrap_or(current.max(ZOOM_MAX))
}

pub(crate) fn step_zoom_out(current: f32) -> f32 {
    ZOOM_STEPS.iter().rev().copied().find(|&s| s < current - 0.005).unwrap_or(current.min(ZOOM_MIN))
}

pub(super) fn can_zoom_in(current: f32) -> bool {
    current < ZOOM_MAX - 0.005
}

pub(super) fn can_zoom_out(current: f32) -> bool {
    current > ZOOM_MIN + 0.005
}

pub(super) fn format_zoom_pct(scale: f32) -> String {
    format!("{:.0}%", scale * 100.0)
}

pub(crate) fn inline_zoom(editor_id: EntityId, id: BlockId) -> Option<f32> {
    STORE.with(|s| s.borrow().inline_zooms.get(&(editor_id, id)).copied())
}

fn inline_scroll_handle(editor_id: EntityId, id: BlockId) -> gpui::ScrollHandle {
    STORE.with(|s| {
        s.borrow_mut()
            .inline_scrolls
            .entry((editor_id, id))
            .or_default()
            .clone()
    })
}

#[cfg(all(test, feature = "shot"))]
pub(crate) fn inline_scroll_x(editor_id: EntityId, id: BlockId) -> Pixels {
    -inline_scroll_handle(editor_id, id).offset().x
}

pub(crate) fn set_inline_zoom(ed: &Entity<Editor>, path: &TextPath, zoom: Option<f32>, cx: &mut App) -> bool {
    let ed_id = ed.entity_id();
    let Some(block_id) = ed.read(cx).doc.node(path).and_then(marklore_core::Block::id) else {
        return false;
    };
    let changed = STORE.with(|s| {
        let mut st = s.borrow_mut();
        let key = (ed_id, block_id);
        let old = st.inline_zooms.get(&key).copied();
        match zoom {
            Some(z) => {
                let clamped = z.clamp(ZOOM_MIN, ZOOM_MAX);
                if old.is_some_and(|o| (o - clamped).abs() < 1e-4) {
                    return false;
                }
                st.inline_zooms.insert(key, clamped);
            }
            None => {
                if old.is_none() {
                    return false;
                }
                st.inline_zooms.remove(&key);
                if let Some(h) = st.inline_scrolls.get(&key) {
                    h.set_offset(point(px(0.0), px(0.0)));
                }
            }
        }
        st.inline_zoom_gen = st.inline_zoom_gen.wrapping_add(1);
        true
    });
    if !changed {
        return false;
    }
    ed.update(cx, |e, cx| {
        e.note_height_row(path.block, true);
        cx.notify();
    });
    true
}

fn inline_zoom_step(ed: &Entity<Editor>, path: &TextPath, base_fit_scale: f32, dir: i32, cx: &mut App) -> bool {
    let Some(block_id) = ed.read(cx).doc.node(path).and_then(marklore_core::Block::id) else {
        return false;
    };
    let cur = inline_zoom(ed.entity_id(), block_id).unwrap_or(base_fit_scale);
    let next = if dir > 0 { step_zoom_in(cur) } else { step_zoom_out(cur) };
    if (next - cur).abs() < 1e-4 {
        return false;
    }
    set_inline_zoom(ed, path, Some(next), cx)
}

/// Whether the wheel at `pos` zooms one of the diagrams drawn at `bodies`,
/// not the note.
pub(crate) fn diagram_takes_scroll(bodies: &[(TextPath, Bounds<Pixels>)], pos: Point<Pixels>, ctrl: bool) -> bool {
    ctrl && bodies.iter().any(|(_, b)| b.contains(&pos))
}

/// A 16 px glyph: `muted`, `ink` while the pointer is over its 28 px button.
pub(super) fn icon(icon: Icon) -> impl IntoElement {
    canvas(
        |bounds, window, _| {
            window.insert_hitbox(
                bounds.dilate(px(crate::shell_style::space::S1)),
                gpui::HitboxBehavior::Normal,
            )
        },
        move |bounds, hitbox, window, cx| {
            let p = crate::theme::palette();
            let color = if hitbox.is_hovered(window) { p.ink } else { p.muted };
            let _ = window.paint_svg(
                bounds,
                SharedString::from(format!("marklore-diagram/{}", icon.name())),
                Some(icon.svg_bytes()),
                TransformationMatrix::unit(),
                color,
                cx,
            );
        },
    )
    .size(px(crate::icons::STANDARD_GLYPH))
}

/// A 28×28 icon button (DESIGN.md §8, §10) on a paper chip, so it reads over
/// the drawing.
pub(super) fn icon_button(
    id: impl Into<gpui::ElementId>,
    glyph: Icon,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let p = crate::theme::palette();
    crate::icons::standard_hit_box(id)
        .bg(p.paper)
        .hover(|s| s.bg(p.hover))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child(icon(glyph))
}

/// The diagram in its code card (`decorateCodeBlocks`: the `mermaid`
/// toolbar; `.diagram-host`: paper, 12 px padding, centred), as a figure.
/// In Read (`editable` false) the source is not offered: the caret cannot
/// leave it there, so the figure would stay as code.
pub(super) fn diagram_card(
    this: &Entity<Editor>,
    doc_rev: u64,
    path: TextPath,
    block_id: BlockId,
    compiled: Rc<Compiled>,
    fit: Fit,
    explicit_zoom: Option<f32>,
    frame_size: super::DiagramFrameSize,
    style: &crate::textblock::TextStyle,
    editable: bool,
) -> AnyElement {
    let (drawn, paint_path) = (compiled.clone(), path.clone());
    let (editor, editor_id, block) = (this.downgrade(), this.entity_id(), path.block);
    let effective_scale = explicit_zoom.unwrap_or(fit.scale);
    let reduced = fit.reduced();
    let code = editable.then(|| {
        let (ed, at) = (this.clone(), path.clone());
        icon_button("diagram-code", Icon::CodeBlock, move |window, cx| {
            ed.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(doc_rev) {
                    e.open_diagram_source(&at, window, cx);
                }
            });
        })
        .debug_selector(|| "diagram-code".to_string())
        .into_any_element()
    });
    let expand = reduced.then(|| {
        let ed = this.clone();
        let compiled_for_expand = compiled.clone();
        icon_button("diagram-expand", Icon::FullScreen, move |window, cx| {
            let compiled_for_expand = compiled_for_expand.clone();
            ed.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(doc_rev) {
                    e.open_diagram_viewer_compiled(compiled_for_expand, window, cx);
                }
            });
        }).into_any_element()
    });
    let zoom_controls = {
        let (ed_out, p_out) = (this.clone(), path.clone());
        let (ed_reset, p_reset) = (this.clone(), path.clone());
        let (ed_in, p_in) = (this.clone(), path.clone());
        let base_fit = fit.scale;
        crate::rawdraw::codetoolbar::DiagramZoomControls {
            label: format_zoom_pct(effective_scale),
            is_fit: explicit_zoom.is_none(),
            can_zoom_out: can_zoom_out(effective_scale),
            can_zoom_in: can_zoom_in(effective_scale),
            on_zoom_out: Rc::new(move |window, cx| {
                if !ed_out.read(cx).preview_hit_is_stale(doc_rev)
                    && inline_zoom_step(&ed_out, &p_out, base_fit, -1, cx)
                {
                    ed_out.update(cx, |e, cx| {
                        e.dismiss_floating_on_viewport_change(crate::editor::ViewportChange::PageLayout, window, cx);
                    });
                }
            }),
            on_reset: Rc::new(move |window, cx| {
                if !ed_reset.read(cx).preview_hit_is_stale(doc_rev)
                    && set_inline_zoom(&ed_reset, &p_reset, None, cx)
                {
                    ed_reset.update(cx, |e, cx| {
                        e.dismiss_floating_on_viewport_change(crate::editor::ViewportChange::PageLayout, window, cx);
                    });
                }
            }),
            on_zoom_in: Rc::new(move |window, cx| {
                if !ed_in.read(cx).preview_hit_is_stale(doc_rev)
                    && inline_zoom_step(&ed_in, &p_in, base_fit, 1, cx)
                {
                    ed_in.update(cx, |e, cx| {
                        e.dismiss_floating_on_viewport_change(crate::editor::ViewportChange::PageLayout, window, cx);
                    });
                }
            }),
        }
    };
    let copy_source = diagram::mermaid_source(&compiled.picture.source);
    let frame: AnyElement = if explicit_zoom.is_none() {
        let crop = inline_crop(compiled.view_box, fit);
        figure_frame(fit, move |bounds, window, cx| {
            let target = Some((editor_id, doc_rev, &paint_path));
            let waiter = Waiter::row(&editor, block);
            paint_diagram(&drawn, crop, bounds, f32::from(bounds.size.width), waiter, true, true, target, window, cx);
        })
        .id(SharedString::from(format!("diagram-{}", path_key(&path))))
        .into_any_element()
    } else {
        let drawn_w = frame_size.drawn_w;
        let drawn_h = frame_size.drawn_h;
        let canvas_el = div()
            .flex_none()
            .w(px(drawn_w))
            .h(px(drawn_h))
            .child(
                canvas(|_, _, _| (), move |bounds, _, window, cx| {
                    let target = Some((editor_id, doc_rev, &paint_path));
                    let waiter = Waiter::row(&editor, block);
                    paint_diagram(&drawn, None, bounds, drawn_w, waiter, false, true, target, window, cx);
                })
                .size_full(),
            );
        if frame_size.hscroll {
            let hscroll = inline_scroll_handle(editor_id, block_id);
            let hscroll_key = format!("diagram:{editor_id:?}:{path:?}");
            let scroll_id: gpui::ElementId = SharedString::from(format!("diagram-scroll-{}", path_key(&path))).into();
            crate::rawdraw::codetoolbar::diagram_hscroll_frame(
                scroll_id,
                hscroll,
                hscroll_key,
                drawn_w,
                crate::theme::palette().reading_ink,
                style.page_scale,
                canvas_el.into_any_element(),
            )
        } else {
            canvas_el
                .id(SharedString::from(format!("diagram-{}", path_key(&path))))
                .into_any_element()
        }
    };
    let id = SharedString::from(format!("diagram-card-{}", path_key(&path)));
    hover_card(id, "diagram-card", Some(this.clone()), Some(path), Some(block_id), Some(doc_rev), copy_source, Some(zoom_controls), Some(fit.scale), frame, code, expand, style)
}

pub(super) fn path_key(path: &TextPath) -> String {
    use std::fmt::Write;
    let mut out = path.block.to_string();
    for step in &path.steps {
        match step {
            marklore_core::edit::Step::List(item, child) => {
                let _ = write!(out, "-l{item}_{child}");
            }
            marklore_core::edit::Step::Quote(child) => {
                let _ = write!(out, "-q{child}");
            }
            marklore_core::edit::Step::Details(child) => {
                let _ = write!(out, "-d{child}");
            }
            marklore_core::edit::Step::Column(col, child) => {
                let _ = write!(out, "-c{col}_{child}");
            }
        }
    }
    if let Some((row, col)) = path.cell {
        let _ = write!(out, "-t{row}_{col}");
    }
    out
}

/// The figure at its fitted size, drawn by `paint`, and faded out where it
/// is clipped.
pub(super) fn figure_frame(fit: Fit, paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static) -> gpui::Div {
    let paper = crate::theme::palette().reading_paper;
    let fade = |angle| linear_gradient(angle, linear_color_stop(paper.opacity(0.), 0.), linear_color_stop(paper, 1.));
    div()
        .relative()
        .flex_none()
        .w(px(fit.frame_w))
        .h(px(fit.frame_h))
        .overflow_hidden()
        .child(canvas(|_, _, _| (), move |bounds, _, window, cx| paint(bounds, window, cx)).size_full())
        .when(fit.clip_y, |d| {
            d.child(div().absolute().left_0().right_0().bottom_0().h(px(diagram::FADE_PX)).bg(fade(180.)))
        })
        .when(fit.clip_x, |d| {
            d.child(div().absolute().top_0().bottom_0().right_0().w(px(diagram::FADE_PX)).bg(fade(90.)))
        })
}

/// Quiet placeholder while a diagram is compiling off-thread: reserves the
/// exact fitted size when known or a stable line-based estimate, painted in
/// the theme's diagram paper colour with no text or spinner. Painting it
/// starts the compile; `waiter` is who draws again when it is done.
pub(super) fn pending_frame(
    key: CompileKey,
    raw: Arc<str>,
    text: String,
    frame: (f32, f32),
    fit_inputs: FitInputs,
    owner: Option<super::DiagramOwner>,
    page_scale: f32,
    waiter: impl FnOnce(&Window) -> Waiter + 'static,
    target: Option<(EntityId, u64, TextPath)>,
) -> gpui::Div {
    let paper = crate::theme::palette().reading_paper;
    let theme = crate::theme::current();
    let (fw, fh) = frame;
    let placeholder = canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            record_paint_state(target.as_ref().map(|(e, r, p)| (*e, *r, p)), bounds, false, false, (0, 0), None, None);
            window.paint_quad(gpui::fill(bounds, paper));
            let waiter = waiter(window);
            request_compile(key, raw, text, theme, fit_inputs, Some((fw, fh)), owner, page_scale, waiter, window, cx);
        },
    );
    div().relative().flex_none().w(px(fw)).h(px(fh)).bg(paper).overflow_hidden().child(placeholder.size_full())
}

/// `frame` in the `mermaid` code card's body, with `buttons` over its top
/// right.
pub(super) fn host_card(
    id: gpui::ElementId,
    editor: Option<Entity<Editor>>,
    path: Option<TextPath>,
    block_id: Option<BlockId>,
    doc_rev: Option<u64>,
    copy_source: Option<String>,
    zoom: Option<crate::rawdraw::codetoolbar::DiagramZoomControls>,
    fit_scale: Option<f32>,
    frame: impl IntoElement,
    buttons: Option<gpui::Div>,
    style: &crate::textblock::TextStyle,
) -> AnyElement {
    let paper = crate::theme::palette().reading_paper;
    let mut body = div().relative().w_full().min_w_0().bg(paper).p(px(HOST_PAD)).flex().justify_center().child(frame).children(buttons);
    if let (Some(ed), Some(at)) = (editor.as_ref(), path.as_ref()) {
        let (ed_w, at_w) = (ed.downgrade(), at.clone());
        let (ed_zoom, at_zoom) = (ed.downgrade(), at.clone());
        let ed_id = ed.entity_id();
        body = body.child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |bounds, hit, window, cx| {
                    let _ = ed_w.update(cx, |e, _| {
                        e.drag_state().diagram_bodies.borrow_mut().push((at_w.clone(), bounds));
                    });
                    if let Some(bid) = block_id
                        && record_host_width(ed_id, bid, f32::from(bounds.size.width))
                    {
                        let waiter = Waiter::row(&ed_w, at_w.block);
                        cx.defer(move |cx| {
                            waiter.wake_remeasure(cx);
                        });
                    }
                    // Capture phase so zoomed diagrams with a horizontal scrollbar still
                    // take Ctrl+wheel first, and compiling placeholders swallow it.
                    let ed_zoom = ed_zoom.clone();
                    let at_zoom = at_zoom.clone();
                    crate::smooth_scroll::on_ctrl_wheel_zoom(window, hit, move |step, window, cx| {
                        if let (Some(base_scale), Some(rev)) = (fit_scale, doc_rev)
                            && let Some(ed) = ed_zoom.upgrade()
                            && !ed.read(cx).preview_hit_is_stale(rev)
                            && inline_zoom_step(&ed, &at_zoom, base_scale, i32::from(step), cx)
                        {
                            ed.update(cx, |e, cx| {
                                e.dismiss_floating_on_viewport_change(crate::editor::ViewportChange::PageLayout, window, cx);
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    if let (Some(ed), Some(at), Some(rev)) = (editor.as_ref(), path.as_ref(), doc_rev) {
        let (ed_click, at_click) = (ed.clone(), at.clone());
        body = body.cursor_pointer().on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            ed_click.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(rev) {
                    e.press_atom_block(&at_click, ev, window, cx);
                }
            });
        });
    }
    crate::rawdraw::render_code_card(
        id,
        editor,
        #[cfg(feature = "shot")]
        path,
        Some("mermaid"),
        copy_source,
        zoom,
        body.into_any_element(),
        style,
    )
}

/// The figure's card that lifts under the pointer and shows its buttons
/// (`code` while hovered, `expand` fading in) at the top right of its body,
/// so a narrow figure keeps its top nodes clear.
#[derive(IntoElement)]
struct DiagramHoverCard {
    id: SharedString,
    group: &'static str,
    editor: Option<Entity<Editor>>,
    path: Option<TextPath>,
    block_id: Option<BlockId>,
    doc_rev: Option<u64>,
    copy_source: Option<String>,
    zoom: Option<crate::rawdraw::codetoolbar::DiagramZoomControls>,
    fit_scale: Option<f32>,
    frame: AnyElement,
    code: Option<AnyElement>,
    expand: Option<AnyElement>,
    style: crate::textblock::TextStyle,
}

impl RenderOnce for DiagramHoverCard {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let p = crate::theme::palette();
        let group = self.group;
        let buttons = div()
            .absolute()
            .top(px(4.0))
            .right(px(4.0))
            .flex()
            .gap(px(4.0))
            .children(self.code.map(|code| div().invisible().group_hover(group, |s| s.visible()).child(code)))
            .children(self.expand.map(|expand| div().invisible().group_hover(group, |s| s.visible()).child(expand)));
        let card_id: gpui::ElementId = (gpui::ElementId::from(self.id.clone()), "host").into();
        let base = div()
            .id(self.id.clone())
            .group(group)
            .relative()
            .w_full()
            .child(host_card(card_id, self.editor, self.path, self.block_id, self.doc_rev, self.copy_source, self.zoom, self.fit_scale, self.frame, Some(buttons), &self.style));
        if let Some(overlay) = crate::motion::current_hover_overlay(window) {
            let id: gpui::ElementId = self.id.into();
            return crate::motion::attach_note_hover(
                base,
                &overlay,
                crate::motion::OverlayKey::Id(id),
                crate::motion::HoverVisual::Outline {
                    color: p.accent,
                    max_alpha: 0.25,
                    dilate: 2.0,
                    shadow: true,
                },
                crate::shell_style::motion::BASE,
                false,
                false,
            );
        }
        base.hover(move |d| d.shadow(crate::rawdraw::prose_shadow(1.0, 0.0, 3.0, 12.0)))
    }
}

pub(super) fn hover_card(
    id: SharedString,
    group: &'static str,
    editor: Option<Entity<Editor>>,
    path: Option<TextPath>,
    block_id: Option<BlockId>,
    doc_rev: Option<u64>,
    copy_source: Option<String>,
    zoom: Option<crate::rawdraw::codetoolbar::DiagramZoomControls>,
    fit_scale: Option<f32>,
    frame: impl IntoElement + 'static,
    code: Option<AnyElement>,
    expand: Option<AnyElement>,
    style: &crate::textblock::TextStyle,
) -> AnyElement {
    DiagramHoverCard {
        id,
        group,
        editor,
        path,
        block_id,
        doc_rev,
        copy_source,
        zoom,
        fit_scale,
        frame: frame.into_any_element(),
        code,
        expand,
        style: style.clone(),
    }
    .into_any_element()
}

/// Height added under a failed diagram card by [`with_error`].
pub(crate) fn error_height(message: &str, width: f32, sm: crate::shell_style::typography::TypeStep) -> f32 {
    let cap_em = (width / sm.size.max(1.0)).max(1.0);
    let rows = crate::sections::code_rows(message, Some(cap_em)) as f32;
    crate::shell_style::space::S3 + rows * sm.line_height
}

/// Electron's error line under the source (`.diagram-error`: danger, 12 px,
/// 10 px above, wrapped as written, in the code's monospace so the caret
/// under the column lines up). Electron puts it inside the dark code card;
/// here it is under the card, on the page, where the danger colour reads.
pub(crate) fn with_error(el: AnyElement, error: Option<String>, style: &crate::textblock::TextStyle) -> AnyElement {
    let Some(message) = error else { return el };
    let p = crate::theme::palette();
    let sm = crate::shell_style::ui_scale().sm;
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(el)
        .child(
            div()
                .mt(px(crate::shell_style::space::S3))
                .font(style.mono.clone())
                .text_size(px(sm.size))
                .line_height(px(sm.line_height))
                .text_color(p.danger)
                .flex()
                .flex_col()
                .children(message.split('\n').map(|l| div().child(if l.is_empty() { " ".to_string() } else { l.to_string() })).collect::<Vec<_>>()),
        )
        .into_any_element()
}

#[cfg(feature = "shot")]
pub(crate) fn diagram_ctrl_wheel_step(
    ent: &Entity<Editor>,
    path: &TextPath,
    n: usize,
    dir: i32,
    cx: &mut App,
) -> Result<String, String> {
    let ed_id = ent.entity_id();
    let bodies = ent.read(cx).drag_state().diagram_bodies.borrow().clone();
    let (_, body_b) = bodies.iter().find(|(p, _)| p == path)
        .ok_or_else(|| "diagram body bounds not recorded".to_string())?;
    let takes_ctrl = diagram_takes_scroll(&bodies, body_b.center(), true);
    let takes_plain = diagram_takes_scroll(&bodies, body_b.center(), false);
    let fit_scale = ent.read(cx).diagram_info_inputs(n)
        .ok()
        .and_then(|(src, fpx, iw, vh, _)| {
            let key = CompileKey::new(&src, crate::theme::current(), fpx, iw);
            match known_or_text(key, &src) {
                Some(Ok(Outcome::Drawn(c))) => Some(diagram::fit(c.width, c.height, iw, vh, fpx).scale),
                _ => None,
            }
        })
        .unwrap_or(1.0);
    inline_zoom_step(ent, path, fit_scale, dir, cx);
    let zoom = ent.read(cx).doc.node(path).and_then(marklore_core::Block::id).and_then(|id| inline_zoom(ed_id, id));
    Ok(format!("takes_ctrl={takes_ctrl} takes_plain={takes_plain} zoom={zoom:?}"))
}
