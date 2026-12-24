//! The note's save baseline: the text last known to match the file on disk,
//! and the file identity of the editor's own last write (the library index
//! uses it to tell its own save echo from an outside change).
//!
//! Only `Editor` methods in editor.rs change it; every path that moves the
//! baseline has its own method, so the paths that keep the file identity and
//! the ones that drop it stay visible.

use marklore_core::treeops::FileIdentity;

pub(super) struct SaveBaseline {
    text: String,
    /// Goes up with every new text.
    rev: u64,
    saved_id: Option<FileIdentity>,
}

impl SaveBaseline {
    pub(super) fn new(text: String) -> Self {
        Self { text, rev: 0, saved_id: None }
    }

    pub(super) fn text(&self) -> &String {
        &self.text
    }

    pub(super) fn rev(&self) -> u64 {
        self.rev
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.rev += 1;
    }

    pub(super) fn saved_id(&self) -> Option<&FileIdentity> {
        self.saved_id.as_ref()
    }

    /// Whether `live` (the note as it stands) differs from the baseline.
    pub(super) fn differs(&self, live: &str) -> bool {
        live != self.text
    }

    /// The editor's own write landed. `id` is `Some` when the write reported
    /// an identity (which may itself be none); `None` leaves the old one.
    pub(super) fn record_save(&mut self, text: String, id: Option<Option<FileIdentity>>) {
        if let Some(id) = id {
            self.saved_id = id;
        }
        self.set_text(text);
    }

    /// A new baseline that keeps the file identity: a session draft restored
    /// against its base, a reload, a tree rename/move rewrite
    /// (treedialogs/mod.rs) and the generated index title.
    pub(super) fn rebase_keep_id(&mut self, text: String) {
        self.set_text(text);
    }

    /// Another writer changed the file (backlink repair in the tree-op queue):
    /// new baseline, and the identity is no longer the editor's own write.
    pub(super) fn mark_saved_external(&mut self, text: String) {
        self.set_text(text);
        self.saved_id = None;
    }

    pub(super) fn forget_saved_id(&mut self) {
        self.saved_id = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> FileIdentity {
        FileIdentity { volume_or_dev: 1, file_id: n, size: 3, modified: None, born: None }
    }

    fn saved(text: &str, n: u64) -> SaveBaseline {
        let mut b = SaveBaseline::new("disk".into());
        b.record_save(text.into(), Some(Some(id(n))));
        b
    }

    #[test]
    fn new_baseline_has_no_id_and_matches_its_text() {
        let b = SaveBaseline::new("disk".into());
        assert_eq!(b.text(), "disk");
        assert_eq!(b.saved_id(), None);
        assert!(!b.differs("disk"));
        assert!(b.differs("disk!"));
    }

    #[test]
    fn record_save_without_identity_report_keeps_old_id() {
        let mut b = saved("v1", 7);
        b.record_save("v2".into(), None);
        assert_eq!(b.text(), "v2");
        assert_eq!(b.saved_id(), Some(&id(7)));
        b.record_save("v3".into(), Some(None));
        assert_eq!(b.saved_id(), None);
    }

    /// Session draft restore (session.rs): the draft's base becomes the
    /// baseline, the live draft text then reads as dirty against it, and the
    /// file identity is left alone.
    #[test]
    fn draft_restore_takes_base_and_keeps_id() {
        let mut b = saved("on disk", 7);
        b.rebase_keep_id("draft base".into());
        assert_eq!(b.text(), "draft base");
        assert!(b.differs("draft base + typed"));
        assert!(!b.differs("draft base"));
        assert_eq!(b.saved_id(), Some(&id(7)));
    }

    /// A tree rename/move that rewrites or moves an open note
    /// (treedialogs/mod.rs) moves the baseline and then forgets the saved
    /// identity (`Editor::forget_saved_identity`), whichever way the
    /// baseline went, so a later save never compares against a stale id.
    #[test]
    fn tree_rewrite_path_forgets_saved_id() {
        let mut b = saved("[a](old.md)", 7);
        b.rebase_keep_id("[a](new.md)".into());
        assert_eq!(b.saved_id(), Some(&id(7)));
        b.forget_saved_id();
        assert_eq!(b.text(), "[a](new.md)");
        assert_eq!(b.saved_id(), None);
        // A later save records the identity it wrote.
        b.record_save("[a](new.md)".into(), Some(Some(id(8))));
        assert_eq!(b.saved_id(), Some(&id(8)));
    }

    /// Pinned: backlink repair from the tree-op queue (treedialogs/queue.rs)
    /// moves the baseline and clears `last_saved_id`, on both its branches.
    #[test]
    fn backlink_repair_path_clears_saved_id() {
        let mut b = saved("[a](old.md)", 7);
        b.mark_saved_external("[a](new.md)".into());
        assert_eq!(b.text(), "[a](new.md)");
        assert_eq!(b.saved_id(), None);

        let mut b = saved("[a](old.md)", 7);
        b.rebase_keep_id("[a](new.md)".into());
        b.forget_saved_id();
        assert_eq!(b.text(), "[a](new.md)");
        assert_eq!(b.saved_id(), None);
    }
}
