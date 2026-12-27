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

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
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
    let result = match arg.trim() {
        "drag" => continuous_drag(handle, any, DragOver::Text, cx).await,
        "drag-source" => continuous_drag(handle, any, DragOver::Source, cx).await,
        "drag-table" => continuous_drag(handle, any, DragOver::Table, cx).await,
        _ => measure_all(root, handle, any, count, cx).await,
    };
    present_stats::set_live_tracking(false);
    result
}

/// What a measured drag goes over.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragOver {
    Text,
    Source,
    /// The cells of a table: inside one of them, or from the first to the last.
    Table,
}

// Use visible, single-line paragraphs or cells so interpolation stays over text
// and does not exercise edge scrolling. Re-read after each previous release.
#[cfg(windows)]
fn drag_span(handle: ActiveWindow, over: DragOver, across: bool, cx: &App) -> Result<(Point<Pixels>, Point<Pixels>), String> {
    let ed = handle.read(cx)?;
    let mut spans = Vec::new();
    if over == DragOver::Source {
        let src = ed.modes.source.as_ref().ok_or("no Source view")?.read(cx);
        let view = src.list.viewport_bounds();
        let painted = src.painted.get(src.edit_revision()).ok_or("stale Source layout")?;
        for &ix in painted.keys() {
            let r = src.buf.line_range(ix);
            if r.len() >= 16
                && let (Some(a), Some(b)) = (src.point_for_offset(r.start), src.point_for_offset(r.end))
                && a.y == b.y && view.contains(&a) && view.contains(&b)
            {
                spans.push(((ix, None), a, b));
            }
        }
    } else {
        let view = ed.effective_drag_viewport();
        for (path, (bounds, lay)) in &ed.painted {
            let in_table = over == DragOver::Table;
            if !path.steps.is_empty() || path.cell.is_some() != in_table || lay.flat.text.len() < 16 {
                continue;
            }
            let at = |offset| {
                let r = lay.caret_rect(offset, false);
                bounds.origin + r.origin + point(px(1.0), r.size.height * 0.5)
            };
            let (a, b) = (at(0), at(lay.flat.text.len()));
            if a.y == b.y && view.contains(&a) && view.contains(&b) {
                spans.push(((path.block, path.cell), a, b));
            }
        }
    }
    spans.sort_by_key(|s| s.0);
    if spans.len() < 3 {
        return Err("need three visible single-line paragraphs or cells of at least 16 bytes".into());
    }
    Ok((spans[0].1, spans[if across { spans.len() - 1 } else { 0 }].2))
}

#[cfg(windows)]
async fn continuous_drag(handle: ActiveWindow, any: AnyWindowHandle, over: DragOver, cx: &mut AsyncApp) -> Result<String, String> {
    use gpui_fast_windows::present_stats::{qpc_now, qpc_to_ms, take_timings};

    fn distribution(name: &str, values: &mut [f64]) -> String {
        values.sort_by(f64::total_cmp);
        format!("{name}_ms_p50={:.4} {name}_ms_p95={:.4} {name}_ms_max={:.4}",
            median(values), percentile(values, 0.95), values[values.len() - 1])
    }

    for hz in [125usize, 1000] {
        for across in [false, true] {
            sleep_ms(cx, SETTLE_MS).await;
            let (a, b) = cx.update(|cx| drag_span(handle, over, across, cx))?;
            let kind = if across { "across" } else { "within" };
            let label = format!("LATENCY drag {kind} over={over:?} hz={hz}");
            cx.update(|cx| super::send(any, PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left, position: a, modifiers: Modifiers::default(),
                click_count: 1, first_mouse: false,
            }), cx))?;
            sleep_ms(cx, DRAG_SETTLE_MS).await;
            let mut sent = Vec::with_capacity(2 * hz);
            let mut handlers = Vec::with_capacity(2 * hz);
            let mut late = Vec::with_capacity(2 * hz);
            let mut pos = a;
            let mut selected = false;
            let _ = take_timings();
            let start = Instant::now();
            // Absolute deadlines: a busy UI thread dispatches the overdue moves
            // in order, without adding another timer interval after each one.
            for i in 0..2 * hz {
                let due = Duration::from_micros((i * 1_000_000 / hz) as u64);
                if let Some(delay) = due.checked_sub(start.elapsed()) {
                    cx.background_executor().timer(delay).await;
                }
                let t = 1.0 - ((i % hz) as f32 * 2.0 / hz as f32 - 1.0).abs();
                pos = point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                late.push(start.elapsed().saturating_sub(due).as_secs_f64() * 1000.0);
                let input = qpc_now();
                cx.update(|cx| super::send(any, PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default(),
                }), cx))?;
                handlers.push(qpc_to_ms(qpc_now() - input));
                sent.push(input);
                if i % hz == hz / 2 {
                    selected |= cx.update(|cx| handle.read(cx).is_ok_and(|ed| {
                        match over {
                            DragOver::Source => ed.modes.source.as_ref().is_some_and(|s| s.read(cx).buf.has_sel()),
                            DragOver::Text => ed.sel().is_some(),
                            DragOver::Table => ed.sel().is_some() || ed.live_cell_sel().is_some(),
                        }
                    }));
                }
            }
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            sleep_ms(cx, DRAG_SETTLE_MS).await;
            let frames = take_timings();
            cx.update(|cx| super::send(any, PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1,
            }), cx))?;
            // UI dispatch cannot interleave with drawing. Both synchronous and
            // pre-draw selection use the last dispatch before frame begin.
            // FrameTiming.input_qpc latches the *first* input, not the last.
            let mut ages = Vec::new();
            let mut scheduled = Vec::new();
            let mut draws = Vec::new();
            let mut shown = Vec::new();
            for (ix, f) in frames.iter().enumerate() {
                let n = sent.partition_point(|&q| q <= f.frame_begin_qpc);
                if n == 0 { continue; }
                let age = qpc_to_ms(f.present_end_qpc - sent[n - 1]);
                ages.push(age);
                scheduled.push(age + late[n - 1]);
                draws.push(qpc_to_ms(f.present_end_qpc - f.frame_begin_qpc));
                // Never attribute a later displayed frame's SyncQPCTime to a
                // skipped one. Some drivers don't supply display statistics.
                let display = frames[ix..].iter().find(|s| {
                    s.stats_ok && s.shown_present_count == f.present_count && s.sync_qpc >= f.present_begin_qpc
                }).map(|s| qpc_to_ms(s.sync_qpc - sent[n - 1]));
                if let Some(ms) = display { shown.push(ms); }
                log(&format!("{label} present={} move={n} age_ms={age:.4} shown_ms={display:?}", f.present_count));
                if n == sent.len() { break; }
            }
            if ages.is_empty() || !selected {
                return Err(format!("{label}: frames={} observed_selection={selected}", ages.len()));
            }
            let times = handlers.iter().map(|ms| format!("{ms:.4}")).collect::<Vec<_>>().join(",");
            log(&format!("{label} handler_ms_by_move={times}"));
            let display = if shown.is_empty() { String::new() } else { distribution("shown", &mut shown) };
            log(&format!("{label} frames={} moves={} elapsed_ms={elapsed:.2} {} {} {} {} {} exact={} {display}",
                ages.len(), sent.len(), distribution("age", &mut ages),
                distribution("scheduled_age", &mut scheduled), distribution("handler", &mut handlers),
                distribution("late", &mut late), distribution("draw", &mut draws), shown.len()));
        }
    }
    Ok("continuous drag complete".into())
}

#[cfg(not(windows))]
pub(super) async fn measure(
    _root: WindowHandle<Shell>,
    _handle: ActiveWindow,
    _any: AnyWindowHandle,
    _arg: &str,
    _cx: &mut AsyncApp,
) -> Result<String, String> {
    Err("latency-measure requires windows".into())
}

#[cfg(windows)]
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
