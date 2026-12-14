//! Ordinary code that must not count: other owners' fields, comments, strings, tests.
use marklore_core::library::save_note; // imported, not called here
use marklore_core::treeops::{self, CaseTwins};

struct Tab {
    dirty: bool,
}

struct Paint {
    doc_rev: u64,
}

impl Paint {
    fn reset(&mut self, rev: u64) {
        self.doc_rev = rev; // self of another type
    }
}

fn others(tabs: &mut [Tab], state: &mut Paint, rev: u64) {
    tabs[0].dirty = false;
    state.doc_rev = rev;
    for tab in tabs.iter_mut() {
        tab.dirty = true;
    }
}

fn not_an_editor(store: &Entity<Settings>, cx: &mut App) {
    store.update(cx, |s, _| s.dirty = true);
}

fn scoped(ed: &Entity<Editor>, cx: &mut App, other: &mut Tab) {
    ed.update(cx, |q, _| {
        let _ = q.doc_rev;
    });
    let q = other;
    q.dirty = true; // q is a Tab here: the closure binding ended
}

fn reads(ed: &mut Editor, m: &ModeState) -> bool {
    let pane = ed.modes.last_pane;
    let same = ed.modes.last_pane == pane;
    ed.dirty == false && same && m.source_pending
}

fn comments_and_strings(ed: &mut Editor) {
    // ed.dirty = true; save_note(&p, "x"); treeops::rename_no_replace(a, b);
    /* e.doc_rev += 1;
       treeops::create_folder(a); */
    let msg = "ed.dirty = true; save_note(p)";
    let raw = r#"e.doc_rev = 2; treeops::create_folder(x) "quoted""#;
    let c = '{';
    let _ = (msg, raw, c);
}

fn names(store: &mut Store, p: &Path) {
    let save_note_count = 3;
    let n = save_note_count as u64;
    store.save_note(p); // a method of another type
    let hint = treeops::rename_no_replace_hint;
    let _ = (n, hint);
}

#[cfg(test)]
mod tests {
    use marklore_core::treeops::rename_no_replace as rn;

    fn t(ed: &mut Editor, a: &Path) {
        ed.dirty = true;
        rn(a, a).ok();
        marklore_core::library::save_note(a, "").ok();
    }
}
