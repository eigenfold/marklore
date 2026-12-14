// Multi-line `use ... as` forms: each marked line counts.
use marklore_core::library::save_note
    as persist_ml;
use marklore_core::treeops::{
    rename_no_replace
        as
        rn_ml,
    create_folder as
        mk_dir_ml,
};

fn run(a: &Path, b: &Path, text: &str) {
    let _ = persist_ml(a, text); // counts: multi-line single use ... as
    let _ = rn_ml(a, b); // counts: multi-line grouped use ... as (3 lines)
    let _ = mk_dir_ml(a); // counts: multi-line grouped use ... as (break after as)
}
