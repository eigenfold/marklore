use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyWindowHandle, App, AsyncApp, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px,
};
use crate::editor::{EditorEvent, OpenDisposition, OpenTarget};
use crate::shell::Choice;
use super::{ActiveWindow, draw, send};
use super::mouse::MOUSE;

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "expect-tabs" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let name = shell.active_path().and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy()).unwrap_or_else(|| "-".into());
            let mode = if shell.accepting_input() { "ready" } else { "prompt" };
            let actual = format!("{} {mode} {name}", shell.tabs.len());
            if actual != arg { return Err(format!("expected {arg:?}, got {actual:?}")); }
            Ok(actual)
        },
        "tab-state" => handle.0.read(cx).map(|s| format!("tabs={} active={:?} confirming={}", s.tabs.len(), s.active_path().and_then(|p| p.file_name()), !s.accepting_input())).map_err(|e| e.to_string()),
        "tab-order" => handle
            .0
            .read(cx)
            .map(|s| {
                s.tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let name = crate::tabbar_ext::tab_display_name(t);
                        let dirty = if t.dirty { "*" } else { "" };
                        if s.active == Some(i) {
                            format!("[{dirty}{name}]")
                        } else {
                            format!("{dirty}{name}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .map_err(|e| e.to_string()),
        "hover-tab" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad tab index {arg:?}"))?;
            let pos = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tab = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?;
                let id = tab.id;
                s.tab_bounds_of(id)
                    .ok_or_else(|| format!("tab {ix} not painted"))?
                    .center()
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
            )
        },
        "right-click-tab" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad tab index {arg:?}"))?;
            let pos = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tab = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?;
                let id = tab.id;
                s.tab_bounds_of(id)
                    .ok_or_else(|| format!("tab {ix} not painted"))?
                    .center()
            };
            MOUSE.with(|m| m.set(pos));
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
                    position: pos,
                    modifiers: Modifiers::default(),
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
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "tab-menu-state" => handle
            .0
            .read(cx)
            .map(|s| match &s.tab_ext.menu {
                Some(m) => {
                    let items: Vec<String> = m
                        .items
                        .iter()
                        .filter_map(|it| match it {
                            crate::tabbar_ext::TabMenuEntry::Item { label, disabled, .. } => {
                                Some(format!("{label}:{}", if *disabled { "off" } else { "on" }))
                            }
                            crate::tabbar_ext::TabMenuEntry::ColorRow { current, .. } => {
                                Some(format!("colors:{}", current.as_str()))
                            }
                            crate::tabbar_ext::TabMenuEntry::Separator => None,
                        })
                        .collect();
                    format!("open target={:?} items=[{}]", m.target_name, items.join(","))
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "tab-menu" => handle
            .0
            .update(cx, |s, w, cx| {
                let needle = arg.trim();
                let ix = s
                    .tab_ext
                    .menu
                    .as_ref()
                    .ok_or_else(|| "tab menu is closed".to_string())?
                    .items
                    .iter()
                    .position(|it| {
                        matches!(
                            it,
                            crate::tabbar_ext::TabMenuEntry::Item { label, disabled: false, .. }
                            if label.as_ref() == needle || label.contains(needle)
                        )
                    })
                    .ok_or_else(|| format!("tab menu entry {arg:?} not found or disabled"))?;
                s.activate_tab_menu_entry(ix, w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "drag-tab" => {
            let nums: Vec<usize> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            let [from_ix, to_ix] = nums[..] else {
                return Err(format!("expected FROM TO tab indices, got {arg:?}"));
            };
            let (from_pos, to_pos) = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let from_id = s
                    .tabs
                    .get(from_ix.wrapping_sub(1))
                    .ok_or_else(|| format!("no tab {from_ix}"))?
                    .id;
                let to_id = s
                    .tabs
                    .get(to_ix.wrapping_sub(1))
                    .ok_or_else(|| format!("no tab {to_ix}"))?
                    .id;
                let fb = s.tab_bounds_of(from_id).ok_or_else(|| format!("tab {from_ix} not painted"))?;
                let tb = s.tab_bounds_of(to_id).ok_or_else(|| format!("tab {to_ix} not painted"))?;
                let tx = if to_ix < from_ix {
                    tb.left() + px(4.0)
                } else {
                    tb.right() - px(4.0)
                };
                (fb.center(), point(tx, tb.center().y))
            };
            MOUSE.with(|m| m.set(from_pos));
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: from_pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            let mid_x = if f32::from(to_pos.x) >= f32::from(from_pos.x) {
                from_pos.x + px(12.0)
            } else {
                from_pos.x - px(12.0)
            };
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(mid_x, from_pos.y),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            MOUSE.with(|m| m.set(to_pos));
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: to_pos,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: to_pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "tab-preview-state" => handle
            .0
            .read(cx)
            .map(|s| match s.tab_ext.preview_shown.get() {
                Some(id) => {
                    let tab = s.index_of_tab(id).and_then(|i| s.tabs.get(i));
                    let name = tab
                        .and_then(|t| t.path.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "-".into());
                    let dirty = tab.is_some_and(|t| t.dirty);
                    let page = s.tab_ext.preview_has_page.get();
                    let b = s
                        .tab_ext
                        .preview_bounds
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
                    format!("shown tab={name} dirty={dirty} page={page} bounds={b}")
                }
                None => "hidden".to_string(),
            })
            .map_err(|e| e.to_string()),
        "outline-toggle" => handle
            .0
            .update(cx, |s, w, cx| {
                s.toggle_outline(w, cx);
                let cfg = crate::settings::current();
                format!("visible={} side={}", s.outline_visible, cfg.outline_placement.as_str())
            })
            .map_err(|e| e.to_string()),
        "outline-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let ov = s.outline_view.read(cx);
                let cfg = crate::settings::current();
                let cur = ov
                    .active_index()
                    .and_then(|ix| ov.items().get(ix).map(|it| format!("{ix}:{}", it.label)))
                    .unwrap_or_else(|| "none".to_string());
                let pinned = ov.pinned().map(|i| i.to_string()).unwrap_or_else(|| "none".to_string());
                let path = ov.heading_path().join(" > ");
                let list: Vec<String> = ov
                    .items()
                    .iter()
                    .map(|it| format!("h{}:d{}:{}", it.level, it.depth, it.label))
                    .collect();
                format!(
                    "visible={} side={} count={} current={cur} pinned={pinned} path=[{path}] items=[{}]",
                    s.outline_visible,
                    cfg.outline_placement.as_str(),
                    ov.items().len(),
                    list.join(", ")
                )
            })
            .map_err(|e| e.to_string()),
        "outline-click" => {
            let trimmed = arg.trim();
            handle
                .0
                .update(cx, |s, w, cx| {
                    let ov = s.outline_view.clone();
                    let ix = ov.read(cx).items().iter().enumerate().find_map(|(i, it)| {
                        if trimmed.parse::<usize>().ok() == Some(i) || it.label.contains(trimmed) {
                            Some(i)
                        } else {
                            None
                        }
                    });
                    let Some(ix) = ix else {
                        return Err(format!("outline item {arg:?} not found"));
                    };
                    ov.update(cx, |v, cx| v.pin_and_select(ix, w, cx));
                    Ok(format!("clicked={ix}"))
                })
                .map_err(|e| e.to_string())?
        },
        "breadcrumb-state" => {
            let heading_path = handle
                .0
                .read(cx)
                .map(|s| s.outline_view.read(cx).heading_path().join(" > "))
                .unwrap_or_default();
            handle
                .read(cx)
                .map(|ed| {
                    let cfg = crate::settings::current();
                    let shown = cfg.show_breadcrumb && ed.breadcrumb.data.is_some();
                    let menu = ed
                        .breadcrumb
                        .open_menu
                        .map(|i| i.to_string())
                        .unwrap_or_else(|| "none".to_string());
                    let segs: Vec<String> = ed
                        .breadcrumb
                        .data
                        .as_ref()
                        .map(|d| {
                            d.segments
                                .iter()
                                .map(|s| {
                                    format!(
                                        "{:?}:{}:{}:{}:{}",
                                        s.kind,
                                        s.clickable,
                                        s.current,
                                        s.siblings.len(),
                                        s.name
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    format!(
                        "setting={} shown={shown} menu={menu} segments=[{}] heading_path=[{heading_path}]",
                        cfg.show_breadcrumb,
                        segs.join(", ")
                    )
                })
                .map_err(|e| e.to_string())
        },
        "breadcrumb-click" => {
            let trimmed = arg.trim();
            handle
                .update(cx, |ed, w, cx| {
                    let ix = ed
                        .breadcrumb
                        .data
                        .as_ref()
                        .and_then(|d| {
                            d.segments.iter().position(|s| {
                                s.clickable && (s.name == trimmed || s.name.contains(trimmed))
                            })
                        })
                        .or_else(|| trimmed.parse::<usize>().ok());
                    let Some(ix) = ix else {
                        return Err(format!("clickable breadcrumb segment {arg:?} not found"));
                    };
                    ed.activate_breadcrumb_segment(ix, OpenDisposition::Default, cx);
                    Ok(format!("seg={ix}"))
                })
                .map_err(|e| e.to_string())?
        },
        "breadcrumb-sep" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad seg index {arg:?}"))?;
            handle
                .update(cx, |ed, _, cx| {
                    ed.toggle_breadcrumb_menu(ix, cx);
                    format!("menu={:?}", ed.breadcrumb.open_menu)
                })
                .map_err(|e| e.to_string())
        },
        "breadcrumb-pick" => {
            let trimmed = arg.trim();
            handle
                .update(cx, |ed, w, cx| {
                    let Some(seg_ix) = ed.breadcrumb.open_menu else {
                        return Err("breadcrumb menu is closed".to_string());
                    };
                    let sib_ix = ed
                        .breadcrumb
                        .data
                        .as_ref()
                        .and_then(|d| d.segments.get(seg_ix))
                        .and_then(|s| {
                            s.siblings
                                .iter()
                                .position(|sib| sib.name == trimmed || sib.name.contains(trimmed))
                        });
                    let Some(sib_ix) = sib_ix else {
                        return Err(format!("breadcrumb sibling {arg:?} not found"));
                    };
                    ed.activate_breadcrumb_sibling(seg_ix, sib_ix, OpenDisposition::Default, w, cx);
                    Ok(format!("picked={seg_ix}:{sib_ix}"))
                })
                .map_err(|e| e.to_string())?
        },
        "open-tree" | "open-tab" | "tab-next" | "tab-prev" | "tab-close" | "confirm" =>
            handle.0.update(cx, |s,w,cx| {
                match cmd {
                    "open-tree" | "open-tab" => {
                        let tree = s.tree.as_ref().ok_or("expected a library window")?;
                        let path = marklore_core::library::resolve(&tree.root, std::path::Path::new(arg)).map_err(|e| e.to_string())?;
                        if path.is_dir() {
                            s.open_folder_page(path, OpenDisposition::Default, w, cx);
                        } else {
                            s.open(&path, OpenDisposition::Default, w, cx);
                        }
                    }
                    "tab-next" | "tab-prev" => s.cycle(cmd == "tab-prev",w,cx),
                    "tab-close" => { if let Some(ix) = s.active { s.close(ix,w,cx); } }
                    "confirm" => s.answer(match arg {
                        "save" => Choice::Save, "discard" => Choice::Discard, "cancel" => Choice::Cancel,
                        _ => return Err("expected save, discard or cancel".to_owned()),
                    },w,cx),
                    _ => {}
                }
                if let Some(message) = &s.message { return Err(message.clone()); }
                Ok(format!("tabs={} active={:?} confirming={}", s.tabs.len(), s.active_path().and_then(|p| p.file_name()), !s.accepting_input()))
            }).map_err(|e| e.to_string())?,
        "nav-back" | "nav-forward" => handle
            .0
            .update(cx, |s, w, cx| {
                s.travel_history(if cmd == "nav-back" { -1 } else { 1 }, w, cx);
                let name = s
                    .active_path()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "-".into());
                format!(
                    "active={name} cursor={} len={}",
                    s.nav_history.cursor_index(),
                    s.nav_history.len()
                )
            })
            .map_err(|e| e.to_string()),
        "history-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let name = s
                    .active_path()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "-".into());
                let block = s
                    .editor()
                    .map(|e| e.read(cx).list.logical_scroll_top().item_ix)
                    .unwrap_or(0);
                format!(
                    "active={name} block={block} cursor={} len={} back={} fwd={}",
                    s.nav_history.cursor_index(),
                    s.nav_history.len(),
                    s.can_navigate(-1, cx),
                    s.can_navigate(1, cx)
                )
            })
            .map_err(|e| e.to_string()),
        "open-file" => {
            if arg.trim().is_empty() {
                return Err("expected a file path".into());
            }
            handle.0.update(cx, |s, w, cx| {
                s.open_paths(vec![std::path::PathBuf::from(arg.trim())], w, cx);
                format!("active={:?}", s.active_path().and_then(|p| p.file_name()))
            }).map_err(|e| e.to_string())
        },
        "group-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let gs: Vec<String> = s
                    .tab_groups
                    .iter()
                    .map(|g| {
                        let members: Vec<String> = s
                            .tabs
                            .iter()
                            .filter(|t| t.group_id.as_deref() == Some(g.id.as_str()))
                            .map(|t| crate::tabbar_ext::tab_display_name(t))
                            .collect();
                        format!(
                            "{}({},{},[{}])",
                            g.name,
                            g.color.as_str(),
                            if g.collapsed { "folded" } else { "open" },
                            members.join(",")
                        )
                    })
                    .collect();
                let ungrouped: Vec<String> = s
                    .tabs
                    .iter()
                    .filter(|t| t.group_id.is_none())
                    .map(|t| crate::tabbar_ext::tab_display_name(t))
                    .collect();
                format!("groups=[{}] ungrouped=[{}]", gs.join("; "), ungrouped.join(","))
            })
            .map_err(|e| e.to_string()),
        "group-new" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let ix: usize = parts.first().and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad group-new {arg:?}"))?;
            let name = parts.get(1).copied().ok_or_else(|| format!("missing group name in {arg:?}"))?;
            let color = parts.get(2).map(|c| crate::tabgroups::GroupColor::parse(c)).unwrap_or(crate::tabgroups::GroupColor::Green);
            handle
                .0
                .update(cx, |s, w, cx| {
                    let tab = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?;
                    let tab_id = tab.id;
                    let gid = s.next_group_id();
                    s.tab_groups.push(crate::tabgroups::TabGroup {
                        id: gid.clone(),
                        name: crate::tabgroups::normalize_name(name),
                        color,
                        collapsed: false,
                    });
                    s.assign_tab_group(tab_id, Some(gid), w, cx);
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "group-assign" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let ix: usize = parts.first().and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad group-assign {arg:?}"))?;
            let gname = parts.get(1).copied().ok_or_else(|| format!("missing group in {arg:?}"))?;
            handle
                .0
                .update(cx, |s, w, cx| {
                    let tab_id = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?.id;
                    let gid = if gname.eq_ignore_ascii_case("none") {
                        None
                    } else {
                        Some(
                            s.tab_groups
                                .iter()
                                .find(|g| g.name == gname || g.id == gname)
                                .ok_or_else(|| format!("no group {gname:?}"))?
                                .id
                                .clone(),
                        )
                    };
                    s.assign_tab_group(tab_id, gid, w, cx);
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "group-toggle" => handle
            .0
            .update(cx, |s, w, cx| {
                let needle = arg.trim();
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                s.toggle_group_collapsed(&gid, w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "group-edit" => {
            let parts: Vec<&str> = arg.split('|').collect();
            if parts.len() < 2 {
                return Err(format!("expected OLD|NEW[|COLOR], got {arg:?}"));
            }
            handle
                .0
                .update(cx, |s, _, cx| {
                    let gid = s
                        .tab_groups
                        .iter()
                        .find(|g| g.name == parts[0].trim() || g.id == parts[0].trim())
                        .ok_or_else(|| format!("no group {:?}", parts[0]))?
                        .id
                        .clone();
                    if let Some(g) = s.group_by_id_mut(&gid) {
                        g.name = crate::tabgroups::normalize_name(parts[1]);
                        if let Some(col) = parts.get(2) {
                            g.color = crate::tabgroups::GroupColor::parse(col);
                        }
                    }
                    cx.notify();
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "group-ungroup" => handle
            .0
            .update(cx, |s, w, cx| {
                let needle = arg.trim();
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                s.ungroup_tabs(&gid, w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "group-close" => handle
            .0
            .update(cx, |s, w, cx| {
                let needle = arg.trim();
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                s.close_tab_group(&gid, w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "click-group" | "hover-group" | "right-click-group" => {
            let needle = arg.trim();
            let pos = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                s.group_bounds_of(&gid)
                    .ok_or_else(|| format!("group {needle:?} not painted"))?
                    .center()
            };
            MOUSE.with(|m| m.set(pos));
            if cmd == "hover-group" {
                return send(
                    any,
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: pos,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            }
            let button = if cmd == "right-click-group" {
                MouseButton::Right
            } else {
                MouseButton::Left
            };
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position: pos,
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
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "drag-tab-to-group" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let ix: usize = parts.first().and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad drag-tab-to-group {arg:?}"))?;
            let needle = parts.get(1).copied().ok_or_else(|| format!("missing group in {arg:?}"))?;
            let (from_pos, to_pos) = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let from_id = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?.id;
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                let fb = s.tab_bounds_of(from_id).ok_or_else(|| format!("tab {ix} not painted"))?;
                let gb = s.group_bounds_of(&gid).ok_or_else(|| format!("group {needle:?} not painted"))?;
                (fb.center(), gb.center())
            };
            MOUSE.with(|m| m.set(from_pos));
            send(any, PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: from_pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx)?;
            let mid_x = if f32::from(to_pos.x) >= f32::from(from_pos.x) { from_pos.x + px(12.0) } else { from_pos.x - px(12.0) };
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position: point(mid_x, from_pos.y), pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() }), cx)?;
            MOUSE.with(|m| m.set(to_pos));
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position: to_pos, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: to_pos, modifiers: Modifiers::default(), click_count: 1 }), cx)
        },
        "drag-group" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let needle = parts.first().copied().ok_or_else(|| format!("bad drag-group {arg:?}"))?;
            let to_ix: usize = parts.get(1).and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad target tab in {arg:?}"))?;
            let (from_pos, to_pos) = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let gid = s
                    .tab_groups
                    .iter()
                    .find(|g| g.name == needle || g.id == needle)
                    .ok_or_else(|| format!("no group {needle:?}"))?
                    .id
                    .clone();
                let to_id = s.tabs.get(to_ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {to_ix}"))?.id;
                let gb = s.group_bounds_of(&gid).ok_or_else(|| format!("group {needle:?} not painted"))?;
                let tb = s.tab_bounds_of(to_id).ok_or_else(|| format!("tab {to_ix} not painted"))?;
                let tx = if f32::from(gb.center().x) < f32::from(tb.center().x) {
                    tb.right() - px(4.0)
                } else {
                    tb.left() + px(4.0)
                };
                (gb.center(), point(tx, tb.center().y))
            };
            MOUSE.with(|m| m.set(from_pos));
            send(any, PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: from_pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx)?;
            let mid_x = if f32::from(to_pos.x) >= f32::from(from_pos.x) { from_pos.x + px(12.0) } else { from_pos.x - px(12.0) };
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position: point(mid_x, from_pos.y), pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() }), cx)?;
            MOUSE.with(|m| m.set(to_pos));
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position: to_pos, pressed_button: Some(MouseButton::Left), modifiers: Modifiers::default() }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: to_pos, modifiers: Modifiers::default(), click_count: 1 }), cx)
        },
        "group-dialog-state" => handle
            .0
            .read(cx)
            .map(|s| match &s.tab_ext.group_dialog {
                Some(d) => {
                    let name = s.tab_ext.group_input.as_ref().map(|i| i.read(cx).text.clone()).unwrap_or_default();
                    format!("open mode={:?} name={name:?} color={} error={:?}", d.mode, d.color.as_str(), d.error)
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "group-dialog-set" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let name = parts.first().copied().unwrap_or("");
            let color = parts.get(1).map(|c| crate::tabgroups::GroupColor::parse(c));
            handle
                .0
                .update(cx, |s, _, cx| {
                    if s.tab_ext.group_dialog.is_none() {
                        return Err("group dialog is closed".to_string());
                    }
                    if let Some(input) = s.tab_ext.group_input.clone() {
                        input.update(cx, |f, cx| f.set_text(name, cx));
                    }
                    if let (Some(c), Some(d)) = (color, &mut s.tab_ext.group_dialog) {
                        d.color = c;
                    }
                    cx.notify();
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
        "group-dialog-submit" => handle
            .0
            .update(cx, |s, w, cx| {
                s.submit_group_dialog(w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "group-dialog-cancel" => handle
            .0
            .update(cx, |s, w, cx| {
                s.close_group_dialog(w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "follow-link" => handle
            .0
            .update(cx, |s, _, cx| -> Result<String, String> {
                let tree = s.tree.as_ref().ok_or("expected a library window")?;
                let path = marklore_core::library::resolve(&tree.root, std::path::Path::new(arg)).map_err(|e| e.to_string())?;
                let ed = s.editor().cloned().ok_or("no active editor")?;
                let open = EditorEvent::Open { target: OpenTarget::note(&path), disposition: OpenDisposition::Default };
                ed.update(cx, |ed, cx| ed.emit_event(open, cx));
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "click-new-tab" => {
            let pos = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                s.tab_ext.new_tab_bounds.get().ok_or("new-tab button not painted")?.center()
            };
            MOUSE.with(|m| m.set(pos));
            send(any, PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1, first_mouse: false }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position: pos, modifiers: Modifiers::default(), click_count: 1 }), cx)
        },
        "new-tab-pos" => handle
            .0
            .read(cx)
            .map(|s| {
                let nb = s.tab_ext.new_tab_bounds.get().ok_or("new-tab button not painted")?;
                let last_r = s.tabs.last().and_then(|t| s.tab_bounds_of(t.id)).ok_or("last tab not painted")?.right();
                Ok(format!(
                    "new_x={:.1} last_tab_right={:.1} delta={:.1}",
                    f32::from(nb.origin.x),
                    f32::from(last_r),
                    f32::from(nb.origin.x - last_r)
                ))
            })
            .map_err(|e| e.to_string())?,
        "click-recent" | "mid-click-recent" | "ctrl-click-recent" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad recent index {arg:?}"))?;
            let b = crate::appshell::recent_item_bounds(ix.wrapping_sub(1)).ok_or_else(|| format!("recent item {ix} not painted"))?;
            let pos = b.center();
            let button = if cmd == "mid-click-recent" { MouseButton::Middle } else { MouseButton::Left };
            let modifiers = Modifiers { control: cmd == "ctrl-click-recent", ..Default::default() };
            MOUSE.with(|m| m.set(pos));
            send(any, PlatformInput::MouseDown(MouseDownEvent { button, position: pos, modifiers, click_count: 1, first_mouse: false }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent { button, position: pos, modifiers, click_count: 1 }), cx)
        },
        "folder-view-state" => handle
            .0
            .read(cx)
            .map(|s| match s.active_tab().and_then(|t| t.editor().map(|ed| (t, ed))) {
                Some((tab, ed)) => {
                    let ed = ed.read(cx);
                    if !ed.is_generated_index() {
                        return "none".to_string();
                    }
                    let title = tab
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| crate::ai_settings::plain(&tab.path));
                    let items: Vec<String> = ed
                        .index_view
                        .as_ref()
                        .and_then(|ix| ix.folder.as_ref())
                        .map(|f| {
                            f.children
                                .iter()
                                .filter(|c| !marklore_core::treeops::is_index_name(&c.name))
                                .map(|c| {
                                    if c.directory {
                                        c.title.clone().unwrap_or_else(|| c.name.clone())
                                    } else {
                                        c.title.clone().unwrap_or_else(|| {
                                            marklore_core::index_list::title_for(&c.name).to_string()
                                        })
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    format!("folder={title} count={} items=[{}]", items.len(), items.join(", "))
                }
                None => "none".to_string(),
            })
            .map_err(|e| e.to_string()),
        "draft-state" => handle
            .0
            .read(cx)
            .map(|s| {
                s.tabs
                    .iter()
                    .map(|t| {
                        let name = crate::tabbar_ext::tab_display_name(t);
                        match t.editor() {
                            Some(ed) => {
                                let e = ed.read(cx);
                                let text = e.note_text().replace('\n', "\\n").replace('\r', "");
                                format!("{name}|untitled={}|dirty={}|text={text}", t.untitled, e.has_changes())
                            }
                            None => format!("{name}|non-editor"),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ; ")
            })
            .map_err(|e| e.to_string()),
        "tab-strip-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let left = (-f32::from(s.tab_scroll.offset().x)).max(0.0);
                let max = f32::from(s.tab_scroll.max_offset().x).max(0.0);
                let width = f32::from(s.tab_scroll.bounds().size.width);
                let act = s.active.map(|i| i + 1).unwrap_or(0);
                let anim = s.tab_ext.glide.is_animating();
                format!("offset={left:.2} max={max:.2} width={width:.1} active={act} anim={anim}")
            })
            .map_err(|e| e.to_string()),
        "tab-strip-wheel" => {
            let pos = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .tab_scroll
                .bounds()
                .center();
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let delta = match parts.as_slice() {
                ["notch", n] => {
                    let notches: f32 = n.parse().map_err(|_| format!("bad notch count {n:?}"))?;
                    ScrollDelta::Lines(point(0.0, -3.0 * notches))
                }
                ["px", dx, dy] => {
                    let dx: f32 = dx.parse().map_err(|_| format!("bad dx {dx:?}"))?;
                    let dy: f32 = dy.parse().map_err(|_| format!("bad dy {dy:?}"))?;
                    ScrollDelta::Pixels(point(px(dx), px(dy)))
                }
                _ => return Err(format!("expected 'notch N' or 'px DX DY', got {arg:?}")),
            };
            send(
                any,
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta,
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            )
        },
        "tab-strip-arrow" => {
            let dir = arg.trim();
            if dir != "back" && dir != "forward" {
                return Err(format!("expected 'back' or 'forward', got {arg:?}"));
            }
            let vp = cx
                .update_window(any, |_, w, _| f32::from(w.viewport_size().width))
                .map_err(|e| e.to_string())?;
            let nav = crate::shell_style::tabs::nav_width(vp, crate::shell_style::ui_scale());
            let strip = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .tab_scroll
                .bounds();
            let pos = if dir == "back" {
                point(strip.left() - px(nav * 0.5), strip.center().y)
            } else {
                point(strip.right() + px(nav * 0.5), strip.center().y)
            };
            MOUSE.with(|m| m.set(pos));
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "tab-strip-activate" => {
            let ix: usize = arg
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("bad tab index {arg:?}"))?
                .checked_sub(1)
                .ok_or_else(|| format!("bad tab index {arg:?}"))?;
            handle
                .0
                .update(cx, |s, w, cx| {
                    if ix >= s.tabs.len() {
                        return Err(format!("no tab {}", ix + 1));
                    }
                    s.activate(ix, w, cx);
                    Ok(String::new())
                })
                .map_err(|e| e.to_string())?
        },
    )
}

pub(super) async fn tab_strip_trace(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let parts: Vec<&str> = arg.split_whitespace().collect();
    let count: usize = parts.first().and_then(|s| s.parse().ok()).unwrap_or(20);
    let step_ms: u64 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(16);
    let with_trace = parts.get(2).is_some_and(|s| *s == "trace");
    let step_dur = Duration::from_millis(step_ms);

    let (init_left, init_max, init_anim) = cx.update(|cx| {
        let s = handle.0.read(cx).map_err(|e| e.to_string())?;
        Ok::<_, String>((
            (-f32::from(s.tab_scroll.offset().x)).max(0.0),
            f32::from(s.tab_scroll.max_offset().x).max(0.0),
            s.tab_ext.glide.is_animating(),
        ))
    })?;
    crate::log(&format!(
        "tab-strip-trace f=0 offset={init_left:.2} max={init_max:.2} anim={init_anim}"
    ));

    if with_trace {
        cx.update(|_| crate::trace::reset());
    }
    let sh_r0 = crate::shell::shell_render_count();
    let mut draw_ms = Vec::with_capacity(count);
    let mut last_offset = init_left;
    for i in 1..=count {
        cx.background_executor().timer(step_dur).await;
        let t0 = Instant::now();
        cx.update(|cx| draw(any, cx));
        let draw_us = t0.elapsed().as_micros();
        draw_ms.push(draw_us as f64 / 1000.0);
        let (left, max, anim) = cx.update(|cx| {
            let s = handle.0.read(cx).map_err(|e| e.to_string())?;
            Ok::<_, String>((
                (-f32::from(s.tab_scroll.offset().x)).max(0.0),
                f32::from(s.tab_scroll.max_offset().x).max(0.0),
                s.tab_ext.glide.is_animating(),
            ))
        })?;
        last_offset = left;
        crate::log(&format!(
            "tab-strip-trace f={i} offset={left:.2} max={max:.2} anim={anim} draw_us={draw_us}"
        ));
    }
    if with_trace {
        cx.update(|_| crate::trace::flush());
    }
    let sh_renders = crate::shell::shell_render_count().saturating_sub(sh_r0);
    draw_ms.sort_by(f64::total_cmp);
    let n = draw_ms.len();
    let (p50, p95, max_ms) = if n == 0 {
        (0.0, 0.0, 0.0)
    } else {
        (draw_ms[(n * 50) / 100], draw_ms[((n - 1) * 95) / 100], draw_ms[n - 1])
    };
    Ok(format!(
        "frames={count} end={last_offset:.2} p50={p50:.2}ms p95={p95:.2}ms max={max_ms:.2}ms shell_renders={sh_renders}"
    ))
}
