use std::cell::Cell;

use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, point, px};
use crate::editor::Editor;
use marklore_core::edit::{Caret, TextPath};
use super::{ActiveWindow, draw, send};

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "hover" | "hover-after" | "hover-at" | "ctrl-click" | "ctrl-dblclick" | "click-after-ctrl" | "mouse-down" | "mouse-down-after" | "mouse-down-at" | "click-at" | "right-click" | "right-click-after" | "right-click-at" | "right-click-table" | "click-sort" | "click-cell" | "shift-click-cell" | "mouse-move-cell" | "mouse-down-cell" | "click-code" | "click-math" | "click-task" | "click-prop" | "mouse-move" | "mouse-move-after" | "mouse-move-block" | "mouse-move-to" | "click-formula" | "dblclick-formula" | "mouse-up" | "click" | "click-after" | "dblclick" | "tripleclick"
        | "shift-click" | "ctrl-click-at" | "middle-click-at" | "dblclick-at" | "click-fold" | "shift-click-at" | "tripleclick-at" => mouse(handle, cmd, arg, cx),
        "blur" => cx
            .update_window(any, |_, window, cx| {
                window.blur(cx);
                String::new()
            })
            .map_err(|e| e.to_string()),
        "mouse-nav" => {
            let dir = match arg.trim() {
                "back" => gpui::NavigationDirection::Back,
                "forward" => gpui::NavigationDirection::Forward,
                _ => return Err(format!("expected back or forward, got {arg:?}")),
            };
            let position = point(px(200.0), px(200.0));
            let button = MouseButton::Navigate(dir);
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    modifiers: Modifiers::default(),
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
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
    )
}

thread_local! {
    pub(super) static MOUSE: Cell<Point<Pixels>> = Cell::new(point(px(0.0), px(0.0)));
}

/// Vertical scroll delta to bring a click target into the editor's uncovered
/// viewport (below the editing toolbar). Returns zero when already uncovered.
pub(super) fn click_scroll_shift(
    target_top: Pixels,
    target_bottom: Pixels,
    click_y: Pixels,
    view_top: Pixels,
    view_bottom: Pixels,
    toolbar_cover: Pixels,
) -> Pixels {
    let uncovered_top = (view_top + toolbar_cover).min(view_bottom);
    let avail = view_bottom - uncovered_top;
    if avail <= Pixels::ZERO {
        return Pixels::ZERO;
    }
    let fits = (target_bottom - target_top) <= avail;
    let (top, bottom) = if fits {
        (target_top, target_bottom)
    } else {
        let pad = px(8.0).min(avail / 4.0);
        (click_y - pad, click_y + pad)
    };
    if top >= uncovered_top && bottom <= view_bottom {
        return Pixels::ZERO;
    }
    let margin = px(12.0).min((avail - (bottom - top)).max(Pixels::ZERO) / 2.0);
    crate::smooth_scroll::bring_into_view_shift(top, bottom, uncovered_top, view_bottom, margin)
}

/// If a target's vertical span lies outside the uncovered editor viewport,
/// scroll the editor's list into view, redraw, and re-read its click position.
pub(super) fn ensure_click_visible(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    cx: &mut App,
    mut locate: impl FnMut(&Editor) -> Result<(Point<Pixels>, Pixels, Pixels), String>,
) -> Result<Point<Pixels>, String> {
    let (mut pos, mut top, mut bottom) = locate(handle.read(cx)?)?;
    for _ in 0..2 {
        let shift = {
            let ed = handle.read(cx)?;
            let view = ed.list.viewport_bounds();
            click_scroll_shift(top, bottom, pos.y, view.top(), view.bottom(), ed.toolbar_cover())
        };
        if shift == Pixels::ZERO {
            break;
        }
        let before = handle.read(cx)?.list.logical_scroll_top();
        handle.update(cx, |ed, _, cx| {
            ed.list.scroll_by(shift);
            cx.notify();
        })?;
        draw(any, cx);
        let (next_pos, next_top, next_bottom) = locate(handle.read(cx)?)?;
        pos = next_pos;
        top = next_top;
        bottom = next_bottom;
        let after = handle.read(cx)?.list.logical_scroll_top();
        if after == before {
            break;
        }
    }
    Ok(pos)
}

fn doc_table_paths(ed: &Editor) -> Vec<TextPath> {
    let mut out = Vec::new();
    for b in 0..ed.doc.blocks.len() {
        for p in ed.doc.places_in(b) {
            if p.cell.is_some() {
                let table = TextPath { cell: None, ..p };
                if out.last() != Some(&table) {
                    out.push(table);
                }
            }
        }
    }
    out
}

fn ensure_table_path(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    n: usize,
    cx: &mut App,
) -> Result<TextPath, String> {
    if let Some((path, _)) = handle.read(cx)?.visible_tables().into_iter().nth(n) {
        return Ok(path);
    }
    let path = doc_table_paths(handle.read(cx)?)
        .into_iter()
        .nth(n)
        .ok_or_else(|| format!("table {n} is not on screen"))?;
    reveal_block(handle, any, path.block, cx)?;
    Ok(path)
}

/// Scrolls block `block` into view and draws it.
fn reveal_block(handle: &ActiveWindow, any: AnyWindowHandle, block: usize, cx: &mut App) -> Result<(), String> {
    let item = handle.read(cx)?.block_to_list_item(block).ok_or_else(|| format!("block {block} is folded away"))?;
    handle.update(cx, |ed, _, cx| {
        ed.list.scroll_to_reveal_item(item);
        cx.notify();
    })?;
    draw(any, cx);
    Ok(())
}

fn table_boxes_for(ed: &Editor, table_path: &TextPath, n: usize) -> Result<crate::rawdraw::TableBoxes, String> {
    ed.visible_tables()
        .into_iter()
        .find(|(p, _)| p == table_path)
        .map(|(_, b)| b)
        .ok_or_else(|| format!("table {n} is not on screen"))
}

fn ensure_block_painted(handle: &ActiveWindow, any: AnyWindowHandle, path: &TextPath, cx: &mut App) -> Result<(), String> {
    if handle.read(cx)?.painted.contains_key(path) {
        return Ok(());
    }
    reveal_block(handle, any, path.block, cx)
}

/// Where the text `needle` (its start, or its end) is painted, in the window,
/// along with its line vertical span.
fn point_span_of(ed: &Editor, needle: &str, after: bool) -> Result<(Point<Pixels>, Pixels, Pixels), String> {
    let mut c = find(ed, needle).ok_or_else(|| format!("{needle:?} not found"))?;
    if after {
        c.at += needle.len();
    }
    let (bounds, lay) = ed.painted.get(&c.path).ok_or_else(|| format!("{needle:?} is not on screen"))?;
    let r = lay.caret_rect(c.at, after);
    let top = bounds.origin.y + r.origin.y;
    let bottom = top + r.size.height;
    Ok((bounds.origin + r.origin + point(px(1.0), r.size.height / 2.0), top, bottom))
}

/// Where the text `needle` (its start, or its end) is painted, in the window.
pub(super) fn point_of(ed: &Editor, needle: &str, after: bool) -> Result<Point<Pixels>, String> {
    point_span_of(ed, needle, after).map(|(p, _, _)| p)
}

/// A point on the first inline formula after `needle` in its block, plus its vertical span.
fn formula_span(ed: &Editor, needle: &str) -> Result<(Point<Pixels>, Pixels, Pixels), String> {
    let c = find(ed, needle).ok_or_else(|| format!("{needle:?} not found"))?;
    let flat = ed.doc.flat(&c.path).unwrap_or_default();
    let from = c.at + needle.len();
    let at = flat.objects().map(|(at, _)| at).find(|&at| at >= from).ok_or("no formula after it")?;
    let (bounds, lay) = ed.painted.get(&c.path).ok_or_else(|| format!("{needle:?} is not on screen"))?;
    let r = lay.caret_rect(at, false);
    let top = bounds.origin.y + r.origin.y;
    let bottom = top + r.size.height;
    Ok((bounds.origin + r.origin + point(px(4.0), r.size.height / 2.0), top, bottom))
}

pub(super) fn mouse(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    let any: AnyWindowHandle = (*handle).into();
    let left = MouseButton::Left;
    if cmd == "mouse-up" {
        let position = MOUSE.with(Cell::get);
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers: Modifiers::default(), click_count: 1 }), cx);
    }
    if matches!(cmd, "mouse-down-at" | "click-at" | "right-click-at" | "ctrl-click-at" | "middle-click-at" | "dblclick-at" | "tripleclick-at" | "shift-click-at") {
        let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let [x, y] = v[..] else { return Err(format!("bad point {arg:?}")) };
        let position = point(px(x), px(y));
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers { control: cmd == "ctrl-click-at", shift: cmd == "shift-click-at", ..Default::default() };
        let button = match cmd {
            "right-click-at" => MouseButton::Right,
            "middle-click-at" => MouseButton::Middle,
            _ => left,
        };
        let count = match cmd {
            "dblclick-at" => 2,
            "tripleclick-at" => 3,
            _ => 1,
        };
        for click_count in 1..=count {
            if click_count > 1 { draw(any, cx); }
            send(any, PlatformInput::MouseDown(MouseDownEvent {
                button, position, modifiers, click_count, first_mouse: false,
            }), cx)?;
            if cmd != "mouse-down-at" {
                send(any, PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count }), cx)?;
            }
        }
        return Ok(String::new());
    }
    if cmd == "click-fold" {
        // `<text>`: a click on the marker of the fold whose summary holds it.
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let p = crate::detailsedit::marker_point(ed, arg)?;
            Ok((p, p.y - px(8.0), p.y + px(8.0)))
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "right-click-table" {
        let v: Vec<usize> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let [n, row, col] = v[..] else { return Err(format!("expected table row column, got {arg:?}")) };
        let table_path = ensure_table_path(handle, any, n, cx)?;
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let b = table_boxes_for(ed, &table_path, n)?;
            let r = b.row_bounds(row).ok_or_else(|| format!("no cell {row},{col}"))?;
            let pos = crate::rawdraw::table_cell_center(&b, row, col).ok_or_else(|| format!("no cell {row},{col}"))?;
            Ok((pos, r.top(), r.bottom()))
        })?;
        MOUSE.with(|m| m.set(position));
        let (button, modifiers) = (MouseButton::Right, Modifiers::default());
        send(any, PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "click-sort" {
        // `<table> <column>`: a click on the sort button of that header cell
        // (`tablesort.rs`: at the cell's end, `right: 1px`, 18px wide).
        let v: Vec<usize> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let [n, col] = v[..] else { return Err(format!("expected table column, got {arg:?}")) };
        let table_path = ensure_table_path(handle, any, n, cx)?;
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let b = table_boxes_for(ed, &table_path, n)?;
            let head = b.first_row().ok_or("no header row")?;
            let right: Pixels = b.cols.iter().take(col + 1).copied().fold(head.left(), |a, w| a + w);
            Ok((point(right - px(10.0), head.center().y), head.top(), head.bottom()))
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "click-cell" || cmd == "shift-click-cell" || cmd == "mouse-move-cell" || cmd == "mouse-down-cell" {
        // `<table> <row> <col> [<text>]`: a click in the cell, after `<text>`
        // in it (none: its middle; `@pad`: in its left padding).
        let mut parts = arg.splitn(4, ' ');
        let mut num = || parts.next().and_then(|s| s.parse::<usize>().ok());
        let (Some(n), Some(row), Some(col)) = (num(), num(), num()) else { return Err(format!("expected table row column [text], got {arg:?}")) };
        let needle = parts.next().unwrap_or("");
        let locate_cell = |ed: &Editor, table_path: &TextPath, needle: &str| -> Result<(Point<Pixels>, Pixels, Pixels), String> {
            let b = table_boxes_for(ed, table_path, n)?;
            let shown = b.shown_row(row);
            let row_bounds = b.row_bounds(shown).ok_or_else(|| format!("no cell {row},{col}"))?;
            let center = crate::rawdraw::table_cell_center(&b, shown, col).ok_or_else(|| format!("no cell {row},{col}"))?;
            let path = TextPath { cell: Some((row, col)), ..table_path.clone() };
            match needle {
                "" => Ok((center, row_bounds.top(), row_bounds.bottom())),
                "@pad" => {
                    let left: Pixels = b.cols.iter().take(col).copied().fold(row_bounds.left(), |a, w| a + w);
                    Ok((point(left + px(3.0), center.y), row_bounds.top(), row_bounds.bottom()))
                }
                _ => {
                    let text = ed.doc.flat(&path).map(|f| f.text).unwrap_or_default();
                    let at = text.find(needle).ok_or_else(|| format!("{needle:?} not in cell {row},{col}"))? + needle.len();
                    let (bounds, lay) = ed.painted.get(&path).ok_or("cell not painted")?;
                    let r = lay.caret_rect(at, true);
                    let top = bounds.origin.y + r.origin.y;
                    // At the caret after the text: a header cell's sort button starts
                    // at least 1 px after its text (`header_end_pad`), never under it.
                    Ok((bounds.origin + r.origin + point(Pixels::ZERO, r.size.height / 2.0), top, top + r.size.height))
                }
            }
        };
        let position = if cmd == "mouse-move-cell" {
            let ed = handle.read(cx).map_err(|e| e.to_string())?;
            let tables = ed.visible_tables();
            let (table_path, _) = tables.get(n).ok_or_else(|| format!("table {n} is not on screen"))?;
            locate_cell(ed, table_path, needle)?.0
        } else {
            let table_path = ensure_table_path(handle, any, n, cx)?;
            // Only the rows near the view are drawn: the row comes into view by
            // its bounds, and only then has its text a place.
            ensure_click_visible(handle, any, cx, |ed| locate_cell(ed, &table_path, ""))?;
            ensure_click_visible(handle, any, cx, |ed| locate_cell(ed, &table_path, needle))?
        };
        MOUSE.with(|m| m.set(position));
        if cmd == "mouse-move-cell" {
            return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(left), modifiers: Modifiers::default() }), cx);
        }
        let modifiers = Modifiers { shift: cmd == "shift-click-cell", ..Default::default() };
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        if cmd == "mouse-down-cell" {
            return Ok(String::new());
        }
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "click-prop" {
        let (target, key_arg) = arg.split_once(' ').unwrap_or((arg, ""));
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let hits = ed.prop_card.hits.borrow();
            let b = match target {
                "title" => hits.title,
                "summary" => hits.summary,
                "more" => hits.more,
                "add" => hits.add,
                "source" => hits.source,
                "source-done" => hits.source_done,
                "value" => hits
                    .rows
                    .iter()
                    .find(|(k, _, _)| k == key_arg)
                    .map(|(_, vb, _)| *vb),
                "delete" => hits
                    .rows
                    .iter()
                    .find(|(k, _, _)| k == key_arg)
                    .map(|(_, _, db)| *db),
                _ => return Err(format!("unknown prop target {arg:?}")),
            };
            let rect = b
                .filter(|r| f32::from(r.size.width) > 0.0 && f32::from(r.size.height) > 0.0)
                .ok_or_else(|| format!("prop target {arg:?} not painted"))?;
            Ok((rect.center(), rect.top(), rect.bottom()))
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "click-code" {
        // `<n> [<text>]`: click in the n-th editable code block, after `<text>`
        // (`@pad`: top-left padding; empty: its center).
        let mut parts = arg.splitn(2, ' ');
        let Some(n) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
            return Err(format!("expected code_index [text], got {arg:?}"));
        };
        let needle = parts.next().unwrap_or("");
        let path = {
            let ed = handle.read(cx).map_err(|e| e.to_string())?;
            let codes: Vec<TextPath> = (0..ed.doc.blocks.len())
                .flat_map(|b| ed.doc.places_in(b))
                .filter(|p| ed.doc.is_code(p))
                .collect();
            codes.get(n).ok_or_else(|| format!("code block {n} not found"))?.clone()
        };
        ensure_block_painted(handle, any, &path, cx)?;
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let (bounds, lay) = ed.painted.get(&path).ok_or("code block not painted")?;
            match needle {
                "" => Ok((bounds.center(), bounds.top(), bounds.bottom())),
                "@pad" => {
                    let pos = bounds.origin - point(px(6.0), px(4.0));
                    Ok((pos, pos.y - px(4.0), pos.y + px(4.0)))
                }
                _ => {
                    let text = ed.doc.flat(&path).map(|f| f.text).unwrap_or_default();
                    let at = text.find(needle).ok_or_else(|| format!("{needle:?} not in code {n}"))? + needle.len();
                    let r = lay.caret_rect(at, true);
                    let top = bounds.origin.y + r.origin.y;
                    Ok((bounds.origin + r.origin + point(px(0.0), r.size.height / 2.0), top, top + r.size.height))
                }
            }
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "click-task" {
        let n: usize = arg
            .trim()
            .parse()
            .map_err(|_| format!("expected task_index, got {arg:?}"))?;
        let mut pinned: Option<(TextPath, usize)> = None;
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let hits = ed.task_hits.borrow();
            let b = match &pinned {
                Some((p, ix)) => hits.iter().find(|(hp, hix, _)| hp == p && hix == ix).map(|(_, _, b)| *b),
                None => hits.get(n).map(|(p, ix, b)| {
                    pinned = Some((p.clone(), *ix));
                    *b
                }),
            }
            .ok_or_else(|| format!("task box {n} not on screen"))?;
            Ok((b.center(), b.top(), b.bottom()))
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(
            any,
            PlatformInput::MouseDown(MouseDownEvent {
                button: left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        )?;
        return send(
            any,
            PlatformInput::MouseUp(MouseUpEvent {
                button: left,
                position,
                modifiers,
                click_count: 1,
            }),
            cx,
        );
    }
    if cmd == "click-math" {
        let mut parts = arg.splitn(2, ' ');
        let Some(n) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
            return Err(format!("expected math_index [text], got {arg:?}"));
        };
        let needle = parts.next().unwrap_or("");
        let mut pinned: Option<TextPath> = None;
        let position = ensure_click_visible(handle, any, cx, |ed| {
            let hits = ed.math_edit.hits.borrow();
            let (path, mbounds) = match &pinned {
                Some(p) => hits.iter().find(|(hp, _)| hp == p).cloned(),
                None => hits.get(n).cloned().inspect(|(p, _)| pinned = Some(p.clone())),
            }
            .ok_or_else(|| format!("math block {n} not on screen"))?;
            match needle {
                "" => Ok((mbounds.center(), mbounds.top(), mbounds.bottom())),
                "@pad" => {
                    let pos = mbounds.origin + point(px(6.0), px(6.0));
                    Ok((pos, mbounds.top(), mbounds.bottom()))
                }
                _ => {
                    let (bounds, lay) = ed.painted.get(&path).ok_or("math block not open/painted")?;
                    let text = ed.doc.flat(&path).map(|f| f.text).unwrap_or_default();
                    let at = text.find(needle).ok_or_else(|| format!("{needle:?} not in math {n}"))? + needle.len();
                    let r = lay.caret_rect(at, true);
                    let top = bounds.origin.y + r.origin.y;
                    Ok((bounds.origin + r.origin + point(px(0.0), r.size.height / 2.0), top, top + r.size.height))
                }
            }
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx);
    }
    if cmd == "mouse-move-to" {
        // To a window point "x y" (outside the note's view, say).
        let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let [x, y] = v[..] else { return Err(format!("bad point {arg:?}")) };
        let position = point(px(x), px(y));
        MOUSE.with(|m| m.set(position));
        return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(left), modifiers: Modifiers::default() }), cx);
    }
    if cmd == "mouse-move-block" {
        // Over the middle of a top-level block (a formula, a table).
        let ix: usize = arg.parse().map_err(|_| format!("bad block {arg:?}"))?;
        let b = handle.read(cx).map_err(|e| e.to_string())?.list.bounds_for_item(ix).ok_or("block not on screen")?;
        let position = b.center();
        MOUSE.with(|m| m.set(position));
        return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(left), modifiers: Modifiers::default() }), cx);
    }
    if cmd == "click-formula" || cmd == "dblclick-formula" {
        if let Some(c) = find(handle.read(cx)?, arg) {
            ensure_block_painted(handle, any, &c.path, cx)?;
        }
        let position = ensure_click_visible(handle, any, cx, |ed| formula_span(ed, arg))?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers::default();
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 1, first_mouse: false }), cx)?;
        send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 1 }), cx)?;
        if cmd == "dblclick-formula" {
            // The second press of a double click lands on what the first drew.
            draw(any, cx);
            send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count: 2, first_mouse: false }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count: 2 }), cx)?;
        }
        return Ok(String::new());
    }
    if cmd == "hover-at" {
        let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let [x, y] = v[..] else { return Err(format!("bad point {arg:?}")) };
        let position = point(px(x), px(y));
        MOUSE.with(|m| m.set(position));
        return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers: Modifiers::default() }), cx);
    }
    if cmd == "hover" || cmd == "hover-after" {
        let (needle, ctrl) = arg.strip_suffix(" ctrl").map(|s| (s, true)).unwrap_or((arg, false));
        let position = handle.read(cx).map_err(|e| e.to_string()).and_then(|ed| {
            if cmd == "hover-after" {
                Ok(point_of(ed, needle, true)? + point(px(4.0), px(0.0)))
            } else {
                let p0 = point_of(ed, needle, false)?;
                let p1 = point_of(ed, needle, true)?;
                Ok(point((p0.x + p1.x) / 2.0, p0.y))
            }
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers { control: ctrl, ..Default::default() };
        return send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx);
    }
    if cmd == "ctrl-click" || cmd == "ctrl-dblclick" || cmd == "click-after-ctrl" || (cmd == "click-after" && arg.ends_with(" ctrl")) {
        let (needle, ctrl) = if cmd == "ctrl-click" || cmd == "ctrl-dblclick" || cmd == "click-after-ctrl" {
            (arg, true)
        } else {
            (arg.strip_suffix(" ctrl").unwrap_or(arg), true)
        };
        if let Some(c) = find(handle.read(cx)?, needle) {
            ensure_block_painted(handle, any, &c.path, cx)?;
        }
        let position = ensure_click_visible(handle, any, cx, |ed| {
            if cmd == "ctrl-click" || cmd == "ctrl-dblclick" {
                let (p0, top, bottom) = point_span_of(ed, needle, false)?;
                let p1 = point_of(ed, needle, true)?;
                Ok((point((p0.x + p1.x) / 2.0, p0.y), top, bottom))
            } else {
                let (p, top, bottom) = point_span_of(ed, needle, true)?;
                Ok((p + point(px(4.0), px(0.0)), top, bottom))
            }
        })?;
        MOUSE.with(|m| m.set(position));
        let modifiers = Modifiers { control: ctrl, ..Default::default() };
        let click_count = if cmd == "ctrl-dblclick" { 2 } else { 1 };
        send(any, PlatformInput::MouseDown(MouseDownEvent { button: left, position, modifiers, click_count, first_mouse: false }), cx)?;
        return send(any, PlatformInput::MouseUp(MouseUpEvent { button: left, position, modifiers, click_count }), cx);
    }
    let after = cmd.ends_with("-after");
    let base_cmd = cmd.trim_end_matches("-after");
    let position = if base_cmd == "mouse-move" {
        handle.read(cx).map_err(|e| e.to_string()).and_then(|ed| point_of(ed, arg, after))?
    } else {
        if let Some(c) = find(handle.read(cx)?, arg) {
            ensure_block_painted(handle, any, &c.path, cx)?;
        }
        ensure_click_visible(handle, any, cx, |ed| point_span_of(ed, arg, after))?
    };
    MOUSE.with(|m| m.set(position));
    let modifiers = Modifiers { shift: cmd == "shift-click", ..Default::default() };
    let button = if cmd.starts_with("right-click") { MouseButton::Right } else { left };
    let down = |click_count| PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
    let up = |click_count| PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count });
    match base_cmd {
        "mouse-down" => send(any, down(1), cx),
        "mouse-move" => send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: Some(left), modifiers }), cx),
        "right-click" => {
            send(any, down(1), cx)?;
            send(any, up(1), cx)
        }
        _ => {
            let n = match cmd {
                "dblclick" => 2,
                "tripleclick" => 3,
                _ => 1,
            };
            send(any, down(n), cx)?;
            send(any, up(n), cx)
        }
    }
}

pub(super) fn find(ed: &Editor, needle: &str) -> Option<Caret> {
    if !ed.editable {
        let mut fm_paths: Vec<TextPath> = ed
            .painted
            .keys()
            .filter(|p| ed.doc.frontmatter_card_slot(p).is_some())
            .cloned()
            .collect();
        fm_paths.sort();
        for p in fm_paths {
            if let Some(f) = ed.doc.flat(&p)
                && let Some(at) = f.text.find(needle)
            {
                return Some(Caret { path: p, at });
            }
        }
    }
    for p in ed.doc.text_paths() {
        if let Some(f) = ed.doc.flat(&p) {
            if let Some(at) = f.text.find(needle) {
                return Some(Caret { path: p, at });
            }
        }
    }
    let mut html_paths: Vec<TextPath> = ed
        .painted
        .keys()
        .filter(|p| ed.doc.raw_html_slot(p).is_some())
        .cloned()
        .collect();
    html_paths.sort();
    for p in html_paths {
        if let Some(f) = ed.doc.flat(&p)
            && let Some(at) = f.text.find(needle)
        {
            return Some(Caret { path: p, at });
        }
    }
    for b in 0..ed.doc.blocks.len() {
        for p in ed.doc.places_in(b) {
            if ed.doc.is_code(&p) || p.is_quote() || p.cell.is_some() || ed.is_math_open(&p) {
                if let Some(f) = ed.doc.flat(&p) {
                    if let Some(at) = f.text.find(needle) {
                        return Some(Caret { path: p, at });
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::click_scroll_shift;
    use gpui::{Pixels, px};

    #[test]
    fn click_scroll_shift_keeps_uncovered_target_in_place() {
        // Viewport 40..620, editing toolbar covers 46px (uncovered 86..620).
        let shift = click_scroll_shift(px(200.0), px(236.0), px(218.0), px(40.0), px(620.0), px(46.0));
        assert_eq!(shift, Pixels::ZERO);
    }

    #[test]
    fn click_scroll_shift_scrolls_below_fold_cell_into_viewport() {
        let view_top = px(40.0);
        let view_bottom = px(620.0);
        let toolbar_cover = px(46.0);
        let (row_top, row_bottom) = (px(612.0), px(648.0));
        let shift = click_scroll_shift(row_top, row_bottom, px(630.0), view_top, view_bottom, toolbar_cover);
        assert!(shift > Pixels::ZERO, "expected downward scroll, got {shift:?}");
        assert!(row_top - shift >= view_top + toolbar_cover);
        assert!(row_bottom - shift <= view_bottom);
    }

    #[test]
    fn click_scroll_shift_uncovers_target_hidden_under_toolbar() {
        let view_top = px(40.0);
        let view_bottom = px(620.0);
        let toolbar_cover = px(46.0);
        let (row_top, row_bottom) = (px(50.0), px(84.0));
        let shift = click_scroll_shift(row_top, row_bottom, px(67.0), view_top, view_bottom, toolbar_cover);
        assert!(shift < Pixels::ZERO, "expected upward scroll, got {shift:?}");
        assert!(row_top - shift >= view_top + toolbar_cover);
        assert!(row_bottom - shift <= view_bottom);
    }

    #[test]
    fn click_scroll_shift_handles_target_taller_than_viewport() {
        let view_top = px(40.0);
        let view_bottom = px(620.0);
        let toolbar_cover = px(46.0);
        let click_y = px(700.0);
        let shift = click_scroll_shift(px(300.0), px(1100.0), click_y, view_top, view_bottom, toolbar_cover);
        assert!(shift > Pixels::ZERO);
        let new_y = click_y - shift;
        assert!(new_y >= view_top + toolbar_cover && new_y <= view_bottom);
    }

    #[test]
    fn click_cell_reaches_a_row_that_is_not_drawn_yet() {
        use super::ActiveWindow;
        use crate::shell::Shell;

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            marklore_core::paths::canonical_temp_dir().join(format!("marklore-click-cell-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let mut md = String::from("| Key | Value |\n| --- | --- |\n");
        for r in 1..=1000 {
            md.push_str(&format!("| {r:04} | row-{r:04} |\n"));
        }
        let note = dir.0.join("table.md");
        std::fs::write(&note, md).unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            Shell::new(Some(note), Default::default(), style, "test-click-cell", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|w, cx| {
            let ed = shell.read(cx).editor().expect("the note").clone();
            ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx));
            ed
        });
        vcx.run_until_parked();
        let cell = marklore_core::edit::TextPath { cell: Some((900, 1)), ..marklore_core::edit::TextPath::top(0) };
        let handle = vcx.update(|w, cx| {
            assert!(!ed.read(cx).painted.contains_key(&cell), "row 900 is drawn from the start");
            ActiveWindow(w.window_handle().downcast::<Shell>().expect("the shell's window"))
        });
        // As the script runs it: from outside the window's own update.
        let clicked = vcx.cx.update(|cx| super::mouse(&handle, "click-cell", "0 900 1 row-0900", cx));
        assert_eq!(clicked, Ok(String::new()));
        vcx.update(|_, cx| {
            let caret = &ed.read(cx).caret;
            assert_eq!((&caret.path, caret.at), (&cell, "row-0900".len()));
        });
    }
}
