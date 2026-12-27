use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, AsyncApp, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Modifiers, PlatformInput, Point, Pixels, WindowHandle, point, px,
};

use super::{ActiveWindow, send};
use crate::sectionfold::editor_render_count;
use crate::shell::Shell;

const EXCERPT_WAIT_MS: u64 = crate::shell_style::motion::INDEX_EXCERPT_HOVER_MS + 32;

fn draw_demand(any: AnyWindowHandle, cx: &mut App) {
    let _ = cx.update_window(any, |_, window, cx| {
        window.simulate_next_frame(cx);
        let t = crate::trace::begin();
        let token = window.draw(cx);
        token.clear(cx);
        crate::trace::end(t, "frame", "");
    });
}

fn time_draw(any: AnyWindowHandle, cx: &mut AsyncApp, out: &mut Vec<f64>) {
    let ms = cx.update(|cx| {
        let t0 = Instant::now();
        draw_demand(any, cx);
        t0.elapsed().as_secs_f64() * 1000.0
    });
    out.push(ms);
}

fn format_frame_stats(draw_ms: &[f64], ed_renders: u64) -> String {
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

fn parse_steps_ms(arg: &str, default_steps: usize, default_ms: u64) -> (usize, u64) {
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

fn parse_sidebar_width(debug: &str) -> f32 {
    debug
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("sidebar="))
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.0)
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
        "ix-hover-trace" => {
            let is_ix = cx
                .update(|cx| handle.read(cx).map(|ed| ed.is_index_view()))
                .unwrap_or(false);
            if !is_ix {
                return None;
            }
            Some(ix_hover_trace(handle, any, arg, cx).await)
        }
        "sidebar-resize-trace" => Some(sidebar_resize_trace(root, any, arg, cx).await),
        "tree-fold-trace" => Some(tree_fold_trace(root, any, arg, cx).await),
        "outline-spy-bench" => Some(outline_spy_bench(handle, any, arg, cx)),
        "split-locate-trace" => Some(split_locate_trace(handle, any, arg, cx).await),
        _ => None,
    }
}

async fn ix_hover_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 10, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (twisty_pts, rail_pts, excerpt_pt, away_pt) = cx.update(|cx| {
        draw_demand(any, cx);
        let ed = handle.read(cx)?;
        let ix = ed.index_view.as_ref().ok_or("not in index view")?;
        let bounds = ix.shot_bounds.borrow();
        let mut twisties: Vec<(String, Point<Pixels>)> = bounds
            .twisties
            .iter()
            .map(|(k, b)| (k.clone(), b.center()))
            .collect();
        twisties.sort_by(|a, b| a.0.cmp(&b.0));
        let mut rails: Vec<(String, Point<Pixels>)> = bounds
            .rails
            .iter()
            .map(|(k, b)| (k.clone(), b.center()))
            .collect();
        rails.sort_by(|a, b| a.0.cmp(&b.0));

        let excerpt_pt = ix
            .slots
            .iter()
            .filter_map(|slot| match slot {
                crate::indexview::IndexSlot::Entry(r) if !r.rest.is_empty() => {
                    bounds.rows.get(&r.ix_id).map(|b| b.center())
                }
                _ => None,
            })
            .next()
            .or_else(|| {
                let mut rows: Vec<_> = bounds.rows.iter().collect();
                rows.sort_by(|a, b| a.0.cmp(b.0));
                rows.first().map(|(_, b)| b.center())
            })
            .ok_or("no index rows painted")?;

        let vp = ed.list.viewport_bounds();
        let away = point(vp.left() + px(4.0), vp.top() + px(4.0));
        Ok::<_, String>((
            twisties.into_iter().take(4).map(|(_, p)| p).collect::<Vec<_>>(),
            rails.into_iter().take(4).map(|(_, p)| p).collect::<Vec<_>>(),
            excerpt_pt,
            away,
        ))
    })?;

    let mut draw_ms = Vec::with_capacity(twisties_rails_cap(&twisty_pts, &rail_pts) + steps + 8);
    let ed_r0 = editor_render_count();

    for pt in twisty_pts.into_iter().chain(rail_pts.into_iter()) {
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pt,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    let ed_r1 = editor_render_count();
    let tr_ed = ed_r1.saturating_sub(ed_r0);

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: excerpt_pt,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);
    cx.background_executor()
        .timer(Duration::from_millis(EXCERPT_WAIT_MS))
        .await;
    time_draw(any, cx, &mut draw_ms);

    for _ in 0..steps {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: away_pt,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        )
    })?;
    for _ in 0..4 {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    let ed_r2 = editor_render_count();
    let ex_ed = ed_r2.saturating_sub(ed_r1);
    let total_ed = ed_r2.saturating_sub(ed_r0);
    Ok(format!(
        "{} mode=index twisty_rail_ed={tr_ed} excerpt_ed={ex_ed}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}

fn twisties_rails_cap(a: &[Point<Pixels>], b: &[Point<Pixels>]) -> usize {
    a.len() + b.len()
}

async fn sidebar_resize_trace(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 16, 16);
    let step_dur = Duration::from_millis(step_ms);

    let (handle_pt, w0) = cx.update(|cx| {
        draw_demand(any, cx);
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let tree = shell.tree.as_ref().ok_or("no library tree")?;
        let b = tree.resize_bounds.get().ok_or("dock edge not painted")?;
        Ok::<_, String>((b.center(), parse_sidebar_width(&tree.debug_width())))
    })?;

    let mut draw_ms = Vec::with_capacity(steps + 4);
    let ed_r0 = editor_render_count();

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: handle_pt,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    time_draw(any, cx, &mut draw_ms);

    let half = (steps / 2).max(1);
    let mut w_mid = w0;
    let mut last_x = handle_pt.x;
    for i in 1..=steps {
        let dx = if i <= half {
            (i as f32 / half as f32) * 60.0
        } else {
            let rem = steps - half;
            let t = if rem > 0 { (i - half) as f32 / rem as f32 } else { 1.0 };
            60.0 * (1.0 - t)
        };
        let x = handle_pt.x + px(dx);
        last_x = x;
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(x, handle_pt.y),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
        if i == half {
            w_mid = cx.update(|cx| {
                root.read(cx)
                    .ok()
                    .and_then(|s| s.tree.as_ref().map(|t| parse_sidebar_width(&t.debug_width())))
                    .unwrap_or(w0)
            });
        }
    }

    cx.update(|cx| {
        send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(last_x, handle_pt.y),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )
    })?;
    for _ in 0..2 {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    let w1 = cx.update(|cx| {
        root.read(cx)
            .ok()
            .and_then(|s| s.tree.as_ref().map(|t| parse_sidebar_width(&t.debug_width())))
            .unwrap_or(w0)
    });
    let total_ed = editor_render_count().saturating_sub(ed_r0);
    Ok(format!(
        "{} width={w0:.0}->{w_mid:.0}->{w1:.0}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}

async fn tree_fold_trace(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (_, step_ms) = parse_steps_ms(arg, 1, 16);
    let step_dur = Duration::from_millis(step_ms);

    let pt = cx.update(|cx| {
        draw_demand(any, cx);
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let tree = shell.tree.as_ref().ok_or("no library tree")?;
        if let Some(b) = tree.unlisted_bounds.borrow().values().next().copied() {
            return Ok::<_, String>(b.center());
        }
        let rows_ref = tree.row_bounds.borrow();
        let mut rows: Vec<_> = rows_ref.iter().collect();
        rows.sort_by(|a, b| a.0.cmp(b.0));
        let b = rows.first().map(|(_, b)| *b).ok_or("no tree rows painted")?;
        Ok(point(b.left() + px(12.0), b.center().y))
    })?;

    let mut draw_ms = Vec::with_capacity(4);
    let ed_r0 = editor_render_count();
    let sh_r0 = crate::shell::shell_render_count();
    for _ in 0..2 {
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pt,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pt,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        })?;
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }
    let total_ed = editor_render_count().saturating_sub(ed_r0);
    let sh_renders = crate::shell::shell_render_count().saturating_sub(sh_r0);
    Ok(format!(
        "{} shell_renders={sh_renders}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}

async fn split_locate_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (steps, step_ms) = parse_steps_ms(arg, 20, 16);
    let step_dur = Duration::from_millis(step_ms);

    let click_pt = cx.update(|cx| {
        draw_demand(any, cx);
        let ed = handle.read(cx)?;
        if !ed.is_split_shown() {
            return Err("not in split mode".to_string());
        }
        let src = ed
            .modes
            .source
            .as_ref()
            .ok_or_else(|| "no source view active".to_string())?;
        let s = src.read(cx);
        let painted = s.painted.borrow();
        let mut lines: Vec<usize> = painted.keys().copied().collect();
        lines.sort_unstable();
        for line in lines {
            let line_text = s.buf.line(line);
            let Some(rel) = line_text
                .char_indices()
                .find(|(_, ch)| ch.is_alphanumeric())
                .map(|(i, _)| i)
            else {
                continue;
            };
            if let Some((bounds, w)) = painted.get(&line) {
                let rows = crate::source::SourceView::rows(w);
                let row = crate::source::SourceView::row_of(&rows, rel);
                let x = crate::source::SourceView::x_in_row(w, &rows, row, rel);
                let line_h =
                    bounds.size.height / ((rows.len().saturating_sub(1)).max(1) as f32);
                return Ok(point(
                    bounds.left() + x,
                    bounds.top() + line_h * (row as f32 + 0.5),
                ));
            }
        }
        Err("no painted source word".to_string())
    })?;

    for click_count in 1..=2 {
        if click_count > 1 {
            cx.update(|cx| draw_demand(any, cx));
        }
        cx.update(|cx| {
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: click_pt,
                    modifiers: Modifiers::default(),
                    click_count,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: click_pt,
                    modifiers: Modifiers::default(),
                    click_count,
                }),
                cx,
            )
        })?;
    }

    for _ in 0..3 {
        cx.background_executor().timer(step_dur).await;
        cx.update(|cx| draw_demand(any, cx));
    }

    let remaining_hold_ms = cx.update(|cx| {
        let ed = handle.read(cx)?;
        let loc = ed
            .locate
            .as_ref()
            .ok_or_else(|| "locate highlight did not activate".to_string())?;
        let elapsed = loc.started.elapsed().as_millis() as u64;
        Ok::<_, String>(
            crate::shell_style::motion::LOCATE_HOLD_MS
                .saturating_sub(elapsed)
                .saturating_add(step_ms),
        )
    })?;
    cx.background_executor()
        .timer(Duration::from_millis(remaining_hold_ms))
        .await;
    cx.update(|cx| draw_demand(any, cx));

    let mut draw_ms = Vec::with_capacity(steps);
    let mut fade_frames = 0usize;
    let ed_r0 = editor_render_count();
    let sh_r0 = crate::shell::shell_render_count();
    for _ in 0..steps {
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
        let alpha = cx.update(|cx| {
            handle.read(cx).ok().and_then(|ed| {
                ed.locate.as_ref().map(|l| {
                    crate::editsplit::location_highlight_alpha(
                        l.started.elapsed().as_millis() as u64,
                        cx.reduce_motion(),
                    )
                })
            })
        });
        if let Some(a) = alpha
            && a > 0.0
            && a < 1.0
        {
            fade_frames += 1;
        }
    }
    let ed_renders = editor_render_count().saturating_sub(ed_r0);
    let sh_renders = crate::shell::shell_render_count().saturating_sub(sh_r0);

    cx.background_executor()
        .timer(Duration::from_millis(
            crate::shell_style::motion::LOCATE_FADE_MS + step_ms * 4,
        ))
        .await;
    cx.update(|cx| draw_demand(any, cx));
    let active_end = cx.update(|cx| handle.read(cx).map(|e| e.locate.is_some()))?;

    Ok(format!(
        "{} shell_renders={sh_renders} fade_frames={fade_frames} active_end={active_end}",
        format_frame_stats(&draw_ms, ed_renders)
    ))
}

fn outline_spy_bench(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let iters: usize = arg.trim().parse().ok().filter(|&n| n > 0).unwrap_or(2000);
    cx.update(|cx| {
        draw_demand(any, cx);
        let ed = handle.read(cx)?;
        let t0 = Instant::now();
        let mut last = None;
        for _ in 0..iters {
            last = crate::outline::compute_spy_current(ed, &ed.outline_items);
        }
        let us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        Ok(format!(
            "iters={iters} items={} total_us={us:.1} per_call_us={:.3} spy={last:?}",
            ed.outline_items.len(),
            us / iters as f64
        ))
    })
}
