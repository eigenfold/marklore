// Editor writes from another file through receivers that are editors: each
// marked line counts.
use crate::editor::Editor;
use gpui::{App, Entity};

fn through_entity(handle: &Entity<Editor>, cx: &mut App) {
    handle.update(cx, |doc_owner, _| {
        doc_owner.dirty = true; // counts: update closure on a typed entity
    });
}

fn through_field(shell: &mut Shell, cx: &mut App) {
    shell.editor.update(cx, |w, _| w.doc_rev += 1); // counts: update on an editor field
}

fn through_type(target: &mut Editor) {
    target.dirty = false; // counts: typed parameter
}

fn through_let(ed: &mut Editor) {
    let held = &mut *ed;
    held.doc_rev = 7; // counts: renamed binding
}

fn through_path(cx: &mut App, h: Entity<Editor>) {
    Entity::<Editor>::update(&h, cx, |v, _| {
        v.dirty = true; // counts: Entity<Editor>::update
    });
}

fn split_call(tab_editor: &Entity<Editor>, cx: &mut App) {
    tab_editor.update(
        cx,
        |inner, _| inner.dirty = true, // counts: closure on a later line
    );
}

struct Holder<'a> {
    editor: &'a mut Editor,
}

impl Holder<'_> {
    fn poke(&mut self) {
        self.editor.dirty = true; // counts: editor at the end of a path
    }
}

impl crate::Touch for Editor {
    fn touch(&mut self) {
        self.doc_rev += 1; // counts: self in a trait impl for Editor
    }
}
