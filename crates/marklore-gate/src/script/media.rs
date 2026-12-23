use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, AsyncApp, Bounds, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, point, px};
use crate::editor::Editor;
use marklore_core::edit::TextPath;
use super::{ActiveWindow, capture, draw, send};
use super::mouse::MOUSE;

const FRAME_STEP: Duration = Duration::new(0, 16_000_000);

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "svg-stats" => {
            let ed = handle.read(cx)?;
            let img_store = ed.images.read(cx);
            let (done, started) = img_store.svg_rasters;
            let mut thrash = img_store.thrash_count();
            if let Some(pk) = ed.note_peek()
                && let Some(pv) = pk.read(cx).images()
            {
                thrash += pv.read(cx).thrash_count();
            }
            Ok(format!("bitmaps {done}/{started} thrash {thrash}"))
        },
        "image-state" => handle.read(cx).map(|ed| ed.image_layout_state()).map_err(|e| e.to_string()),
        "image-grant" => handle
            .update(cx, |ed, window, cx| ed.script_image_grant(arg, window, cx))
            .map_err(|e| e.to_string())?
            .map(|()| String::new()),
        "image-retry" => handle
            .update(cx, |ed, _, cx| format!("files={}", ed.retry_failed_images(cx)))
            .map_err(|e| e.to_string()),
        "image-copy" => {
            let (from, to) = arg.split_once(" | ").ok_or("expected <from> | <to>")?;
            let bytes = std::fs::copy(from, to).map_err(|e| e.to_string())?;
            Ok(format!("bytes={bytes}"))
        },
        "image-click" | "image-drag" | "image-bar" => image_step(*handle, cmd, arg, cx),
        "images-state" => handle
            .read(cx)
            .map(|ed| {
                let (loaded, loading, evicted, failed, bytes) = ed.images.read(cx).stats();
                format!("loaded={loaded} loading={loading} evicted={evicted} failed={failed} bytes={bytes}")
            })
            .map_err(|e| e.to_string()),
        "image-layout-geometry" => handle.read(cx).map(|ed| ed.image_layout_geometry()).map_err(|e| e.to_string()),
        "diagram-svg" => {
            // `diagram-svg 1 16 out.svg`: Ondine's SVG at 16 px (and out.svg.resolved.svg).
            let mut it = arg.split_whitespace();
            let (n, font, out) = (it.next().unwrap_or(""), it.next().unwrap_or("16"), it.collect::<Vec<_>>().join(" "));
            let ed = handle.read(cx)?;
            let n: usize = n.parse().map_err(|_| format!("bad diagram number {n:?}"))?;
            let path = ed.diagram_paths().get(n.wrapping_sub(1)).cloned().ok_or_else(|| format!("no diagram {n}"))?;
            let Some(marklore_core::Block::Raw { source, .. }) = ed.doc.node(&path) else { return Err("not a raw block".into()) };
            let (raw, resolved) = crate::diagram_view::electron_svgs(source, font.parse().map_err(|_| "bad font size")?)?;
            std::fs::write(&out, &raw).map_err(|e| e.to_string())?;
            std::fs::write(format!("{out}.resolved.svg"), &resolved).map_err(|e| e.to_string())?;
            Ok(format!("{} bytes", raw.len()))
        },
        "diagram-source" => {
            let path = diagram_path(handle.read(cx)?, arg)?;
            handle.update(cx, |ed, window, cx| ed.open_diagram_source(&path, window, cx))?;
            draw(any, cx);
            Ok(String::new())
        },
        "diagram-top" => {
            // The paragraph before it at the top of the view.
            let path = diagram_path(handle.read(cx)?, arg)?;
            handle.update(cx, |ed, _, cx| {
                ed.list.scroll_to(gpui::ListOffset { item_ix: path.block.saturating_sub(1), offset_in_item: px(0.0) });
                cx.notify();
            })?;
            Ok(String::new())
        },
        "hover-diagram" | "click-diagram" => {
            let (ed_id, path) = {
                let ent = handle.entity(cx)?;
                let ed = ent.read(cx);
                (ent.entity_id(), diagram_path(ed, arg)?)
            };
            let position = if cmd == "hover-diagram" {
                let doc_rev = handle.read(cx)?.doc_rev();
                crate::diagram_view::frame_bounds(ed_id, doc_rev, &path).ok_or("the diagram is not on screen")?.center()
            } else {
                let doc_rev = handle.read(cx)?.doc_rev();
                if crate::diagram_view::frame_bounds(ed_id, doc_rev, &path).is_none() {
                    handle.update(cx, |ed, _, cx| {
                        ed.list.scroll_to_reveal_item(path.block);
                        cx.notify();
                    })?;
                    draw(any, cx);
                }
                super::mouse::ensure_click_visible(handle, any, cx, |ed| {
                    let b = crate::diagram_view::frame_bounds(ed_id, ed.doc_rev(), &path)
                        .ok_or("the diagram is not on screen")?;
                    Ok((b.center(), b.top(), b.bottom()))
                })?
            };
            MOUSE.with(|m| m.set(position));
            let modifiers = Modifiers::default();
            if cmd == "hover-diagram" {
                return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
            }
            send(any, PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers, click_count: 1 }), cx)
        },
        "viewer-zoom" => {
            let pct: f32 = arg.trim().parse().map_err(|_| format!("bad zoom {arg:?}"))?;
            handle.update(cx, |ed, window, cx| ed.viewer_zoom_to(pct / 100.0, None, window, cx))?;
            Ok(String::new())
        },
        "viewer-reset" => handle.update(cx, |ed, window, cx| ed.viewer_reset(window, cx)).map(|_| String::new()),
        "viewer-close" => handle.update(cx, |ed, window, cx| ed.close_diagram_viewer(window, cx)).map(|_| String::new()),
        "viewer-state" => handle.update(cx, |ed, window, _| ed.viewer_state(window).unwrap_or_else(|| "closed".into())),
        "diagram-stats" => {
            let s = crate::diagram_view::stats();
            Ok(format!(
                "compiles {} ({} us) bitmaps {}/{} ({} us) cached draws {} disk_hits 0 thrash {}",
                s.compiles, s.compile_us, s.rasters_done, s.rasters_started, s.raster_us, s.raster_hits, s.thrash
            ))
        },
        "diagram-paint-state" => {
            let (ed_id, doc_rev) = {
                let ent = handle.entity(cx)?;
                (ent.entity_id(), ent.read(cx).doc_rev())
            };
            let (_, _, snap) = crate::diagram_view::paint_frame_snapshot(ed_id, doc_rev);
            let pending = crate::diagram_view::pending_count();
            let editors = crate::diagram_view::tracked_editor_count();
            let tops = painted_tops(handle, cx);
            let diagrams: Vec<String> = snap
                .iter()
                .map(|(p, painted, _, r)| {
                    format!(
                        "{}:{}:{:.1},{:.1}x{:.1}",
                        format_path(p),
                        if *painted { "painted" } else { "placeholder" },
                        f32::from(r.origin.y),
                        f32::from(r.size.width),
                        f32::from(r.size.height)
                    )
                })
                .collect();
            let blocks: Vec<String> = tops.into_iter().map(|(b, y)| format!("{b}@{y:.1}")).collect();
            Ok(format!("pending={pending} editors={editors} diagrams=[{}] blocks=[{}]", diagrams.join(","), blocks.join(",")))
        },
        "media-resolution" => {
            const CAP: i32 = crate::images::raster_cache::MAX_GPU_TEXTURE_DIM as i32;
            let cap_dims = |dw: i32, dh: i32| -> (i32, i32) {
                let max_side = dw.max(dh);
                if max_side > CAP {
                    let s = CAP as f32 / max_side as f32;
                    ((dw as f32 * s).round().max(1.0) as i32, (dh as f32 * s).round().max(1.0) as i32)
                } else {
                    (dw, dh)
                }
            };
            let (ed_id, doc_rev, mut img_records) = {
                let ent = handle.entity(cx)?;
                let ed = ent.read(cx);
                let mut recs = ed.images.read(cx).resolution_records();
                if let Some(pk) = ed.note_peek() {
                    let pk = pk.read(cx);
                    if pk.is_visible()
                        && let Some(pv) = pk.images()
                    {
                        recs.extend(pv.read(cx).resolution_records());
                    }
                }
                (ent.entity_id(), ed.doc_rev(), recs)
            };
            let diag_snap = crate::diagram_view::paint_resolution_snapshot(ed_id, doc_rev);
            let mut failures = Vec::new();
            let mut diag_count = 0usize;
            let mut max_diag_w = 0i32;
            for (path, painted, exact, (dw, dh), bmp) in diag_snap {
                if !painted || !exact || dw <= 0 || dh <= 0 {
                    continue;
                }
                diag_count += 1;
                let (exp_w, exp_h) = cap_dims(dw, dh);
                match bmp {
                    Some((bw, bh)) => {
                        max_diag_w = max_diag_w.max(bw);
                        if bw + 1 < exp_w || bh + 1 < exp_h {
                            failures.push(format!(
                                "diagram {}: bmp {}x{} < expected {}x{} (disp {}x{})",
                                format_path(&path), bw, bh, exp_w, exp_h, dw, dh
                            ));
                        }
                    }
                    None => failures.push(format!("diagram {}: missing bitmap", format_path(&path))),
                }
            }
            let mut img_count = 0usize;
            let mut max_img_dim = 0i32;
            for rec in img_records.drain(..) {
                if rec.upgrading || rec.displayed_dev.0 <= 0 || rec.displayed_dev.1 <= 0 {
                    continue;
                }
                img_count += 1;
                let (dw, dh) = cap_dims(rec.displayed_dev.0, rec.displayed_dev.1);
                let (exp_w, exp_h) = match rec.natural_px {
                    Some((nw, nh)) => (dw.min(nw.min(CAP)), dh.min(nh.min(CAP))),
                    None => (dw, dh),
                };
                let (bw, bh) = rec.bitmap_px;
                max_img_dim = max_img_dim.max(bw.max(bh));
                if bw + 1 < exp_w || bh + 1 < exp_h {
                    failures.push(format!(
                        "{} b{}: bmp {}x{} < expected {}x{} (disp {}x{} nat={:?})",
                        rec.kind, rec.block, bw, bh, exp_w, exp_h,
                        rec.displayed_dev.0, rec.displayed_dev.1, rec.natural_px
                    ));
                }
            }
            if failures.is_empty() {
                Ok(format!(
                    "ok images={img_count} diagrams={diag_count} max_diagram_w={max_diag_w} max_image_dim={max_img_dim}"
                ))
            } else {
                Err(failures.join("; "))
            }
        },
    )
}

pub(super) async fn try_async_step(
    handle: ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = handle.into();
    match cmd {
        "diagram-info" => Some(diagram_info_step(handle, arg, cx).await),
        "diagram-open" => Some(open_diagram_async(handle, any, arg, cx).await),
        "diagrams-wait" => Some(wait_diagrams(handle, any, cx).await),
        "diagram-viewport-open-trace" => Some(open_trace(handle, any, arg, cx).await),
        _ => None,
    }
}

async fn diagram_info_step(handle: ActiveWindow, arg: &str, cx: &mut AsyncApp) -> Result<String, String> {
    let n: usize = arg.trim().parse().map_err(|_| format!("bad diagram number {arg:?}"))?;
    let (source, font_px, inner_w, vh, theme) = cx.update(|cx| handle.read(cx)?.diagram_info_inputs(n))?;
    crate::diagram_view::diagram_info_async(source, font_px, inner_w, vh, theme, cx).await
}

async fn open_diagram_async(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let arg_owned = arg.to_string();
    cx.update(|cx| {
        let path = diagram_path(handle.read(cx)?, &arg_owned)?;
        handle.update(cx, |ed, window, cx| ed.open_diagram_viewer(&path, window, cx))?
    })?;
    let start = Instant::now();
    while cx
        .update(|cx| handle.read(cx).map(|ed| ed.viewer_is_loading()))
        .unwrap_or(false)
    {
        if start.elapsed() > Duration::new(15, 0) {
            return Err("diagram-open timed out while loading".into());
        }
        cx.background_executor().timer(FRAME_STEP).await;
        cx.update(|cx| draw(any, cx));
    }
    Ok(String::new())
}

fn painted_tops(handle: &ActiveWindow, cx: &App) -> BTreeMap<usize, f32> {
    let Ok(ed) = handle.read(cx) else { return BTreeMap::new() };
    let mut tops = BTreeMap::new();
    for (p, (b, _)) in &ed.painted {
        if p.steps.is_empty() && p.cell.is_none() {
            let y = f32::from(b.origin.y);
            tops.entry(p.block).and_modify(|prev: &mut f32| *prev = prev.min(y)).or_insert(y);
        }
    }
    tops
}

fn format_path(path: &TextPath) -> String {
    if path.steps.is_empty() {
        return path.block.to_string();
    }
    let mut out = path.block.to_string();
    for step in &path.steps {
        match step {
            marklore_core::edit::Step::List(item, child) => {
                out.push_str(&format!("[L{item}.{child}]"));
            }
            marklore_core::edit::Step::Quote(child) => {
                out.push_str(&format!("[Q{child}]"));
            }
            marklore_core::edit::Step::Details(child) => {
                out.push_str(&format!("[D{child}]"));
            }
            marklore_core::edit::Step::Column(col, child) => {
                out.push_str(&format!("[C{col}.{child}]"));
            }
        }
    }
    out
}

fn update_frozen_trace(
    target_paths: &BTreeSet<TextPath>,
    snap: &[(TextPath, bool, bool, Bounds<Pixels>)],
    viewport: Bounds<Pixels>,
    pending: usize,
    frame_ix: usize,
    now_ms: f64,
    first_painted: &mut BTreeMap<TextPath, (usize, f64)>,
    left_viewport: &mut BTreeSet<TextPath>,
) -> bool {
    let mut visible_now = BTreeSet::new();
    for (path, painted, exact, bounds) in snap {
        if !target_paths.contains(path) {
            continue;
        }
        if crate::diagram_view::bounds_intersect(*bounds, viewport) {
            visible_now.insert(path.clone());
            left_viewport.remove(path);
            if *painted && *exact {
                first_painted.entry(path.clone()).or_insert((frame_ix, now_ms));
            }
        }
    }
    if pending == 0 {
        for path in target_paths {
            if !first_painted.contains_key(path) && !visible_now.contains(path) {
                left_viewport.insert(path.clone());
            }
        }
    }
    first_painted.len() + left_viewport.len() == target_paths.len()
}

async fn wait_diagrams(handle: ActiveWindow, any: AnyWindowHandle, cx: &mut AsyncApp) -> Result<String, String> {
    let (editor_id, doc_rev, expected) = cx
        .update(|cx| {
            let ent = handle.entity(cx)?;
            let ed = ent.read(cx);
            Ok::<_, String>((ent.entity_id(), ed.doc_rev(), ed.diagram_paths()))
        })?;
    if expected.is_empty() {
        return Err("no mermaid diagrams in note (0/0)".into());
    }
    let expected_set: BTreeSet<TextPath> = expected.iter().cloned().collect();
    let start = Instant::now();
    let mut frames = 0usize;
    let mut painted_paths: BTreeSet<TextPath> = BTreeSet::new();
    let mut scrolled_to: Option<(TextPath, usize, f32)> = None;
    loop {
        let (viewport, scroll_top, snap) = crate::diagram_view::paint_frame_snapshot(editor_id, doc_rev);
        let pending = crate::diagram_view::pending_count();
        if scroll_top.is_none() {
            if start.elapsed() > Duration::new(15, 0) {
                return Err(format!(
                    "timed out waiting for diagrams (pending={pending} painted={}/{})",
                    painted_paths.len(),
                    expected_set.len()
                ));
            }
            cx.background_executor().timer(FRAME_STEP).await;
            cx.update(|cx| draw(any, cx));
            frames += 1;
            continue;
        }
        let mut snap_by_path: BTreeMap<TextPath, (bool, bool, Bounds<Pixels>)> = BTreeMap::new();
        for (path, painted, exact, bounds) in &snap {
            snap_by_path.insert(path.clone(), (*painted, *exact, *bounds));
            if *painted
                && *exact
                && expected_set.contains(path)
                && crate::diagram_view::bounds_intersect(*bounds, viewport)
            {
                painted_paths.insert(path.clone());
            }
        }
        if pending == 0 && painted_paths.len() == expected_set.len() {
            return Ok(format!(
                "frames={frames} ms={:.2} painted={}/{}",
                start.elapsed().as_secs_f64() * 1000.0,
                painted_paths.len(),
                expected_set.len()
            ));
        }
        let visible_waiting = snap.iter().any(|(path, painted, exact, bounds)| {
            expected_set.contains(path)
                && (!*painted || !*exact)
                && crate::diagram_view::bounds_intersect(*bounds, viewport)
        });
        if pending == 0 && !visible_waiting {
            if let Some(next_path) = expected.iter().find(|p| !painted_paths.contains(*p)) {
                match scrolled_to.as_ref() {
                    Some((target, tries, prev_off)) if target == next_path => {
                        if *tries >= 8 {
                            return Err(format!(
                                "diagram at {} did not paint (painted={}/{})",
                                format_path(next_path),
                                painted_paths.len(),
                                expected_set.len()
                            ));
                        }
                        let next_off = if let Some(&(_, _, bounds)) = snap_by_path.get(next_path) {
                            let delta = f32::from(bounds.top() - viewport.top());
                            if delta.abs() > 1.0 {
                                (*prev_off + delta).max(0.0)
                            } else {
                                *prev_off + (f32::from(viewport.size.height) * 0.75).max(120.0)
                            }
                        } else {
                            *prev_off + (f32::from(viewport.size.height) * 0.75).max(120.0)
                        };
                        let block_ix = next_path.block;
                        cx.update(|cx| {
                            handle.update(cx, |ed, _, cx| {
                                ed.list.scroll_to(gpui::ListOffset {
                                    item_ix: block_ix,
                                    offset_in_item: px(next_off),
                                });
                                cx.notify();
                            })
                        })?;
                        scrolled_to = Some((next_path.clone(), *tries + 1, next_off));
                    }
                    _ => {
                        let block_ix = next_path.block;
                        cx.update(|cx| {
                            handle.update(cx, |ed, _, cx| {
                                ed.list.scroll_to(gpui::ListOffset {
                                    item_ix: block_ix,
                                    offset_in_item: px(0.0),
                                });
                                cx.notify();
                            })
                        })?;
                        scrolled_to = Some((next_path.clone(), 0, 0.0));
                    }
                }
            }
        }
        if start.elapsed() > Duration::new(15, 0) {
            return Err(format!(
                "timed out waiting for diagrams (pending={pending} painted={}/{})",
                painted_paths.len(),
                expected_set.len()
            ));
        }
        cx.background_executor().timer(FRAME_STEP).await;
        cx.update(|cx| draw(any, cx));
        frames += 1;
    }
}

async fn open_trace(
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let parts: Vec<&str> = arg.split('|').map(str::trim).collect();
    let [note_path, first_png, settled_png] = parts[..] else {
        return Err("expected <note-path> | <first-png> | <settled-png>".into());
    };
    crate::diagram_view::clear_paint_state();
    let start = Instant::now();
    cx.update(|cx| {
        handle.0.update(cx, |s, w, cx| {
            s.open_paths(vec![std::path::PathBuf::from(note_path)], w, cx);
        })
    })
    .map_err(|e| e.to_string())?;

    let (editor_id, doc_rev, expected) = cx
        .update(|cx| {
            let ent = handle.entity(cx)?;
            let ed = ent.read(cx);
            Ok::<_, String>((ent.entity_id(), ed.doc_rev(), ed.diagram_paths()))
        })?;
    if expected.is_empty() {
        return Err("no mermaid diagrams in note (0/0)".into());
    }
    let expected_set: BTreeSet<TextPath> = expected.iter().cloned().collect();

    cx.update(|cx| capture(any, first_png, cx))?;
    let f1_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (f1_viewport, _, f1_snap) = crate::diagram_view::paint_frame_snapshot(editor_id, doc_rev);
    let f1_visible: Vec<(TextPath, bool, bool, Bounds<Pixels>)> = f1_snap
        .into_iter()
        .filter(|(p, _, _, b)| expected_set.contains(p) && crate::diagram_view::bounds_intersect(*b, f1_viewport))
        .collect();
    if f1_visible.is_empty() {
        return Err(format!(
            "opening viewport contains 0/{} diagrams; none scheduled",
            expected.len()
        ));
    }
    let target_paths: BTreeSet<TextPath> = f1_visible.iter().map(|(p, _, _, _)| p.clone()).collect();
    let f1_tops = cx.update(|cx| painted_tops(&handle, cx));

    let mut first_painted: BTreeMap<TextPath, (usize, f64)> = BTreeMap::new();
    let mut left_viewport: BTreeSet<TextPath> = BTreeSet::new();
    update_frozen_trace(
        &target_paths,
        &f1_visible,
        f1_viewport,
        crate::diagram_view::pending_count(),
        1,
        f1_ms,
        &mut first_painted,
        &mut left_viewport,
    );

    let mut frame_ix = 1usize;
    let mut all_painted_frame = None;
    let mut all_painted_ms = 0.0;
    loop {
        let (viewport, _, snap) = crate::diagram_view::paint_frame_snapshot(editor_id, doc_rev);
        let pending = crate::diagram_view::pending_count();
        let now_ms = start.elapsed().as_secs_f64() * 1000.0;
        let all_done = update_frozen_trace(
            &target_paths,
            &snap,
            viewport,
            pending,
            frame_ix,
            now_ms,
            &mut first_painted,
            &mut left_viewport,
        );
        let painted_targets: BTreeSet<TextPath> = first_painted.keys().cloned().collect();
        let fading = crate::diagram_view::is_fading_paths(editor_id, doc_rev, &painted_targets);
        if all_done && all_painted_frame.is_none() {
            all_painted_frame = Some(frame_ix);
            all_painted_ms = now_ms;
        }
        if all_done && !fading {
            break;
        }
        if start.elapsed() > Duration::new(15, 0) {
            return Err("diagram-viewport-open-trace timed out".into());
        }
        cx.background_executor().timer(FRAME_STEP).await;
        frame_ix += 1;
        cx.update(|cx| draw(any, cx));
    }

    cx.update(|cx| capture(any, settled_png, cx))?;
    let settled_tops = cx.update(|cx| painted_tops(&handle, cx));
    let mut max_dy = 0.0f32;
    for (b, y0) in &f1_tops {
        if let Some(y1) = settled_tops.get(b) {
            max_dy = max_dy.max((y1 - y0).abs());
        }
    }
    let vp_painted = first_painted.len();
    let f1_desc: Vec<String> = f1_visible
        .iter()
        .map(|(p, painted, _, r)| {
            format!(
                "{}:{}:{:.0}x{:.0}",
                format_path(p),
                if *painted { "painted" } else { "paper" },
                f32::from(r.size.width),
                f32::from(r.size.height)
            )
        })
        .collect();
    let fp_desc: Vec<String> = first_painted
        .iter()
        .map(|(p, (f, ms))| format!("{}@f{f}({ms:.1}ms)", format_path(p)))
        .collect();
    let left_desc: Vec<String> = left_viewport.iter().map(format_path).collect();
    let s = crate::diagram_view::stats();
    Ok(format!(
        "f1={f1_ms:.2}ms painted_frame={} ({all_painted_ms:.2}ms) settled_frame={frame_ix} viewport_painted={vp_painted}/{} (note_total={}) max_dy={max_dy:.2} f1=[{}] first_painted=[{}] left_viewport=[{}] stats=[compiles={} ({}us) bitmaps={}/{} ({}us) disk_hits=0]",
        all_painted_frame.unwrap_or(frame_ix),
        target_paths.len(),
        expected.len(),
        f1_desc.join(","),
        fp_desc.join(","),
        left_desc.join(","),
        s.compiles,
        s.compile_us,
        s.rasters_done,
        s.rasters_started,
        s.raster_us,
    ))
}

/// Image layout steps (`imgedit.rs`), as a pointer would do them:
/// `image-click B I` clicks image I of block B; `image-drag left|right DX [STEPS]`
/// drags a handle of the selected image DX px outwards; `image-bar N`
/// clicks button N of its bar (0..2 left/centre/right, 3 own size).
fn image_step(handle: ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    let any: AnyWindowHandle = handle.into();
    let left = MouseButton::Left;
    let modifiers = Modifiers::default();
    let down = |position| PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false });
    let up = |position| PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 });
    let mv = |position| PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(left), modifiers });
    let words: Vec<&str> = arg.split_whitespace().collect();
    match cmd {
        "image-click" => {
            let nums: Vec<usize> = words.iter().filter_map(|s| s.parse().ok()).collect();
            let [b, i] = nums[..] else { return Err(format!("bad image {arg:?}")) };
            let ed = handle.read(cx).map_err(|e| e.to_string())?;
            let at = ed.shown_images().into_iter().find(|s| s.block == b && s.index == i).ok_or("image not drawn")?.bounds.center();
            send(any, down(at), cx)?;
            send(any, up(at), cx)?;
        }
        "image-drag" => {
            let right = words.first() == Some(&"right");
            let dx: f32 = words.get(1).and_then(|s| s.parse().ok()).ok_or("bad distance")?;
            let at = handle.read(cx).map_err(|e| e.to_string())?.image_handle_center(right).ok_or("no image selected")?;
            let sign = if right { 1.0 } else { -1.0 };
            let steps: usize = words.get(2).and_then(|s| s.parse().ok()).unwrap_or(3).max(1);
            send(any, down(at), cx)?;
            for k in 1..=steps {
                send(any, mv(at + point(px(sign * dx * k as f32 / steps as f32), px(0.0))), cx)?;
                draw(any, cx);
            }
            send(any, up(at + point(px(sign * dx), px(0.0))), cx)?;
        }
        "image-bar" => {
            let n: f32 = arg.trim().parse().map_err(|_| format!("bad button {arg:?}"))?;
            let bar = handle.read(cx).map_err(|e| e.to_string())?.img_edit_bar().ok_or("no bar")?;
            let at = point(bar.left() + px(4.0 + n * 30.0 + 14.0), bar.center().y);
            send(any, down(at), cx)?;
            send(any, up(at), cx)?;
        }
        _ => return Err(format!("unknown {cmd}")),
    }
    draw(any, cx);
    Ok(String::new())
}

/// Diagram numbers count diagrams in document order from 1.
fn diagram_path(ed: &Editor, arg: &str) -> Result<TextPath, String> {
    let n: usize = arg.trim().parse().map_err(|_| format!("bad diagram number {arg:?}"))?;
    ed.diagram_paths().get(n.wrapping_sub(1)).cloned().ok_or_else(|| format!("no diagram {n}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn bounds_intersect_rejects_offscreen_and_empty_rects() {
        let vp = Bounds { origin: point(px(0.0), px(40.0)), size: size(px(800.0), px(460.0)) };
        let inside = Bounds { origin: point(px(50.0), px(100.0)), size: size(px(200.0), px(150.0)) };
        let partial = Bounds { origin: point(px(50.0), px(450.0)), size: size(px(200.0), px(150.0)) };
        let below = Bounds { origin: point(px(50.0), px(500.0)), size: size(px(200.0), px(150.0)) };
        let above = Bounds { origin: point(px(50.0), px(0.0)), size: size(px(200.0), px(40.0)) };
        let empty = Bounds { origin: point(px(50.0), px(100.0)), size: size(px(0.0), px(150.0)) };

        assert!(crate::diagram_view::bounds_intersect(inside, vp));
        assert!(crate::diagram_view::bounds_intersect(partial, vp));
        assert!(!crate::diagram_view::bounds_intersect(below, vp));
        assert!(!crate::diagram_view::bounds_intersect(above, vp));
        assert!(!crate::diagram_view::bounds_intersect(empty, vp));
    }

    #[test]
    fn frozen_open_trace_targets_ignore_later_exposed_diagrams() {
        let p1 = TextPath::top(1);
        let p2 = TextPath::top(2);
        let vp = Bounds { origin: point(px(0.0), px(40.0)), size: size(px(800.0), px(500.0)) };
        let b1 = Bounds { origin: point(px(0.0), px(80.0)), size: size(px(400.0), px(200.0)) };
        let b2 = Bounds { origin: point(px(0.0), px(300.0)), size: size(px(400.0), px(200.0)) };

        let mut target_paths = BTreeSet::new();
        target_paths.insert(p1.clone());
        let mut first_painted = BTreeMap::new();
        let mut left_viewport = BTreeSet::new();

        // Frame 1: p1 is placeholder.
        assert!(!update_frozen_trace(
            &target_paths,
            &[(p1.clone(), false, false, b1)],
            vp,
            1,
            1,
            20.0,
            &mut first_painted,
            &mut left_viewport,
        ));
        // Frame 2: p1 paints, and p2 becomes visible as placeholder -> p1 completes trace.
        assert!(update_frozen_trace(
            &target_paths,
            &[(p1.clone(), true, true, b1), (p2.clone(), false, false, b2)],
            vp,
            0,
            2,
            40.0,
            &mut first_painted,
            &mut left_viewport,
        ));
        // Even if p2 later paints, first_painted keeps only frozen target p1.
        assert!(update_frozen_trace(
            &target_paths,
            &[(p1.clone(), true, true, b1), (p2.clone(), true, true, b2)],
            vp,
            0,
            3,
            60.0,
            &mut first_painted,
            &mut left_viewport,
        ));
        assert_eq!(first_painted.len(), 1);
        assert_eq!(first_painted.get(&p1), Some(&(2, 40.0)));
        assert_eq!(first_painted.get(&p2), None);
        assert!(left_viewport.is_empty());
    }

    #[test]
    fn frozen_open_trace_rejects_clipped_bitmap_and_reports_left_viewport() {
        let p1 = TextPath::top(1);
        let p2 = TextPath::top(2);
        let vp = Bounds { origin: point(px(0.0), px(40.0)), size: size(px(800.0), px(400.0)) };
        let b1 = Bounds { origin: point(px(0.0), px(60.0)), size: size(px(400.0), px(340.0)) };
        let b2_pushed = Bounds { origin: point(px(0.0), px(460.0)), size: size(px(400.0), px(150.0)) };

        let mut target_paths = BTreeSet::new();
        target_paths.insert(p1.clone());
        target_paths.insert(p2.clone());
        let mut first_painted = BTreeMap::new();
        let mut left_viewport = BTreeSet::new();

        // While p2 is still offscreen below viewport and exact=true (e.g. clipped row paint),
        // it must not be credited as viewport-painted; once pending==0, it is reported as left_viewport.
        assert!(update_frozen_trace(
            &target_paths,
            &[(p1.clone(), true, true, b1), (p2.clone(), true, true, b2_pushed)],
            vp,
            0,
            2,
            40.0,
            &mut first_painted,
            &mut left_viewport,
        ));
        assert_eq!(first_painted.len(), 1);
        assert!(first_painted.contains_key(&p1));
        assert!(!first_painted.contains_key(&p2));
        assert_eq!(left_viewport, BTreeSet::from([p2]));
    }
}
