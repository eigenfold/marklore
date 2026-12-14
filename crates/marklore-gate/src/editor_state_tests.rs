//! Editor state owners driven through `Editor` itself: the save baseline,
//! `dirty`/`doc_rev` and the Source sync state change only through their
//! methods, and those methods keep their invariants.

#![cfg(feature = "shot")]

use std::path::PathBuf;

use gpui::{App, AppContext, Entity};
use marklore_core::Document;

use super::Editor;

/// A file-backed editor on `text`, as a tab opens it (no window).
pub(crate) fn test_editor(path: PathBuf, text: &str, cx: &mut App) -> Entity<Editor> {
    let style = test_style();
    cx.new(|cx| Editor::from_text(path, text.into(), None, style, "test", 100, PathBuf::new(), cx))
}

/// `test_editor` as the root of a window, which draws it whenever it is notified
/// (its render path runs); `init` runs on it before the first draw.
pub(crate) fn test_editor_in_window(
    path: PathBuf,
    text: &str,
    cx: &mut gpui::TestAppContext,
    init: impl FnOnce(&mut Editor, &mut gpui::Context<Editor>),
) -> Entity<Editor> {
    let style = test_style();
    let text = text.to_string();
    let window = cx.add_window(|_, cx| {
        let mut ed = Editor::from_text(path, text.into(), None, style, "test", 100, PathBuf::new(), cx);
        init(&mut ed, cx);
        ed
    });
    window.root(cx).unwrap()
}

fn test_style() -> crate::textblock::TextStyle {
    let font = gpui::font("sans");
    crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: gpui::px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
    }
}

#[test]
fn swap_document_leaves_a_note_draft_alone() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::from("Note.md"), "# Saved\n", cx);
        ed.update(cx, |ed, cx| {
            ed.apply_document_text("# Draft\n".into(), true, cx);
            let rev = ed.doc_rev;
            assert!(ed.has_changes());
            ed.swap_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.file_text(), "# Draft\n");
            assert_eq!(ed.saved_text().as_str(), "# Saved\n");
            assert!(ed.has_changes());
            assert_eq!(ed.doc_rev, rev);
        });
    });
}

#[test]
fn swap_document_retitles_a_generated_folder_index() {
    gpui::TestAppContext::single().update(|cx| {
        let ed = test_editor(PathBuf::new(), "", cx);
        ed.update(cx, |ed, _| {
            ed.index_view = Some(crate::indexview::IndexViewState::new_generated(PathBuf::from("Folder")));
            assert!(ed.is_generated_index());
            let rev = ed.doc_rev;
            ed.swap_document(Document::open("# Folder\n"), "# Folder\n".into());
            assert_eq!(ed.doc.save(), "# Folder\n");
            assert_eq!(ed.saved_text().as_str(), "# Folder\n");
            assert_eq!(ed.doc_rev, rev.wrapping_add(1));
        });
    });
}
