use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, AppContext, AsyncApp, MouseMoveEvent, PlatformInput, point, px};
use marklore_core::edit::TextPath;

use super::ActiveWindow;

const IDLE_SECONDS: u64 = 5;
const PRESENT_SETTLE_MS: u64 = 120;
const SWEEP_STEP_MS: u64 = 4;

/// A hidden window has no display clock. Sample the same demand flags as the
/// platform frame loop and draw only when the window requests a frame.
pub(super) async fn idle(any: AnyWindowHandle, cx: &mut AsyncApp) -> String {
    let start = Instant::now();
    let mut frames = 0;
    let mut callbacks = 0;
    while start.elapsed() < Duration::from_secs(IDLE_SECONDS) {
        cx.background_executor().timer(super::STEP_INTERVAL).await;
        let Some((dirty, pending)) = cx.update(|cx| {
            let state = cx.debug_state();
            let frame = &state["windows"].as_array()?.first()?["frame"];
            Some((frame["dirty"].as_bool()?, frame["next_frame_callbacks"].as_u64()?))
        }) else {
            return "motion-idle ERROR no window frame state".into();
        };
        if dirty || pending != 0 {
            cx.update(|cx| super::draw(any, cx));
            frames += 1;
            callbacks += pending;
        }
    }
    format!("motion-idle {:.2}s frames={frames} callbacks={callbacks}", start.elapsed().as_secs_f64())
}

pub(super) async fn present_measure(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> String {
    let (ms, rest) = arg.split_once(' ').unwrap_or((arg, ""));
    let ms: u64 = ms.parse().unwrap_or(300);
    cx.background_executor().timer(Duration::from_millis(PRESENT_SETTLE_MS)).await;
    let _ = crate::smooth_scroll::present_samples();
    crate::trace::reset();
    if let Some(coords) = rest.strip_prefix("sweep ") {
        let nums: Vec<f32> = coords.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        if nums.len() < 4 {
            return format!("present-measure {rest} -> ERROR expected sweep x1 y1 x2 y2");
        }
        let (x1, y1, x2, y2) = (nums[0], nums[1], nums[2], nums[3]);
        let start = Instant::now();
        let dur = Duration::from_millis(ms);
        let mut i = 0u64;
        while start.elapsed() < dur {
            let frac = (start.elapsed().as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
            let t = if frac <= 0.5 { frac * 2.0 } else { (1.0 - frac) * 2.0 };
            let pos = point(px(x1 + (x2 - x1) * t), px(y1 + (y2 - y1) * t));
            let _ = cx.update(|cx| {
                super::send(any, PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Default::default(),
                }), cx)
            });
            i += 1;
            cx.background_executor().timer(Duration::from_millis(SWEEP_STEP_MS)).await;
        }
        let _ = i;
    } else {
        let (sub_cmd, sub_arg) = rest.split_once(' ').unwrap_or((rest, ""));
        let res = cx.update(|cx| super::step(handle, sub_cmd, sub_arg, cx));
        match res {
            None => return format!("present-measure {rest} -> ERROR unknown step {sub_cmd:?}"),
            Some(Err(err)) => return format!("present-measure {rest} -> ERROR {err}"),
            Some(Ok(_)) => {}
        }
        cx.background_executor().timer(Duration::from_millis(ms)).await;
    }
    let samples = crate::smooth_scroll::present_samples();
    let summary = crate::smooth_scroll::present_summary(samples.clone());
    #[cfg(all(windows, feature = "fast"))]
    let (steps, intervals) = {
        let period_ms = crate::motion::refresh_period().as_secs_f64() * 1000.0;
        let mut deltas = Vec::new();
        let mut ivs_ms: Vec<f64> = Vec::new();
        let mut first_gap = true;
        for w in samples.windows(2) {
            if w[0].ok && w[1].ok && w[0].shown_refresh != 0 && w[1].shown_refresh != 0 {
                let dp = w[1].shown_present_count.wrapping_sub(w[0].shown_present_count);
                let dr = w[1].shown_refresh.wrapping_sub(w[0].shown_refresh);
                if dp > 0 {
                    deltas.push(format!("{dp}:{dr}"));
                    if first_gap {
                        first_gap = false;
                    } else {
                        ivs_ms.push((dr as f64 / dp as f64) * period_ms);
                    }
                }
            }
        }
        let iv_summary = if ivs_ms.is_empty() {
            "intervals_ms=none".to_string()
        } else {
            let over = ivs_ms.iter().filter(|&&v| v > 16.7).count();
            ivs_ms.sort_by(f64::total_cmp);
            let n = ivs_ms.len();
            let p50 = ivs_ms[(n * 50) / 100];
            let p95 = ivs_ms[((n - 1) * 95) / 100];
            let max_v = ivs_ms[n - 1];
            format!("intervals_ms(n={n} p50={p50:.2} p95={p95:.2} max={max_v:.2} >16.7ms={over})")
        };
        (deltas.join(","), iv_summary)
    };
    #[cfg(not(all(windows, feature = "fast")))]
    let (steps, intervals) = (String::new(), String::new());
    crate::trace::flush();
    format!("present-measure {rest} -> {summary}; {intervals}; steps(dp:dr)=[{steps}]")
}

/// Samples pixels in the dock header strip to verify the editing toolbar does not paint over a sliding dock.
pub(super) fn dock_header_sample(any: AnyWindowHandle, arg: &str, cx: &mut App) -> Result<String, String> {
    let side = arg.trim();
    if side != "left" && side != "right" {
        return Err(format!("expected left or right, got {side:?}"));
    }
    super::draw(any, cx);
    let (img, vp_w, scale) = cx
        .update_window(any, |_, window, _| {
            let vp = window.viewport_size();
            let scale = window.scale_factor();
            window.render_to_image().map(|img| (img, f32::from(vp.width), scale))
        })
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    let dock_w = crate::shell_style::sidebar::width(vp_w);
    let (x_lo, x_hi) = if side == "right" {
        (vp_w - dock_w + 16.0, vp_w - dock_w + 40.0)
    } else {
        (dock_w - 40.0, dock_w - 16.0)
    };
    let x_range = |lo: f32, hi: f32| {
        let a = ((lo * scale).floor().max(0.0) as u32).min(w.saturating_sub(1));
        let b = ((hi * scale).ceil().max(0.0) as u32).min(w).max(a + 1);
        a..b
    };
    let y_range = |lo: f32, hi: f32| {
        let a = ((lo * scale).floor().max(0.0) as u32).min(h.saturating_sub(1));
        let b = ((hi * scale).ceil().max(0.0) as u32).min(h).max(a + 1);
        a..b
    };
    let xs = x_range(x_lo, x_hi);
    let mean_rgb = |ys: std::ops::Range<u32>| -> [u8; 3] {
        let mut sum = [0u64; 3];
        let mut count = 0u64;
        for y in ys {
            for x in xs.clone() {
                let p = img.get_pixel(x, y).0;
                sum[0] += p[0] as u64;
                sum[1] += p[1] as u64;
                sum[2] += p[2] as u64;
                count += 1;
            }
        }
        [0, 1, 2].map(|c| (sum[c] / count.max(1)) as u8)
    };
    let l1 = |a: [u8; 3], b: [u8; 3]| -> u32 {
        a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32
    };
    let topbar_h = crate::shell_style::layout::TOPBAR_H;
    let tb_top = crate::shell_style::editing_toolbar::TOP;
    let pad_y = crate::shell_style::layout::PANEL_PAD_Y;
    let ref_rgb = mean_rgb(y_range(topbar_h + 1.0, topbar_h + 4.0));
    let bar_rgb = mean_rgb(y_range(topbar_h + tb_top + 1.5, topbar_h + tb_top + 5.5));
    let hdr_rgb = mean_rgb(y_range(topbar_h + pad_y, topbar_h + 40.0));
    let bar_diff = l1(bar_rgb, ref_rgb);
    let mut border_max = 0u32;
    for y in y_range(topbar_h + tb_top - 0.5, topbar_h + tb_top + 1.5) {
        for x in xs.clone() {
            let p = img.get_pixel(x, y).0;
            border_max = border_max.max(l1([p[0], p[1], p[2]], ref_rgb));
        }
    }
    let palette = crate::theme::palette_for(crate::theme::current());
    let line = palette.line.to_rgb();
    let panel = palette.panel.to_rgb();
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let line_l1 = to_u8(line.r).abs_diff(to_u8(panel.r))
        + to_u8(line.g).abs_diff(to_u8(panel.g))
        + to_u8(line.b).abs_diff(to_u8(panel.b));
    if border_max * 2 > line_l1 {
        return Err(format!(
            "toolbar overlapped {side} dock header: ref={ref_rgb:?} bar={bar_rgb:?} hdr={hdr_rgb:?} bar_diff={bar_diff} border_max={border_max}/{line_l1}"
        ));
    }
    Ok(format!(
        "side={side} ref={ref_rgb:?} bar={bar_rgb:?} hdr={hdr_rgb:?} bar_diff={bar_diff} border_max={border_max}/{line_l1}"
    ))
}

/// Captures `count` presented frames (`render_to_image`) spaced `step_ms` apart to `<dir>/fNNNN.png`.
pub(super) async fn record_frames(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> String {
    let mut parts = arg.split_whitespace();
    let Some(dir) = parts.next() else {
        return "record-frames ERROR expected <dir> [count] [step_ms] [start_idx]".into();
    };
    let count: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    let start_idx: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let area = cx.update(|cx| {
        let vb = handle.read(cx).map(|e| e.list.viewport_bounds()).ok()?;
        let s = cx.update_window(any, |_, w, _| w.scale_factor()).ok()?;
        Some((vb, s))
    });
    let mut prev: Option<super::Frame> = None;
    let mut pending_save = Vec::with_capacity(count);
    for i in 0..count {
        cx.background_executor().timer(Duration::from_millis(step_ms)).await;
        cx.update(|cx| super::draw(any, cx));
        let rendered = cx.update(|cx| {
            cx.update_window(any, |_, w, _| w.render_to_image())
                .ok()
                .and_then(Result::ok)
        });
        let Some(img) = rendered else {
            return format!("record-frames ERROR render_to_image failed at frame {i}");
        };
        let cur = super::Frame { w: img.width(), h: img.height(), px: img.into_raw() };
        let info = cx.update(|cx| {
            let ent = handle.entity(cx).ok().cloned();
            let viewer = cx
                .update_window(any, |_, w, cx| {
                    ent.as_ref().and_then(|e| e.read(cx).viewer_state(w))
                })
                .ok()
                .flatten();
            if let Some(vs) = viewer {
                vs
            } else {
                let mut parts = Vec::new();
                if let Ok(ed) = handle.read(cx) {
                    let (offset, _, _) = crate::scrollbar::estimated_metrics(&ed.list);
                    parts.push(format!("offset {:.2}", f32::from(offset)));
                }
                if let Ok(sh) = handle.0.read(cx) {
                    if let Ok(y) = sh.panel_scroll_offset("settings", cx) {
                        parts.push(format!("settings={y:.2}"));
                    }
                    if let Ok(y) = sh.panel_scroll_offset("tree", cx) {
                        parts.push(format!("tree={y:.2}"));
                    }
                    if let Ok(y) = sh.panel_scroll_offset("outline", cx) {
                        parts.push(format!("outline={y:.2}"));
                    }
                    if let Ok(y) = sh.panel_scroll_offset("search", cx) {
                        parts.push(format!("search={y:.2}"));
                    }
                    if let Ok(y) = sh.panel_scroll_offset("breadcrumb", cx) {
                        parts.push(format!("breadcrumb={y:.2}"));
                    }
                }
                parts.join(" ")
            }
        });
        if let (Some(a), Some((vb, s))) = (prev.as_ref(), area) {
            crate::log(&format!("rec {}: {} · {info}", start_idx + i, super::frame_diff(a, &cur, vb, s)));
        } else {
            crate::log(&format!("rec {}: {}x{} · {info}", start_idx + i, cur.w, cur.h));
        }
        if let Some(prev_frame) = prev.replace(cur) {
            pending_save.push((format!("{dir}/f{:04}.png", start_idx + i - 1), prev_frame));
        }
    }
    if let Some(last) = prev {
        pending_save.push((format!("{dir}/f{:04}.png", start_idx + count - 1), last));
    }
    for (out_path, frame) in pending_save {
        if let Some(img) = image::RgbaImage::from_raw(frame.w, frame.h, frame.px)
            && let Err(err) = img.save(&out_path)
        {
            return format!("record-frames ERROR save {out_path}: {err}");
        }
    }
    format!("record-frames {dir} count={count} start={start_idx}")
}

pub(super) fn hover_state(handle: &ActiveWindow, cx: &mut App) -> Result<String, String> {
    let any: AnyWindowHandle = (*handle).into();
    let ed_id = handle.entity(cx)?.entity_id();
    cx.update_window(any, |_, window, cx| crate::motion::hover_overlay_snapshot(ed_id, window, cx))
        .map_err(|e| e.to_string())
}

pub(super) fn set_reduce_motion(arg: &str, cx: &mut App) -> Result<String, String> {
    let on = match arg.trim() {
        "on" | "true" | "1" => true,
        "off" | "false" | "0" => false,
        other => return Err(format!("expected on|off, got {other:?}")),
    };
    cx.set_reduce_motion(on);
    Ok(format!("reduce_motion={on}"))
}

struct FoldSample {
    active: bool,
    anchor_y: f32,
    anchor_h: f32,
    below_y: f32,
    span_h: f32,
    glyph_h: f32,
    code_h: Option<f32>,
}

fn sample_fold(
    handle: &ActiveWindow,
    anchor_block: usize,
    below_block: usize,
    code_idx: Option<usize>,
    cx: &App,
) -> Result<FoldSample, String> {
    let entity = handle.entity(cx)?;
    let ed_id = entity.entity_id();
    let ed = entity.read(cx);
    let active = crate::motion::fold_has_active(ed_id);
    let (anchor_y, anchor_h) = ed
        .list
        .item_span(anchor_block)
        .map(|(y, h)| (f32::from(y), f32::from(h)))
        .ok_or_else(|| format!("anchor block {anchor_block} has no span"))?;
    let below_y = ed
        .list
        .item_span(below_block)
        .map(|(y, _)| f32::from(y))
        .unwrap_or(anchor_y + anchor_h);
    let span_h = below_y - anchor_y;
    let glyph_h = ed
        .painted
        .get(&TextPath::top(below_block))
        .or_else(|| ed.painted.get(&TextPath::top(anchor_block)))
        .or_else(|| {
            ed.painted
                .iter()
                .find(|(p, _)| p.block == anchor_block || p.block == below_block)
                .map(|(_, v)| v)
        })
        .map(|(_, lay)| f32::from(lay.caret_rect(0, false).size.height))
        .unwrap_or_else(|| f32::from(ed.style.size));
    let code_h = code_idx.and_then(|ci| {
        let path = (0..ed.doc.blocks.len())
            .flat_map(|b| ed.doc.places_in(b))
            .filter(|p| ed.doc.is_code(p))
            .nth(ci)?;
        crate::rawdraw::codetoolbar::shot_toolbar(Some(ed_id), &path).map(|s| s.body_height)
    });
    Ok(FoldSample {
        active,
        anchor_y,
        anchor_h,
        below_y,
        span_h,
        glyph_h,
        code_h,
    })
}

pub(super) fn fold_probe(handle: &ActiveWindow, arg: &str, cx: &mut App) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let anchor_block: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("expected <anchor_block> <below_block> [code_idx]")?;
    let below_block: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("expected <anchor_block> <below_block> [code_idx]")?;
    let code_idx: Option<usize> = parts.next().and_then(|s| s.parse().ok());
    let s = sample_fold(handle, anchor_block, below_block, code_idx, cx)?;
    let gap = s.below_y - (s.anchor_y + s.anchor_h);
    let mut out = format!(
        "active={} anchor_y={:.2} anchor_h={:.2} below_y={:.2} span_h={:.2} gap={:.2} glyph_h={:.2}",
        s.active, s.anchor_y, s.anchor_h, s.below_y, s.span_h, gap, s.glyph_h
    );
    if let Some(ch) = s.code_h {
        out.push_str(&format!(" code_h={ch:.2}"));
    }
    Ok(out)
}

pub(super) async fn fold_trace(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let anchor_block: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("expected <anchor_block> <below_block> [frames] [step_ms] [code_idx]")?;
    let below_block: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("expected <anchor_block> <below_block> [frames] [step_ms] [code_idx]")?;
    let frames: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(24);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    let code_idx: Option<usize> = parts.next().and_then(|s| s.parse().ok());

    let mut samples = Vec::with_capacity(frames);
    let mut draw_us = Vec::with_capacity(frames);
    for i in 0..frames {
        if i > 0 {
            cx.background_executor().timer(Duration::from_millis(step_ms)).await;
        }
        let t0 = Instant::now();
        cx.update(|cx| super::draw(any, cx));
        let dt_us = t0.elapsed().as_micros() as u64;
        draw_us.push(dt_us);
        let s = cx.update(|cx| sample_fold(handle, anchor_block, below_block, code_idx, cx))?;
        crate::log(&format!(
            "fold-trace f={i} active={} ay={:.2} ah={:.2} by={:.2} span={:.2} gh={:.2} code_h={:?} draw_us={dt_us}",
            s.active, s.anchor_y, s.anchor_h, s.below_y, s.span_h, s.glyph_h, s.code_h
        ));
        let done = !s.active && i > 0;
        samples.push(s);
        if done {
            break;
        }
    }
    let first = &samples[0];
    let active_frames = samples.iter().filter(|s| s.active).count();
    let anchor_drift = samples
        .iter()
        .map(|s| (s.anchor_y - first.anchor_y).abs())
        .fold(0.0f32, f32::max);
    let glyph_drift = samples
        .iter()
        .map(|s| (s.glyph_h - first.glyph_h).abs())
        .fold(0.0f32, f32::max);
    let below_follow_err = samples
        .iter()
        .map(|s| {
            if let (Some(ch), Some(ch0)) = (s.code_h, first.code_h) {
                ((s.below_y - first.below_y) - (ch - ch0)).abs()
            } else if s.active {
                (s.below_y - (s.anchor_y + s.anchor_h)).abs()
            } else {
                0.0
            }
        })
        .fold(0.0f32, f32::max);
    let h_series: Vec<f32> = samples
        .iter()
        .map(|s| s.code_h.unwrap_or(s.span_h))
        .collect();
    let h0 = h_series[0];
    let h_end = *h_series.last().unwrap();
    let eps = 0.05f32;
    let mono = if h_end > h0 + eps {
        h_series.windows(2).all(|w| w[1] + eps >= w[0])
    } else if h_end + eps < h0 {
        h_series.windows(2).all(|w| w[1] <= w[0] + eps)
    } else {
        true
    };
    let dir = if h_end > h0 + eps {
        "inc"
    } else if h_end + eps < h0 {
        "dec"
    } else {
        "flat"
    };
    draw_us.sort_unstable();
    let n = draw_us.len().max(1);
    let p50 = draw_us[n / 2];
    let p95 = draw_us[((n - 1) * 95) / 100];
    let max_us = *draw_us.last().unwrap_or(&0);
    Ok(format!(
        "frames={} active={} anchor_drift={anchor_drift:.2} mono={} dir={dir} h={h0:.1}->{h_end:.1} below_err={below_follow_err:.2} glyph_drift={glyph_drift:.2} draw_us={p50}/{p95}/{max_us}",
        samples.len(),
        active_frames,
        if mono { "ok" } else { "fail" },
    ))
}

pub(super) fn nav_visible(handle: &ActiveWindow, arg: &str, cx: &mut App) -> Result<String, String> {
    let needle = arg.trim();
    if needle.is_empty() {
        return Err("expected needle text".into());
    }
    let entity = handle.entity(cx)?;
    let ed_id = entity.entity_id();
    let ed = entity.read(cx);
    let view = ed.list.viewport_bounds();
    let (path, byte) = (0..ed.doc.blocks.len())
        .flat_map(|b| ed.doc.places_in(b))
        .find_map(|p| {
            let flat = ed.doc.flat(&p)?;
            flat.text.find(needle).map(|at| (p, at))
        })
        .ok_or_else(|| format!("needle {needle:?} not found in document"))?;
    let fold_active = crate::motion::fold_has_active(ed_id);
    let details_open = !ed.doc.is_folded_away(&path);
    let mut sec_folded = Vec::new();
    if ed.modes.is_read() {
        let map = crate::sectionfold::build_sections(&ed.doc);
        for s in map.chain(path.block) {
            if ed.modes.folds.folded.contains(&map.list[s].key) {
                sec_folded.push(map.list[s].key.clone());
            }
        }
    }
    let code_snap = if ed.doc.is_code(&path) && !ed.editable {
        crate::rawdraw::codetoolbar::shot_toolbar(Some(ed_id), &path)
    } else {
        None
    };
    let code_collapsed = code_snap.as_ref().is_some_and(|s| s.collapsed);
    let (painted, y_top, y_bot) = match ed.painted.get(&path) {
        Some((bounds, lay)) => {
            let span = crate::find::HitSpan::Flat(byte..byte + needle.len());
            if let Some(rect) = lay.span_rects(&span).into_iter().next() {
                let top = f32::from(bounds.origin.y + rect.origin.y);
                let bot = top + f32::from(rect.size.height);
                (true, top, bot)
            } else {
                (true, f32::from(bounds.top()), f32::from(bounds.bottom()))
            }
        }
        None => (false, 0.0, 0.0),
    };
    let vp_top = f32::from(view.top());
    let vp_bot = f32::from(view.bottom());
    let in_vp = painted && y_bot > vp_top && y_top < vp_bot;
    let visible = in_vp && details_open && sec_folded.is_empty() && !code_collapsed;
    Ok(format!(
        "visible={visible} fold_active={fold_active} sec_folded=[{}] details_open={details_open} code_collapsed={code_collapsed} y={y_top:.1}..{y_bot:.1} vp={vp_top:.1}..{vp_bot:.1}",
        sec_folded.join(","),
    ))
}

pub(super) fn outline_key(handle: &ActiveWindow, arg: &str, cx: &mut App) -> Result<String, String> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Err("expected <index_or_label> [key]".into());
    }
    let (target, key) = match trimmed.rsplit_once(' ') {
        Some((lhs, rhs)) if matches!(rhs.trim(), "enter" | "space") => (lhs.trim(), rhs.trim()),
        _ => (trimmed, "enter"),
    };
    let any: AnyWindowHandle = (*handle).into();
    let ov = handle
        .0
        .read(cx)
        .map_err(|e| e.to_string())?
        .outline_view
        .clone();
    let ix = ov
        .read(cx)
        .items()
        .iter()
        .enumerate()
        .find_map(|(i, it)| {
            if target.parse::<usize>().ok() == Some(i) || it.label.contains(target) {
                Some(i)
            } else {
                None
            }
        })
        .ok_or_else(|| format!("outline item {target:?} not found"))?;
    let handled = cx
        .update_window(any, |_, w, cx| {
            ov.update(cx, |v, cx| v.handle_row_key(ix, key, w, cx))
        })
        .map_err(|e| e.to_string())?;
    Ok(format!("ix={ix} key={key} handled={handled}"))
}
