use std::time::Instant;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, point, px,
};

use super::mouse::{MOUSE, point_of};
use super::{ActiveWindow, draw, send};

fn sweep_stats(times_us: &mut [u64]) -> String {
    if times_us.is_empty() {
        return "steps=0".to_string();
    }
    let total: u128 = times_us.iter().map(|&t| t as u128).sum();
    times_us.sort_unstable();
    let avg_ms = (total as f64 / times_us.len() as f64) / 1000.0;
    let p95_ms = times_us[(times_us.len() * 95 / 100).min(times_us.len() - 1)] as f64 / 1000.0;
    let max_ms = *times_us.last().unwrap_or(&0) as f64 / 1000.0;
    format!(
        "steps={} avg={avg_ms:.2}ms p95={p95_ms:.2}ms max={max_ms:.2}ms",
        times_us.len()
    )
}

pub(crate) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "drag-sweep" => {
            let nums: Vec<f32> = arg
                .split_whitespace()
                .filter_map(|s| s.parse().ok())
                .collect();
            let [x0, y0, x1, y1, steps_f] = nums[..] else {
                return Err(format!("expected x0 y0 x1 y1 steps, got {arg:?}"));
            };
            let steps = (steps_f.round() as usize).max(1);
            let start = point(px(x0), px(y0));
            let modifiers = Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: start,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            draw(any, cx);
            let mut times_us = Vec::with_capacity(steps);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let pos = point(px(x0 + (x1 - x0) * t), px(y0 + (y1 - y0) * t));
                MOUSE.with(|m| m.set(pos));
                let t0 = Instant::now();
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }),
                    cx,
                )?;
                draw(any, cx);
                times_us.push(t0.elapsed().as_micros() as u64);
            }
            let end = point(px(x1), px(y1));
            MOUSE.with(|m| m.set(end));
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: end,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            Ok(sweep_stats(&mut times_us))
        },
        "split-drag" => {
            let mut parts = arg.split_whitespace();
            let to_pct: f32 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| format!("expected to_pct [steps], got {arg:?}"))?;
            let steps: usize = parts
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(24)
                .max(1);
            draw(any, cx);
            let (panes, divider) = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let panes = shell
                    .split_drag
                    .panes_bounds
                    .get()
                    .ok_or_else(|| "split panes not laid out".to_string())?;
                let divider = shell
                    .split_drag
                    .divider_bounds
                    .get()
                    .ok_or_else(|| "split divider not laid out".to_string())?;
                (panes, divider)
            };
            let start = divider.center();
            let target_x = f32::from(panes.left()) + f32::from(panes.size.width) * (to_pct / 100.0);
            let modifiers = Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: start,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            draw(any, cx);
            let mut times_us = Vec::with_capacity(steps);
            let mut max_err_px = 0.0f32;
            let x0 = f32::from(start.x);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let x = x0 + (target_x - x0) * t;
                let pos = point(px(x), start.y);
                MOUSE.with(|m| m.set(pos));
                let t0 = Instant::now();
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    }),
                    cx,
                )?;
                draw(any, cx);
                times_us.push(t0.elapsed().as_micros() as u64);
                let div_x = handle
                    .0
                    .read(cx)
                    .map_err(|e| e.to_string())?
                    .split_drag
                    .divider_bounds
                    .get()
                    .map(|b| f32::from(b.center().x))
                    .unwrap_or(x);
                max_err_px = max_err_px.max((div_x - x).abs());
            }
            let end = point(px(target_x), start.y);
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: end,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            let final_split = crate::settings::current().split;
            Ok(format!(
                "{} max_err_px={max_err_px:.2} split={final_split}",
                sweep_stats(&mut times_us)
            ))
        },
        "locate-state" => {
            draw(any, cx);
            let ed = handle.read(cx)?;
            Ok(crate::editsplit::locate_state_summary(ed, cx))
        },
        "source-sel" => {
            draw(any, cx);
            let src = {
                let ed = handle.read(cx)?;
                ed.modes
                    .source
                    .as_ref()
                    .ok_or_else(|| "no source view active".to_string())?
                    .clone()
            };
            let (sel, text, top_line, focused) = cx
                .update_window(any, |_, window, cx| {
                    let s = src.read(cx);
                    let r = s.buf.sel();
                    let snippet = s.buf.text.get(r.clone()).unwrap_or("").to_string();
                    (r, snippet, s.top_line(), s.focus.is_focused(window))
                })
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "sel={}..{} text={snippet:?} top_line={top_line} focused={focused}",
                sel.start,
                sel.end,
                snippet = text
            ))
        },
        "source-dblclick" => {
            draw(any, cx);
            let needle = arg;
            let ed = handle.read(cx)?;
            let src = ed
                .modes
                .source
                .as_ref()
                .ok_or_else(|| "no source view active".to_string())?
                .clone();
            let pos = {
                let s = src.read(cx);
                let byte = s
                    .buf
                    .text
                    .find(needle)
                    .ok_or_else(|| format!("{needle:?} not in source"))?;
                let line = s.buf.line_of(byte);
                let rel = byte - s.buf.starts[line] + needle.len() / 2;
                let painted = s.painted.borrow();
                let (bounds, w) = painted
                    .get(&line)
                    .ok_or_else(|| format!("source line {line} not painted"))?;
                let rows = crate::source::SourceView::rows(w);
                let row = crate::source::SourceView::row_of(&rows, rel);
                let x = crate::source::SourceView::x_in_row(w, &rows, row, rel);
                let line_h = bounds.size.height / ((rows.len().saturating_sub(1)).max(1) as f32);
                point(bounds.left() + x, bounds.top() + line_h * (row as f32 + 0.5))
            };
            MOUSE.with(|m| m.set(pos));
            let modifiers = Modifiers::default();
            for click_count in 1..=2 {
                if click_count > 1 {
                    draw(any, cx);
                }
                send(
                    any,
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: pos,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    }),
                    cx,
                )?;
                send(
                    any,
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: pos,
                        modifiers,
                        click_count,
                    }),
                    cx,
                )?;
            }
            Ok(String::new())
        },
        "alt-dblclick" | "alt-dblclick-at" => {
            draw(any, cx);
            let pos = if cmd == "alt-dblclick-at" {
                let v: Vec<f32> = arg
                    .split_whitespace()
                    .filter_map(|s| s.parse().ok())
                    .collect();
                let [x, y] = v[..] else {
                    return Err(format!("bad point {arg:?}"));
                };
                point(px(x), px(y))
            } else {
                let ed = handle.read(cx)?;
                let p0 = point_of(ed, arg, false)?;
                let p1 = point_of(ed, arg, true)?;
                point((p0.x + p1.x) * 0.5, p0.y)
            };
            MOUSE.with(|m| m.set(pos));
            let modifiers = Modifiers {
                alt: true,
                ..Default::default()
            };
            for click_count in 1..=2 {
                if click_count > 1 {
                    draw(any, cx);
                }
                send(
                    any,
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: pos,
                        modifiers,
                        click_count,
                        first_mouse: false,
                    }),
                    cx,
                )?;
                send(
                    any,
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: pos,
                        modifiers,
                        click_count,
                    }),
                    cx,
                )?;
            }
            Ok(String::new())
        },
        "flush-source" => {
            handle.update(cx, |ed, _, cx| {
                ed.sync_from_source(cx);
            })?;
            Ok(String::new())
        },
        "source-line-pos" => {
            let line: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("expected line index, got {arg:?}"))?;
            let ed = handle.read(cx)?;
            let src = ed
                .modes
                .source
                .as_ref()
                .ok_or_else(|| "no source view active".to_string())?;
            let pos = src
                .read(cx)
                .painted
                .borrow()
                .get(&line)
                .map(|(b, _)| b.center())
                .ok_or_else(|| format!("source line {line} not painted"))?;
            MOUSE.with(|m| m.set(pos));
            Ok(String::new())
        },
        "dblclick-mouse-nodraw" => {
            let pos = MOUSE.with(std::cell::Cell::get);
            let modifiers = Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 2,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 2,
                }),
                cx,
            )?;
            Ok(String::new())
        },
    )
}
