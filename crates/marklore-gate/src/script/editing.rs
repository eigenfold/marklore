use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, ClipboardEntry, ClipboardItem, EntityInputHandler, ExternalPaths, FileDropEvent, Focusable, Image, ImageFormat, Keystroke, Modifiers, Pixels, PlatformInput, point, px};
use super::{ActiveWindow, draw, send};
use super::mouse::{find, point_of};

fn write_text(path: impl AsRef<std::path::Path>, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| e.to_string())
}

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "math-state" => handle
            .read(cx)
            .map(|ed| format!("open={:?} count={}", ed.math_edit.open, ed.math_edit.hits.borrow().len()))
            .map_err(|e| e.to_string()),
        "math-pop" => handle
            .read(cx)
            .map(|ed| crate::mathpop::state(ed, cx))
            .map_err(|e| e.to_string()),
        "prop-state" => handle
            .read(cx)
            .map(|ed| {
                let hits = ed.prop_card.hits.borrow();
                let keys: Vec<&str> = hits.rows.iter().map(|(k, _, _)| k.as_str()).collect();
                format!(
                    "unfolded={} more={} editing={:?} source_open={:?} title={} rows=[{}]",
                    ed.prop_card.unfolded,
                    ed.prop_card.more_open,
                    ed.prop_card.editing,
                    ed.prop_card.source_open,
                    hits.title.is_some(),
                    keys.join(",")
                )
            })
            .map_err(|e| e.to_string()),
        "folds" => handle.read(cx).map(crate::detailsedit::folds_state).map_err(|e| e.to_string()),
        "tables" => handle
            .read(cx)
            .map(|ed| {
                let rows: Vec<String> = ed
                    .visible_tables()
                    .iter()
                    .map(|(p, b)| {
                        let ys: Vec<String> = (0..b.row_count()).filter_map(|i| b.row_bounds(i)).map(|r| format!("{:.0}+{:.0}", f32::from(r.origin.y), f32::from(r.size.height))).collect();
                        let ws: Vec<String> = b.cols.iter().map(|w| format!("{:.0}", f32::from(*w))).collect();
                        let order = if b.order.iter().enumerate().all(|(i, &o)| i == o) { String::new() } else { format!(" order {:?}", b.order) };
                        format!("{}{:?} rows {} cols {}{}", p.block, p.steps, ys.join(","), ws.join(","), order)
                    })
                    .collect();
                rows.join(" | ")
            })
            .map_err(|e| e.to_string()),
        "painted" => handle
            .read(cx)
            .map(|ed| {
                let mut rows: Vec<String> = ed
                    .painted
                    .iter()
                    .map(|(p, (b, _))| {
                        let sel = ed.selected_in(p).map(|r| format!(" sel {}..{}", r.start, if r.end == usize::MAX { "end".into() } else { r.end.to_string() }));
                        format!("{}{:?} y{:.0} h{:.0}{}", p.block, p.steps, f32::from(b.origin.y), f32::from(b.size.height), sel.unwrap_or_default())
                    })
                    .collect();
                rows.sort();
                rows.join(" | ")
            })
            .map_err(|e| e.to_string()),
        "caret-at" | "caret-after" | "extend-at" | "extend-after" | "word-at" => handle
            .update(cx, |ed, window, cx| {
                let mut c = find(ed, arg).ok_or_else(|| format!("{arg:?} not found"))?;
                if cmd.ends_with("-after") {
                    c.at += arg.len();
                }
                let had_pop = ed.math_pop.is_some();
                if cmd == "word-at" {
                    ed.select_unit(c, true, cx);
                } else {
                    ed.place(c, cmd.starts_with("extend"), cx);
                }
                if had_pop && ed.math_pop.is_none() {
                    window.focus(&ed.focus, cx);
                }
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "key" => {
            // `parse` wants a static string; a script is short-lived.
            let t = crate::trace::begin();
            let k = Keystroke::parse(Box::leak(arg.to_string().into_boxed_str())).map_err(|e| e.to_string())?;
            let res = cx.update_window(any, |_, window, cx| window.dispatch_keystroke(k, cx)).map_err(|e| e.to_string()).map(|handled| {
                if handled { String::new() } else { "not handled".into() }
            });
            crate::trace::end(t, "key_action", &format!("key={arg}"));
            res
        },
        "zoom" => {
            let pct: u16 = arg.trim().parse().map_err(|_| format!("bad zoom {arg:?}"))?;
            handle
                .update(cx, |ed, window, cx| {
                    ed.set_zoom(pct, window, cx);
                    format!("{}%", ed.zoom_pct)
                })
                .map_err(|e| e.to_string())
        },
        "type" | "press" => {
            let shell_handled = handle
                .0
                .update(cx, |s, window, cx| {
                    if s.tree_dialog.is_some() && s.tree_input.read(cx).is_focused(window) {
                        s.tree_input
                            .update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        true
                    } else if s.settings_panel.is_some() && s.settings_search.read(cx).is_focused(window) {
                        s.settings_search
                            .update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        true
                    } else if let Some(inp) = s
                        .settings_panel
                        .as_ref()
                        .and_then(|p| p.template_input.as_ref())
                        .filter(|inp| inp.read(cx).is_focused(window))
                        .cloned()
                    {
                        inp.update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if shell_handled {
                Ok(String::new())
            } else if let Some(field) = cx
                .update_window(any, |_, w, cx| {
                    crate::rawdraw::codetoolbar::focused_lang_input(w, cx)
                })
                .ok()
                .flatten()
            {
                cx.update_window(any, |_, w, cx| {
                    field.update(cx, |f, cx| f.replace_text_in_range(None, arg, w, cx))
                })
                .map_err(|e| e.to_string())?;
                Ok(String::new())
            } else if handle.read(cx).is_ok_and(|ed| ed.toolbar.form.is_some() || ed.color_picker.open.is_some()) {
                // FindInput emits back to Editor, so dispatch outside its update.
                let field = handle.update(cx, |ed, window, cx| {
                    ed.toolbar_input_at_focus(window, cx)
                        .or_else(|| ed.color_input_focused(window, cx).then(|| ed.color_input.clone()))
                })?.ok_or("toolbar input is not focused")?;
                cx.update_window(any, |_, w, cx| field.update(cx, |f, cx| f.replace_text_in_range(None, arg, w, cx)))
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            } else if let Some(done) = handle.entity(cx).ok().cloned().and_then(|ed| crate::modes::script_type(&ed, any, arg, cx)) {
                done
            } else {
                handle
                    .update(cx, |ed, window, cx| {
                        let t = crate::trace::begin();
                        if let Some(pop_in) = ed.math_pop_input().filter(|p| p.read(cx).focus.is_focused(window)) {
                            pop_in.update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        } else if ed.prop_input_focused(window, cx) {
                            ed.prop_type_text(arg, window, cx);
                        } else if ed.color_input_focused(window, cx) {
                            ed.color_input
                                .update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        } else if ed.linkbox_input_focused(window, cx) {
                            ed.link_input
                                .update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        } else if let Some(field) = ed.find_focused_input(window, cx) {
                            field.update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                        } else {
                            ed.replace_text_in_range(None, arg, window, cx);
                        }
                        crate::trace::end(t, "type_action", "");
                        String::new()
                    })
                    .map_err(|e| e.to_string())
            }
        },
        "paste" => handle
            .update(cx, |ed, _, cx| {
                ed.paste_text(&arg.replace("\\n", "\n"), cx);
                String::new()
            })
            .map_err(|e| e.to_string()),
        "copy" => handle.read(cx).map(|ed| format!("{:?}", ed.copied().unwrap_or_default())).map_err(|e| e.to_string()),
        "clipboard" => Ok(crate::editor::read_test_clipboard_text().unwrap_or_default()),
        "set-now" => {
            if arg.trim().is_empty() {
                crate::ctxprops::set_script_now(None);
                Ok(String::new())
            } else if let Some(st) = marklore_core::properties::StampTime::parse(arg) {
                crate::ctxprops::set_script_now(Some(st));
                Ok(String::new())
            } else {
                let ts = marklore_core::ctxanchor::LocalTimestamp::parse_datetime(arg)
                    .ok_or_else(|| format!("expected YYYY-MM-DD HH:MM, got {arg:?}"))?;
                crate::ctxprops::set_script_now(Some(crate::ctxprops::stamp_from_local(ts)));
                Ok(String::new())
            }
        },
        "clipboard-set" => {
            let item = ClipboardItem::new_string(arg.replace("\\n", "\n"));
            if crate::editor::write_test_clipboard_item(item) {
                Ok(String::new())
            } else {
                Err("test clipboard not enabled".to_string())
            }
        },
        "clipboard-get" => Ok(format!("{:?}", crate::editor::read_test_clipboard_text().unwrap_or_default())),
        "clipboard-html" => Ok(format!("{:?}", crate::htmlclip::read_test_clipboard_html().unwrap_or_default())),
        "clipboard-save" => {
            let text = crate::editor::read_test_clipboard_text().unwrap_or_default();
            write_text(arg, &text)?;
            Ok(String::new())
        },
        "compose" => handle
            .update(cx, |ed, window, cx| {
                if let Some(pop_in) = ed.math_pop_input().filter(|p| p.read(cx).focus.is_focused(window)) {
                    pop_in.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, arg, None, window, cx));
                } else if ed.prop_input_focused(window, cx) {
                    ed.prop_compose_text(arg, window, cx);
                } else if ed.color_input_focused(window, cx) {
                    ed.color_input
                        .update(cx, |f, cx| f.replace_and_mark_text_in_range(None, arg, None, window, cx));
                } else if ed.linkbox_input_focused(window, cx) {
                    ed.link_input
                        .update(cx, |f, cx| f.replace_and_mark_text_in_range(None, arg, None, window, cx));
                } else if let Some(field) = ed.find_focused_input(window, cx) {
                    field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, arg, None, window, cx));
                } else {
                    ed.replace_and_mark_text_in_range(None, arg, None, window, cx);
                }
                String::new()
            })
            .map_err(|e| e.to_string()),
        "bubble-state" => handle
            .update(cx, |ed, window, _| {
                if !ed.bubble.is_shown() {
                    return "closed".to_string();
                }
                let bounds = ed
                    .bubble
                    .bounds
                    .get()
                    .map(|r| {
                        format!(
                            "{:.0},{:.0},{:.0},{:.0}",
                            f32::from(r.origin.x),
                            f32::from(r.origin.y),
                            f32::from(r.size.width),
                            f32::from(r.size.height)
                        )
                    })
                    .unwrap_or_else(|| "none".into());
                let actions = ed.bubble_actions();
                let focused_id = if ed.bubble.focus.is_focused(window) {
                    ed.bubble
                        .active_idx
                        .and_then(|i| actions.get(i))
                        .map(|a| a.id())
                        .unwrap_or("none")
                } else {
                    "none"
                };
                let ed_focused = ed.focus.is_focused(window);
                let btns = ed.bubble.buttons.borrow();
                let btn_pos = crate::bubble::BubbleAction::ALL
                    .iter()
                    .filter_map(|a| {
                        btns.get(a).map(|r| {
                            format!(
                                "{}@{:.0},{:.0}",
                                a.id(),
                                f32::from(r.center().x),
                                f32::from(r.center().y)
                            )
                        })
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("open bounds={bounds} focused={focused_id} editor_focused={ed_focused} buttons=[{btn_pos}]")
            })
            .map_err(|e| e.to_string()),
        "bubble-click" => {
            let action = crate::bubble::BubbleAction::from_name(arg)
                .ok_or_else(|| format!("unknown bubble action {arg:?}"))?;
            handle
                .update(cx, |ed, window, cx| {
                    if !ed.bubble.is_shown() {
                        return Err("bubble is closed".to_string());
                    }
                    ed.apply_bubble_action(action, window, cx);
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "bubble-right-click" => {
            let action = crate::bubble::BubbleAction::from_name(arg)
                .ok_or_else(|| format!("unknown bubble action {arg:?}"))?;
            let kind = action
                .paint_kind()
                .ok_or_else(|| format!("{arg:?} has no color picker"))?;
            handle
                .update(cx, |ed, window, cx| {
                    if !ed.bubble.is_shown() {
                        return Err("bubble is closed".to_string());
                    }
                    let anchor = ed
                        .bubble
                        .buttons
                        .borrow()
                        .get(&action)
                        .copied()
                        .ok_or_else(|| format!("bubble button {arg:?} has no bounds"))?;
                    ed.open_color_picker(kind, anchor, window, cx);
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "color-pick" => handle
            .update(cx, |ed, window, cx| {
                if ed.color_picker.open.is_none() {
                    return Err("color picker is closed".to_string());
                }
                let trimmed = arg.trim();
                let ok = if trimmed == "clear" || trimmed == "none" {
                    ed.pick_color_and_close(None, window, cx)
                } else {
                    ed.pick_color_and_close(Some(trimmed), window, cx)
                };
                if ok {
                    Ok(String::new())
                } else {
                    Err(format!("invalid color {arg:?}"))
                }
            })
            .map_err(|e| e.to_string())?,
        "color-picker-state" => handle
            .read(cx)
            .map(|ed| match &ed.color_picker.open {
                Some(o) => {
                    let bounds = o
                        .bounds
                        .get()
                        .map(|r| {
                            format!(
                                "{:.0},{:.0},{:.0},{:.0}",
                                f32::from(r.origin.x),
                                f32::from(r.origin.y),
                                f32::from(r.size.width),
                                f32::from(r.size.height)
                            )
                        })
                        .unwrap_or_else(|| "none".into());
                    format!(
                        "open kind={:?} remembered={} input={:?} bounds={bounds}",
                        o.kind,
                        ed.color_picker.remembered(o.kind),
                        ed.color_input.read(cx).text
                    )
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "linkbox-state" => handle
            .read(cx)
            .map(|ed| match &ed.link_box {
                Some(b) => {
                    let bounds = b
                        .bounds
                        .get()
                        .map(|r| {
                            format!(
                                "{:.0},{:.0},{:.0},{:.0}",
                                f32::from(r.origin.x),
                                f32::from(r.origin.y),
                                f32::from(r.size.width),
                                f32::from(r.size.height)
                            )
                        })
                        .unwrap_or_else(|| "none".into());
                    format!(
                        "open existing={} href={:?} input={:?} bounds={bounds}",
                        b.target.existing,
                        b.target.href,
                        ed.link_input.read(cx).text
                    )
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "linkbox-type" => handle
            .update(cx, |ed, window, cx| {
                if ed.link_box.is_none() {
                    return Err("link box is closed".to_string());
                }
                let focus = ed.link_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                ed.link_input
                    .update(cx, |f, cx| f.replace_text_in_range(None, arg, window, cx));
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "linkbox-remove" => handle
            .update(cx, |ed, window, cx| {
                if ed.remove_link_from_box(window, cx) {
                    Ok(String::new())
                } else {
                    Err("link box is closed or not an existing link".to_string())
                }
            })
            .map_err(|e| e.to_string())?,
        "find" => handle
            .update(cx, |ed, window, cx| {
                ed.open_find(window, cx);
                if !arg.is_empty() {
                    ed.find_input.update(cx, |f, cx| f.set_text(arg, cx));
                    ed.refresh_find(true, cx);
                    ed.scroll_to_current_match(window);
                }
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1).unwrap_or(0);
                format!("{cur}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-next" => handle
            .update(cx, |ed, window, cx| {
                ed.step_find(true, window, cx);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1).unwrap_or(0);
                format!("{cur}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-prev" => handle
            .update(cx, |ed, window, cx| {
                ed.step_find(false, window, cx);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                let cur = ed.find.as_ref().and_then(|f| f.current).map(|i| i + 1).unwrap_or(0);
                format!("{cur}/{count}")
            })
            .map_err(|e| e.to_string()),
        "find-case" => handle
            .update(cx, |ed, window, cx| {
                ed.toggle_find_case(window, cx);
                let case = ed.find.as_ref().is_some_and(|f| f.case_sensitive);
                let count = ed.find.as_ref().map(|f| f.count()).unwrap_or(0);
                format!("case={case} count={count}")
            })
            .map_err(|e| e.to_string()),
        "find-close" => handle
            .update(cx, |ed, window, cx| {
                ed.close_find(window, cx);
                String::new()
            })
            .map_err(|e| e.to_string()),
        "find-state" => handle
            .read(cx)
            .map(|ed| match &ed.find {
                Some(f) => format!(
                    "open query={:?} cur={:?}/{} capped={} case={}",
                    ed.find_input.read(cx).text,
                    f.current.map(|i| i + 1),
                    f.count(),
                    f.capped,
                    f.case_sensitive
                ),
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "menu" => handle
            .update(cx, |ed, window, cx| {
                let Some(m) = &ed.ctx_menu else {
                    return Err("context menu is closed".to_string());
                };
                let path = crate::ctxmenu::find_entry_path(&m.items, arg)
                    .ok_or_else(|| format!("menu entry {arg:?} not found or disabled"))?;
                match path {
                    (ix, None) => {
                        ed.activate_ctx_entry(ix, window, cx);
                    }
                    (sub_ix, Some(child_ix)) => {
                        ed.activate_ctx_submenu_entry(sub_ix, child_ix, window, cx);
                    }
                }
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "ctx-state" => handle
            .read(cx)
            .map(|ed| match &ed.ctx_menu {
                Some(m) => {
                    let b = m
                        .bounds
                        .get()
                        .map(|b| format!("{:.0},{:.0},{:.0},{:.0}", f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)))
                        .unwrap_or_else(|| "none".into());
                    let mut items: Vec<String> = Vec::new();
                    for it in &m.items {
                        match it {
                            crate::ctxmenu::MenuEntry::Item { label, disabled, .. } => {
                                items.push(format!("{label}:{}", if *disabled { "off" } else { "on" }));
                            }
                            crate::ctxmenu::MenuEntry::Submenu { label, items: sub, disabled, .. } => {
                                items.push(format!("{label}:{}", if *disabled { "off" } else { "on" }));
                                for child in sub {
                                    if let crate::ctxmenu::MenuEntry::Item { label, disabled, .. } = child {
                                        items.push(format!("{label}:{}", if *disabled { "off" } else { "on" }));
                                    }
                                }
                            }
                            crate::ctxmenu::MenuEntry::Separator => {}
                        }
                    }
                    format!(
                        "open pos={:.0},{:.0} bounds={b} sel={:?} items=[{}]",
                        f32::from(m.pos.x),
                        f32::from(m.pos.y),
                        m.view.read(cx).state().0,
                        items.join(",")
                    )
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "scroll" | "scroll-pixels" | "scroll-at" => {
            let (position, d) = if cmd == "scroll-at" {
                let values = arg.split_whitespace().map(str::parse::<f32>).collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                let [x, y, dy] = values[..] else { return Err("expected X Y DY".into()) };
                (point(px(x), px(y)), dy)
            } else {
                let d = arg.parse().map_err(|_| format!("bad distance {arg:?}"))?;
                (handle.read(cx)?.list.viewport_bounds().center(), d)
            };
            let delta = if cmd == "scroll-pixels" {
                gpui::ScrollDelta::Pixels(point(px(0.0), px(d)))
            } else {
                gpui::ScrollDelta::Lines(point(0.0, d / 20.0))
            };
            send(
                any,
                PlatformInput::Scroll(gpui::ScrollEvent {
                    position,
                    delta,
                    modifiers: Modifiers::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                }),
                cx,
            )
        },
        "save" => {
            let text = handle.read(cx).map_err(|e| e.to_string())?.file_text();
            write_text(arg, &text)?;
            Ok(String::new())
        },
        "scrollbar" => handle
            .read(cx)
            .map(|ed| {
                let (offset, content, view) = crate::scrollbar::estimated_metrics(&ed.list);
                let thumb = ed
                    .scrollbar
                    .snapshot()
                    .map(|(top, h, f, x)| format!("thumb y={:.1} h={:.1} f={:.4} x={:.1}", f32::from(top), f32::from(h), f, f32::from(x)))
                    .unwrap_or_else(|| "thumb none".into());
                format!(
                    "offset={:.1} content={:.1} view={:.1} anim={} unmeasured={} · {thumb}",
                    f32::from(offset),
                    f32::from(content),
                    f32::from(view),
                    ed.smooth_scroll.is_animating(),
                    ed.list.idle_unmeasured()
                )
            })
            .map_err(|e| e.to_string()),
        "state" => handle
            .read(cx)
            .map(|ed| {
                let top = ed.list.logical_scroll_top();
                let gap = ed.quote_gap.map(|(b, a)| format!(" gap({b},{a})")).unwrap_or_default();
                let bgap = ed
                    .block_gap
                    .as_ref()
                    .map(|(p, a)| format!(" bgap({}{:?},{a})", p.block, p.steps))
                    .unwrap_or_default();
                let node = ed.node_selected().map(|p| format!(" node({}{:?})", p.block, p.steps)).unwrap_or_default();
                let e = ed.sel_edge();
                let edge = if e.head_before || e.head_after || e.anchor_before || e.anchor_after {
                    format!(
                        " edge(hb={},ha={},ab={},aa={})",
                        e.head_before, e.head_after, e.anchor_before, e.anchor_after
                    )
                } else {
                    String::new()
                };
                format!(
                    "caret {:?} at {} upstream {}{}{}{}{} · scroll top block {} +{:?} · {} blocks",
                    ed.caret.path,
                    ed.caret.at,
                    ed.upstream,
                    gap,
                    bgap,
                    node,
                    edge,
                    top.item_ix,
                    top.offset_in_item,
                    ed.doc.blocks.len()
                )
            })
            .map_err(|e| e.to_string()),
        "set-unsaved" => handle
            .update(cx, |ed, _, _| {
                let path = arg.trim();
                ed.file = if path.is_empty() {
                    std::path::PathBuf::new()
                } else {
                    std::path::PathBuf::from(path)
                };
                String::new()
            })
            .map_err(|e| e.to_string()),
        "clipboard-image" => {
            let path = std::path::PathBuf::from(arg.trim());
            let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {arg:?}: {e}"))?;
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let fmt = match ext.as_str() {
                "png" => ImageFormat::Png,
                "jpg" | "jpeg" => ImageFormat::Jpeg,
                "gif" => ImageFormat::Gif,
                "webp" => ImageFormat::Webp,
                "bmp" => ImageFormat::Bmp,
                "svg" => ImageFormat::Svg,
                "tif" | "tiff" => ImageFormat::Tiff,
                "ico" => ImageFormat::Ico,
                _ => ImageFormat::Png,
            };
            let item = ClipboardItem::new_image(&Image::from_bytes(fmt, bytes));
            if crate::editor::write_test_clipboard_item(item) {
                Ok(String::new())
            } else {
                Err("test clipboard not enabled".to_string())
            }
        },
        "clipboard-files" => {
            let paths: Vec<std::path::PathBuf> = arg
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect();
            let item = ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths.into()))],
            };
            if crate::editor::write_test_clipboard_item(item) {
                Ok(String::new())
            } else {
                Err("test clipboard not enabled".to_string())
            }
        },
        "insert-image" => {
            let paths: Vec<std::path::PathBuf> = arg
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect();
            handle
                .update(cx, |ed, _, cx| {
                    ed.insert_image_paths(&paths, cx);
                    String::new()
                })
                .map_err(|e| e.to_string())
        },
        "drop-enter" => {
            let mut parts = arg.splitn(3, ' ');
            let (Some(x), Some(y), Some(rest)) = (
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next(),
            ) else {
                return Err(format!("expected x y path1|path2, got {arg:?}"));
            };
            let paths: Vec<std::path::PathBuf> = rest
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect();
            let position = point(px(x), px(y));
            send(
                any,
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths(paths.into()),
                }),
                cx,
            )
        },
        "drop-move" => {
            let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            let [x, y] = v[..] else { return Err(format!("bad point {arg:?}")) };
            send(
                any,
                PlatformInput::FileDrop(FileDropEvent::Pending {
                    position: point(px(x), px(y)),
                }),
                cx,
            )
        },
        "drop-submit" => {
            let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            let [x, y] = v[..] else { return Err(format!("bad point {arg:?}")) };
            let position = point(px(x), px(y));
            send(
                any,
                PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                cx,
            )?;
            send(any, PlatformInput::FileDrop(FileDropEvent::Exited), cx)?;
            send(any, PlatformInput::FileDrop(FileDropEvent::Ended), cx)
        },
        "drop-exit" => {
            send(any, PlatformInput::FileDrop(FileDropEvent::Exited), cx)?;
            send(any, PlatformInput::FileDrop(FileDropEvent::Ended), cx)
        },
        "drop-at" | "drop-after" => {
            let (needle, rest) = arg
                .split_once(' ')
                .ok_or_else(|| format!("expected needle path1|path2, got {arg:?}"))?;
            let after = cmd == "drop-after";
            let position = handle
                .read(cx)
                .map_err(|e| e.to_string())
                .and_then(|ed| point_of(ed, needle, after))?;
            let paths: Vec<std::path::PathBuf> = rest
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect();
            send(
                any,
                PlatformInput::FileDrop(FileDropEvent::Entered {
                    position,
                    paths: ExternalPaths(paths.into()),
                }),
                cx,
            )?;
            draw(any, cx);
            send(
                any,
                PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                cx,
            )?;
            send(any, PlatformInput::FileDrop(FileDropEvent::Exited), cx)?;
            send(any, PlatformInput::FileDrop(FileDropEvent::Ended), cx)
        },
        "blocks" => handle
            .read(cx)
            .map(|ed| {
                // Each painted top-level block: top and height relative to
                // the first, as the Electron metrics give them.
                let first = ed.list.bounds_for_item(0).map(|b| b.origin.y);
                let mut out = Vec::new();
                for i in 0..ed.doc.blocks.len() {
                    if let (Some(b), Some(f)) = (ed.list.bounds_for_item(i), first) {
                        out.push(format!("{i}:{:.1}+{:.1}", f32::from(b.origin.y - f), f32::from(b.size.height)));
                    }
                }
                out.join(" ")
            })
            .map_err(|e| e.to_string()),
        "table-paint" => handle
            .read(cx)
            .map(|ed| {
                let rect = |b: gpui::Bounds<Pixels>| {
                    let [x, y, w, h] = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                    format!("{x:.2},{y:.2},{w:.2},{h:.2}")
                };
                let mut cells: Vec<_> = ed.painted.iter().filter_map(|(path, (bounds, layout))| {
                    let (row, col) = path.cell?;
                    let images = layout.image_rects(bounds.origin).into_iter().map(rect).collect::<Vec<_>>();
                    Some(format!("{},{row},{col}={}/{}", path.block, rect(*bounds), images.join("|")))
                }).collect();
                cells.sort();
                cells.join(" ")
            })
            .map_err(|e| e.to_string()),
        "compose-range" => {
            let mut parts = arg.splitn(4, ' ');
            let mut offset = || parts.next().and_then(|n| n.parse::<usize>().ok())
                .ok_or_else(|| "expected compose-range <start> <end> <caret> <text>".to_string());
            let (start, end, caret) = (offset()?, offset()?, offset()?);
            if start > end {
                return Err("composition start follows its end".into());
            }
            let text = parts.next().unwrap_or("");
            handle.update(cx, |ed, window, cx| {
                ed.replace_and_mark_text_in_range(Some(start..end), text, Some(caret..caret), window, cx);
                String::new()
            }).map_err(|e| e.to_string())
        },
        "compose-unmark" => handle.update(cx, |ed, window, cx| {
            ed.unmark_text(window, cx);
            String::new()
        }).map_err(|e| e.to_string()),
        "disk-write" => {
            let path = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .active
                .and_then(|ix| handle.0.read(cx).ok().map(|s| s.tabs[ix].path.clone()))
                .ok_or_else(|| "no active note".to_string())?;
            let content = arg.replace("\\n", "\n");
            write_text(&path, &content)?;
            Ok(String::new())
        },
        "drop-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let toast = s
                    .editor()
                    .and_then(|ed| ed.read(cx).img_insert.toast.clone())
                    .or_else(|| s.toast.as_ref().map(|t| t.message.clone()))
                    .unwrap_or_else(|| "none".to_string());
                format!("over={} tabs={} toast={toast}", s.file_drop_over(), s.tabs.len())
            })
            .map_err(|e| e.to_string()),
        "clipboard-set-html" => {
            let (html, plain) = arg.split_once(" ||| ").unwrap_or((arg, ""));
            let html = html.replace("\\n", "\n");
            let plain = plain.replace("\\n", "\n");
            if crate::editor::write_test_clipboard_item(ClipboardItem::new_string(plain)) {
                crate::htmlclip::set_test_clipboard_html(Some(html));
                Ok(String::new())
            } else {
                Err("test clipboard not enabled".to_string())
            }
        },
    )
}
