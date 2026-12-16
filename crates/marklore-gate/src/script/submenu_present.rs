#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use gpui::prelude::*;
use gpui::{AnyWindowHandle, AsyncApp, WindowHandle};
#[cfg(windows)]
use gpui::{
    App, Bounds, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, point, px, size,
};

use super::ActiveWindow;
#[cfg(windows)]
use super::send;
#[cfg(windows)]
use crate::ctxmenu::{MenuEntry, menu_size, place_menu, submenu_row_rect};
#[cfg(windows)]
use crate::sectionfold::editor_render_count;
use crate::shell::Shell;
#[cfg(windows)]
use crate::shell::shell_render_count;

#[cfg(windows)]
const TICK_MS: u64 = 15;
#[cfg(windows)]
const RESIZE_TIMEOUT_MS: u64 = 2000;

pub(super) fn skips_initial_warmup(steps: &[String]) -> bool {
    steps
        .iter()
        .find_map(|l| {
            let t = l.trim_start_matches('\u{feff}').trim();
            (!t.is_empty() && !t.starts_with('#')).then_some(t)
        })
        .is_some_and(|t| t.starts_with("startup-present-check"))
}

#[cfg(not(windows))]
fn unsupported_platform_step(cmd: &str) -> Option<Result<String, String>> {
    match cmd {
        "submenu-present-check" | "startup-present-check" | "present-frames" => {
            Some(Err(format!("{cmd}: not on this platform")))
        }
        _ => None,
    }
}

#[cfg(not(windows))]
pub(super) async fn try_async_step(
    _root: WindowHandle<Shell>,
    _handle: ActiveWindow,
    _any: AnyWindowHandle,
    cmd: &str,
    _arg: &str,
    _cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    unsupported_platform_step(cmd)
}

#[cfg(windows)]
pub(super) async fn try_async_step(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    match cmd {
        "submenu-present-check" => Some(submenu_present_check(root, handle, any, arg, cx).await),
        "startup-present-check" => Some(startup_present_check(root, any, arg, cx).await),
        "present-frames" => Some(present_frames(any, arg, cx).await),
        _ => None,
    }
}

#[cfg(windows)]
fn demand_present(
    any: AnyWindowHandle,
    force: bool,
    cx: &mut App,
) -> Result<Option<(image::RgbaImage, usize)>, String> {
    cx.update_window(any, |_, window, cx| {
        if !force && !window.is_dirty() {
            return Ok(None);
        }
        window.simulate_next_frame(cx);
        let token = window.draw(cx);
        token.clear(cx);
        let deferred = window.deferred_draw_count();
        let img = window.present_to_image().map_err(|e| e.to_string())?;
        Ok(Some((img, deferred)))
    })
    .map_err(|e| e.to_string())?
}

#[cfg(windows)]
async fn demand_pump(
    any: AnyWindowHandle,
    ms: u64,
    cx: &mut AsyncApp,
) -> Result<(usize, Option<image::RgbaImage>, usize), String> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut frames = 0usize;
    let mut last_img = None;
    let mut last_deferred = 0usize;
    while Instant::now() < deadline {
        cx.background_executor()
            .timer(Duration::from_millis(TICK_MS))
            .await;
        if let Some((img, deferred)) = cx.update(|cx| demand_present(any, false, cx))? {
            frames += 1;
            last_img = Some(img);
            last_deferred = deferred;
        }
    }
    Ok((frames, last_img, last_deferred))
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct SubmenuSnap {
    selected: Option<usize>,
    open_sub: Option<usize>,
    sub_sel: Option<usize>,
    main_bounds: Option<Bounds<Pixels>>,
    sub_bounds: Option<Bounds<Pixels>>,
    row_bounds: Option<Bounds<Pixels>>,
    scale: f32,
}

#[cfg(windows)]
fn snapshot(root: WindowHandle<Shell>, any: AnyWindowHandle, cx: &mut App) -> Result<SubmenuSnap, String> {
    let scale = cx
        .update_window(any, |_, w, _| w.scale_factor())
        .map_err(|e| e.to_string())?;
    root.read(cx)
        .map_err(|e| e.to_string())
        .and_then(|s| {
            let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
            let e = ed.read(cx);
            let m = e.ctx_menu.as_ref().ok_or_else(|| "ctx_menu closed".to_string())?;
            let v = m.view.read(cx);
            let (selected, open_sub, sub_sel) = v.state();
            let row_bounds = open_sub.and_then(|ix| v.row_bound(ix));
            Ok(SubmenuSnap {
                selected,
                open_sub,
                sub_sel,
                main_bounds: m.bounds.get(),
                sub_bounds: m.submenu_bounds.get(),
                row_bounds,
                scale,
            })
        })
}

#[cfg(windows)]
fn row_rect_by_label(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    needle: &str,
    cx: &mut App,
) -> Result<(usize, Bounds<Pixels>), String> {
    let vp = cx
        .update_window(any, |_, w, _| w.viewport_size())
        .map_err(|e| e.to_string())?;
    root.read(cx)
        .map_err(|e| e.to_string())
        .and_then(|s| {
            let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
            let e = ed.read(cx);
            let m = e.ctx_menu.as_ref().ok_or_else(|| "ctx_menu closed".to_string())?;
            let ix = m
                .items
                .iter()
                .position(|ent| match ent {
                    MenuEntry::Item { label, .. } | MenuEntry::Submenu { label, .. } => *label == needle,
                    MenuEntry::Separator => false,
                })
                .ok_or_else(|| format!("row {needle:?} not found"))?;
            let v = m.view.read(cx);
            let rect = v.row_bound(ix).unwrap_or_else(|| {
                let origin = m
                    .bounds
                    .get()
                    .map(|b| b.origin)
                    .unwrap_or_else(|| place_menu(m.pos, menu_size(&m.items), vp));
                submenu_row_rect(origin, &m.items, ix)
            });
            Ok((ix, rect))
        })
}

/// Counts pixels inside `bounds` (logical) that differ by L1 > 24 between `a` and `b`.
#[cfg(windows)]
fn changed_pixels_in(
    a: &image::RgbaImage,
    b: &image::RgbaImage,
    bounds: Bounds<Pixels>,
    scale: f32,
) -> usize {
    if a.dimensions() != b.dimensions() {
        return 0;
    }
    let (w, h) = a.dimensions();
    let x0 = ((f32::from(bounds.left()) * scale).floor().max(0.0) as u32).min(w);
    let y0 = ((f32::from(bounds.top()) * scale).floor().max(0.0) as u32).min(h);
    let x1 = ((f32::from(bounds.right()) * scale).ceil().max(0.0) as u32).min(w);
    let y1 = ((f32::from(bounds.bottom()) * scale).ceil().max(0.0) as u32).min(h);
    let mut diff = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let pa = a.get_pixel(x, y).0;
            let pb = b.get_pixel(x, y).0;
            let l1 = pa[0].abs_diff(pb[0]) as u32
                + pa[1].abs_diff(pb[1]) as u32
                + pa[2].abs_diff(pb[2]) as u32;
            if l1 > 24 {
                diff += 1;
            }
        }
    }
    diff
}

/// Counts distinct bright/dark text-edge pixels inside `bounds` in a single frame
/// (used after resize when dimensions changed so baseline diff cannot be used).
#[cfg(windows)]
fn content_contrast_pixels(img: &image::RgbaImage, bounds: Bounds<Pixels>, scale: f32) -> usize {
    let (w, h) = img.dimensions();
    let x0 = ((f32::from(bounds.left()) * scale).floor().max(0.0) as u32).min(w);
    let y0 = ((f32::from(bounds.top()) * scale).floor().max(0.0) as u32).min(h);
    let x1 = ((f32::from(bounds.right()) * scale).ceil().max(0.0) as u32).min(w);
    let y1 = ((f32::from(bounds.bottom()) * scale).ceil().max(0.0) as u32).min(h);
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return 0;
    }
    let bg = img.get_pixel(x0 + 2, y0 + 2).0;
    let mut ink = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let p = img.get_pixel(x, y).0;
            let l1 = p[0].abs_diff(bg[0]) as u32
                + p[1].abs_diff(bg[1]) as u32
                + p[2].abs_diff(bg[2]) as u32;
            if l1 > 60 {
                ink += 1;
            }
        }
    }
    ink
}

#[cfg(windows)]
fn send_move(any: AnyWindowHandle, position: Point<Pixels>, cx: &mut App) -> Result<(), String> {
    send(
        any,
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        cx,
    )?;
    Ok(())
}

#[cfg(windows)]
fn send_click(any: AnyWindowHandle, position: Point<Pixels>, button: MouseButton, cx: &mut App) -> Result<(), String> {
    let modifiers = Modifiers::default();
    send(
        any,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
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
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    )?;
    Ok(())
}

#[cfg(windows)]
fn send_key(any: AnyWindowHandle, key: &'static str, cx: &mut App) -> Result<(), String> {
    let keystroke = Keystroke::parse(key).map_err(|e| format!("bad key {key:?}: {e}"))?;
    send(
        any,
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    )?;
    Ok(())
}

#[cfg(windows)]
fn save_png(dir: &Path, name: &str, img: &image::RgbaImage) -> Result<(), String> {
    if !dir.as_os_str().is_empty() {
        img.save(dir.join(name)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Runs the real present path (`DirectXRenderer::draw` -> partial/full render ->
/// backbuffer readback -> `swap_chain.Present`) under demand-driven framing for
/// the full table context-menu submenu lifecycle:
/// 1) jittery hover across `行与列` (mouse moving while hovering),
/// 2) steady hover timer wake,
/// 3) click switch to `列对齐`,
/// 4) resize alignment when viewport clamp shifts the main menu,
/// 5) keyboard Left/Right and Left/Enter reopen.
#[cfg(windows)]
async fn submenu_present_check(
    root: WindowHandle<Shell>,
    handle: ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let out_dir = Path::new(arg.trim());
    let mut failures: Vec<String> = Vec::new();

    // 0) Open context menu on table 0 row 1 col 0 and establish baseline presented frame.
    let cell_pos = cx.update(|cx| {
        let tables = handle.read(cx).map_err(|e| e.to_string())?.visible_tables();
        let (_, b) = tables.first().ok_or_else(|| "table 0 not on screen".to_string())?;
        crate::rawdraw::table_cell_center(b, 1, 0).ok_or_else(|| "no cell 1,0".to_string())
    })?;
    cx.update(|cx| send_click(any, cell_pos, MouseButton::Right, cx))?;
    let (_, base_img_opt, base_def) = demand_pump(any, 120, cx).await?;
    let baseline = match base_img_opt {
        Some(img) => img,
        None => cx
            .update(|cx| demand_present(any, true, cx))?
            .ok_or("baseline present failed")?
            .0,
    };
    save_png(out_dir, "present_base.png", &baseline)?;
    let (_, row0_rect) = cx.update(|cx| row_rect_by_label(root, any, "行与列", cx))?;

    // 1) Jittery hover across `行与列`: 6 mouse moves spaced 45ms apart (270ms > 120ms delay).
    let ed_before = editor_render_count();
    let sh_before = shell_render_count();
    let mut jitter_img: Option<image::RgbaImage> = None;
    let mut jitter_frames = 0usize;
    let mut jitter_def = 0usize;
    for step in 0..6 {
        let pos = point(
            row0_rect.left() + px(24.0 + step as f32 * 18.0),
            row0_rect.center().y,
        );
        cx.update(|cx| send_move(any, pos, cx))?;
        let (f, img, def) = demand_pump(any, 45, cx).await?;
        jitter_frames += f;
        if let Some(i) = img {
            jitter_img = Some(i);
            jitter_def = def;
        }
    }
    let jitter_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let jitter_px = jitter_img
        .as_ref()
        .zip(jitter_snap.sub_bounds)
        .map_or(0, |(img, b)| changed_pixels_in(&baseline, img, b, jitter_snap.scale));
    if jitter_snap.open_sub != Some(0) || jitter_snap.sub_bounds.is_none() || jitter_px < 400 {
        failures.push(format!(
            "jitter_hover(open={:?} sub={:?} px={jitter_px} frames={jitter_frames} def={jitter_def})",
            jitter_snap.open_sub, jitter_snap.sub_bounds.is_some()
        ));
    }
    if let Some(ref img) = jitter_img {
        save_png(out_dir, "present_jitter.png", img)?;
    }

    // 2) Steady hover tail (verify demand-driven timer wake).
    let ed_steady_before = editor_render_count();
    let sh_steady_before = shell_render_count();
    let (steady_frames, steady_img_opt, steady_def) = demand_pump(any, 220, cx).await?;
    let steady_img = steady_img_opt.or(jitter_img).unwrap_or_else(|| baseline.clone());
    let steady_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let steady_px = steady_snap
        .sub_bounds
        .map_or(0, |b| changed_pixels_in(&baseline, &steady_img, b, steady_snap.scale));
    let ed_steady_delta = editor_render_count() - ed_steady_before;
    let sh_steady_delta = shell_render_count() - sh_steady_before;
    let ed_hover_delta = editor_render_count() - ed_before;
    let sh_hover_delta = shell_render_count() - sh_before;
    save_png(out_dir, "present_hover.png", &steady_img)?;
    if steady_snap.open_sub != Some(0) || steady_px < 400 {
        failures.push(format!(
            "steady_hover(open={:?} px={steady_px} frames={steady_frames} def={steady_def})",
            steady_snap.open_sub
        ));
    }

    // 3) Click `列对齐` to switch submenu immediately.
    let (_, row1_rect) = cx.update(|cx| row_rect_by_label(root, any, "列对齐", cx))?;
    let ed_click_before = editor_render_count();
    let sh_click_before = shell_render_count();
    cx.update(|cx| send_click(any, row1_rect.center(), MouseButton::Left, cx))?;
    let (click_frames, click_img_opt, click_def) = demand_pump(any, 120, cx).await?;
    let click_img = click_img_opt.unwrap_or_else(|| steady_img.clone());
    let click_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let click_px = click_snap
        .sub_bounds
        .map_or(0, |b| changed_pixels_in(&baseline, &click_img, b, click_snap.scale));
    let ed_click_delta = editor_render_count() - ed_click_before;
    let sh_click_delta = shell_render_count() - sh_click_before;
    save_png(out_dir, "present_click.png", &click_img)?;
    if click_snap.open_sub != Some(1) || click_px < 250 {
        failures.push(format!(
            "click_switch(open={:?} px={click_px} frames={click_frames} def={click_def})",
            click_snap.open_sub
        ));
    }

    // 4) Keyboard: Left closes submenu, Right reopens, Left closes, Enter reopens
    //    (at wide viewport, pure CtxMenuView notify must not rebuild Editor).
    cx.update(|cx| send_key(any, "left", cx))?;
    let (_, closed_img_opt, _) = demand_pump(any, 100, cx).await?;
    let closed_img = closed_img_opt.unwrap_or_else(|| click_img.clone());
    let closed_snap = cx.update(|cx| snapshot(root, any, cx))?;
    if closed_snap.open_sub.is_some() {
        failures.push(format!("key_left_close(open={:?})", closed_snap.open_sub));
    }

    let ed_kb_before = editor_render_count();
    let sh_kb_before = shell_render_count();
    cx.update(|cx| send_key(any, "right", cx))?;
    let (_, right_img_opt, right_def) = demand_pump(any, 100, cx).await?;
    let right_img = right_img_opt.unwrap_or_else(|| closed_img.clone());
    save_png(out_dir, "present_key_right.png", &right_img)?;
    let right_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let right_px = right_snap
        .sub_bounds
        .map_or(0, |b| changed_pixels_in(&closed_img, &right_img, b, right_snap.scale));
    if right_snap.open_sub != Some(1) || right_snap.sub_sel != Some(0) || right_px < 250 {
        failures.push(format!(
            "key_right(open={:?} sub_sel={:?} px={right_px} def={right_def})",
            right_snap.open_sub, right_snap.sub_sel
        ));
    }

    cx.update(|cx| send_key(any, "left", cx))?;
    let _ = demand_pump(any, 100, cx).await?;
    cx.update(|cx| send_key(any, "enter", cx))?;
    let (_, enter_img_opt, enter_def) = demand_pump(any, 100, cx).await?;
    let enter_img = enter_img_opt.unwrap_or_else(|| closed_img.clone());
    save_png(out_dir, "present_key_enter.png", &enter_img)?;
    let enter_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let enter_px = enter_snap
        .sub_bounds
        .map_or(0, |b| changed_pixels_in(&closed_img, &enter_img, b, enter_snap.scale));
    let ed_kb_delta = editor_render_count() - ed_kb_before;
    let sh_kb_delta = shell_render_count() - sh_kb_before;
    if enter_snap.open_sub != Some(1) || enter_snap.sub_sel != Some(0) || enter_px < 250 {
        failures.push(format!(
            "key_enter(open={:?} sub_sel={:?} px={enter_px} def={enter_def})",
            enter_snap.open_sub, enter_snap.sub_sel
        ));
    }
    if ed_kb_delta > 0 {
        failures.push(format!("key_rebuilt_editor(ed={ed_kb_delta} sh={sh_kb_delta})"));
    }

    // 5) Resize smaller vertically so `place_menu` shifts `main_bounds` upward:
    //    verify submenu remains painted AND aligned vertically with its parent row
    //    (sub_bounds is recorded by the inner padding-box canvas, so sb.top() == rb.top() + border).
    let target_h = enter_snap
        .main_bounds
        .map(|b| (f32::from(b.bottom()) - 40.0).max(360.0))
        .unwrap_or(420.0);
    let before_vp = cx.update(|cx| {
        cx.update_window(any, |_, w, _| {
            let before = w.viewport_size();
            w.resize(size(before.width, px(target_h)));
            before
        })
        .map_err(|e| e.to_string())
    })?;
    let resize_until = Instant::now() + Duration::from_millis(RESIZE_TIMEOUT_MS);
    while Instant::now() < resize_until {
        let cur = cx.update(|cx| cx.update_window(any, |_, w, _| w.viewport_size()).unwrap());
        if cur != before_vp {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(TICK_MS))
            .await;
    }
    let (_, resize_img_opt, resize_def) = demand_pump(any, 160, cx).await?;
    let resize_img = match resize_img_opt {
        Some(img) => img,
        None => cx
            .update(|cx| demand_present(any, true, cx))?
            .ok_or("resize present failed")?
            .0,
    };
    save_png(out_dir, "present_resize.png", &resize_img)?;
    let resize_snap = cx.update(|cx| snapshot(root, any, cx))?;
    let resize_ink = resize_snap
        .sub_bounds
        .map_or(0, |b| content_contrast_pixels(&resize_img, b, resize_snap.scale));
    let resize_dy = match (resize_snap.sub_bounds, resize_snap.row_bounds) {
        (Some(sb), Some(rb)) => (f32::from(sb.top()) - f32::from(rb.top())).abs(),
        _ => 999.0,
    };
    if resize_snap.open_sub != Some(1) || resize_ink < 80 || resize_dy > 2.0 {
        failures.push(format!(
            "resize_align(open={:?} ink={resize_ink} dy={resize_dy:.1} sub={:?} row={:?} def={resize_def})",
            resize_snap.open_sub, resize_snap.sub_bounds, resize_snap.row_bounds
        ));
    }

    let summary = format!(
        "base_def={base_def} jitter_px={jitter_px} steady_px={steady_px} click_px={click_px} resize_ink={resize_ink} resize_dy={resize_dy:.1} right_px={right_px} enter_px={enter_px} ed_sh_hover={ed_hover_delta}/{sh_hover_delta} ed_sh_steady={ed_steady_delta}/{sh_steady_delta} ed_sh_click={ed_click_delta}/{sh_click_delta} ed_sh_kb={ed_kb_delta}/{sh_kb_delta}"
    );
    if failures.is_empty() {
        Ok(format!("PASS {summary}"))
    } else {
        Err(format!("FAIL [{}] | {summary}", failures.join("; ")))
    }
}

#[cfg(windows)]
fn full_diff_pixels(a: &image::RgbaImage, b: &image::RgbaImage) -> usize {
    if a.dimensions() != b.dimensions() {
        return usize::MAX;
    }
    a.pixels()
        .zip(b.pixels())
        .filter(|(pa, pb)| {
            pa.0[0].abs_diff(pb.0[0]) as u32
                + pa.0[1].abs_diff(pb.0[1]) as u32
                + pa.0[2].abs_diff(pb.0[2]) as u32
                > 24
        })
        .count()
}

#[cfg(windows)]
struct StartupFrame {
    idx: usize,
    ms: f64,
    idle_unmeasured: usize,
    offset: f32,
    content_h: f32,
    spy: Option<usize>,
    tabs: usize,
    tree_idle: bool,
    img: image::RgbaImage,
}

/// Captures presented startup frames via the real D3D11 `present_to_image` path
/// starting immediately after `open_window`, mimicking `Window::on_request_frame`
/// (next-frame callbacks -> draw if dirty -> present).
/// Usage: `startup-present-check [out_dir] [count]`
#[cfg(windows)]
async fn startup_present_check(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let out_dir = parts.next().filter(|s| *s != "-").unwrap_or("");
    let count: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n >= 2)
        .unwrap_or(8);
    let out_path = Path::new(out_dir);

    let mut frames: Vec<StartupFrame> = Vec::with_capacity(count);
    for idx in 0..count {
        if idx > 0 {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
        }
        let captured = cx.update(|cx| -> Result<Option<StartupFrame>, String> {
            let presented = cx
                .update_window(any, |_, window, cx| {
                    window.simulate_next_frame(cx);
                    let dirty = window.is_dirty();
                    if idx == 0 || dirty || idx + 1 == count {
                        if dirty {
                            let token = window.draw(cx);
                            token.clear(cx);
                        }
                        let img = window.present_to_image().map_err(|e| e.to_string())?;
                        Ok::<_, String>(Some(img))
                    } else {
                        Ok(None)
                    }
                })
                .map_err(|e| e.to_string())??;
            let Some(img) = presented else {
                return Ok(None);
            };
            let ms = crate::startup::elapsed_ms();
            let (tabs, tree_idle, idle_unmeasured, offset, content_h, spy) = root
                .read(cx)
                .map(|s| {
                    let tree_idle = s.tree.as_ref().is_none_or(|t| t.idle());
                    if let Some(ed) = s.editor() {
                        let e = ed.read(cx);
                        let (off, ch, _) = crate::scrollbar::estimated_metrics(&e.list);
                        let spy = crate::outline::compute_spy_current(e, &e.outline_items);
                        (
                            s.tabs.len(),
                            tree_idle,
                            e.list.idle_unmeasured(),
                            f32::from(off),
                            f32::from(ch),
                            spy,
                        )
                    } else {
                        (s.tabs.len(), tree_idle, 0, 0.0, 0.0, None)
                    }
                })
                .map_err(|e| e.to_string())?;
            Ok(Some(StartupFrame {
                idx,
                ms,
                idle_unmeasured,
                offset,
                content_h,
                spy,
                tabs,
                tree_idle,
                img,
            }))
        })?;
        if let Some(f) = captured {
            frames.push(f);
        }
    }

    let settled = frames.last().ok_or("no frames presented")?;
    let (note_bounds, scale) = cx.update(|cx| {
        let scale = cx
            .update_window(any, |_, w, _| w.scale_factor())
            .unwrap_or(1.0);
        let bounds = root
            .read(cx)
            .ok()
            .and_then(|s| s.editor().map(|ed| ed.read(cx).list.viewport_bounds()));
        (bounds, scale)
    });

    if !out_dir.is_empty() {
        for f in &frames {
            save_png(out_path, &format!("p{}.png", f.idx), &f.img)?;
        }
    }

    let mut settled_ms = settled.ms;
    let mut first_note_diff = 0usize;
    let mut first_full_diff = 0usize;
    for (pos, f) in frames.iter().enumerate() {
        let full_px = full_diff_pixels(&f.img, &settled.img);
        let note_px = note_bounds.map_or(full_px, |b| changed_pixels_in(&f.img, &settled.img, b, scale));
        if pos == 0 {
            first_full_diff = full_px;
            first_note_diff = note_px;
        }
        if note_px == 0 && f.idle_unmeasured == 0 && f.spy == settled.spy && settled_ms == settled.ms {
            settled_ms = f.ms;
        }
        crate::log(&format!(
            "startup-frame {}: {:.1}ms tabs={} idle={} off={:.2} ch={:.1} spy={:?} tree_idle={} full_diff={} note_diff={}",
            f.idx, f.ms, f.tabs, f.idle_unmeasured, f.offset, f.content_h, f.spy, f.tree_idle, full_px, note_px
        ));
    }

    let f0 = &frames[0];
    Ok(format!(
        "presented={} first_ms={:.1} settled_ms={:.1} f0_tabs={} f0_idle={} f0_off={:.2}->{:.2} f0_spy={:?}->{:?} f0_note_diff={} f0_full_diff={}",
        frames.len(),
        f0.ms,
        settled_ms,
        f0.tabs,
        f0.idle_unmeasured,
        f0.offset,
        settled.offset,
        f0.spy,
        settled.spy,
        first_note_diff,
        first_full_diff,
    ))
}

/// `present-frames <dir> [count] [step_ms]`: like `record-frames`, but each
/// frame goes through the real present path the platform loop takes (next
/// frame callbacks, draw only when the window is dirty, present), so partial
/// redraw, layers and retained subtrees are what is captured.
#[cfg(windows)]
async fn present_frames(any: AnyWindowHandle, arg: &str, cx: &mut AsyncApp) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let dir = parts.next().ok_or("expected <dir> [count] [step_ms]")?;
    let count: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    let mut drawn = 0usize;
    for i in 0..count {
        cx.background_executor().timer(Duration::from_millis(step_ms)).await;
        let img = cx.update(|cx| {
            cx.update_window(any, |_, window, cx| {
                window.simulate_next_frame(cx);
                let dirty = window.is_dirty();
                if dirty {
                    let token = window.draw(cx);
                    token.clear(cx);
                }
                window.present_to_image().map(|img| (img, dirty)).map_err(|e| e.to_string())
            })
            .map_err(|e| e.to_string())?
        });
        let (img, dirty) = img?;
        drawn += usize::from(dirty);
        img.save(Path::new(dir).join(format!("f{i:04}.png"))).map_err(|e| e.to_string())?;
    }
    Ok(format!("frames={count} drawn={drawn}"))
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    #[test]
    fn d3d_present_steps_report_not_on_this_platform_off_windows() {
        for cmd in ["submenu-present-check", "startup-present-check", "present-frames"] {
            let err = super::unsupported_platform_step(cmd).unwrap().unwrap_err();
            assert!(err.contains("not on this platform"), "{cmd}: {err}");
        }
        assert!(super::unsupported_platform_step("other-step").is_none());
    }
}
