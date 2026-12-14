use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AsyncApp, Modifiers, MouseMoveEvent, Pixels, PlatformInput, Point,
    ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px,
};

use super::{ActiveWindow, draw, send};
use crate::editor::Editor;
use crate::scrollbar::estimated_metrics;

fn menu_target_point(ed: &Editor, dx: f32, dy: f32) -> Result<Point<Pixels>, String> {
    let b = ed.breadcrumb.menu_scroll.bounds();
    let rect = if b.size.width > px(0.0) && b.size.height > px(0.0) {
        b
    } else {
        ed.breadcrumb
            .menu_bounds
            .get()
            .ok_or_else(|| "breadcrumb menu bounds missing".to_string())?
    };
    Ok(rect.center() + point(px(dx), px(dy)))
}

fn format_state(ed: &Editor) -> String {
    let scroll_y = ed.breadcrumb.menu_scroll_offset_y();
    let max_y = f32::from(ed.breadcrumb.menu_scroll.max_offset().y).max(0.0);
    let (note_y, _, _) = estimated_metrics(&ed.list);
    let bounds_str = match ed.breadcrumb.menu_bounds.get() {
        Some(b) => format!(
            "({:.0},{:.0},{:.0}x{:.0})",
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height)
        ),
        None => "none".to_string(),
    };
    format!(
        "open={:?} pinned={} menu_hov={} sep_hov={:?} timer={} close={:?} scroll={scroll_y:.2}/{max_y:.2} bounds={bounds_str} note_y={:.2}",
        ed.breadcrumb.open_menu,
        ed.breadcrumb.pinned,
        ed.breadcrumb.menu_hovered,
        ed.breadcrumb.sep_hovered,
        ed.breadcrumb.close_timer.is_some(),
        ed.breadcrumb.last_close_caller,
        f32::from(note_y),
    )
}

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "breadcrumb-debug" => handle.read(cx).map(format_state),
        "breadcrumb-menu-hover" => {
            let nums: Vec<f32> = arg
                .split_whitespace()
                .map(str::parse::<f32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let (dx, dy) = match nums[..] {
                [] => (0.0, 0.0),
                [dx, dy] => (dx, dy),
                _ => return Err("expected [DX DY]".into()),
            };
            let pos = menu_target_point(handle.read(cx)?, dx, dy)?;
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            Ok(format!("pos=({:.1},{:.1})", f32::from(pos.x), f32::from(pos.y)))
        },
        "breadcrumb-menu-wheel" => {
            let nums: Vec<f32> = arg
                .split_whitespace()
                .map(str::parse::<f32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let (dx, dy, delta) = match nums[..] {
                [delta] => (0.0, 0.0, delta),
                [dx, dy, delta] => (dx, dy, delta),
                _ => return Err("expected [DX DY] DELTA".into()),
            };
            let pos = menu_target_point(handle.read(cx)?, dx, dy)?;
            send(
                any,
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Lines(point(0.0, delta / 20.0)),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            )?;
            Ok(format!("wheel={delta:.1} at=({:.1},{:.1})", f32::from(pos.x), f32::from(pos.y)))
        },
    )
}

pub(super) async fn trace(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let count: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(16);
    for i in 0..count {
        cx.background_executor()
            .timer(Duration::from_millis(step_ms))
            .await;
        cx.update(|cx| draw(any, cx));
        let line = cx.update(|cx| handle.read(cx).map(format_state))?;
        crate::log(&format!("bc-trace f={i} {line}"));
    }
    Ok(format!("frames={count}"))
}
