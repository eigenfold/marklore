use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AsyncApp, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, point, px,
};

use super::mouse::{MOUSE, point_of};
use super::{ActiveWindow, draw, send};
use crate::rawdraw::codetoolbar::shot_toolbars_for;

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

/// The note the preview shows.
fn shown_note(handle: &ActiveWindow, cx: &App) -> Result<Option<PathBuf>, String> {
    let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
    Ok(shell.note_peek().read(cx).active_path().map(Path::to_path_buf))
}

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "preview-kb-state" => {
            let shell_peek = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().clone();
            Ok(handle.update(cx, |ed, w, cx| {
                let pk = shell_peek.read(cx);
                let scroll = pk.loaded().map(|l| {
                    let t = l.list.logical_scroll_top();
                    format!("{}:{:.1}", t.item_ix, f32::from(t.offset_in_item))
                }).unwrap_or_else(|| "none".into());
                let sel_len = pk.preview_selection_text().len();
                format!(
                    "focused_link={:?} visible={} card_focused={} editor_focused={} preview_size={} settings_preview_size={} scroll_top={} sel_len={}",
                    ed.prose_peek.focused_link_dest().unwrap_or("none"),
                    pk.is_visible(),
                    pk.is_card_focused(w),
                    ed.focus.is_focused(w),
                    pk.preview_size(),
                    crate::settings::current().preview_size,
                    scroll,
                    sel_len,
                )
            })?)
        },
        "preview-card-select" => {
            let mut parts = arg.split_whitespace();
            let b0: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <from_block> <to_block>")?;
            let b1: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("expected <from_block> <to_block>")?;
            let (start, end) = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let pk = shell.note_peek().read(cx);
                let r0 = pk.painted_flat_bounds(b0).ok_or_else(|| format!("preview flat {b0} not painted"))?;
                let r1 = pk.painted_flat_bounds(b1).ok_or_else(|| format!("preview flat {b1} not painted"))?;
                (
                    point(r0.origin.x + px(4.0), r0.center().y),
                    point(r1.right() - px(4.0), r1.center().y),
                )
            };
            let modifiers = Modifiers::default();
            let button = MouseButton::Left;
            send(any, PlatformInput::MouseDown(MouseDownEvent {
                button, position: start, modifiers, click_count: 1, first_mouse: false,
            }), cx)?;
            draw(any, cx);
            send(any, PlatformInput::MouseMove(MouseMoveEvent {
                position: end, pressed_button: Some(button), modifiers,
            }), cx)?;
            draw(any, cx);
            send(any, PlatformInput::MouseUp(MouseUpEvent {
                button, position: end, modifiers, click_count: 1,
            }), cx)?;
            draw(any, cx);
            let sel = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().read(cx).preview_selection_text();
            Ok(format!("{sel:?}"))
        },
        "preview-card-copy" => {
            Ok(crate::editor::read_test_clipboard_text().unwrap_or_default())
        },
        "preview-code-copy" => {
            let n: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let card_bounds = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().read(cx).card_bounds().ok_or("preview card not painted")?;
            let snaps: Vec<_> = shot_toolbars_for(None)
                .into_iter()
                .filter(|(_, s)| s.copy_bounds.is_some_and(|b| card_bounds.contains(&b.center())))
                .collect();
            let (path, snap) = snaps.get(n).ok_or_else(|| format!("preview code block {n} not found"))?.clone();
            let btn = snap.copy_bounds.ok_or("preview code copy button not painted")?;
            click_point(any, btn.center(), cx)?;
            draw(any, cx);
            let after = shot_toolbars_for(None)
                .into_iter()
                .find(|(p, _)| *p == path)
                .map(|(_, s)| s.copied)
                .unwrap_or(false);
            let clip = crate::editor::read_test_clipboard_text().unwrap_or_default();
            Ok(format!("copied={after} clip={clip:?}"))
        },
        "preview-settings-check" => {
            let key = arg.trim();
            let path = crate::settings_path();
            let loaded = crate::settings::Settings::load(&path);
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let has_key = !key.is_empty() && raw.lines().any(|l| l.trim() == key);
            Ok(format!("preview_size={} has_key={has_key}", loaded.preview_size))
        },
        "topbar-state" => {
            let b = crate::tabs::shot_topbar_bounds();
            let fmt_b = |opt: Option<gpui::Bounds<Pixels>>| -> String {
                match opt {
                    Some(r) => format!(
                        "{:.0},{:.0},{:.0}x{:.0}",
                        f32::from(r.origin.x),
                        f32::from(r.origin.y),
                        f32::from(r.size.width),
                        f32::from(r.size.height),
                    ),
                    None => "none".into(),
                }
            };
            let tip = if b.wide { "切换为窄版" } else { "切换为宽版" };
            Ok(format!(
                "has_note={} wide={} width_tip={:?} open={} save={} export={} width={} theme={} settings={}",
                b.has_note,
                b.wide,
                tip,
                fmt_b(b.open),
                fmt_b(b.save),
                fmt_b(b.export),
                fmt_b(b.width_toggle),
                fmt_b(b.theme),
                fmt_b(b.settings),
            ))
        },
        "topbar-click" => {
            let b = crate::tabs::shot_topbar_bounds();
            let which = arg.trim();
            let bounds = match which {
                "open" => b.open,
                "save" => b.save,
                "export" => b.export,
                "width-toggle" => b.width_toggle,
                "theme" => b.theme,
                "settings" => b.settings,
                _ => return Err(format!("unknown topbar button {which:?}")),
            }
            .ok_or_else(|| format!("topbar button {which:?} not painted"))?;
            click_point(any, bounds.center(), cx)?;
            draw(any, cx);
            Ok(format!("clicked {which}"))
        },
        "wide-state" => {
            let cfg = crate::settings::current();
            let persisted = crate::settings::Settings::load(&crate::settings_path()).wide;
            let col_w = handle
                .0
                .read(cx)
                .ok()
                .and_then(|s| {
                    s.editor().map(|ed| {
                        let e = ed.read(cx);
                        e.column_width_for_list(e.live_list_width(None))
                    })
                })
                .unwrap_or_else(|| cfg.column_width_in(16.0, 0.0));
            let dirty = handle
                .0
                .read(cx)
                .ok()
                .and_then(|s| s.editor().map(|ed| ed.read(cx).is_dirty()))
                .unwrap_or(false);
            Ok(format!(
                "wide={} persisted={} col_w={:.1} dirty={}",
                cfg.wide, persisted, col_w, dirty
            ))
        },
        "tree-refresh-state" => {
            let (refresh, add) = crate::tree::shot_tree_header_bounds();
            let fmt_b = |opt: Option<gpui::Bounds<Pixels>>| -> String {
                match opt {
                    Some(r) => format!(
                        "{:.0},{:.0},{:.0}x{:.0}",
                        f32::from(r.origin.x),
                        f32::from(r.origin.y),
                        f32::from(r.size.width),
                        f32::from(r.size.height),
                    ),
                    None => "none".into(),
                }
            };
            let query = handle
                .0
                .read(cx)
                .map(|s| s.library_search_query(cx))
                .unwrap_or_default();
            Ok(format!(
                "refresh={} add={} search_query={:?}",
                fmt_b(refresh),
                fmt_b(add),
                query,
            ))
        },
        "tree-refresh-click" => {
            let (refresh, _) = crate::tree::shot_tree_header_bounds();
            let bounds = refresh.ok_or("library-refresh button not painted")?;
            click_point(any, bounds.center(), cx)?;
            draw(any, cx);
            Ok("clicked library-refresh".to_string())
        },
        "preview-clip-check" => {
            let rect_json = |b: gpui::Bounds<Pixels>| -> serde_json::Value {
                serde_json::json!([
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                ])
            };
            let rect_inside = |inner: gpui::Bounds<Pixels>, outer: gpui::Bounds<Pixels>| -> bool {
                let tol = px(1.0);
                inner.origin.x + tol >= outer.origin.x
                    && inner.origin.y + tol >= outer.origin.y
                    && inner.right() <= outer.right() + tol
                    && inner.bottom() <= outer.bottom() + tol
            };
            let (ed_id, card, body) = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let pk_handle = shell.note_peek();
                let pk = pk_handle.read(cx);
                (
                    pk_handle.entity_id(),
                    pk.card_bounds(),
                    pk.body_bounds(),
                )
            };
            let snap = crate::motion::preview_hover_overlay_snapshot(ed_id);
            let mut violations: Vec<String> = Vec::new();
            if card.is_none() {
                violations.push("missing card_bounds".into());
            }
            if body.is_none() {
                violations.push("missing body_bounds".into());
            }
            if let (Some(c), Some(b)) = (card, body)
                && !rect_inside(b, c)
            {
                violations.push("body_bounds outside card_bounds".into());
            }
            if !snap.editor_lit.is_empty() {
                violations.push(format!("editor overlay lit during preview: {:?}", snap.editor_lit));
            }
            if let (Some(clip), Some(b)) = (snap.preview_clip, body)
                && !rect_inside(clip, b)
            {
                violations.push("preview_clip outside body_bounds".into());
            }
            if let Some(b) = body {
                for (label, eff) in &snap.preview_painted {
                    if !rect_inside(*eff, b) {
                        violations.push(format!("painted entry {label:?} outside body_bounds"));
                    }
                }
            }
            if arg.trim() == "expect_lit" && snap.preview_lit.is_empty() {
                violations.push("expected preview overlay lit".into());
            }
            Ok(serde_json::json!({
                "ok": violations.is_empty(),
                "card": card.map(rect_json),
                "body": body.map(rect_json),
                "clip": snap.preview_clip.map(rect_json),
                "editor_lit": snap.editor_lit,
                "preview_entries": snap.preview_entries,
                "preview_hovered": snap.preview_hovered,
                "preview_lit": snap.preview_lit,
                "preview_painted": snap.preview_painted.iter().map(|(l, r)| serde_json::json!([l, rect_json(*r)])).collect::<Vec<_>>(),
                "violations": violations,
            })
            .to_string())
        },
        "peek-hover-badge" => {
            let (block_ix, pos) = {
                let ed = handle.read(cx)?;
                let target_ix = if arg.trim().is_empty() {
                    ed.backlinks
                        .targets
                        .first()
                        .map(|t| t.block_ix)
                        .ok_or_else(|| "no backlink targets".to_string())?
                } else {
                    arg.trim()
                        .parse::<usize>()
                        .map_err(|_| format!("bad block {arg:?}"))?
                };
                let b = ed
                    .backlinks
                    .badge_hits
                    .borrow()
                    .get(&target_ix)
                    .copied()
                    .ok_or_else(|| format!("backlink badge {target_ix} not painted"))?;
                (target_ix, b.center())
            };
            MOUSE.with(|m| m.set(pos));
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            Ok(format!("block={block_ix} at={:.0},{:.0}", f32::from(pos.x), f32::from(pos.y)))
        },
        "peek-geom" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let pk = shell.note_peek().read(cx);
            let fmt_b = |b: Option<gpui::Bounds<Pixels>>| {
                b.map_or_else(
                    || "none".to_string(),
                    |r| {
                        format!(
                            "{:.0},{:.0}@{:.0}x{:.0}",
                            f32::from(r.left()),
                            f32::from(r.top()),
                            f32::from(r.size.width),
                            f32::from(r.size.height),
                        )
                    },
                )
            };
            let (bl_card, bl_pinned, bl_close_t, bl_eye1) = shell
                .editor()
                .map(|ed| {
                    let e = ed.read(cx);
                    (
                        e.backlinks.card_bounds(),
                        e.backlinks.card.as_ref().is_some_and(|c| c.pinned),
                        e.backlinks.has_close_timer(),
                        e.backlinks
                            .card
                            .as_ref()
                            .and_then(|c| c.peek_btn_bounds.borrow().get(&0).copied()),
                    )
                })
                .unwrap_or((None, false, false, None));
            Ok(format!(
                "bl_card={} bl_pinned={bl_pinned} bl_close_timer={bl_close_t} bl_eye1={} peek_card={} peek_pin={} peek_leave_timer={}",
                fmt_b(bl_card),
                fmt_b(bl_eye1),
                fmt_b(pk.card_bounds()),
                fmt_b(pk.header_button_bounds("preview-pin")),
                pk.has_leave_timer(),
            ))
        },
        "peek-header-click" => {
            let mut parts = arg.split_whitespace();
            let btn_id = parts.next().ok_or("peek-header-click needs <button_id> [jitter]")?;
            let jitter = parts.next() == Some("jitter");
            let pos = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                shell
                    .note_peek()
                    .read(cx)
                    .header_button_bounds(btn_id)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("peek header button {btn_id:?} not painted"))?
            };
            MOUSE.with(|m| m.set(pos));
            if jitter {
                let modifiers = Modifiers::default();
                let button = MouseButton::Left;
                send(
                    any,
                    PlatformInput::MouseDown(MouseDownEvent {
                        button,
                        position: pos,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                )?;
                let jpos = point(pos.x + px(2.0), pos.y + px(1.0));
                MOUSE.with(|m| m.set(jpos));
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: jpos,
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
                        position: jpos,
                        modifiers,
                        click_count: 1,
                    }),
                    cx,
                )?;
            } else {
                click_point(any, pos, cx)?;
            }
            draw(any, cx);
            handle
                .0
                .read(cx)
                .map(|s| s.note_peek().read(cx).peek_debug_state())
                .map_err(|e| e.to_string())
        },
        "peek-win-state" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let pk = shell.note_peek().read(cx);
            let card = pk.card_bounds().map_or_else(
                || "none".to_string(),
                |b| {
                    format!(
                        "{:.0},{:.0}@{:.0}x{:.0}",
                        f32::from(b.left()),
                        f32::from(b.top()),
                        f32::from(b.size.width),
                        f32::from(b.size.height),
                    )
                },
            );
            let menu = pk.ctx_menu_bounds().map_or_else(
                || "none".to_string(),
                |b| {
                    format!(
                        "{:.0},{:.0}@{:.0}x{:.0}",
                        f32::from(b.left()),
                        f32::from(b.top()),
                        f32::from(b.size.width),
                        f32::from(b.size.height),
                    )
                },
            );
            let ed_y = shell
                .editor()
                .and_then(|ed| ed.read(cx).list.bounds_for_item(0))
                .map(|b| format!("{:.1}", f32::from(b.top())))
                .unwrap_or_else(|| "none".into());
            Ok(format!(
                "visible={} pinned={} deleted={} can_back={} ctx_menu={} card={} title={:?} path={:?} ed_b0_y={}",
                pk.is_visible(),
                pk.is_pinned(),
                pk.is_source_deleted(),
                pk.can_go_back(),
                menu,
                card,
                pk.title(),
                pk.path_label(),
                ed_y,
            ))
        },
        "peek-drag-header" => {
            let mut parts = arg.split_whitespace();
            let dx: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("peek-drag-header needs <dx> <dy> [steps]")?;
            let dy: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("peek-drag-header needs <dx> <dy> [steps]")?;
            let steps: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(6).max(1);
            let card = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .note_peek()
                .read(cx)
                .card_bounds()
                .ok_or("peek card not painted")?;
            let start = point(card.left() + px(48.0), card.top() + px(16.0));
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
            let mut frames = Vec::with_capacity(steps + 1);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let pos = point(px(f32::from(start.x) + dx * t), px(f32::from(start.y) + dy * t));
                MOUSE.with(|m| m.set(pos));
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: Some(button),
                        modifiers,
                    }),
                    cx,
                )?;
                draw(any, cx);
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let cb = shell.note_peek().read(cx).card_bounds();
                let ed_y = shell
                    .editor()
                    .and_then(|ed| ed.read(cx).list.bounds_for_item(0))
                    .map(|b| f32::from(b.top()))
                    .unwrap_or(-1.0);
                let r_s = cb.map_or_else(
                    || "none".into(),
                    |b| format!("{:.0},{:.0}@{:.0}x{:.0}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height)),
                );
                frames.push(format!("f{i}:{r_s}:ey={ed_y:.1}"));
            }
            let end = point(px(f32::from(start.x) + dx), px(f32::from(start.y) + dy));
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
            draw(any, cx);
            Ok(frames.join(" "))
        },
        "peek-resize-edge" => {
            let mut parts = arg.split_whitespace();
            let edge = parts.next().ok_or("peek-resize-edge needs <edge> <dx> <dy> [steps]")?;
            let dx: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("bad dx")?;
            let dy: f32 = parts.next().and_then(|s| s.parse().ok()).ok_or("bad dy")?;
            let steps: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(6).max(1);
            let card = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .note_peek()
                .read(cx)
                .card_bounds()
                .ok_or("peek card not painted")?;
            let start = match edge {
                "n" => point(card.center().x, card.top()),
                "s" => point(card.center().x, card.bottom()),
                "w" => point(card.left(), card.center().y),
                "e" => point(card.right(), card.center().y),
                "nw" => point(card.left(), card.top()),
                "ne" => point(card.right(), card.top()),
                "sw" => point(card.left(), card.bottom()),
                "se" => point(card.right(), card.bottom()),
                _ => return Err(format!("unknown edge {edge:?}")),
            };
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
            let mut frames = Vec::with_capacity(steps + 1);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let pos = point(px(f32::from(start.x) + dx * t), px(f32::from(start.y) + dy * t));
                MOUSE.with(|m| m.set(pos));
                send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: Some(button),
                        modifiers,
                    }),
                    cx,
                )?;
                draw(any, cx);
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let cb = shell.note_peek().read(cx).card_bounds();
                let ed_y = shell
                    .editor()
                    .and_then(|ed| ed.read(cx).list.bounds_for_item(0))
                    .map(|b| f32::from(b.top()))
                    .unwrap_or(-1.0);
                let r_s = cb.map_or_else(
                    || "none".into(),
                    |b| format!("{:.0},{:.0}@{:.0}x{:.0}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height)),
                );
                frames.push(format!("f{i}:{r_s}:ey={ed_y:.1}"));
            }
            let end = point(px(f32::from(start.x) + dx), px(f32::from(start.y) + dy));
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
            draw(any, cx);
            Ok(frames.join(" "))
        },
        "peek-right-click" => {
            let body = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .note_peek()
                .read(cx)
                .body_bounds()
                .ok_or("peek body not painted")?;
            let pos = body.center();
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
            draw(any, cx);
            let menu_bounds = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .note_peek()
                .read(cx)
                .ctx_menu_bounds();
            if let Ok(row_ix) = arg.trim().parse::<usize>()
                && let Some(mb) = menu_bounds
            {
                let row_y = f32::from(mb.top())
                    + crate::ctxmenu::PAD
                    + (row_ix as f32 + 0.5) * crate::ctxmenu::row_h();
                let click_pos = point(mb.center().x, px(row_y));
                click_point(any, click_pos, cx)?;
                draw(any, cx);
            }
            let clip = crate::editor::read_test_clipboard_text().unwrap_or_default();
            let mb_s = menu_bounds.map_or_else(
                || "none".into(),
                |b| format!("{:.0},{:.0}@{:.0}x{:.0}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height)),
            );
            Ok(format!("menu={mb_s} clip={clip:?}"))
        },
        "peek-sim-delete" => {
            let path = shown_note(handle, cx)?;
            // Read from the disk before the window is held.
            let twins = marklore_core::treeops::CaseTwins::read(&path);
            let deleted = handle
                .0
                .update(cx, |s, _, cx| {
                    if let Some(p) = path {
                        s.note_peek().clone().update(cx, |pk, cx| pk.on_path_deleted(&p, &twins, cx));
                    }
                    s.note_peek().read(cx).is_source_deleted()
                })
                .map_err(|e| e.to_string())?;
            draw(any, cx);
            Ok(format!("source_deleted={deleted}"))
        },
        "peek-sim-rename" => {
            let new_name = arg.trim();
            if new_name.is_empty() {
                return Err("peek-sim-rename needs <new_filename>".into());
            }
            let old = shown_note(handle, cx)?;
            let twins = marklore_core::treeops::CaseTwins::read(&old);
            let out = handle
                .0
                .update(cx, |s, _, cx| {
                    if let Some(old_p) = old {
                        let new_p = old_p.with_file_name(new_name);
                        s.note_peek().clone().update(cx, |pk, cx| pk.on_paths_moved(&[(old_p, new_p)], &twins, cx));
                    }
                    let pk = s.note_peek().read(cx);
                    format!("title={:?} path={:?}", pk.title(), pk.path_label())
                })
                .map_err(|e| e.to_string())?;
            draw(any, cx);
            Ok(out)
        },
    )
}

fn resolve_peek_point(handle: &ActiveWindow, spec: &str, cx: &App) -> Result<Point<Pixels>, String> {
    if spec == "mouse" {
        return Ok(MOUSE.with(|m| m.get()));
    }
    if let Some((xs, ys)) = spec.split_once(',')
        && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
    {
        return Ok(point(px(x), px(y)));
    }
    let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
    if spec == "preview-pin" {
        return shell
            .note_peek()
            .read(cx)
            .header_button_bounds("preview-pin")
            .map(|b| b.center())
            .ok_or_else(|| "preview-pin not painted".to_string());
    }
    if spec == "preview-card" {
        return shell
            .note_peek()
            .read(cx)
            .card_bounds()
            .map(|b| b.center())
            .ok_or_else(|| "preview-card not painted".to_string());
    }
    if spec == "backlink-card" {
        let ed = shell.editor().ok_or("no active editor")?;
        return ed
            .read(cx)
            .backlinks
            .card_bounds()
            .map(|b| b.center())
            .ok_or_else(|| "backlink-card not painted".to_string());
    }
    if let Some(rest) = spec.strip_prefix("backlink-eye:") {
        let ix = rest
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| format!("bad backlink-eye {spec:?}"))?;
        let ed = shell.editor().ok_or("no active editor")?;
        let e = ed.read(cx);
        let card = e.backlinks.card.as_ref().ok_or("backlinks card closed")?;
        return card
            .peek_btn_bounds
            .borrow()
            .get(&ix)
            .map(|b| b.center())
            .ok_or_else(|| format!("backlink-eye {rest} not painted"));
    }
    if let Some(rest) = spec.strip_prefix("backlink-row:") {
        let ix = rest
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| format!("bad backlink-row {spec:?}"))?;
        let ed = shell.editor().ok_or("no active editor")?;
        let e = ed.read(cx);
        let card = e.backlinks.card.as_ref().ok_or("backlinks card closed")?;
        return card
            .row_bounds
            .borrow()
            .get(&ix)
            .map(|b| b.center())
            .ok_or_else(|| format!("backlink-row {rest} not painted"));
    }
    if let Some(rest) = spec.strip_prefix("search-eye:") {
        let n: usize = rest.parse().map_err(|_| format!("bad search-eye {spec:?}"))?;
        return shell
            .search_peek_btn_bounds(n)
            .map(|b| b.center())
            .ok_or_else(|| format!("search-eye {n} not painted"));
    }
    if let Some(rest) = spec.strip_prefix("search-row:") {
        let n: usize = rest.parse().map_err(|_| format!("bad search-row {spec:?}"))?;
        return shell
            .search_row_bounds(n)
            .map(|b| b.center())
            .ok_or_else(|| format!("search-row {n} not painted"));
    }
    if let Some(rest) = spec.strip_prefix("tree-row:") {
        let tree = shell.tree.as_ref().ok_or("no library tree")?;
        return tree
            .row_bounds
            .borrow()
            .iter()
            .find(|(p, _)| p.file_name().is_some_and(|n| n.to_string_lossy().contains(rest)))
            .map(|(_, b)| b.center())
            .ok_or_else(|| format!("tree-row {rest:?} not painted"));
    }
    if let Some(rest) = spec.strip_prefix("prose:") {
        let ed = shell.editor().ok_or("no active editor")?.read(cx);
        let p0 = point_of(ed, rest, false)?;
        let p1 = point_of(ed, rest, true)?;
        return Ok(point((p0.x + p1.x) / 2.0, p0.y));
    }
    if spec == "outside" {
        return Ok(point(px(24.0), px(24.0)));
    }
    Err(format!("unknown peek point {spec:?}"))
}

pub(super) async fn try_async_step(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    if cmd != "peek-move-path" {
        return None;
    }
    let mut parts = arg.split_whitespace();
    let Some(from_spec) = parts.next() else {
        return Some(Err("peek-move-path needs <from> <to> [steps] [step_ms] [arc_px]".into()));
    };
    let Some(to_spec) = parts.next() else {
        return Some(Err("peek-move-path needs <from> <to> [steps] [step_ms] [arc_px]".into()));
    };
    let steps: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(14).max(1);
    let step_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(20);
    let arc_px: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);

    let endpoints = cx.update(|cx| {
        let from = resolve_peek_point(handle, from_spec, cx)?;
        let to = resolve_peek_point(handle, to_spec, cx)?;
        Ok::<_, String>((from, to))
    });
    let (from, to) = match endpoints {
        Ok(pts) => pts,
        Err(e) => return Some(Err(e)),
    };
    let dx = f32::from(to.x - from.x);
    let dy = f32::from(to.y - from.y);
    let dist = dx.hypot(dy).max(1.0);
    let nx = -dy / dist;
    let ny = dx / dist;

    let mut lost_peek_at: Option<usize> = None;
    let mut lost_bl_at: Option<usize> = None;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let bump = 4.0 * t * (1.0 - t) * arc_px;
        let pos = point(
            px(f32::from(from.x) + dx * t + nx * bump),
            px(f32::from(from.y) + dy * t + ny * bump),
        );
        let state = cx.update(|cx| {
            MOUSE.with(|m| m.set(pos));
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            draw(any, cx);
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let pk_vis = shell.note_peek().read(cx).is_visible();
            let bl_open = shell
                .editor()
                .is_some_and(|ed| ed.read(cx).backlinks.card.is_some());
            Ok::<_, String>((pk_vis, bl_open))
        });
        match state {
            Ok((pk_vis, bl_open)) => {
                if !pk_vis && lost_peek_at.is_none() {
                    lost_peek_at = Some(i);
                }
                if !bl_open && lost_bl_at.is_none() {
                    lost_bl_at = Some(i);
                }
            }
            Err(e) => return Some(Err(e)),
        }
        if i < steps && step_ms > 0 {
            cx.background_executor().timer(Duration::from_millis(step_ms)).await;
        }
    }
    let final_state = cx.update(|cx| {
        draw(any, cx);
        let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
        let pk_vis = shell.note_peek().read(cx).is_visible();
        let bl_open = shell
            .editor()
            .is_some_and(|ed| ed.read(cx).backlinks.card.is_some());
        Ok::<_, String>((pk_vis, bl_open))
    });
    match final_state {
        Ok((pk_vis, bl_open)) => Some(Ok(format!(
            "from={:.0},{:.0} to={:.0},{:.0} steps={steps}x{step_ms}ms arc={arc_px:.0} peek={pk_vis} bl={bl_open} lost_peek={lost_peek_at:?} lost_bl={lost_bl_at:?}",
            f32::from(from.x),
            f32::from(from.y),
            f32::from(to.x),
            f32::from(to.y),
        ))),
        Err(e) => Some(Err(e)),
    }
}
