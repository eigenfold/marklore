// Receivers from if let / let bindings and simple return values: each marked
// line counts; negative cases below must not count.
use crate::editor::Editor;
use crate::modes::ModeState;
use gpui::{App, Entity, WeakEntity};

fn active_doc<'a>(shell: &'a mut Shell) -> &'a mut Editor {
    shell.editor.as_mut().unwrap()
}

fn maybe_doc<'a>(shell: &'a mut Shell) -> Option<&'a mut Editor> {
    shell.editor.as_mut()
}

fn open_handle(
    shell: &mut Shell,
    cx: &mut App,
) -> Result<Entity<Editor>, String> {
    let _ = (shell, cx);
    unimplemented!()
}

fn active_modes<'a>(ed: &'a mut Editor) -> &'a mut ModeState {
    &mut ed.modes
}

fn maybe_modes<'a>(ed: &'a mut Editor) -> Option<&'a mut ModeState> {
    Some(&mut ed.modes)
}

fn paint_state<'a>(shell: &'a mut Shell) -> &'a mut EditorPaintState {
    &mut shell.paint
}

fn via_if_let(shell: &mut Shell, weak_ed: &WeakEntity<Editor>, cx: &mut App) {
    if let Some(target) = shell.editor {
        target.dirty = true; // counts: if let on an editor field
    }
    if let Some(mut target) = weak_ed.upgrade() {
        target.update(cx, |v, _| v.doc_rev += 1); // counts: if let on upgrade()
    }
}

fn via_let_else(shell: &mut Shell, tab: &Tab, is_main: bool, cx: &mut App) {
    let Some(target) = shell.editor() else {
        return;
    };
    target.dirty = false; // counts: let ... else on editor()

    let chained = shell
        .editor()
        .unwrap();
    chained.doc_rev += 1; // counts: multi-line let chain on editor()

    if is_main && let TabBody::Editor(target) = &tab.body {
        target.update(cx, |v, _| v.dirty = true); // counts: && let enum variant Editor(...)
    }
}

fn via_return_values(shell: &mut Shell, cx: &mut App) -> Result<(), String> {
    let target = active_doc(shell);
    target.dirty = true; // counts: let from fn -> &mut Editor

    if let Some(target) = maybe_doc(shell) {
        target.doc_rev += 1; // counts: if let from fn -> Option<&mut Editor>
    }

    active_doc(shell).dirty = true; // counts: direct write on return value

    if let Ok(handle) = open_handle(shell, cx) {
        handle.update(cx, |v, _| v.dirty = true); // counts: if let Ok from multi-line fn
    }

    open_handle(shell, cx)?.update(cx, |v, _| v.doc_rev += 1); // counts: direct update on return value

    if let Some(target) = crate::helpers::shared_target(shell) {
        target.dirty = true; // counts: cross-file pub fn return value
    }

    Ok(())
}

fn via_modes(ed: &mut Editor) {
    let m = active_modes(ed);
    m.source_pending = true; // counts: let from fn -> &mut ModeState

    if let Some(m) = maybe_modes(ed) {
        m.last_pane = ActivePane::Source; // counts: if let from fn -> Option<&mut ModeState>
    }

    active_modes(ed).source_pending = true; // counts: direct write on ModeState return value
}

fn negatives(shell: &mut Shell, other_tab: &mut Tab, cx: &mut App) {
    if let Err(err) = open_handle(shell, cx) {
        err.dirty = true; // must not count: Err arm is not an Editor
    }
    let paint = paint_state(shell);
    paint.doc_rev = 1; // must not count: EditorPaintState is not Editor
    if let Some(d) = shell.editor {
        let _ = d.doc_rev;
    }
    let d = other_tab;
    d.dirty = true; // must not count: if let binding ended at }
}
