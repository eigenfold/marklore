use gpui::{AnyWindowHandle, App, Bounds, Pixels};

use crate::editsplit::ActivePane;
use crate::script::{ActiveWindow, draw};

fn bounds_center_str(b: Bounds<Pixels>) -> String {
    let cx = f32::from(b.origin.x) + f32::from(b.size.width) * 0.5;
    let cy = f32::from(b.origin.y) + f32::from(b.size.height) * 0.5;
    format!(
        "{cx:.1} {cy:.1} x={:.1} y={:.1} w={:.1} h={:.1}",
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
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
        "split-state" => {
            draw(any, cx);
            let ed = handle.entity(cx)?.clone();
            let e = ed.read(cx);
            let cfg = crate::settings::current();
            let last_pane = match e.modes.last_pane() {
                ActivePane::Preview => "preview",
                ActivePane::Source => "source",
            };
            let source_top = e
                .modes
                .source
                .as_ref()
                .map(|s| s.read(cx).top_line() as isize)
                .unwrap_or(-1);
            Ok(format!(
                "mode={} split_shown={} rich_active={} rich_ok={} rich_blocked={} rich_edit={} edit_split={} split={} last_pane={} rich_target={} preview_top={} source_top={} click_count={}",
                e.modes.mode.name(),
                e.is_split_shown(),
                e.rich_active(),
                e.modes.rich_ok,
                e.modes.rich_blocked,
                cfg.rich_edit,
                cfg.edit_split,
                cfg.split,
                last_pane,
                e.rich_target(),
                e.list.logical_scroll_top().item_ix,
                source_top,
                e.modes.last_preview_click_count,
            ))
        },
        "split-divider-pos" => {
            draw(any, cx);
            let b = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .split_drag
                .divider_bounds
                .get()
                .ok_or_else(|| "split divider not laid out".to_string())?;
            Ok(bounds_center_str(b))
        },
        "split-pane-pos" => {
            draw(any, cx);
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let b = match arg.trim() {
                "source" => shell.split_drag.source_bounds.get(),
                "preview" => shell.split_drag.preview_bounds.get(),
                "panes" => shell.split_drag.panes_bounds.get(),
                other => return Err(format!("expected source, preview or panes, got {other:?}")),
            }
            .ok_or_else(|| format!("split pane {arg:?} not laid out"))?;
            Ok(bounds_center_str(b))
        },
        "settings-switch-pos" => {
            draw(any, cx);
            let key = arg.trim();
            let b = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .settings_panel
                .as_ref()
                .and_then(|p| p.switch_anchors.borrow().get(key).copied())
                .ok_or_else(|| format!("settings switch {key:?} not laid out"))?;
            Ok(bounds_center_str(b))
        },
        "source-scroll" => {
            let delta: isize = arg
                .trim()
                .parse()
                .map_err(|_| format!("invalid line delta: {arg:?}"))?;
            let ed = handle.entity(cx)?.clone();
            let src = ed
                .read(cx)
                .modes
                .source
                .clone()
                .ok_or_else(|| "no source view active".to_string())?;
            src.update(cx, |s, cx| s.scroll_by_lines(delta, cx));
            draw(any, cx);
            Ok(format!("source_top={}", src.read(cx).top_line()))
        },
        "source-scroll-to" => {
            let offset: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("invalid offset: {arg:?}"))?;
            let ed = handle.entity(cx)?.clone();
            let src = ed
                .read(cx)
                .modes
                .source
                .clone()
                .ok_or_else(|| "no source view active".to_string())?;
            src.update(cx, |s, cx| {
                let target = s.buf.line_of(offset.min(s.buf.text.len())) as isize;
                let cur = s.top_line() as isize;
                s.scroll_by_lines(target - cur, cx);
            });
            draw(any, cx);
            Ok(format!("source_top={}", src.read(cx).top_line()))
        },
    )
}
