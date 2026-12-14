use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, AsyncApp, Pixels, PlatformInput, px};

use crate::log;

use super::{ActiveWindow, capture, draw, send, step};

pub(super) async fn frames(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) {
    // Draws N frames 16 ms apart and checks each against the one
    // before: inside the note view, is it the previous frame moved
    // by a whole number of device pixels? Rows that do not match
    // (drawn elsewhere, jittered, stale) are reported.
    let n: usize = arg.parse().unwrap_or(20);
    let area = cx.update(|cx| {
        let vb = handle.read(cx).map(|e| e.list.viewport_bounds()).ok()?;
        let s = cx.update_window(any, |_, w, _| w.scale_factor()).ok()?;
        Some((vb, s))
    });
    let mut prev: Option<Frame> = None;
    for i in 0..n {
        cx.background_executor().timer(Duration::from_millis(16)).await;
        cx.update(|cx| draw(any, cx));
        let img = cx.update(|cx| cx.update_window(any, |_, w, _| w.render_to_image()).ok().and_then(Result::ok)).map(|i| Frame { w: i.width(), h: i.height(), px: i.into_raw() });
        // Where the list and the thumb are: the offset should
        // only grow while gliding down, and the thumb with it.
        let pos = cx.update(|cx| handle.read(cx).map(|ed| {
            let (offset, content, _) = crate::scrollbar::estimated_metrics(&ed.list);
            let top = ed.list.logical_scroll_top();
            let thumb = ed.scrollbar.snapshot().map_or(-1.0, |(t, _, _, _)| f32::from(t));
            format!("offset {:.2} content {:.0} top {}+{:.2} thumb {:.2}", f32::from(offset), f32::from(content), top.item_ix, f32::from(top.offset_in_item), thumb)
        }).unwrap_or_default());
        if let (Some(a), Some(b), Some((vb, s))) = (prev.as_ref(), img.as_ref(), area) {
            log(&format!("frame {i}: {} · {pos}", frame_diff(a, b, vb, s)));
        } else {
            log(&format!("frame {i}: · {pos}"));
        }
        prev = img;
    }
}

pub(super) async fn hold(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) {
    // `hold <key> <presses> <ms>`: a held key, repeating every
    // `ms` while frames are drawn 16 ms apart; logs each frame's
    // scroll offset and whether a press came before it.
    let mut it = arg.split_whitespace();
    let key = it.next().unwrap_or("down").to_string();
    let presses: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(30);
    let every: u64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(33);
    let start = std::time::Instant::now();
    let (mut sent, mut i) = (0usize, 0usize);
    while sent < presses || i < 30 + presses * every as usize / 16 {
        let mut pressed = false;
        if sent < presses && start.elapsed().as_millis() as u64 >= sent as u64 * every {
            let _ = cx.update(|cx| step(handle, "key", &key, cx));
            sent += 1;
            pressed = true;
        }
        cx.update(|cx| draw(any, cx));
        let pos = cx.update(|cx| handle.read(cx).map(|ed| {
            let (offset, _, _) = crate::scrollbar::estimated_metrics(&ed.list);
            format!("offset {:.2} block {} anim {}", f32::from(offset), ed.caret.path.block, ed.smooth_scroll.is_animating())
        }).unwrap_or_default());
        log(&format!("hold {i}{}: {pos}", if pressed { " key" } else { "" }));
        i += 1;
        cx.background_executor().timer(Duration::from_millis(16)).await;
    }
}

pub(super) async fn frames_rec(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let dir = parts.next().filter(|s| !s.is_empty()).ok_or("expected frames-rec <dir> <count> [ms]")?;
    let count: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .ok_or("expected positive frame count")?;
    let interval_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    let start_idx = std::fs::read_dir(dir)
        .map_err(|e| format!("frames-rec {dir}: {e}"))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name();
            let s = name.to_str()?;
            let num = s.strip_prefix("frame-")?.strip_suffix(".png")?;
            num.parse::<usize>().ok()
        })
        .max()
        .map_or(0, |m| m + 1);

    let mut prev_state: Option<String> = None;
    let mut saved = 0usize;
    for i in 0..count {
        cx.background_executor().timer(Duration::from_millis(interval_ms)).await;
        cx.update(|cx| draw(any, cx));
        let ed_ent = cx.update(|cx| handle.entity(cx).ok().cloned());
        let state = cx.update(|cx| {
            cx.update_window(any, |_, window, cx| {
                let win_active = window.is_window_active();
                ed_ent
                    .as_ref()
                    .map(|e| {
                        let ed = e.read(cx);
                        format!(
                            "bubble={} anchor={} sel={} ed_focus={} b_focus={} picker={} ctx={} painted={} win_active={}",
                            ed.bubble.is_shown(),
                            ed.bubble.anchor.is_some(),
                            ed.sel().is_some(),
                            ed.focus.is_focused(window),
                            ed.bubble.focus.is_focused(window),
                            ed.color_picker.open.is_some(),
                            ed.ctx_menu.is_some(),
                            ed.painted.len(),
                            win_active,
                        )
                    })
                    .unwrap_or_else(|| "no_ed".to_string())
            })
            .unwrap_or_else(|e| format!("no_win={e}"))
        });
        let idx = start_idx + i;
        if prev_state.as_ref() != Some(&state) {
            log(&format!("frames-rec f={idx:04} {state}"));
            prev_state = Some(state);
        }
        let img = cx
            .update(|cx| cx.update_window(any, |_, w, _| w.render_to_image()).ok().and_then(Result::ok))
            .ok_or("render_to_image failed")?;
        let path = std::path::Path::new(dir).join(format!("frame-{idx:04}.png"));
        img.save(&path).map_err(|e| e.to_string())?;
        saved += 1;
    }
    Ok(format!("{saved} frames ({start_idx}..{})", start_idx + saved))
}

pub(super) fn block_y(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut App,
) -> Result<String, String> {
    let mut args = arg.split_whitespace();
    let target = args.next().ok_or("expected first or BLOCK[:LINE]")?;
    let png = args.next();
    if let Some(mode) = args.next() {
        let mode = crate::modes::Mode::parse(mode).ok_or("expected read, edit or source")?;
        handle.update(cx, |ed, w, cx| ed.set_mode(mode, w, cx))?;
    }
    if let Some(png) = png {
        capture(any, png, cx)?;
    } else {
        draw(any, cx);
    }
    let ed = handle.read(cx)?;
    if ed.modes.is_source() { return Ok("source frame".into()); }
    let view = ed.list.viewport_bounds();
    let lines = ed.painted.iter().flat_map(|(path, (bounds, layout))| {
        layout.lines.iter().enumerate().map(move |(i, line)| (path.block, i, bounds.top() + line.top, bounds.top() + line.bottom))
    });
    let hit = if target == "first" {
        lines.filter(|&(_, _, top, bottom)| bottom > view.top() && top < view.bottom())
            .min_by_key(|&(block, i, top, _)| (top, block, i))
    } else {
        let (block, line) = target.split_once(':').unwrap_or((target, "0"));
        let block: usize = block.parse().map_err(|_| "bad block number")?;
        let line: usize = line.parse().map_err(|_| "bad line number")?;
        lines.filter(|&(b, i, _, _)| b == block && i == line).min_by_key(|&(_, _, top, _)| top)
    }.ok_or("line was not painted")?;
    let (block, line, y, _) = hit;
    let (offset, content, view) = crate::scrollbar::estimated_metrics(&ed.list);
    let thumb = ed.scrollbar.snapshot().map_or(-1.0, |(_, _, f, _)| f);
    Ok(format!("{block}:{line} y={:.3} offset={:.3} max={:.3} thumb={thumb:.6} anim={}",
        f32::from(y), f32::from(offset), f32::from((content - view).max(px(0.0))), ed.smooth_scroll.is_animating()))
}

pub(super) fn bench_op(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut App,
) -> Result<String, String> {
    let (count_str, rest) = arg
        .split_once(' ')
        .ok_or_else(|| "expected bench-op <count> <cmd> [arg]".to_string())?;
    let count: usize = count_str
        .parse()
        .map_err(|_| format!("bad bench-op count {count_str:?}"))?;
    let (sub_cmd, sub_arg) = rest.split_once(' ').unwrap_or((rest, ""));
    crate::trace::reset();
    let trace_on = crate::trace::enabled();
    let mut frames = Vec::with_capacity(if trace_on { count } else { 0 });
    for iter in 0..count {
        let c0 = if trace_on { crate::trace::counts() } else { [0; 5] };
        let s0 = if trace_on { crate::trace::span_totals_us() } else { [0; 7] };
        let m0 = if trace_on { crate::trace::miss_counts() } else { [0; 5] };
        let d0 = if trace_on { gpui::scroll_layer_decisions() } else { [0; 3] };
        let t = crate::trace::begin();
        match step(*handle, sub_cmd, sub_arg, cx) {
            Some(res) => {
                res?;
            }
            None => return Err(format!("unknown step {sub_cmd:?}")),
        }
        let t_draw = if trace_on { Some(std::time::Instant::now()) } else { None };
        draw(any, cx);
        if let Some(td) = t_draw
            && let Some(t0) = t
        {
            let total_us = t0.elapsed().as_micros();
            let draw_us = td.elapsed().as_micros();
            let step_us = total_us.saturating_sub(draw_us);
            let s1 = crate::trace::span_totals_us();
            let m1 = crate::trace::miss_counts();
            let d1 = gpui::scroll_layer_decisions();
            let ds: [u64; 7] = std::array::from_fn(|k| s1[k].saturating_sub(s0[k]));
            let dm: [u64; 5] = std::array::from_fn(|k| m1[k].saturating_sub(m0[k]));
            let dd: [u64; 3] = std::array::from_fn(|k| d1[k].saturating_sub(d0[k]));
            frames.push((draw_us, iter, step_us, ds, dm, dd));
            if total_us > 6_000 {
                let c1 = crate::trace::counts();
                crate::trace::log_line(format!(
                    "TRACE slow_iter op={sub_cmd} i={iter} total_us={total_us} step_us={step_us} draw_us={draw_us} layouts={} builds={} places={} raw={} fpaint={} sl=[{},{},{}]",
                    c1[0] - c0[0],
                    c1[1] - c0[1],
                    c1[2] - c0[2],
                    c1[3] - c0[3],
                    c1[4] - c0[4],
                    dd[0],
                    dd[1],
                    dd[2],
                ));
            }
        }
        crate::trace::end(t, "input_to_frame", "");
    }
    if trace_on && !frames.is_empty() {
        frames.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let top_n = (count * 5).div_ceil(100).max(1).min(frames.len());
        for (draw_us, iter, step_us, ds, dm, dd) in frames.into_iter().take(top_n) {
            crate::trace::log_line(format!(
                "TRACE top5_frame op={sub_cmd} i={iter} draw_us={draw_us} step_us={step_us} render_us={} blocks_us={} text_lay_us={} raw_us={} table_us={} fpaint_us={} tbuild_us={} misses=[{},{},{},{},{}] sl=[{},{},{}]",
                ds[0], ds[1], ds[2], ds[3], ds[4], ds[5], ds[6],
                dm[0], dm[1], dm[2], dm[3], dm[4],
                dd[0], dd[1], dd[2],
            ));
        }
    }
    log(&format!("BENCH_OP {count} {sub_cmd}"));
    crate::trace::flush();
    Ok(format!("{count}x {sub_cmd}"))
}

pub(super) async fn find_type_bench(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    use gpui::EntityInputHandler as _;

    let word = arg.trim();
    if word.is_empty() {
        return Err("expected <word> for find-type-bench".into());
    }
    let (ed_entity, input_entity) = cx.update(|cx| {
        let ed_entity = handle.entity(cx)?.clone();
        let input_entity = ed_entity.read(cx).find_input.clone();
        Ok::<_, String>((ed_entity, input_entity))
    })?;
    let mut steps_log = Vec::new();
    let mut cold_ms = 0.0f64;
    let mut all_max_ms = 0.0f64;
    let mut warm_max_ms = 0.0f64;
    let mut warm_sum_ms = 0.0f64;
    let mut warm_n = 0usize;

    let mut record = |label: String,
                      t0: std::time::Instant,
                      t1: std::time::Instant,
                      t2: std::time::Instant,
                      cnt: usize,
                      cap: bool|
     -> Result<(), String> {
        if cnt == 0 {
            return Err(format!("find count remained 0 after {label}"));
        }
        let search_ms = (t1 - t0).as_secs_f64() * 1000.0;
        let draw_ms = (t2 - t1).as_secs_f64() * 1000.0;
        let total_ms = (t2 - t0).as_secs_f64() * 1000.0;
        if steps_log.is_empty() {
            cold_ms = total_ms;
        } else {
            warm_max_ms = warm_max_ms.max(total_ms);
            warm_sum_ms += total_ms;
            warm_n += 1;
        }
        all_max_ms = all_max_ms.max(total_ms);
        steps_log.push(format!(
            "{label}:{total_ms:.2}ms(s={search_ms:.2},d={draw_ms:.2},n={cnt}{})",
            if cap { "+" } else { "" }
        ));
        Ok(())
    };

    let chars: Vec<char> = word.chars().collect();
    for ch in &chars {
        let s = ch.to_string();
        let inp = input_entity.clone();
        let t0 = std::time::Instant::now();
        cx.update(|cx| {
            cx.update_window(any, |_, window, cx| {
                inp.update(cx, |f, cx| f.replace_text_in_range(None, &s, window, cx));
            })
        })
        .map_err(|e| e.to_string())?;
        let t1 = std::time::Instant::now();
        cx.update(|cx| draw(any, cx));
        let t2 = std::time::Instant::now();
        let (cnt, cap) = cx.update(|cx| {
            let ed = ed_entity.read(cx);
            let f = ed.find.as_ref().ok_or("find closed during bench")?;
            Ok::<_, String>((f.count(), f.capped))
        })?;
        record(format!("+{ch}"), t0, t1, t2, cnt, cap)?;
    }
    for _ in 1..chars.len() {
        let inp = input_entity.clone();
        let t0 = std::time::Instant::now();
        cx.update(|cx| {
            cx.update_window(any, |_, window, cx| {
                inp.update(cx, |f, cx| {
                    let len16 = f.text.encode_utf16().count();
                    if len16 > 0 {
                        f.replace_text_in_range(Some((len16 - 1)..len16), "", window, cx);
                    }
                });
            })
        })
        .map_err(|e| e.to_string())?;
        let t1 = std::time::Instant::now();
        cx.update(|cx| draw(any, cx));
        let t2 = std::time::Instant::now();
        let (cnt, cap) = cx.update(|cx| {
            let ed = ed_entity.read(cx);
            let f = ed.find.as_ref().ok_or("find closed during bench")?;
            Ok::<_, String>((f.count(), f.capped))
        })?;
        record("-bs".to_string(), t0, t1, t2, cnt, cap)?;
    }
    let warm_avg_ms = if warm_n > 0 { warm_sum_ms / warm_n as f64 } else { 0.0 };
    Ok(format!(
        "cold={cold_ms:.2}ms warm_avg={warm_avg_ms:.2}ms warm_max={warm_max_ms:.2}ms all_max={all_max_ms:.2}ms [{}]",
        steps_log.join(" ")
    ))
}

pub(super) fn drag_record_step(handle: &ActiveWindow, arg: &str, cx: &mut App) -> Result<String, String> {
    let any: AnyWindowHandle = (*handle).into();
    let parts: Vec<&str> = arg.split_whitespace().collect();
    let [sx0, sy0, sx1, sy1, rest @ ..] = parts.as_slice() else {
        return Err(format!("expected x0 y0 x1 y1 [steps] [out_prefix], got {arg:?}"));
    };
    let (x0, y0, x1, y1): (f32, f32, f32, f32) = (
        sx0.parse().map_err(|_| format!("bad x0 {sx0:?}"))?,
        sy0.parse().map_err(|_| format!("bad y0 {sy0:?}"))?,
        sx1.parse().map_err(|_| format!("bad x1 {sx1:?}"))?,
        sy1.parse().map_err(|_| format!("bad y1 {sy1:?}"))?,
    );
    let (steps, prefix) = match rest.first().and_then(|s| s.parse::<usize>().ok()) {
        Some(n) => (n.max(1), rest.get(1).copied()),
        None => (16usize, rest.first().copied()),
    };
    let left = gpui::MouseButton::Left;
    let modifiers = gpui::Modifiers::default();
    let start = gpui::point(px(x0), px(y0));
    send(
        any,
        PlatformInput::MouseDown(gpui::MouseDownEvent {
            button: left,
            position: start,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    )?;
    draw(any, cx);
    let mut prev_pos = None::<(marklore_core::edit::TextPath, usize)>;
    let mut backward = 0usize;
    let mut root_resets = 0usize;
    let forward_drag = y1 >= y0;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let position = gpui::point(px(x0 + (x1 - x0) * t), px(y0 + (y1 - y0) * t));
        send(
            any,
            PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position,
                pressed_button: Some(left),
                modifiers,
            }),
            cx,
        )?;
        draw(any, cx);
        let cur_pos = {
            let ed = handle.read(cx)?;
            (ed.caret.path.clone(), ed.caret.at)
        };
        if let Some((pp, pat)) = &prev_pos {
            if pp.block == cur_pos.0.block && cur_pos.0.steps.len() < pp.steps.len() && cur_pos.1 == 0 {
                root_resets += 1;
            }
            if (forward_drag && (&cur_pos.0, cur_pos.1) < (pp, *pat))
                || (!forward_drag && (&cur_pos.0, cur_pos.1) > (pp, *pat))
            {
                backward += 1;
            }
        }
        prev_pos = Some(cur_pos);
        if let Some(p) = prefix {
            let _ = capture(any, &format!("{p}_{i:02}.png"), cx)?;
        }
    }
    let end = gpui::point(px(x1), px(y1));
    send(
        any,
        PlatformInput::MouseUp(gpui::MouseUpEvent {
            button: left,
            position: end,
            modifiers,
            click_count: 1,
        }),
        cx,
    )?;
    draw(any, cx);
    Ok(format!("steps={steps} backward={backward} root_resets={root_resets}"))
}

/// `b` against `a` inside `vb` (logical, scale `s`): the whole-device-pixel
/// shift that best maps `a` onto `b` (positive: content moved up), and the
/// rows that still differ after it, as logical y ranges from the view top.
pub(crate) struct Frame {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) px: Vec<u8>,
}

impl Frame {
    fn get(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.w + x) * 4) as usize;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }
}

pub(crate) fn frame_diff(a: &Frame, b: &Frame, vb: gpui::Bounds<Pixels>, s: f32) -> String {
    let (w, h) = (a.w.min(b.w), a.h.min(b.h));
    let x0 = ((f32::from(vb.left()) * s) as u32).min(w);
    // Leave out the scrollbar lane at the right edge: it moves on its own.
    let x1 = ((f32::from(vb.right()) * s) as u32).saturating_sub((16.0 * s) as u32).min(w);
    let y0 = ((f32::from(vb.top()) * s) as u32).min(h);
    let y1 = ((f32::from(vb.bottom()) * s) as u32).min(h);
    if x1 <= x0 || y1 <= y0 {
        return "empty area".into();
    }
    let sig = |img: &Frame, y: u32| -> u64 {
        (x0..x1).step_by(2).map(|x| {
            let p = img.get(x, y);
            (x as u64 + 1) * (p[0] as u64 + p[1] as u64 + p[2] as u64)
        }).sum()
    };
    let sa: Vec<u64> = (y0..y1).map(|y| sig(a, y)).collect();
    let sb: Vec<u64> = (y0..y1).map(|y| sig(b, y)).collect();
    let rows = sa.len() as i64;
    let mut best = (0i64, u64::MAX);
    for shift in -400i64..=400 {
        let mut cost = 0u64;
        let mut count = 0u64;
        for y in 0..rows {
            let ya = y + shift;
            if ya < 0 || ya >= rows {
                continue;
            }
            cost += sa[ya as usize].abs_diff(sb[y as usize]);
            count += 1;
        }
        if count > (rows as u64) / 2 {
            let norm = cost / count;
            if norm < best.1 {
                best = (shift, norm);
            }
        }
    }
    let shift = best.0;
    // Rows of `b` that are not `a`'s row `shift` further down.
    let mut bad: Vec<u32> = Vec::new();
    for y in 0..rows {
        let ya = y + shift;
        if ya < 0 || ya >= rows {
            continue;
        }
        let (ra, rb) = (y0 + ya as u32, y0 + y as u32);
        let differs = (x0..x1).any(|x| {
            let (p, q) = (a.get(x, ra), b.get(x, rb));
            (0..3).map(|c| p[c].abs_diff(q[c]) as u32).sum::<u32>() > 24
        });
        if differs {
            bad.push(y as u32);
        }
    }
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for y in bad.iter().copied() {
        match ranges.last_mut() {
            Some(r) if r.1 + 1 == y => r.1 = y,
            _ => ranges.push((y, y)),
        }
    }
    let shown: Vec<String> = ranges
        .iter()
        .take(6)
        .map(|(a, b)| format!("{:.0}-{:.0}", *a as f32 / s, (*b + 1) as f32 / s))
        .collect();
    format!(
        "shift {:+} dev px ({:+.2} px), {} rows differ{}",
        shift,
        shift as f32 / s,
        bad.len(),
        if shown.is_empty() { String::new() } else { format!(" at {}{}", shown.join(", "), if ranges.len() > 6 { " …" } else { "" }) }
    )
}
