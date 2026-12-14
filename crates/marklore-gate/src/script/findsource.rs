use gpui::{AnyWindowHandle, App, Focusable, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

use super::{ActiveWindow, send};

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "find-word" => handle
            .update(cx, |ed, window, cx| {
                ed.toggle_find_word(window, cx);
                let word = ed.find.as_ref().is_some_and(|f| f.whole_word);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                format!("word={word} count={count}")
            })
            .map_err(|e| e.to_string()),
        "find-regex" => handle
            .update(cx, |ed, window, cx| {
                ed.toggle_find_regex(window, cx);
                let regex = ed.find.as_ref().is_some_and(|f| f.regex);
                let invalid = ed.find.as_ref().is_some_and(|f| f.invalid_regex);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                format!("regex={regex} invalid={invalid} count={count}")
            })
            .map_err(|e| e.to_string()),
        "find-replace-toggle" => handle
            .update(cx, |ed, window, cx| {
                ed.toggle_find_replace(window, cx);
                let open = ed.find_replace_open();
                format!("replace_open={open}")
            })
            .map_err(|e| e.to_string()),
        "find-replace-text" => handle
            .update(cx, |ed, _, cx| {
                if let Some(f) = &ed.find {
                    f.replace_input.update(cx, |r, cx| r.set_text(arg, cx));
                }
                String::new()
            })
            .map_err(|e| e.to_string()),
        "find-replace-focus" => handle
            .update(cx, |ed, window, cx| {
                if ed.find_replace_open()
                    && let Some(f) = &ed.find
                {
                    let focus = f.replace_input.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
                String::new()
            })
            .map_err(|e| e.to_string()),
        "find-replace" => handle
            .update(cx, |ed, window, cx| {
                ed.replace_current_find(window, cx);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1).unwrap_or(0);
                format!("{cur}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-replace-all" => handle
            .update(cx, |ed, window, cx| {
                ed.replace_all_find(window, cx);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1).unwrap_or(0);
                format!("{cur}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-to-source" => handle
            .update(cx, |ed, window, cx| {
                ed.open_find_in_source(window, cx);
                let mode = ed.modes.mode.name();
                let query = ed.find_input.read(cx).text.clone();
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1);
                format!("mode={mode} query={query:?} cur={cur:?}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-full-state" => handle
            .read(cx)
            .map(|ed| match &ed.find {
                Some(f) => format!(
                    "open query={:?} replace={:?} replace_open={} cur={:?}/{} capped={} case={} word={} regex={} invalid={}",
                    ed.find_input.read(cx).text,
                    f.replace_input.read(cx).text,
                    ed.find_replace_open(),
                    f.current.map(|i| i + 1),
                    f.count(),
                    f.capped,
                    f.case_sensitive,
                    f.whole_word,
                    f.regex,
                    f.invalid_regex,
                ),
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "source-caption" => handle
            .read(cx)
            .and_then(|ed| {
                let src = ed
                    .modes
                    .source
                    .as_ref()
                    .filter(|_| ed.modes.is_source())
                    .ok_or("not in Source mode")?;
                Ok(crate::source::caption_text(&src.read(cx).buf))
            })
            .map_err(|e| e.to_string()),
        "source-rclick" => {
            let any: AnyWindowHandle = (*handle).into();
            let pos = {
                let ed = handle.read(cx)?;
                let src = ed
                    .modes
                    .source
                    .as_ref()
                    .filter(|_| ed.modes.is_source())
                    .ok_or("not in Source mode")?
                    .read(cx);
                let at = if arg.trim().is_empty() {
                    src.buf.head
                } else {
                    src.buf
                        .text
                        .find(arg)
                        .ok_or_else(|| format!("source text {arg:?} not found"))?
                };
                src.point_for_offset(at)
                    .ok_or("source target offset not painted")?
            };
            let modifiers = Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Right,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            Ok(format!("at {:.0},{:.0}", f32::from(pos.x), f32::from(pos.y)))
        }
    )
}
