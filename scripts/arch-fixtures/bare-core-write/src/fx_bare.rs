// Bare-name core write references: each marked line counts.
use marklore_core::library::{save_note, save_note_with_identity};
use marklore_core::treeops::create_folder as mk_dir;

fn pass_bare(items: Vec<(&Path, &str)>, store: &mut Store, path: &Path) {
    let _ = items.iter().map(save_note); // counts: passed to .map(save_note)
    run(path, save_note); // counts: passed as argument
    let f = save_note; // counts: bound as bare value
    let _ = items.iter().map(mk_dir); // counts: bare alias passed to .map
    let _ = items.iter().map(
        save_note_with_identity, // counts: multi-line bare argument
    );
    let _ = f;

    // Must not count: shadowed local variable and method call.
    let save_note_count = 3;
    let n = save_note_count as u64;
    let _ = items.iter().map(|_| save_note_count);
    store.save_note(path);
    let _ = n;
}
