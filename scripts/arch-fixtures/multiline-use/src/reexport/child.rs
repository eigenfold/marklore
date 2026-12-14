fn keep(p: &Path, text: &str) {
    let _ = super::store_note_ml(p, text, None); // counts: multi-line pub use ... as
}
