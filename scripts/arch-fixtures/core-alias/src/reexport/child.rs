fn keep(p: &Path, text: &str) {
    let _ = super::store_note(p, text, None); // counts: pub use ... as, from another file
}
