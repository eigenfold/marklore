use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, AsyncApp, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PlatformInput, Point, Pixels, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowHandle, point, px,
};

use super::{ActiveWindow, send};
use crate::sectionfold::editor_render_count;
use crate::shell::{Shell, shell_render_count};

pub(super) fn draw_demand(any: AnyWindowHandle, cx: &mut App) {
    let _ = cx.update_window(any, |_, window, cx| {
        window.simulate_next_frame(cx);
        let t = crate::trace::begin();
        let token = window.draw(cx);
        token.clear(cx);
        crate::trace::end(t, "frame", "");
    });
}

pub(super) fn time_draw(any: AnyWindowHandle, cx: &mut AsyncApp, out: &mut Vec<f64>) {
    let ms = cx.update(|cx| {
        let t0 = Instant::now();
        draw_demand(any, cx);
        t0.elapsed().as_secs_f64() * 1000.0
    });
    out.push(ms);
}

pub(super) fn format_frame_stats(draw_ms: &[f64], ed_renders: u64) -> String {
    if draw_ms.is_empty() {
        return format!("frames=0 p50=0.00ms p95=0.00ms max=0.00ms ed_renders={ed_renders}");
    }
    let mut sorted = draw_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let p50 = sorted[(n * 50) / 100];
    let p95 = sorted[((n - 1) * 95) / 100];
    let max_ms = sorted[n - 1];
    format!("frames={n} p50={p50:.2}ms p95={p95:.2}ms max={max_ms:.2}ms ed_renders={ed_renders}")
}

fn send_click(any: AnyWindowHandle, pos: Point<Pixels>, button: MouseButton, cx: &mut App) -> Result<(), String> {
    let modifiers = Modifiers::default();
    send(
        any,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: pos,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    )?;
    send(
        any,
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: pos,
            modifiers,
            click_count: 1,
        }),
        cx,
    )?;
    Ok(())
}

pub(super) fn parse_steps_ms(arg: &str, default_steps: usize, default_ms: u64) -> (usize, u64) {
    let mut parts = arg.split_whitespace();
    let steps = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default_steps);
    let step_ms = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&m| m > 0)
        .unwrap_or(default_ms);
    (steps, step_ms)
}

pub(super) async fn try_async_step(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    match cmd {
        "scrollbar-drag-trace" => Some(scrollbar_drag_trace(handle, any, arg, cx).await),
        "diagram-pan-zoom-trace" => Some(diagram_pan_zoom_trace(handle, any, arg, cx).await),
        "ix-hover-trace" => Some(ix_hover_trace(handle, any, arg, cx).await),
        "preview-scroll-trace" => Some(preview_scroll_trace(root, any, arg, cx).await),
        "overlay-open-trace" => Some(overlay_open_trace(root, handle, any, arg, cx).await),
        "tab-drag-trace" => Some(tab_drag_trace(root, any, arg, cx).await),
        _ => None,
    }
}

async fn scrollbar_drag_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 18, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (thumb_top, thumb_h, track_x, vp, offset0) = cx.update(|cx| {
        let ed = handle.read(cx)?;
        let (top, h, _, x) = ed.scrollbar.snapshot().ok_or("scrollbar not visible")?;
        let vp = ed.list.viewport_bounds();
        let (off, _, _) = crate::scrollbar::estimated_metrics(&ed.list);
        Ok::<_, String>((top, h, x, vp, f32::from(off)))
    })?;

    let start_y = f32::from(thumb_top + thumb_h * 0.5);
    let end_y = (f32::from(vp.bottom()) - 24.0).max(start_y + 40.0);
    let away_x = f32::from(vp.left()) + 40.0;
    let away_y = f32::from(vp.top()) + 40.0;

    let mut draw_ms = Vec::with_capacity(steps + 24);
    let ed_r0 = editor_render_count();

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(track_x, px(start_y)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    for i in 1..=steps {
        let frac = i as f32 / steps as f32;
        let y = start_y + (end_y - start_y) * frac;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(track_x, px(y)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    let ed_r1 = editor_render_count();
    let drag_ed = ed_r1.saturating_sub(ed_r0);

    // Hold at rest: a held thumb that does not move asks for no refresh.
    let rest_frames = ((120u64 / step_ms).max(6)) as usize;
    for _ in 0..rest_frames {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    let ed_r2 = editor_render_count();
    let rest_ed = ed_r2.saturating_sub(ed_r1);

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(track_x, px(end_y)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )?;
        send(
            any,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(away_x), px(away_y)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        )
    })?;
    for _ in 0..12 {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    let total_ed = editor_render_count().saturating_sub(ed_r0);
    let offset1 = cx.update(|cx| {
        let ed = handle.read(cx)?;
        let (off, _, _) = crate::scrollbar::estimated_metrics(&ed.list);
        Ok::<_, String>(f32::from(off))
    })?;

    Ok(format!(
        "{} drag_ed={drag_ed} rest_ed={rest_ed} offset={offset0:.1}->{offset1:.1}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}

async fn diagram_pan_zoom_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 12, 16);
    let step_dur = Duration::from_millis(step_ms);

    let center = cx.update(|cx| {
        draw_demand(any, cx);
        let ent = handle.entity(cx)?.clone();
        let has_viewer = cx
            .update_window(any, |_, w, cx| ent.read(cx).viewer_state(w))
            .map_err(|e| e.to_string())?
            .is_some();
        if !has_viewer {
            return Err("diagram viewer is not open".to_string());
        }
        let vp = cx
            .update_window(any, |_, w, _| w.viewport_size())
            .map_err(|e| e.to_string())?;
        Ok(point(vp.width * 0.5, vp.height * 0.5))
    })?;

    let mut draw_ms = Vec::with_capacity(steps + 36);
    let ed_r0 = editor_render_count();

    // 1. Pan drag
    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    let mut cur_x = f32::from(center.x);
    let mut cur_y = f32::from(center.y);
    for _ in 0..steps {
        cur_x += 8.0;
        cur_y += 4.0;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(cur_x), px(cur_y)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(cur_x), px(cur_y)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);
    let ed_r1 = editor_render_count();
    let pan_ed = ed_r1.saturating_sub(ed_r0);

    // 2. Ctrl+wheel zoom in and out
    let ctrl = Modifiers { control: true, ..Modifiers::default() };
    for dy in [1.0f32, 1.0, 1.0, -1.0, -1.0] {
        cx.update(|cx| {
            send(
                any,
                PlatformInput::Scroll(ScrollEvent {
                    position: center,
                    delta: ScrollDelta::Lines(point(0.0, dy)),
                    modifiers: ctrl,
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            )
        })?;
        for _ in 0..4 {
            cx.background_executor().timer(step_dur).await;
            time_draw(any, cx, &mut draw_ms);
        }
    }

    // 3. Zoom buttons (+ and reset)
    for btn_ix in [2usize, 1] {
        let bounds = cx.update(|_| crate::diagram_view::viewer_shot_bounds(btn_ix));
        if let Some(b) = bounds {
            cx.update(|cx| send_click(any, b.center(), MouseButton::Left, cx))?;
            for _ in 0..8 {
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
            }
        }
    }
    let ed_r2 = editor_render_count();
    let zoom_ed = ed_r2.saturating_sub(ed_r1);

    let state = cx.update(|cx| {
        let ent = handle.entity(cx)?.clone();
        cx.update_window(any, |_, w, cx| ent.read(cx).viewer_state(w).unwrap_or_else(|| "closed".into()))
            .map_err(|e| e.to_string())
    })?;

    Ok(format!(
        "{} pan_ed={pan_ed} zoom_ed={zoom_ed} state={state}",
        format_frame_stats(&draw_ms, ed_r2.saturating_sub(ed_r0))
    ))
}

async fn ix_hover_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 16, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (is_index, vp, col_w) = cx.update(|cx| {
        draw_demand(any, cx);
        let ed = handle.read(cx)?;
        let col_w = crate::settings::current().column_width_px(f32::from(ed.style.size));
        Ok::<_, String>((ed.is_index_view(), ed.list.viewport_bounds(), col_w))
    })?;

    let pad_x = crate::shell_style::layout::NOTE_PAD_X;
    let col_left = ((f32::from(vp.left()) + f32::from(vp.right()) - col_w) * 0.5)
        .max(f32::from(vp.left()) + pad_x);
    let rail_x = (col_left - 12.0).max(f32::from(vp.left()) + 4.0);
    let body_x = f32::from(vp.center().x);
    let ix_x = f32::from(vp.left()) + 80.0;
    let y0 = f32::from(vp.top()) + 60.0;
    let y1 = (f32::from(vp.bottom()) - 40.0).max(y0 + 40.0);

    let mut draw_ms = Vec::with_capacity(steps + 6);
    let ed_r0 = editor_render_count();

    for i in 0..steps {
        let frac = if steps > 1 { i as f32 / (steps - 1) as f32 } else { 0.0 };
        let x = if is_index {
            ix_x
        } else if i < steps / 2 {
            rail_x
        } else {
            body_x
        };
        let y = y0 + (y1 - y0) * frac;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(x), px(y)),
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    for _ in 0..6 {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    let ed_renders = editor_render_count().saturating_sub(ed_r0);
    let mode = if is_index { "index" } else { "note" };
    Ok(format!("{} mode={mode}", format_frame_stats(&draw_ms, ed_renders)))
}

async fn preview_scroll_trace(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 12, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (card_bounds, drag_from, drag_to) = cx.update(|cx| {
        draw_demand(any, cx);
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let pk = shell.note_peek().read(cx);
        let b = pk.card_bounds().ok_or("preview card not visible")?;
        let (from, to) = match (pk.painted_flat_bounds(0), pk.painted_flat_bounds(1)) {
            (Some(r0), Some(r1)) => (
                point(r0.origin.x + px(4.0), r0.center().y),
                point(r1.right() - px(4.0), r1.center().y),
            ),
            _ => {
                let cx0 = f32::from(b.center().x);
                let cy0 = f32::from(b.center().y);
                (point(px(cx0 - 40.0), px(cy0 - 16.0)), point(px(cx0 + 40.0), px(cy0 + 16.0)))
            }
        };
        Ok::<_, String>((b, from, to))
    })?;

    let mut draw_ms = Vec::with_capacity(steps + 10);
    let ed_r0 = editor_render_count();

    // 1. Card wheel scroll
    for _ in 0..2 {
        cx.update(|cx| {
            send(
                any,
                PlatformInput::Scroll(ScrollEvent {
                    position: card_bounds.center(),
                    delta: ScrollDelta::Lines(point(0.0, -2.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    for _ in 2..steps {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    let ed_r1 = editor_render_count();
    let scroll_ed = ed_r1.saturating_sub(ed_r0);

    // 2. Card drag-select
    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: drag_from,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    let drag_steps = (steps / 2).max(4);
    let (fx, fy) = (f32::from(drag_from.x), f32::from(drag_from.y));
    let (tx, ty) = (f32::from(drag_to.x), f32::from(drag_to.y));
    for i in 1..=drag_steps {
        let t = i as f32 / drag_steps as f32;
        let x = fx + (tx - fx) * t;
        let y = fy + (ty - fy) * t;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(x), px(y)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: drag_to,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);
    let ed_r2 = editor_render_count();
    let drag_ed = ed_r2.saturating_sub(ed_r1);

    let sel_len = cx.update(|cx| {
        root.read(cx)
            .map(|s| s.note_peek().read(cx).preview_selection_text().len())
            .unwrap_or(0)
    });

    Ok(format!(
        "{} scroll_ed={scroll_ed} drag_ed={drag_ed} sel_len={sel_len}",
        format_frame_stats(&draw_ms, ed_r2.saturating_sub(ed_r0))
    ))
}

async fn tab_drag_trace(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 18, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (start_pos, end_x, start_scroll) = cx.update(|cx| {
        draw_demand(any, cx);
        let s = root.read(cx).map_err(|e| e.to_string())?;
        let strip = s.tab_scroll.bounds();
        let start_scroll = (-f32::from(s.tab_scroll.offset().x)).max(0.0);
        let target = s
            .tabs
            .iter()
            .filter_map(|t| {
                let b = s.tab_bounds_of(t.id)?;
                (b.center().x >= strip.left() + px(8.0) && b.center().x <= strip.right() - px(40.0))
                    .then_some(b)
            })
            .next()
            .ok_or_else(|| "no visible tab to drag".to_string())?;
        let end_x = f32::from(strip.right()) - 8.0;
        Ok::<_, String>((target.center(), end_x, start_scroll))
    })?;

    let mut draw_ms = Vec::with_capacity(steps + 10);
    let sh_r0 = shell_render_count();
    let ed_r0 = editor_render_count();

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: start_pos,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    let x0 = f32::from(start_pos.x);
    let y = start_pos.y;
    for i in 1..=steps {
        let frac = i as f32 / steps as f32;
        let x = x0 + (end_x - x0) * frac;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(px(x), y),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    for _ in 0..6 {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(end_x), y),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    let sh_renders = shell_render_count().saturating_sub(sh_r0);
    let ed_renders = editor_render_count().saturating_sub(ed_r0);
    let end_scroll = cx.update(|cx| {
        root.read(cx)
            .map(|s| (-f32::from(s.tab_scroll.offset().x)).max(0.0))
            .unwrap_or(start_scroll)
    });

    Ok(format!(
        "{} shell_renders={sh_renders} scroll={start_scroll:.1}->{end_scroll:.1}",
        format_frame_stats(&draw_ms, ed_renders)
    ))
}

async fn overlay_open_trace(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let kind = parts.next().filter(|s| !s.is_empty()).unwrap_or("ctxmenu");
    let frames: usize = parts.next().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(12);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).filter(|&m| m > 0).unwrap_or(16);
    let step_dur = Duration::from_millis(step_ms);

    let (vp, win_vp) = cx.update(|cx| {
        draw_demand(any, cx);
        let vp = handle.read(cx)?.list.viewport_bounds();
        let win_vp = cx
            .update_window(any, |_, w, _| w.viewport_size())
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((vp, win_vp))
    })?;

    let mut draw_ms = Vec::with_capacity(frames + 8);
    let sh_r0 = shell_render_count();
    let ed_r0 = editor_render_count();
    let mut extra = String::new();

    match kind {
        "ctxmenu" => {
            let origin = vp.center();
            cx.update(|cx| send_click(any, origin, MouseButton::Right, cx))?;
            time_draw(any, cx, &mut draw_ms);
            let (mx, my0) = cx.update(|cx| {
                let b = handle.read(cx).ok().and_then(|ed| ed.ctx_menu_bounds());
                match b {
                    Some(r) => (f32::from(r.origin.x) + 24.0, f32::from(r.origin.y) + 12.0),
                    None => (f32::from(origin.x) + 24.0, f32::from(origin.y) + 12.0),
                }
            });
            for i in 0..frames {
                let y = my0 + (i as f32) * 16.0;
                cx.update(|cx| {
                    send(
                        any,
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: point(px(mx), px(y)),
                            pressed_button: None,
                            modifiers: Modifiers::default(),
                        }),
                        cx,
                    )
                })?;
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
            }
            cx.update(|cx| {
                let k = Keystroke::parse("escape").map_err(|e| e.to_string())?;
                cx.update_window(any, |_, w, cx| w.dispatch_keystroke(k, cx))
                    .map_err(|e| e.to_string())
            })?;
            time_draw(any, cx, &mut draw_ms);
        }
        "tab-preview" => {
            let tab_pos = cx.update(|cx| {
                let s = root.read(cx).map_err(|e| e.to_string())?;
                let strip = s.tab_scroll.bounds();
                let pos = s
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(ix, t)| s.active != Some(*ix) && !t.is_start())
                    .filter_map(|(_, t)| s.tab_bounds_of(t.id))
                    .find(|b| b.center().x >= strip.left() + px(8.0) && b.center().x <= strip.right() - px(8.0))
                    .map(|b| b.center())
                    .ok_or_else(|| "no visible inactive tab for preview".to_string())?;
                Ok::<_, String>(pos)
            })?;
            cx.update(|cx| {
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: tab_pos,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                )
            })?;
            time_draw(any, cx, &mut draw_ms);
            let wait_ms = crate::shell_style::tab_preview::OPEN_MS + step_ms;
            cx.background_executor().timer(Duration::from_millis(wait_ms)).await;
            for _ in 0..frames {
                time_draw(any, cx, &mut draw_ms);
                cx.background_executor().timer(step_dur).await;
            }
            let shown = cx.update(|cx| {
                root.read(cx)
                    .map(|s| s.tab_ext.preview_bounds.get().is_some())
                    .unwrap_or(false)
            });
            cx.update(|cx| {
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(4.0), win_vp.height - px(4.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                )
            })?;
            time_draw(any, cx, &mut draw_ms);
            extra = format!(" shown={shown}");
        }
        "tab-menu" => {
            let tab_pos = cx.update(|cx| {
                let s = root.read(cx).map_err(|e| e.to_string())?;
                let strip = s.tab_scroll.bounds();
                let pos = s
                    .tabs
                    .iter()
                    .filter_map(|t| s.tab_bounds_of(t.id))
                    .find(|b| b.center().x >= strip.left() + px(8.0) && b.center().x <= strip.right() - px(8.0))
                    .map(|b| b.center())
                    .ok_or_else(|| "no visible tab for tab-menu".to_string())?;
                Ok::<_, String>(pos)
            })?;
            cx.update(|cx| send_click(any, tab_pos, MouseButton::Right, cx))?;
            time_draw(any, cx, &mut draw_ms);
            let (mx, my0) = cx.update(|cx| {
                let b = root
                    .read(cx)
                    .ok()
                    .and_then(|s| s.tab_ext.menu.as_ref()?.bounds.get());
                match b {
                    Some(r) => (f32::from(r.origin.x) + 24.0, f32::from(r.origin.y) + 12.0),
                    None => (f32::from(tab_pos.x) + 24.0, f32::from(tab_pos.y) + 16.0),
                }
            });
            for i in 0..frames {
                let y = my0 + (i as f32) * 16.0;
                cx.update(|cx| {
                    send(
                        any,
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: point(px(mx), px(y)),
                            pressed_button: None,
                            modifiers: Modifiers::default(),
                        }),
                        cx,
                    )
                })?;
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
            }
            cx.update(|cx| {
                let k = Keystroke::parse("escape").map_err(|e| e.to_string())?;
                cx.update_window(any, |_, w, cx| w.dispatch_keystroke(k, cx))
                    .map_err(|e| e.to_string())
            })?;
            time_draw(any, cx, &mut draw_ms);
        }
        "mathpop" => {
            cx.update(|cx| {
                handle.update(cx, |ed, _w, cx| {
                    let mut target: Option<(usize, Option<usize>)> = None;
                    for b_ix in 0..ed.doc.blocks.len() {
                        let path = marklore_core::edit::TextPath::top(b_ix);
                        if ed.doc.math_display_tex(&path).is_some() {
                            target = Some((b_ix, None));
                            break;
                        }
                        if let Some(flat) = ed.doc.flat(&path) {
                            for (at, ch) in flat.text.char_indices() {
                                if ch == marklore_core::edit::ATOM
                                    && matches!(flat.atom_at(at), Some(marklore_core::Inline::Math { .. }))
                                {
                                    target = Some((b_ix, Some(at)));
                                    break;
                                }
                            }
                            if target.is_some() {
                                break;
                            }
                        }
                    }
                    let (b_ix, at_opt) = target.ok_or_else(|| "no formula in note".to_string())?;
                    ed.list.scroll_to_reveal_item(b_ix);
                    let path = marklore_core::edit::TextPath::top(b_ix);
                    let opened = match at_opt {
                        Some(at) => ed.open_math_inline(path, at, None, cx),
                        None => ed.open_math_display(path, None, cx),
                    };
                    if opened {
                        Ok(())
                    } else {
                        Err("failed to open math popover".to_string())
                    }
                })?
            })?;
            time_draw(any, cx, &mut draw_ms);
            time_draw(any, cx, &mut draw_ms);
            let open_ed = editor_render_count().saturating_sub(ed_r0);
            let ed_drag0 = editor_render_count();
            let pop_bounds = cx.update(|cx| {
                handle
                    .read(cx)?
                    .math_pop_bounds()
                    .ok_or_else(|| "mathpop bounds missing".to_string())
            })?;
            let fy = f32::from(pop_bounds.origin.y) + 18.0;
            let fx0 = f32::from(pop_bounds.origin.x) + 12.0;
            let fx1 = (f32::from(pop_bounds.right()) - 56.0).max(fx0 + 20.0);
            cx.update(|cx| {
                send(
                    any,
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(fx0), px(fy)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                )
            })?;
            time_draw(any, cx, &mut draw_ms);
            for i in 1..=frames {
                let frac = i as f32 / frames as f32;
                let x = fx0 + (fx1 - fx0) * frac;
                cx.update(|cx| {
                    send(
                        any,
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: point(px(x), px(fy)),
                            pressed_button: Some(MouseButton::Left),
                            modifiers: Modifiers::default(),
                        }),
                        cx,
                    )
                })?;
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
            }
            cx.update(|cx| {
                send(
                    any,
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(fx1), px(fy)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                )
            })?;
            time_draw(any, cx, &mut draw_ms);
            let drag_ed = editor_render_count().saturating_sub(ed_drag0);
            let sel_len = cx.update(|cx| {
                handle
                    .read(cx)
                    .ok()
                    .and_then(|ed| ed.math_pop_input().map(|i| i.read(cx).buf.sel().len()))
                    .unwrap_or(0)
            });
            cx.update(|cx| {
                let k = Keystroke::parse("escape").map_err(|e| e.to_string())?;
                cx.update_window(any, |_, w, cx| w.dispatch_keystroke(k, cx))
                    .map_err(|e| e.to_string())
            })?;
            time_draw(any, cx, &mut draw_ms);
            extra = format!(" open_ed={open_ed} drag_ed={drag_ed} sel_len={sel_len}");
        }
        "find" => {
            cx.update(|cx| {
                let k = Keystroke::parse("ctrl-f").map_err(|e| e.to_string())?;
                cx.update_window(any, |_, w, cx| w.dispatch_keystroke(k, cx))
                    .map_err(|e| e.to_string())
            })?;
            time_draw(any, cx, &mut draw_ms);
            for _ in 0..frames {
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
            }
            cx.update(|cx| {
                let k = Keystroke::parse("escape").map_err(|e| e.to_string())?;
                cx.update_window(any, |_, w, cx| w.dispatch_keystroke(k, cx))
                    .map_err(|e| e.to_string())
            })?;
            time_draw(any, cx, &mut draw_ms);
        }
        "diagram" => {
            cx.update(|cx| {
                let path = handle
                    .read(cx)?
                    .diagram_paths()
                    .into_iter()
                    .next()
                    .ok_or_else(|| "no diagram in note".to_string())?;
                handle.update(cx, |ed, w, cx| ed.open_diagram_viewer(&path, w, cx))?
            })?;
            time_draw(any, cx, &mut draw_ms);
            for _ in 0..frames {
                cx.background_executor().timer(step_dur).await;
                time_draw(any, cx, &mut draw_ms);
                let loading = cx.update(|cx| handle.read(cx).map(|ed| ed.viewer_is_loading())).unwrap_or(false);
                if !loading {
                    break;
                }
            }
            cx.update(|cx| handle.update(cx, |ed, w, cx| ed.close_diagram_viewer(w, cx)))?;
            time_draw(any, cx, &mut draw_ms);
        }
        other => return Err(format!("unknown overlay kind {other:?}")),
    }

    let sh_renders = shell_render_count().saturating_sub(sh_r0);
    let ed_renders = editor_render_count().saturating_sub(ed_r0);
    Ok(format!(
        "{} shell_renders={sh_renders} kind={kind}{extra}",
        format_frame_stats(&draw_ms, ed_renders)
    ))
}
