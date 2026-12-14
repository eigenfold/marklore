use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, AsyncApp, EntityInputHandler as _, Pixels, Size, WindowHandle, px, size};

use super::frame_trace::{draw_demand, format_frame_stats, parse_steps_ms, time_draw};
use super::ActiveWindow;
use crate::sectionfold::editor_render_count;
use crate::shell::{Shell, shell_render_count};
use crate::source::source_shape_count;

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "source-type" => {
            let text = if arg.is_empty() { "a" } else { arg };
            let src = handle
                .read(cx)?
                .modes
                .source
                .clone()
                .ok_or_else(|| "no SourceView".to_string())?;
            cx.update_window(any, |_, window, cx| {
                src.update(cx, |s, cx| {
                    s.replace_text_in_range(None, text, window, cx);
                });
            })
            .map_err(|e| e.to_string())?;
            Ok(format!("typed={} bytes", text.len()))
        },
    )
}

pub(super) async fn try_async_step(
    _root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    match cmd {
        "resize-sweep" => Some(resize_sweep(handle, any, arg, cx).await),
        "split-type-trace" => Some(split_type_trace(handle, any, arg, cx).await),
        _ => None,
    }
}

async fn wait_viewport_resize(
    any: AnyWindowHandle,
    before: Size<Pixels>,
    target: Size<Pixels>,
    max_ms: u64,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let poll_ms: u64 = 5;
    let poll = Duration::from_millis(poll_ms);
    let until = Instant::now() + Duration::from_millis(max_ms);
    loop {
        let done = cx.update(|cx| {
            let actual = cx
                .update_window(any, |_, window, _| window.viewport_size())
                .map_err(|e| e.to_string())?;
            Ok::<bool, String>(actual != before || actual == target)
        })?;
        if done || Instant::now() >= until {
            return Ok(());
        }
        cx.background_executor().timer(poll).await;
    }
}

fn parse_resize_args(arg: &str) -> (f32, f32, usize, f32, u64) {
    let parts: Vec<&str> = arg.split_whitespace().collect();
    let start_w = parts.first().and_then(|s| s.parse().ok()).unwrap_or(1097.0);
    let end_w = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(1650.0);
    let steps = parts.get(2).and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(18);
    let height = parts.get(3).and_then(|s| s.parse().ok()).unwrap_or(617.0);
    let step_ms = parts.get(4).and_then(|s| s.parse().ok()).filter(|&m| m > 0).unwrap_or(16);
    (start_w, end_w, steps, height, step_ms)
}

async fn resize_sweep(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (start_w, end_w, steps, height, step_ms) = parse_resize_args(arg);
    let step_dur = Duration::from_millis(step_ms);
    let settle_wait_ms: u64 = 140;
    let settle_dur = Duration::from_millis(settle_wait_ms);
    let target0 = size(px(start_w), px(height));
    let before0 = cx.update(|cx| {
        cx.update_window(any, |_, window, _| {
            let prev = window.viewport_size();
            window.resize(target0);
            prev
        })
        .map_err(|e| e.to_string())
    })?;
    wait_viewport_resize(any, before0, target0, 2000, cx).await?;
    cx.update(|cx| draw_demand(any, cx));
    cx.background_executor().timer(settle_dur).await;
    cx.update(|cx| draw_demand(any, cx));

    let (ed_r0, sh_r0, svg0, font0) = cx.update(|cx| {
        let ed = handle.read(cx)?;
        Ok::<_, String>((
            editor_render_count(),
            shell_render_count(),
            ed.images.read(cx).svg_rasters.1,
            f32::from(ed.style.size),
        ))
    })?;

    let mut draw_ms = Vec::with_capacity(steps * 2 + 4);
    for i in 1..=steps {
        let frac = i as f32 / steps as f32;
        let w = start_w + (end_w - start_w) * frac;
        let target = size(px(w), px(height));
        let before = cx.update(|cx| {
            cx.update_window(any, |_, window, _| {
                let prev = window.viewport_size();
                window.resize(target);
                prev
            })
            .map_err(|e| e.to_string())
        })?;
        wait_viewport_resize(any, before, target, 1000, cx).await?;
        time_draw(any, cx, &mut draw_ms);
        cx.background_executor().timer(step_dur).await;
        time_draw(any, cx, &mut draw_ms);
    }

    let (sweep_ed, sweep_svg) = cx.update(|cx| {
        let ed = handle.read(cx)?;
        Ok::<_, String>((
            editor_render_count().saturating_sub(ed_r0),
            ed.images.read(cx).svg_rasters.1.saturating_sub(svg0),
        ))
    })?;

    cx.background_executor().timer(settle_dur).await;
    time_draw(any, cx, &mut draw_ms);
    time_draw(any, cx, &mut draw_ms);

    let (total_ed, total_sh, total_svg, font1) = cx.update(|cx| {
        let ed = handle.read(cx)?;
        Ok::<_, String>((
            editor_render_count().saturating_sub(ed_r0),
            shell_render_count().saturating_sub(sh_r0),
            ed.images.read(cx).svg_rasters.1.saturating_sub(svg0),
            f32::from(ed.style.size),
        ))
    })?;
    let settle_ed = total_ed.saturating_sub(sweep_ed);

    Ok(format!(
        "{} sweep_ed={sweep_ed} settle_ed={settle_ed} shell_renders={total_sh} svg_rasters={sweep_svg}->{total_svg} font_px={font0:.2}->{font1:.2}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}

async fn split_type_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let (count, step_ms) = parse_steps_ms(arg, 30, 16);
    let step_dur = Duration::from_millis(step_ms);
    let debounce_wait_ms: u64 = 360;

    let src = cx.update(|cx| {
        let ed = handle.read(cx)?;
        let src = ed
            .modes
            .source
            .clone()
            .ok_or_else(|| "no SourceView".to_string())?;
        let focus = src.read(cx).focus.clone();
        cx.update_window(any, |_, window, cx| window.focus(&focus, cx))
            .map_err(|e| e.to_string())?;
        draw_demand(any, cx);
        Ok::<_, String>(src)
    })?;

    let ed_r0 = editor_render_count();
    let sh_r0 = shell_render_count();
    let shapes0 = source_shape_count();
    let mut draw_ms = Vec::with_capacity(count + 4);

    for _ in 0..count {
        cx.update(|cx| {
            cx.update_window(any, |_, window, cx| {
                src.update(cx, |s, cx| {
                    s.replace_text_in_range(None, "a", window, cx);
                });
            })
            .map_err(|e| e.to_string())
        })?;
        time_draw(any, cx, &mut draw_ms);
        cx.background_executor().timer(step_dur).await;
    }

    let type_ed = editor_render_count().saturating_sub(ed_r0);
    let type_sh = shell_render_count().saturating_sub(sh_r0);
    let type_shapes = source_shape_count().saturating_sub(shapes0);

    cx.background_executor()
        .timer(Duration::from_millis(debounce_wait_ms))
        .await;
    time_draw(any, cx, &mut draw_ms);
    time_draw(any, cx, &mut draw_ms);

    let total_ed = editor_render_count().saturating_sub(ed_r0);
    let total_sh = shell_render_count().saturating_sub(sh_r0);
    let debounce_ed = total_ed.saturating_sub(type_ed);
    let needle = "a".repeat(count);
    let synced = cx.update(|cx| {
        let ed = handle.read(cx)?;
        Ok::<bool, String>(ed.doc.save().contains(&needle))
    })?;

    Ok(format!(
        "{} type_ed={type_ed} debounce_ed={debounce_ed} shell_renders={total_sh} type_sh={type_sh} shapes={type_shapes} synced={synced}",
        format_frame_stats(&draw_ms, total_ed)
    ))
}
