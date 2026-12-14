// core-write through aliases: each marked line counts.
use marklore_core::library::{self, save_note as persist};
use marklore_core::treeops as ops;
use marklore_core::treeops::rename_no_replace as rn;

fn move_it(a: &Path, b: &Path) {
    rn(a, b).ok(); // counts: function alias
}

fn save_it(p: &Path, text: &str) {
    let _ = persist(p, text); // counts: alias inside a use group
}

fn by_value(a: &Path, b: &Path) {
    let mv = ops::rename_no_replace; // counts: named through the module alias, as a value
    let _ = mv(a, b);
    let _ = ops::create_folder(a); // counts: module alias, direct call
}
