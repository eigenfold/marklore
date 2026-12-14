use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowHandle, point, px,
};

use crate::log;
use crate::shell::Shell;
use super::ActiveWindow;

const SETTLE_MS: u64 = 160;
const POLL_MS: u64 = 1;
const SAMPLE_TIMEOUT_MS: u64 = 300;
const SAMPLES_PER_KIND: usize = 25;
const STAGGER_BASE_MS: u64 = 67;
const STAGGER_MOD_MS: u64 = 17;
const DRAG_SETTLE_MS: u64 = 60;
const WHEEL_SETTLE_MS: u64 = 220;

async fn sleep_ms(cx: &mut AsyncApp, ms: u64) {
    cx.background_executor().timer(Duration::from_millis(ms)).await;
}

async fn sleep_staggered(cx: &mut AsyncApp, base_ms: u64, idx: usize) {
    sleep_ms(cx, base_ms + (idx as u64 % STAGGER_MOD_MS)).await;
}

#[derive(Clone, Copy)]
struct Sample {
    wait_ms: f64,
    draw_ms: f64,
    to_present_ms: f64,
    to_photon_ms: f64,
    refreshes: f64,
    vis_photon_ms: Option<f64>,
    exact: bool,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = ((sorted.len() as f64) * p).floor() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn median(sorted: &[f64]) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) * 0.5
    }
}

fn summarize(kind: &str, samples: &[Sample]) -> String {
    if samples.is_empty() {
        return format!("LATENCY {kind} n=0");
    }
    let mut waits: Vec<f64> = samples.iter().map(|s| s.wait_ms).collect();
    let mut draws: Vec<f64> = samples.iter().map(|s| s.draw_ms).collect();
    let mut presents: Vec<f64> = samples.iter().map(|s| s.to_present_ms).collect();
    let mut photons: Vec<f64> = samples.iter().map(|s| s.to_photon_ms).collect();
    let mut refs: Vec<f64> = samples.iter().map(|s| s.refreshes).collect();
    let mut vis_photons: Vec<f64> = samples.iter().filter_map(|s| s.vis_photon_ms).collect();
    for v in [&mut waits, &mut draws, &mut presents, &mut photons, &mut refs, &mut vis_photons] {
        v.sort_by(|a, b| a.total_cmp(b));
    }
    let exact_count = samples.iter().filter(|s| s.exact).count();
    let vis_part = if vis_photons.is_empty() {
        String::new()
    } else {
        format!(
            " vis_photon_p50={:.2} vis_photon_p95={:.2}",
            median(&vis_photons),
            percentile(&vis_photons, 0.95)
        )
    };
    format!(
        "LATENCY {kind} n={} exact={exact_count} wait_p50={:.2} wait_p95={:.2} draw_p50={:.2} draw_p95={:.2} present_p50={:.2} present_p95={:.2} photon_p50={:.2} photon_p95={:.2} ref_p50={:.2} ref_p95={:.2}{vis_part}",
        samples.len(),
        median(&waits),
        percentile(&waits, 0.95),
        median(&draws),
        percentile(&draws, 0.95),
        median(&presents),
        percentile(&presents, 0.95),
        median(&photons),
        percentile(&photons, 0.95),
        median(&refs),
        percentile(&refs, 0.95),
    )
}

#[cfg(all(windows, feature = "fast"))]
async fn measure_one(
    cx: &mut AsyncApp,
    label: &str,
    track_tint: bool,
    dispatch: impl FnOnce(&mut App) -> Result<(), String>,
) -> Result<Sample, String> {
    use gpui_fast_windows::present_stats;

    let _ = present_stats::take_timings();
    let before = present_stats::poll_live_stats()
        .ok_or_else(|| "live swap chain stats unavailable (window not visible?)".to_string())?;
    let period_ms = present_stats::dwm_timing()
        .filter(|t| t.refresh_period_qpc > 0)
        .map(|t| present_stats::qpc_to_ms(t.refresh_period_qpc))
        .unwrap_or(16.6667);

    let tint_before = if track_tint { crate::motion::last_tint_change_qpc() } else { 0 };
    let t_input = present_stats::qpc_now();
    present_stats::note_input(t_input, 0);
    cx.update(dispatch)?;

    let deadline = Instant::now() + Duration::from_millis(SAMPLE_TIMEOUT_MS);
    let mut presented = None;
    let mut vis_present = None;
    let mut first_sync_qpc = None;
    let mut vis_sync_qpc = None;
    let mut exact = true;

    while Instant::now() < deadline {
        for timing in present_stats::take_timings() {
            if timing.present_count > before.last_present_count {
                if presented.is_none() {
                    presented = Some(timing);
                }
                if track_tint && vis_present.is_none() && crate::motion::last_tint_change_qpc() > tint_before {
                    vis_present = Some(timing);
                }
            }
        }
        if let Some(live) = present_stats::poll_live_stats()
            && live.ok
            && live.sync_qpc > 0
        {
            if let Some(first) = presented
                && first_sync_qpc.is_none()
                && live.shown_present_count >= first.present_count
            {
                if live.shown_present_count > first.present_count {
                    exact = false;
                }
                first_sync_qpc = Some(live.sync_qpc);
            }
            if let Some(vp) = vis_present
                && vis_sync_qpc.is_none()
                && live.shown_present_count >= vp.present_count
            {
                vis_sync_qpc = Some(live.sync_qpc);
            }
        }
        if first_sync_qpc.is_some() && (!track_tint || vis_sync_qpc.is_some()) {
            break;
        }
        sleep_ms(cx, POLL_MS).await;
    }

    let first = presented.ok_or_else(|| format!("{label}: timed out waiting for present"))?;
    let sync_qpc = first_sync_qpc.ok_or_else(|| format!("{label}: timed out waiting for DXGI SyncQPCTime"))?;
    let to_photon_ms = present_stats::qpc_to_ms(sync_qpc - t_input).max(0.0);
    let vis_photon_ms = vis_sync_qpc.map(|q| present_stats::qpc_to_ms(q - t_input).max(0.0));
    Ok(Sample {
        wait_ms: present_stats::qpc_to_ms(first.frame_begin_qpc - t_input).max(0.0),
        draw_ms: present_stats::qpc_to_ms(first.present_end_qpc - first.frame_begin_qpc).max(0.0),
        to_present_ms: present_stats::qpc_to_ms(first.present_end_qpc - t_input).max(0.0),
        to_photon_ms,
        refreshes: to_photon_ms / period_ms,
        vis_photon_ms,
        exact,
    })
}

fn editor_drag_points(handle: &ActiveWindow, min_points: usize, cx: &App) -> Result<Vec<Point<Pixels>>, String> {
    let ed = handle.read(cx).map_err(|e| e.to_string())?;
    let (bounds, lay) = ed
        .painted
        .iter()
        .max_by_key(|(_, (_, l))| l.flat.text.len())
        .map(|(_, v)| v)
        .ok_or_else(|| "no painted text block".to_string())?;
    let text = &lay.flat.text;
    let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    offsets.push(text.len());
    if offsets.len() < min_points + 2 {
        return Err(format!("paragraph too short ({} chars) for {min_points} drag points", offsets.len()));
    }
    let step = (offsets.len() - 1) / (min_points + 1);
    let step = step.max(1);
    let mut pts = Vec::with_capacity(min_points + 1);
    for i in 0..=min_points {
        let idx = (i * step).min(offsets.len() - 1);
        let r = lay.caret_rect(offsets[idx], false);
        pts.push(bounds.origin + r.origin + point(px(1.0), r.size.height * 0.5));
    }
    Ok(pts)
}

#[cfg(all(windows, feature = "fast"))]
async fn wait_scroll_settled(handle: &ActiveWindow, cx: &mut AsyncApp) {
    let deadline = Instant::now() + Duration::from_millis(SAMPLE_TIMEOUT_MS * 2);
    while Instant::now() < deadline {
        let anim = cx.update(|cx| handle.read(cx).is_ok_and(|ed| ed.smooth_scroll.is_animating()));
        if !anim {
            break;
        }
        sleep_ms(cx, POLL_MS).await;
    }
}

#[cfg(all(windows, feature = "fast"))]
pub(super) async fn measure(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    use gpui_fast_windows::present_stats;

    let count: usize = arg.trim().parse().ok().filter(|&n| n > 0).unwrap_or(SAMPLES_PER_KIND);
    present_stats::set_live_tracking(true);
    let result = measure_all(root, handle, any, count, cx).await;
    present_stats::set_live_tracking(false);
    result
}

#[cfg(not(all(windows, feature = "fast")))]
pub(super) async fn measure(
    _root: WindowHandle<Shell>,
    _handle: ActiveWindow,
    _any: AnyWindowHandle,
    _arg: &str,
    _cx: &mut AsyncApp,
) -> Result<String, String> {
    Err("latency-measure requires windows + fast feature".into())
}

#[cfg(all(windows, feature = "fast"))]
async fn measure_all(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    count: usize,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    sleep_ms(cx, SETTLE_MS).await;
    let _ = cx.update(|cx| super::step(handle, "mode", "edit", cx));
    sleep_ms(cx, SETTLE_MS).await;
    let _ = cx.update(|cx| {
        let _ = super::step(handle, "caret-after", "First paragraph", cx);
        super::draw(any, cx);
    });
    sleep_ms(cx, SETTLE_MS).await;

    let mut lines = Vec::new();
    let drag_pts = cx.update(|cx| editor_drag_points(&handle, count, cx))?;
    let pt_start = drag_pts[0];
    let pt_mid = drag_pts[drag_pts.len() / 2];
    let pt_end = *drag_pts.last().unwrap();

    // 1. Typing a key press.
    let mut type_samples = Vec::with_capacity(count);
    for i in 0..count {
        let s = measure_one(cx, "type", false, |cx| {
            super::step(handle, "type", "a", cx)
                .ok_or_else(|| "missing type step".to_string())??;
            Ok(())
        })
        .await?;
        type_samples.push(s);
        sleep_staggered(cx, STAGGER_BASE_MS, i).await;
    }
    let line = summarize("type", &type_samples);
    log(&line);
    lines.push(line);

    // 2. Arrow-key caret move.
    let mut arrow_samples = Vec::with_capacity(count);
    for i in 0..count {
        let key = if i % 2 == 0 { "left" } else { "right" };
        let k = Keystroke::parse(key).map_err(|e| e.to_string())?;
        let s = measure_one(cx, "arrow", false, move |cx| {
            cx.update_window(any, |_, window, cx| {
                let _ = window.dispatch_keystroke(k, cx);
            })
            .map_err(|e| e.to_string())
        })
        .await?;
        arrow_samples.push(s);
        sleep_staggered(cx, STAGGER_BASE_MS, i).await;
    }
    let line = summarize("arrow", &arrow_samples);
    log(&line);
    lines.push(line);

    // 3. Mouse click placing the caret.
    let mut click_samples = Vec::with_capacity(count);
    for i in 0..count {
        let pos = if i % 2 == 0 { pt_start } else { pt_mid };
        let s = measure_one(cx, "click", false, move |cx| {
            super::send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            super::send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )?;
            Ok(())
        })
        .await?;
        click_samples.push(s);
        sleep_staggered(cx, STAGGER_BASE_MS, i).await;
    }
    let line = summarize("click", &click_samples);
    log(&line);
    lines.push(line);

    // 4. Drag-selecting across distinct characters in the paragraph.
    cx.update(|cx| {
        super::send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: pt_start,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )
    })?;
    sleep_ms(cx, DRAG_SETTLE_MS).await;
    let mut drag_samples = Vec::with_capacity(count);
    for i in 0..count {
        let pos = drag_pts[i + 1];
        let s = measure_one(cx, "drag", false, move |cx| {
            super::send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            Ok(())
        })
        .await?;
        drag_samples.push(s);
        sleep_staggered(cx, STAGGER_BASE_MS, i).await;
    }
    cx.update(|cx| {
        super::send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: pt_end,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        )
    })?;
    sleep_ms(cx, DRAG_SETTLE_MS).await;
    let line = summarize("drag", &drag_samples);
    log(&line);
    lines.push(line);

    // 5. Wheel scrolling (scroll down first so we are away from scroll bounds).
    let vp_center = cx.update(|cx| {
        handle.read(cx).map(|ed| ed.list.viewport_bounds().center()).map_err(|e| e.to_string())
    })?;
    cx.update(|cx| {
        super::send(
            any,
            PlatformInput::Scroll(ScrollEvent {
                position: vp_center,
                delta: ScrollDelta::Lines(point(0.0, -6.0)),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }),
            cx,
        )
    })?;
    wait_scroll_settled(&handle, cx).await;
    sleep_ms(cx, WHEEL_SETTLE_MS).await;

    let mut wheel_samples = Vec::with_capacity(count);
    for i in 0..count {
        let dy = if i % 2 == 0 { -2.0 } else { 2.0 };
        let _ = gpui_fast_windows::present_stats::take();
        let s = measure_one(cx, "wheel", false, move |cx| {
            super::send(
                any,
                PlatformInput::Scroll(ScrollEvent {
                    position: vp_center,
                    delta: ScrollDelta::Lines(point(0.0, dy)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            )?;
            Ok(())
        })
        .await?;
        wait_scroll_settled(&handle, cx).await;
        if i == 0 {
            let samples = gpui_fast_windows::present_stats::take();
            let summary = crate::smooth_scroll::present_summary(samples);
            log(&format!("WHEEL_GLIDE_0 {summary}"));
        }
        wheel_samples.push(s);
        sleep_staggered(cx, WHEEL_SETTLE_MS, i).await;
    }
    let line = summarize("wheel", &wheel_samples);
    log(&line);
    lines.push(line);

    // 6 & 7. Hovering and pressing a toolbar button (fullscreen control button).
    let btn_center = cx.update(|cx| {
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let b = shell.win_chrome.bounds.borrow();
        let rect = b
            .fullscreen_btn
            .or(b.min_btn)
            .ok_or_else(|| "window control bounds unavailable".to_string())?;
        Ok::<Point<Pixels>, String>(rect.center())
    })?;
    let off_btn = point(px(12.0), px(120.0));

    let mut hover_samples = Vec::with_capacity(count);
    let mut press_samples = Vec::with_capacity(count);
    for i in 0..count {
        cx.update(|cx| {
            super::send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: off_btn,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )
        })?;
        sleep_ms(cx, SETTLE_MS).await;

        let hs = measure_one(cx, "hover", true, move |cx| {
            super::send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: btn_center,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            Ok(())
        })
        .await?;
        hover_samples.push(hs);
        sleep_ms(cx, SETTLE_MS).await;

        let ps = measure_one(cx, "press", true, move |cx| {
            super::send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: btn_center,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            Ok(())
        })
        .await?;
        press_samples.push(ps);
        sleep_ms(cx, DRAG_SETTLE_MS).await;
        cx.update(|cx| {
            super::send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: off_btn,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        })?;
        sleep_staggered(cx, STAGGER_BASE_MS, i).await;
    }
    let hover_line = summarize("hover", &hover_samples);
    let press_line = summarize("press", &press_samples);
    log(&hover_line);
    log(&press_line);
    lines.push(hover_line);
    lines.push(press_line);

    Ok(format!("{} kinds measured (n={count})", lines.len()))
}
