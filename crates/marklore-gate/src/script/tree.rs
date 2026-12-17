use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, point};
use super::{ActiveWindow, draw, send};
use super::mouse::MOUSE;

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "tree-right-click" => {
            let position = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                let target_path = if arg.trim() == "." || arg.trim().is_empty() {
                    tree.root.clone()
                } else {
                    marklore_core::library::resolve(&tree.root, std::path::Path::new(arg.trim()))
                        .map_err(|e| e.to_string())?
                };
                tree.row_bounds
                    .borrow()
                    .get(&target_path)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("tree row {arg:?} not painted"))?
            };
            MOUSE.with(|m| m.set(position));
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Right,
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
                    button: MouseButton::Right,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "tree-menu" => handle
            .0
            .update(cx, |s, w, cx| {
                let Some(m) = &s.tree_menu else {
                    return Err("tree context menu is closed".to_string());
                };
                let ix = crate::treedialogs::find_tree_menu_entry(&m.items, arg)
                    .ok_or_else(|| format!("tree menu entry {arg:?} not found or disabled"))?;
                s.activate_tree_menu_entry(ix, w, cx);
                Ok(String::new())
            })
            .map_err(|e| e.to_string())?,
        "tree-menu-state" => handle
            .0
            .read(cx)
            .map(|s| match &s.tree_menu {
                Some(m) => {
                    let items: Vec<String> = m
                        .items
                        .iter()
                        .filter_map(|it| match it {
                            crate::treedialogs::TreeMenuEntry::Item { label, disabled, .. } => {
                                Some(format!("{label}:{}", if *disabled { "off" } else { "on" }))
                            }
                            crate::treedialogs::TreeMenuEntry::Separator => None,
                        })
                        .collect();
                    format!("open target={:?} items=[{}]", m.target.name, items.join(","))
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "tree-dialog-state" => handle
            .0
            .read(cx)
            .map(|s| match &s.tree_dialog {
                Some(crate::treedialogs::TreeDialog::NamePrompt { kind, .. }) => format!(
                    "name-prompt kind={kind:?} text={:?} selected={:?} in-tree={:?}",
                    s.tree_input.read(cx).text,
                    s.tree_input.read(cx).selected_text(),
                    s.tree.as_ref().and_then(|t| t.editing.clone()),
                ),
                Some(crate::treedialogs::TreeDialog::AskCreateIndex { folder_name, under_name, .. }) => {
                    format!("ask-create-index folder={folder_name:?} under={under_name:?}")
                }
                Some(crate::treedialogs::TreeDialog::PickFolder {
                    source_name,
                    filtered,
                    selected_ix,
                    ..
                }) => {
                    let sel = filtered.get(*selected_ix).map(|f| f.rel.as_str()).unwrap_or("-");
                    format!(
                        "pick-folder src={source_name:?} query={:?} count={} sel={sel:?}",
                        s.tree_input.read(cx).text,
                        filtered.len()
                    )
                }
                Some(crate::treedialogs::TreeDialog::AskLinks {
                    kind,
                    title,
                    children,
                    children_checked,
                    affected,
                    affected_with,
                    ..
                }) => {
                    let list = if *children_checked { affected_with } else { affected };
                    format!(
                        "ask-links kind={kind:?} title={title:?} children={} checked={children_checked} affected={}",
                        children.len(),
                        list.len()
                    )
                }
                Some(crate::treedialogs::TreeDialog::ConfirmTrash { name, is_dir, .. }) => {
                    format!("confirm-trash name={name:?} is_dir={is_dir}")
                }
                Some(crate::treedialogs::TreeDialog::AskUnify {
                    folder_name,
                    only,
                    deep,
                    plan,
                    ..
                }) => {
                    format!(
                        "ask-unify folder={folder_name:?} only={only:?} deep={deep} count={} skipped={}",
                        plan.notes.len(),
                        plan.skipped.len()
                    )
                }
                Some(crate::treedialogs::TreeDialog::PickIndexIssue { issues, selected_ix, .. }) => {
                    format!("pick-index-issue count={} sel={selected_ix}", issues.len())
                }
                Some(crate::treedialogs::TreeDialog::AskIndexRepair {
                    entry,
                    candidates,
                    creatable,
                    selected_ix,
                    ..
                }) => {
                    format!(
                        "ask-index-repair name={:?} candidates={} creatable={creatable} sel={selected_ix}",
                        entry.name,
                        candidates.len()
                    )
                }
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "tree-dialog-press" => handle
            .0
            .update(cx, |s, w, cx| {
                let needle = arg.trim();
                let lower = needle.to_ascii_lowercase();
                if matches!(lower.as_str(), "cancel" | "取消") {
                    s.close_tree_dialog(w, cx);
                    return Ok(String::new());
                }
                if matches!(lower.as_str(), "only" | "只改名" | "只移动") {
                    s.submit_ask_links_without_rewriting(w, cx);
                    return Ok(String::new());
                }
                if matches!(
                    lower.as_str(),
                    "ok" | "submit" | "confirm" | "apply" | "move" | "rename" | "trash"
                        | "确定" | "重命名" | "移动" | "移到这里" | "移到回收站" | "移到废纸篓" | "建立 _目录.md"
                ) || needle.starts_with("更新")
                {
                    s.submit_tree_dialog(w, cx);
                    return Ok(String::new());
                }
                Err(format!("unknown tree dialog button {arg:?}"))
            })
            .map_err(|e| e.to_string())?,
        "tree-dialog-toggle-children" => handle
            .0
            .update(cx, |s, _, cx| {
                s.toggle_ask_links_children(cx);
                String::new()
            })
            .map_err(|e| e.to_string()),
        "tree-dialog-pick" => handle
            .0
            .update(cx, |s, _, cx| {
                let needle = arg.trim().to_lowercase();
                let Some(crate::treedialogs::TreeDialog::PickFolder {
                    filtered,
                    selected_ix,
                    scroll,
                    ..
                }) = &mut s.tree_dialog
                else {
                    return Err("pick-folder dialog is not open".to_string());
                };
                let ix = filtered
                    .iter()
                    .position(|f| {
                        f.name.to_lowercase() == needle
                            || f.rel.to_lowercase() == needle
                            || f.rel.to_lowercase().contains(&needle)
                    })
                    .ok_or_else(|| format!("folder option {arg:?} not found"))?;
                *selected_ix = ix;
                scroll.scroll_to_item(ix);
                cx.notify();
                Ok(filtered[ix].rel.clone())
            })
            .map_err(|e| e.to_string())?,
        "tree-state" => handle
            .0
            .read(cx)
            .map(|s| {
                s.tree
                    .as_ref()
                    .map(|t| t.debug_rows().join(" | "))
                    .unwrap_or_else(|| "no tree".into())
            })
            .map_err(|e| e.to_string()),
        "tree-undo-move" => handle
            .0
            .update(cx, |s, w, cx| {
                s.perform_undo_move(w, cx);
                s.toast
                    .as_ref()
                    .map(|t| t.message.clone())
                    .unwrap_or_default()
            })
            .map_err(|e| e.to_string()),
        // `tree-drag[-begin] FROM TO PLACE`; use `FROM | TO | PLACE` for
        // paths with spaces. `-begin` leaves the button held for a shot,
        // then `mouse-up` drops it or `key escape` cancels it.
        "tree-drag" | "tree-drag-begin" => {
            let parts: Vec<_> = if arg.contains('|') {
                arg.split('|').map(str::trim).collect()
            } else {
                arg.split_whitespace().collect()
            };
            let [from, to, place] = parts[..] else { return Err("expected FROM TO before|after|into".into()) };
            let fraction = match place {
                "before" => 0.125,
                "after" => 0.875,
                "into" => 0.5,
                _ => return Err("expected before, after or into".into()),
            };
            let (start, end) = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                let bounds = tree.row_bounds.borrow();
                let row = |relative: &str| {
                    let path = tree_script_path(&tree.root, relative)?;
                    bounds.get(&path).copied().ok_or_else(|| format!("tree row {relative:?} not painted"))
                };
                let to = row(to)?;
                (row(from)?.center(), point(to.center().x, to.top() + to.size.height * fraction))
            };
            let button = MouseButton::Left;
            let modifiers = Modifiers::default();
            send(any, PlatformInput::MouseDown(MouseDownEvent {
                button, position: start, modifiers, click_count: 1, first_mouse: false,
            }), cx)?;
            send(any, PlatformInput::MouseMove(MouseMoveEvent {
                position: end, pressed_button: Some(button), modifiers,
            }), cx)?;
            MOUSE.with(|m| m.set(end));
            if cmd == "tree-drag" {
                send(any, PlatformInput::MouseUp(MouseUpEvent {
                    button, position: end, modifiers, click_count: 1,
                }), cx)?;
            }
            Ok(String::new())
        },
        "tree-drag-state" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            Ok(shell.tree.as_ref().ok_or("no library tree")?.debug_drag())
        },
        "tree-key" => {
            let (relative, key) = arg.trim().rsplit_once(' ').ok_or("expected PATH alt-up|alt-down|alt-shift-left|alt-shift-right")?;
            let shortcut = match key {
                "alt-up" => "alt-up",
                "alt-down" => "alt-down",
                "alt-shift-left" => "alt-shift-left",
                "alt-shift-right" => "alt-shift-right",
                _ => return Err(format!("unknown tree shortcut {key:?}")),
            };
            handle.0.update(cx, |s, w, cx| -> Result<(), String> {
                let tree = s.tree.as_mut().ok_or("no library tree")?;
                let path = tree_script_path(&tree.root, relative.trim())?;
                tree.selected_row = Some(path);
                w.focus(&tree.focus, cx);
                cx.notify();
                Ok(())
            }).map_err(|e| e.to_string())??;
            draw(any, cx);
            let key = Keystroke::parse(shortcut).map_err(|e| e.to_string())?;
            cx.update_window(any, |_, w, cx| w.dispatch_keystroke(key, cx))
                .map(|handled| if handled { String::new() } else { "not handled".into() })
                .map_err(|e| e.to_string())
        },
        "tree-focus-state" => handle.0.update(cx, |s, w, _| -> Result<String, String> {
            let tree = s.tree.as_ref().ok_or("no library tree")?;
            if !tree.focus.is_focused(w) { return Ok("outside tree".into()); }
            Ok(tree.debug_focus())
        }).map_err(|e| e.to_string())?,
        "tree-unify-toggle-deep" => handle.0.update(cx, |s, w, cx| {
            if !matches!(s.tree_dialog, Some(crate::treedialogs::TreeDialog::AskUnify { only: None, .. })) {
                return Err("folder unify dialog is not open".into());
            }
            s.toggle_unify_deep(w, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "tree-index-repair-pick" => handle.0.update(cx, |s, _, cx| {
            use crate::treedialogs::TreeDialog;
            let needle = arg.trim().to_lowercase();
            let (index, current) = match &s.tree_dialog {
                Some(TreeDialog::PickIndexIssue { issues, selected_ix, .. }) => (
                    issues.iter().position(|issue| issue.name.to_lowercase() == needle),
                    *selected_ix,
                ),
                Some(TreeDialog::AskIndexRepair { candidates, selected_ix, .. }) => (
                    candidates.iter().position(|candidate| candidate.rel.to_lowercase() == needle),
                    *selected_ix,
                ),
                _ => return Err("index repair dialog is not open".into()),
            };
            let index = index.ok_or_else(|| format!("index repair option {arg:?} not found"))?;
            s.step_tree_picker(index as isize - current as isize, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "tree-index-repair" => handle.0.update(cx, |s, w, cx| {
            use marklore_core::treeops::IndexRepairAction;
            let Some(crate::treedialogs::TreeDialog::AskIndexRepair { creatable, .. }) = &s.tree_dialog else {
                return Err("index repair dialog is not open".into());
            };
            let action = match arg.trim() {
                "remove" => IndexRepairAction::Remove,
                "create" if *creatable => IndexRepairAction::Create,
                "create" => return Err("missing note cannot be created".into()),
                _ => return Err("expected create or remove".into()),
            };
            s.apply_index_repair_action(action, w, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "tree-toast-state" => handle.0.read(cx)
            .map(|s| s.toast.as_ref().map(|toast| toast.message.clone()).unwrap_or_default())
            .map_err(|e| e.to_string()),
        // The library dock's width, its bounds and the reading column's
        // painted width (the widest text block on screen).
        "tree-width-state" => handle.0.update(cx, |s, w, cx| -> Result<String, String> {
            let tree = s.tree.as_ref().ok_or("no library tree")?;
            let column = s.editor().map_or(0.0, |ed| {
                ed.read(cx).painted.values().map(|(b, _)| f32::from(b.size.width)).fold(0.0, f32::max)
            });
            Ok(format!("{} column={column:.0} viewport={:.0}", tree.debug_width(), f32::from(w.viewport_size().width)))
        }).map_err(|e| e.to_string())?,
        // `tree-resize-drag[-begin] DX`: the dock's edge pressed, moved DX
        // px (negative: left) and, without `-begin`, released.
        "tree-resize-drag" | "tree-resize-drag-begin" | "tree-resize-dblclick" => {
            let dx: f32 = if cmd == "tree-resize-dblclick" { 0.0 } else { arg.trim().parse().map_err(|_| "expected DX")? };
            let start = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                tree.resize_bounds.get().ok_or("dock edge not painted")?.center()
            };
            let (button, modifiers) = (MouseButton::Left, Modifiers::default());
            let end = point(start.x + gpui::px(dx), start.y);
            let clicks = if cmd == "tree-resize-dblclick" { 2 } else { 1 };
            for click_count in 1..=clicks {
                send(any, PlatformInput::MouseDown(MouseDownEvent {
                    button, position: start, modifiers, click_count, first_mouse: false,
                }), cx)?;
                if click_count < clicks {
                    send(any, PlatformInput::MouseUp(MouseUpEvent { button, position: start, modifiers, click_count }), cx)?;
                    draw(any, cx);
                }
            }
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position: end, pressed_button: Some(button), modifiers }), cx)?;
            MOUSE.with(|m| m.set(end));
            if cmd != "tree-resize-drag-begin" {
                send(any, PlatformInput::MouseUp(MouseUpEvent { button, position: end, modifiers, click_count: clicks }), cx)?;
            }
            Ok(String::new())
        },
        // `tree-resize-key KEY`: a keystroke on the focused dock edge.
        "tree-resize-key" => {
            handle.0.update(cx, |s, w, cx| -> Result<(), String> {
                let tree = s.tree.as_ref().ok_or("no library tree")?;
                w.focus(&tree.resize_focus, cx);
                Ok(())
            }).map_err(|e| e.to_string())??;
            draw(any, cx);
            let key = Keystroke::parse(Box::leak(arg.trim().to_string().into_boxed_str())).map_err(|e| e.to_string())?;
            cx.update_window(any, |_, w, cx| w.dispatch_keystroke(key, cx))
                .map(|handled| if handled { String::new() } else { "not handled".into() })
                .map_err(|e| e.to_string())
        },
        // `tree-hover PATH [ctrl]`: the pointer over a painted row (Ctrl held).
        "tree-hover" => {
            let (relative, ctrl) = match arg.trim().strip_suffix(" ctrl") {
                Some(rest) => (rest.trim(), true),
                None => (arg.trim(), false),
            };
            let position = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                let path = tree_script_path(&tree.root, relative)?;
                tree.row_bounds.borrow().get(&path).map(|b| b.center())
                    .ok_or_else(|| format!("tree row {relative:?} not painted"))?
            };
            MOUSE.with(|m| m.set(position));
            let modifiers = Modifiers { control: ctrl, ..Default::default() };
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx)
        },
        // `tree-focus-row PATH`: focuses the tree on `PATH` (shows immediate focus tooltip if clipped).
        "tree-focus-row" => handle.0.update(cx, |s, w, cx| -> Result<String, String> {
            let tree = s.tree.as_mut().ok_or("no library tree")?;
            let path = tree_script_path(&tree.root, arg.trim())?;
            tree.focus_row(path, w, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        // `tree-unlisted-toggle PATH`: clicks the `未列入目录` row inside folder `PATH`.
        "tree-unlisted-toggle" => {
            let position = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                let path = tree_script_path(&tree.root, arg.trim())?;
                tree.unlisted_bounds.borrow().get(&path).map(|b| b.center())
                    .ok_or_else(|| format!("unlisted toggle for {arg:?} not painted"))?
            };
            MOUSE.with(|m| m.set(position));
            let modifiers = Modifiers::default();
            let button = MouseButton::Left;
            send(any, PlatformInput::MouseDown(MouseDownEvent {
                button, position, modifiers, click_count: 1, first_mouse: false,
            }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent {
                button, position, modifiers, click_count: 1,
            }), cx)
        },
        // `tree-focus-header-click`: clicks the `← <folder>` focus-folder header.
        "tree-focus-header-click" => {
            let position = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                tree.focus_header_bounds.get().ok_or("focus folder header not painted")?.center()
            };
            MOUSE.with(|m| m.set(position));
            let modifiers = Modifiers::default();
            let button = MouseButton::Left;
            send(any, PlatformInput::MouseDown(MouseDownEvent {
                button, position, modifiers, click_count: 1, first_mouse: false,
            }), cx)?;
            send(any, PlatformInput::MouseUp(MouseUpEvent {
                button, position, modifiers, click_count: 1,
            }), cx)
        },
        // `tree-focus-folder-state`: the focused folder relative to the root, or "none".
        "tree-focus-folder-state" => handle.0.read(cx).map(|s| {
            let Some(tree) = s.tree.as_ref() else { return "no tree".into() };
            match tree.focused_folder() {
                Some(f) => f.strip_prefix(&tree.root).unwrap_or(f).to_string_lossy().replace('\\', "/"),
                None => "none".into(),
            }
        }).map_err(|e| e.to_string()),
        // `tree-nav-key KEY`: dispatches a keystroke to the focused library tree.
        "tree-nav-key" => {
            handle.0.update(cx, |s, w, cx| -> Result<(), String> {
                let tree = s.tree.as_ref().ok_or("no library tree")?;
                w.focus(&tree.focus, cx);
                Ok(())
            }).map_err(|e| e.to_string())??;
            draw(any, cx);
            let key = Keystroke::parse(Box::leak(arg.trim().to_string().into_boxed_str())).map_err(|e| e.to_string())?;
            cx.update_window(any, |_, w, cx| w.dispatch_keystroke(key, cx))
                .map(|handled| if handled { String::new() } else { "not handled".into() })
                .map_err(|e| e.to_string())
        },
        // `tree-preview-state`: active tab, history count, and sidebar Ctrl+hover preview placement.
        "tree-preview-state" => handle.0.read(cx).map(|s| {
            let tree = s.tree.as_ref();
            let active = s.active_path().map(|p| {
                tree.map(|t| p.strip_prefix(&t.root).unwrap_or(p)).unwrap_or(p).to_string_lossy().replace('\\', "/")
            }).unwrap_or_default();
            let hist = s.nav_history.len();
            let pk = s.note_peek().read(cx);
            if !pk.is_visible() || !pk.is_tree_active() {
                return format!("active={active} hist={hist} visible=false");
            }
            let bounds = pk.card_bounds();
            let left = bounds.map_or(0.0, |b| f32::from(b.left()));
            let top = bounds.map_or(0.0, |b| f32::from(b.top()));
            format!("active={active} hist={hist} visible=true title={:?} path={:?} left={left:.0} top={top:.0}", pk.title(), pk.path_label())
        }).map_err(|e| e.to_string()),
        // `tree-click-index REL`: moves cursor over a folder's open-index button and clicks it.
        "tree-click-index" => {
            let position = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let tree = shell.tree.as_ref().ok_or("no library tree")?;
                let target_path = tree_script_path(
                    &tree.root,
                    if arg.trim().is_empty() { "." } else { arg.trim() },
                )?;
                tree.index_btn_bounds
                    .borrow()
                    .get(&target_path)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("tree index button {arg:?} not painted"))?
            };
            MOUSE.with(|m| m.set(position));
            send(
                any,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            draw(any, cx);
            send(
                any,
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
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
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        // `tree-current-state`: active tab path and which tree row is currently marked current/focused.
        "tree-current-state" => handle
            .0
            .read(cx)
            .map(|s| {
                s.tree
                    .as_ref()
                    .map_or_else(|| "no-tree".to_string(), |t| t.debug_current_state(s.active_path()))
            })
            .map_err(|e| e.to_string()),
    )
}

fn tree_script_path(root: &std::path::Path, relative: &str) -> Result<std::path::PathBuf, String> {
    if relative == "." { return Ok(root.to_path_buf()); }
    marklore_core::library::resolve(root, std::path::Path::new(relative)).map_err(|e| e.to_string())
}
