//! Empty-sidebar and tree-row keyboard helpers (`tree.rs`).
use std::path::Path;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, KeyBinding, Keystroke, MouseButton, Pixels, Point,
    Window, actions, div, point, px,
};

use super::Tree;
use crate::shell::Shell;
use crate::shell_style::{focus, radius, sidebar as css, space, typography};

actions!(
    empty_tree_btn,
    [
        EmptyTreeActivate,
        EmptyTreeNext,
        EmptyTreePrev,
        EmptyTreeStep,
        EmptyTreeEscape,
    ]
);

/// Registers keyboard bindings for the empty-library placeholder buttons.
pub(crate) fn bind_keys(cx: &mut App) {
    let ctx = Some("EmptyTreeButton");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("enter", EmptyTreeActivate, ctx),
        KeyBinding::new("space", EmptyTreeActivate, ctx),
        KeyBinding::new("tab", EmptyTreeNext, ctx),
        KeyBinding::new("shift-tab", EmptyTreePrev, ctx),
        KeyBinding::new("down", EmptyTreeStep, ctx),
        KeyBinding::new("up", EmptyTreeStep, ctx),
        KeyBinding::new("escape", EmptyTreeEscape, ctx),
    ]);
}

/// Ctrl+Shift+. : Windows reports it as Ctrl and ">", with Shift used up.
pub(super) fn shows_only_folder(stroke: &Keystroke) -> bool {
    let m = stroke.modifiers;
    crate::keys::primary_modifier(&m) && !m.alt && (stroke.key == ">" || (m.shift && stroke.key == "."))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EmptyTreeKeyPlan {
    FocusFirst,
    FocusLast,
    PrevStop,
    Pass,
}

/// Plans keyboard transitions from the empty library tree area into its placeholder actions.
pub(super) fn plan_empty_tree_key(stroke: &Keystroke) -> EmptyTreeKeyPlan {
    let m = stroke.modifiers;
    if m.control || m.alt || m.platform {
        return EmptyTreeKeyPlan::Pass;
    }
    match (m.shift, stroke.key.as_str()) {
        (false, "tab" | "down") => EmptyTreeKeyPlan::FocusFirst,
        (true, "tab") => EmptyTreeKeyPlan::PrevStop,
        (false, "up") => EmptyTreeKeyPlan::FocusLast,
        _ => EmptyTreeKeyPlan::Pass,
    }
}

/// Routes `Tab`, `Shift+Tab`, `Up`, and `Down` from the empty tree focus handle.
pub(super) fn handle_empty_tree_key(
    shell: &mut Shell,
    ev: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> bool {
    let Some(tree) = shell.tree.as_ref().filter(|t| {
        t.drag.is_none()
            && t.editing.is_none()
            && t.rows.is_empty()
            && t.focused_folder.is_none()
            && t.focus.is_focused(window)
    }) else {
        return false;
    };
    match plan_empty_tree_key(&ev.keystroke) {
        EmptyTreeKeyPlan::FocusFirst => {
            window.focus(&tree.empty_focuses[0], cx);
            cx.notify();
            true
        }
        EmptyTreeKeyPlan::FocusLast => {
            window.focus(&tree.empty_focuses[1], cx);
            cx.notify();
            true
        }
        EmptyTreeKeyPlan::PrevStop => {
            window.focus_prev(cx);
            cx.notify();
            true
        }
        EmptyTreeKeyPlan::Pass => false,
    }
}

/// Which of the two empty-library buttons draw the focus ring: the focused
/// one, and only after keyboard input (`DESIGN.md` §10).
pub(super) fn empty_button_rings(keyboard: bool, focused: [bool; 2]) -> [bool; 2] {
    focused.map(|f| f && keyboard)
}

/// Renders the empty-library placeholder (`尚未添加文件夹`) with keyboard-focusable actions.
pub(super) fn render_empty_placeholder(tree: &Tree, window: &Window, cx: &Context<Shell>) -> AnyElement {
    let p = crate::theme::palette();
    let ringed = empty_button_rings(
        focus::visible(window),
        [0, 1].map(|ix| tree.empty_focuses[ix].is_focused(window)),
    );
    let empty_btn = |idx: usize,
                     id: &'static str,
                     label: &'static str,
                     action_fn: fn(&mut Shell, &mut Window, &mut Context<Shell>)| {
        let handle = tree.empty_focuses[idx].clone();
        let other = tree.empty_focuses[1 - idx].clone();
        div()
            .id(id)
            .relative()
            .h(px(css::ROW))
            .px(px(space::S2))
            .flex()
            .items_center()
            .rounded(px(radius::SM))
            .cursor_pointer()
            .text_color(p.accent)
            .key_context("EmptyTreeButton")
            .track_focus(&handle)
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            // The shared outset ring, after keyboard input only (§10).
            .when(ringed[idx], |d| d.bg(p.hover).child(focus::ring(radius::SM, focus::Kind::Button)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |s, _, w, cx| action_fn(s, w, cx)))
            .on_action(cx.listener(move |s, _: &EmptyTreeActivate, w, cx| {
                cx.stop_propagation();
                action_fn(s, w, cx);
            }))
            .on_action(cx.listener(|_, _: &EmptyTreeNext, w, cx| {
                cx.stop_propagation();
                w.focus_next(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &EmptyTreePrev, w, cx| {
                cx.stop_propagation();
                w.focus_prev(cx);
                cx.notify();
            }))
            .on_action(cx.listener(move |_, _: &EmptyTreeStep, w, cx| {
                cx.stop_propagation();
                w.focus(&other, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|s, _: &EmptyTreeEscape, w, cx| {
                cx.stop_propagation();
                s.restore_focus(w, cx);
            }))
            .child(label)
    };

    div()
        .py(px(space::S1))
        .flex()
        .flex_col()
        .gap(px(space::S1))
        .text_size(px(typography::CHROME_SM.size))
        .text_color(p.muted)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, _, w, cx| {
                if let Some(t) = &s.tree {
                    w.focus(&t.focus, cx);
                }
            }),
        )
        .child(div().px(px(space::S2)).child(marklore_core::i18n::t("尚未添加文件夹")))
        .child(empty_btn(
            0,
            "library-open-folder",
            marklore_core::i18n::t("打开文件夹"),
            Shell::open_folder_dialog,
        ))
        .child(empty_btn(
            1,
            "library-open-showcase",
            marklore_core::i18n::t("打开示例库"),
            Shell::open_showcase,
        ))
        .into_any_element()
}

#[cfg(feature = "shot")]
pub(crate) fn try_step(
    handle: &crate::script::ActiveWindow,
    cmd: &str,
    _arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    match cmd {
        "tree-empty-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, _| -> Result<String, String> {
                    let tree = s.tree.as_ref().ok_or("no library tree")?;
                    let cur = if tree.empty_focuses[0].is_focused(w) {
                        "open-folder"
                    } else if tree.empty_focuses[1].is_focused(w) {
                        "open-showcase"
                    } else if tree.focus.is_focused(w) {
                        "tree"
                    } else {
                        "outside"
                    };
                    Ok(format!("{cur} kb={}", w.last_input_was_keyboard()))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        "tree-menu-focus-state" => Some(
            handle
                .0
                .update(cx, |s, w, _| -> Result<String, String> {
                    let tree = s.tree.as_ref().ok_or("no library tree")?;
                    let tree_focused = tree.focus.is_focused(w);
                    let row = tree.debug_focus();
                    let Some(m) = &s.tree_menu else {
                        return Ok(format!("closed tree_focused={tree_focused} row={row}"));
                    };
                    Ok(format!(
                        "open menu_focused={} tree_focused={tree_focused} selected={:?} target={:?} pos=({:.0},{:.0}) row={row}",
                        m.focus.is_focused(w),
                        m.selected,
                        m.target.name,
                        f32::from(m.pos.x),
                        f32::from(m.pos.y),
                    ))
                })
                .map_err(|e| e.to_string())
                .and_then(|r| r),
        ),
        _ => None,
    }
}

/// Computes the window anchor point for a keyboard-opened tree row context menu.
pub(super) fn tree_row_menu_anchor(
    row_bounds: Option<Bounds<Pixels>>,
    list_bounds: Bounds<Pixels>,
) -> Point<Pixels> {
    if let Some(b) = row_bounds
        && f32::from(b.size.width) > 0.0
        && f32::from(b.size.height) > 0.0
    {
        crate::ctxmenu::anchor_point_for_bounds(b)
    } else {
        point(list_bounds.left() + px(space::S2), list_bounds.top() + px(space::S2))
    }
}

/// Opens the focused tree row's context menu via `Shift+F10` or `Menu`.
pub(super) fn open_tree_menu_by_keyboard(
    shell: &mut Shell,
    window: &mut Window,
    cx: &mut Context<Shell>,
) {
    if shell.has_l3_modal(cx) || shell.tree_dialog.is_some() {
        return;
    }
    let active = shell.active_path().map(Path::to_owned);
    let Some((path, top, pos)) = (|| {
        let tree = shell.tree.as_mut().filter(|t| {
            t.drag.is_none() && t.editing.is_none() && t.focus.is_focused(window)
        })?;
        let ix = tree.focused_index(active.as_deref())?;
        let row = tree.rows.get(ix).filter(|r| !r.separator && !r.input)?;
        let path = row.entry.path.clone();
        let top = tree.focused_folder.is_none() && row.entry.directory && row.depth == 0;
        let row_bounds = tree.row_bounds.borrow().get(&path).copied();
        if row_bounds.is_none() {
            tree.hierarchy.reveal_index(ix);
        }
        let list_bounds = tree.scroll.0.borrow().base_handle.bounds();
        let pos = tree_row_menu_anchor(row_bounds, list_bounds);
        Some((path, top, pos))
    })() else {
        return;
    };

    shell.dismiss_list_peek(cx);
    if let Some(tree) = shell.tree.as_mut() {
        tree.kb_tip = false;
        tree.focus_index_btn = false;
        tree.selected_unlisted = None;
    }
    if let Some(target) = shell.tree_target_for_row(&path, top, cx) {
        shell.open_tree_menu(target, pos, window, cx);
        if let Some(menu) = shell.tree_menu.as_mut() {
            menu.selected = crate::ctxmenu::edge_menu_index(&menu.items, false, |e| {
                matches!(
                    e,
                    crate::treedialogs::TreeMenuEntry::Item {
                        disabled: false,
                        ..
                    }
                )
            });
        }
        cx.notify();
    }
}
