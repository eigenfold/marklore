use gpui::{
    AnyWindowHandle, App, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput, Point, Pixels, point, px,
};
use marklore_core::edit::TextPath;

use super::mouse::ensure_click_visible;
use super::{ActiveWindow, draw, send};
use crate::rawdraw::codetoolbar::{shot_diagram_copy, shot_menu, shot_toolbar, CodeToolbarSnapshot, DiagramCopySnapshot};
use crate::rawdraw::hscroll;

fn code_paths(handle: &ActiveWindow, cx: &App) -> Result<(gpui::EntityId, Vec<TextPath>), String> {
    let entity = handle.entity(cx)?;
    let ed_id = entity.entity_id();
    let ed = entity.read(cx);
    let paths = (0..ed.doc.blocks.len())
        .flat_map(|b| ed.doc.places_in(b))
        .filter(|p| ed.doc.is_code(p))
        .collect();
    Ok((ed_id, paths))
}

fn nth_code_snapshot(handle: &ActiveWindow, n: usize, cx: &App) -> Result<CodeToolbarSnapshot, String> {
    let (ed_id, paths) = code_paths(handle, cx)?;
    let path = paths
        .get(n)
        .ok_or_else(|| format!("code block {n} not found"))?;
    shot_toolbar(Some(ed_id), path).ok_or_else(|| format!("code block {n} toolbar not painted"))
}

fn nth_diagram_copy_snapshot(handle: &ActiveWindow, n: usize, cx: &App) -> Result<DiagramCopySnapshot, String> {
    let entity = handle.entity(cx)?;
    let ed_id = entity.entity_id();
    let ed = entity.read(cx);
    let path = ed
        .diagram_paths()
        .get(n.wrapping_sub(1))
        .cloned()
        .ok_or_else(|| format!("diagram {n} not found"))?;
    shot_diagram_copy(Some(ed_id), &path).ok_or_else(|| format!("diagram {n} copy button not painted"))
}

fn click_point(any: AnyWindowHandle, position: Point<Pixels>, cx: &mut App) -> Result<(), String> {
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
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

fn drag_horizontal(
    any: AnyWindowHandle,
    start: Point<Pixels>,
    dx: f32,
    cx: &mut App,
) -> Result<(), String> {
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    send(
        any,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: start,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    )?;
    draw(any, cx);
    let end = point(start.x + px(dx), start.y);
    send(
        any,
        PlatformInput::MouseMove(MouseMoveEvent {
            position: end,
            pressed_button: Some(button),
            modifiers,
        }),
        cx,
    )?;
    draw(any, cx);
    send(
        any,
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: end,
            modifiers,
            click_count: 1,
        }),
        cx,
    )?;
    Ok(())
}

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "code-toolbar-state" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let snap = nth_code_snapshot(handle, n, cx)?;
            let hs = hscroll::snapshot(&snap.hscroll_key);
            let hs_str = match hs {
                Some(h) => format!("shown={} offset={:.1} max={:.1}", h.shown, h.offset_x, h.max_x),
                None => "shown=false offset=0.0 max=0.0".to_string(),
            };
            Ok(format!(
                "lang={:?} params={:?} wrap={} copied={} picker={} {}",
                snap.lang, snap.params, snap.wrap, snap.copied, snap.picker_open, hs_str
            ))
        },
        "click-code-copy" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let (ed_id, paths) = code_paths(handle, cx)?;
            let path = paths.get(n).ok_or_else(|| format!("code block {n} not found"))?.clone();
            let pos = ensure_click_visible(handle, any, cx, |_| {
                let snap = shot_toolbar(Some(ed_id), &path).ok_or_else(|| format!("code block {n} toolbar not painted"))?;
                let b = snap.copy_bounds.ok_or("copy button not painted")?;
                Ok((b.center(), b.top(), b.bottom()))
            })?;
            click_point(any, pos, cx)?;
            Ok(String::new())
        },
        "click-code-wrap" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let (ed_id, paths) = code_paths(handle, cx)?;
            let path = paths.get(n).ok_or_else(|| format!("code block {n} not found"))?.clone();
            let pos = ensure_click_visible(handle, any, cx, |_| {
                let snap = shot_toolbar(Some(ed_id), &path).ok_or_else(|| format!("code block {n} toolbar not painted"))?;
                let b = snap.wrap_bounds.ok_or("wrap button not painted")?;
                Ok((b.center(), b.top(), b.bottom()))
            })?;
            click_point(any, pos, cx)?;
            Ok(String::new())
        },
        "click-code-lang" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let (ed_id, paths) = code_paths(handle, cx)?;
            let path = paths.get(n).ok_or_else(|| format!("code block {n} not found"))?.clone();
            let pos = ensure_click_visible(handle, any, cx, |_| {
                let snap = shot_toolbar(Some(ed_id), &path).ok_or_else(|| format!("code block {n} toolbar not painted"))?;
                let b = snap.lang_bounds.ok_or("lang button not painted")?;
                Ok((b.center(), b.top(), b.bottom()))
            })?;
            click_point(any, pos, cx)?;
            Ok(String::new())
        },
        "code-lang-menu" => {
            let Some(m) = shot_menu() else {
                return Ok("open=false".to_string());
            };
            let first = m.items.first().map(String::as_str).unwrap_or("");
            Ok(format!("open=true count={} active={} first={first:?}", m.count, m.active))
        },
        "pick-code-lang-row" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad row {arg:?}"))?;
            let m = shot_menu().ok_or("language menu not open")?;
            let b = m.row_bounds.get(ix).copied().ok_or_else(|| format!("row {ix} not painted"))?;
            click_point(any, b.center(), cx)?;
            Ok(String::new())
        },
        "drag-code-hscroll" => {
            let mut parts = arg.split_whitespace();
            let n: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <n> <dx>")?;
            let dx: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <n> <dx>")?;
            let snap = nth_code_snapshot(handle, n, cx)?;
            let hs = hscroll::snapshot(&snap.hscroll_key).ok_or("no hscroll snapshot")?;
            let thumb = hs.thumb.ok_or("code hscroll thumb not shown")?;
            drag_horizontal(any, thumb.center(), dx, cx)?;
            let after = hscroll::snapshot(&snap.hscroll_key).ok_or("no hscroll snapshot after")?;
            Ok(format!("offset={:.1} max={:.1}", after.offset_x, after.max_x))
        },
        "table-hscroll" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad table index {arg:?}"))?;
            let ed = handle.read(cx)?;
            let tables = ed.visible_tables();
            let (path, boxes) = tables.get(n).ok_or_else(|| format!("table {n} not on screen"))?;
            let key = format!("table:{}:{path:?}", ed.table_hits.scope_id());
            let cell_x = boxes.rows.first().map_or(0.0, |b| f32::from(b.left()));
            match hscroll::snapshot(&key) {
                Some(h) if h.shown => {
                    let t = h.thumb.map_or("none".to_string(), |b| {
                        format!("{:.1},{:.1},{:.1},{:.1}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height))
                    });
                    Ok(format!("shown=true offset={:.1} max={:.1} thumb={t} cell_x={cell_x:.1}", h.offset_x, h.max_x))
                }
                _ => Ok(format!("shown=false offset=0.0 max=0.0 thumb=none cell_x={cell_x:.1}")),
            }
        },
        "drag-table-hscroll" => {
            let mut parts = arg.split_whitespace();
            let n: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <n> <dx>")?;
            let dx: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <n> <dx>")?;
            let (key, thumb) = {
                let ed = handle.read(cx)?;
                let tables = ed.visible_tables();
                let (path, _) = tables.get(n).ok_or_else(|| format!("table {n} not on screen"))?;
                let key = format!("table:{}:{path:?}", ed.table_hits.scope_id());
                let hs = hscroll::snapshot(&key).ok_or("no table hscroll snapshot")?;
                let thumb = hs.thumb.ok_or("table hscroll thumb not shown")?;
                (key, thumb)
            };
            drag_horizontal(any, thumb.center(), dx, cx)?;
            let after = hscroll::snapshot(&key).ok_or("no table hscroll snapshot after")?;
            let cell_x = handle.read(cx)?.visible_tables().get(n)
                .and_then(|(_, b)| b.rows.first())
                .map_or(0.0, |b| f32::from(b.left()));
            Ok(format!("offset={:.1} max={:.1} cell_x={cell_x:.1}", after.offset_x, after.max_x))
        },
        "columns-details-state" => {
            fn count_nested_cols(b: &marklore_core::Block, in_container: bool) -> usize {
                match b {
                    marklore_core::Block::Columns(cols) => {
                        let self_hit = usize::from(in_container);
                        let sub: usize = cols.iter()
                            .flat_map(|c| c.blocks.iter())
                            .map(|child| count_nested_cols(child, true))
                            .sum();
                        self_hit + sub
                    }
                    marklore_core::Block::Details { children, .. }
                    | marklore_core::Block::Quote(children) => {
                        children.iter().map(|c| count_nested_cols(c, true)).sum()
                    }
                    marklore_core::Block::List { items, .. } => {
                        items.iter().flat_map(|it| it.blocks.iter()).map(|c| count_nested_cols(c, true)).sum()
                    }
                    _ => 0,
                }
            }
            let ed = handle.read(cx)?;
            let nested_cols: usize = ed.doc.blocks.iter()
                .map(|e| count_nested_cols(&e.block, false))
                .sum();
            let inner_rects: Vec<String> = ed.painted.iter()
                .filter(|(p, _)| p.steps.iter().filter(|s| matches!(s, marklore_core::edit::Step::Column(..))).count() >= 2)
                .map(|(p, (b, _))| format!("{:?}:({:.1},{:.1},{:.1}x{:.1})", p.steps, f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height)))
                .collect();
            let block_heights: Vec<String> = (0..ed.doc.blocks.len())
                .filter_map(|ix| {
                    let h = ed.list.bounds_for_item(ix).map(|b| f32::from(b.size.height))?;
                    Some(format!("{ix}:{h:.1}"))
                })
                .collect();
            Ok(format!(
                "nested_cols={nested_cols} inner_rects=[{}] block_heights=[{}]",
                inner_rects.join(", "),
                block_heights.join(", ")
            ))
        },
        "diagram-copy-state" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let snap = nth_diagram_copy_snapshot(handle, n, cx)?;
            let b_str = snap.copy_bounds.map_or_else(
                || "none".to_string(),
                |b| format!("{:.1},{:.1},{:.1}x{:.1}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height)),
            );
            Ok(format!("copied={} bounds={b_str}", snap.copied))
        },
        "click-diagram-copy" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let (ed_id, path) = {
                let entity = handle.entity(cx)?;
                let path = entity
                    .read(cx)
                    .diagram_paths()
                    .get(n.wrapping_sub(1))
                    .cloned()
                    .ok_or_else(|| format!("diagram {n} not found"))?;
                (entity.entity_id(), path)
            };
            let pos = ensure_click_visible(handle, any, cx, |_| {
                let snap = shot_diagram_copy(Some(ed_id), &path)
                    .ok_or_else(|| format!("diagram {n} copy button not painted"))?;
                let b = snap.copy_bounds.ok_or("diagram copy button not painted")?;
                Ok((b.center(), b.top(), b.bottom()))
            })?;
            click_point(any, pos, cx)?;
            Ok(String::new())
        },
        "code-fold-state" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let snap = nth_code_snapshot(handle, n, cx)?;
            Ok(format!(
                "foldable={} collapsed={} lines={} body_h={:.1}",
                snap.foldable,
                snap.collapsed,
                snap.fold_lines.unwrap_or(0),
                snap.body_height
            ))
        },
        "click-code-fold" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let (ed_id, paths) = code_paths(handle, cx)?;
            let path = paths.get(n).ok_or_else(|| format!("code block {n} not found"))?.clone();
            let pos = ensure_click_visible(handle, any, cx, |_| {
                let snap = shot_toolbar(Some(ed_id), &path).ok_or_else(|| format!("code block {n} toolbar not painted"))?;
                let b = snap.fold_bounds.ok_or("fold button not painted")?;
                Ok((b.center(), b.top(), b.bottom()))
            })?;
            click_point(any, pos, cx)?;
            Ok(String::new())
        },
    )
}
