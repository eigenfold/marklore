//! File-picker filter lists and start-folder rules matching Electron's
//! `desktop/main.mjs` (`pickFiles`, `pickFolder`, `pickImage`, `saveAs`),
//! `desktop/save-path.mjs`, and `src/document-sync.js`.

#[cfg(feature = "shot")]
use std::cell::RefCell;
use std::path::{Path, PathBuf};

use marklore_core::imginsert::ALLOWED_EXTS;
use marklore_core::treeops::NOTE_EXTENSIONS;

const MARKDOWN_EXTS: &[&str] = &NOTE_EXTENSIONS;
const MARKDOWN_DIFF_EXTS: &[&str] = &{
    let [md, markdown, mdown, mkd, txt] = NOTE_EXTENSIONS;
    [md, markdown, mdown, mkd, txt, "diff", "patch"]
};
const MARKDOWN_SAVE_EXTS: &[&str] = &["md"];
pub(crate) const INSERT_IMAGE_TITLE: &str = "插入图片（复制到笔记旁的 assets 文件夹）"; // i18n-key

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileFilter {
    pub name: &'static str,
    pub extensions: &'static [&'static str],
}

impl FileFilter {
    #[cfg(any(windows, feature = "shot", test))]
    pub(crate) fn win_spec(&self) -> String {
        self.extensions
            .iter()
            .map(|ext| format!("*.{ext}"))
            .collect::<Vec<_>>()
            .join(";")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenDialogKind {
    OpenFiles,
    OpenFolder,
    InsertImage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenDialogRequest {
    pub kind: OpenDialogKind,
    pub directories: bool,
    pub multiple: bool,
    pub title: Option<&'static str>,
    pub start_folder: Option<PathBuf>,
    pub filters: Vec<FileFilter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SaveDialogRequest {
    pub start_folder: Option<PathBuf>,
    pub suggested_name: String,
    pub filters: Vec<FileFilter>,
}

#[cfg(any(feature = "shot", test))]
fn format_filters(filters: &[FileFilter]) -> String {
    if filters.is_empty() {
        return "[]".into();
    }
    let parts: Vec<String> = filters
        .iter()
        .map(|f| format!("{} ({})", f.name, f.win_spec()))
        .collect();
    format!("[{}]", parts.join(", "))
}

#[cfg(any(feature = "shot", test))]
impl OpenDialogRequest {
    pub(crate) fn describe(&self) -> String {
        let kind = match self.kind {
            OpenDialogKind::OpenFiles => "open-files",
            OpenDialogKind::OpenFolder => "open-folder",
            OpenDialogKind::InsertImage => "insert-image",
        };
        let folder = self
            .start_folder
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".into());
        let title = self.title.unwrap_or("-");
        format!(
            "picker kind={kind} dirs={} multi={} title={title:?} start_folder={folder:?} filters={}",
            self.directories,
            self.multiple,
            format_filters(&self.filters)
        )
    }
}

#[cfg(any(feature = "shot", test))]
impl SaveDialogRequest {
    pub(crate) fn describe(&self) -> String {
        let folder = self
            .start_folder
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".into());
        format!(
            "picker kind=save-as name={:?} start_folder={folder:?} filters={}",
            self.suggested_name,
            format_filters(&self.filters)
        )
    }
}

#[cfg(feature = "shot")]
thread_local! {
    static RECORDED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "shot")]
pub(crate) fn record_open(req: &OpenDialogRequest) {
    let line = req.describe();
    crate::log(&line);
    RECORDED.with(|r| r.borrow_mut().push(line));
}

#[cfg(feature = "shot")]
pub(crate) fn record_save(req: &SaveDialogRequest) {
    let line = req.describe();
    crate::log(&line);
    RECORDED.with(|r| r.borrow_mut().push(line));
}

#[cfg(feature = "shot")]
pub(crate) fn take_recorded() -> Vec<String> {
    RECORDED.with(|r| std::mem::take(&mut *r.borrow_mut()))
}

fn parent_dir(note_path: Option<&Path>) -> Option<PathBuf> {
    note_path
        .and_then(Path::parent)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(crate::appshell::plain_path)
}

pub(crate) fn open_files_request(other_formats: bool) -> OpenDialogRequest {
    let filter = if other_formats {
        FileFilter {
            name: "Markdown / Text / Diff",
            extensions: MARKDOWN_DIFF_EXTS,
        }
    } else {
        FileFilter {
            name: "Markdown / Text",
            extensions: MARKDOWN_EXTS,
        }
    };
    OpenDialogRequest {
        kind: OpenDialogKind::OpenFiles,
        directories: false,
        multiple: true,
        title: None,
        start_folder: None,
        filters: vec![filter],
    }
}

pub(crate) fn open_folder_request(active_note: Option<&Path>) -> OpenDialogRequest {
    OpenDialogRequest {
        kind: OpenDialogKind::OpenFolder,
        directories: true,
        multiple: false,
        title: None,
        start_folder: parent_dir(active_note),
        filters: Vec::new(),
    }
}

pub(crate) fn insert_image_request(note_path: Option<&Path>) -> OpenDialogRequest {
    OpenDialogRequest {
        kind: OpenDialogKind::InsertImage,
        directories: false,
        multiple: false,
        title: Some(marklore_core::i18n::t(INSERT_IMAGE_TITLE)),
        start_folder: parent_dir(note_path),
        filters: vec![FileFilter {
            name: marklore_core::i18n::t("图片"),
            extensions: ALLOWED_EXTS,
        }],
    }
}

/// Start folder precedence matches `src/document-sync.js:46-47` and
/// `desktop/save-path.mjs`: target note's folder, else active saved tab's
/// folder (for untitled background tabs), else first library root.
pub(crate) fn save_as_request(
    target_note: Option<&Path>,
    active_note: Option<&Path>,
    first_root: Option<&Path>,
    suggested_name: String,
) -> SaveDialogRequest {
    let start_folder = parent_dir(target_note)
        .or_else(|| parent_dir(active_note))
        .or_else(|| {
            first_root
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(crate::appshell::plain_path)
        });
    SaveDialogRequest {
        start_folder,
        suggested_name,
        filters: vec![FileFilter {
            name: "Markdown",
            extensions: MARKDOWN_SAVE_EXTS,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[cfg(windows)]
    fn fixture_paths() -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        (
            p(r"\\?\C:\lib"),
            p(r"C:\lib"),
            p(r"\\?\C:\lib\sub\note.md"),
            p(r"C:\lib\sub"),
            p(r"\\?\C:\other\active.md"),
            p(r"C:\other"),
        )
    }

    #[cfg(not(windows))]
    fn fixture_paths() -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        (
            p(r"\\?\C:/lib"),
            p("C:/lib"),
            p(r"\\?\C:/lib/sub/note.md"),
            p("C:/lib/sub"),
            p(r"\\?\C:/other/active.md"),
            p("C:/other"),
        )
    }

    #[test]
    fn open_files_dialog_uses_electron_markdown_filters_and_no_start_folder() {
        let std_req = open_files_request(false);
        assert!(!std_req.directories);
        assert!(std_req.multiple);
        assert_eq!(std_req.title, None);
        assert_eq!(std_req.start_folder, None);
        assert_eq!(
            std_req.filters,
            vec![FileFilter {
                name: "Markdown / Text",
                extensions: &["md", "markdown", "mdown", "mkd", "txt"],
            }]
        );
        assert_eq!(
            std_req.filters[0].win_spec(),
            "*.md;*.markdown;*.mdown;*.mkd;*.txt"
        );

        let diff_req = open_files_request(true);
        assert!(!diff_req.directories);
        assert!(diff_req.multiple);
        assert_eq!(diff_req.title, None);
        assert_eq!(diff_req.start_folder, None);
        assert_eq!(
            diff_req.filters,
            vec![FileFilter {
                name: "Markdown / Text / Diff",
                extensions: &["md", "markdown", "mdown", "mkd", "txt", "diff", "patch"],
            }]
        );
        assert_eq!(
            diff_req.filters[0].win_spec(),
            "*.md;*.markdown;*.mdown;*.mkd;*.txt;*.diff;*.patch"
        );
    }

    #[test]
    fn open_folder_dialog_starts_in_active_saved_note_folder_only() {
        let (_, _, note, note_dir, _, _) = fixture_paths();
        let active_req = open_folder_request(Some(&note));
        assert!(active_req.directories);
        assert!(!active_req.multiple);
        assert_eq!(active_req.title, None);
        assert!(active_req.filters.is_empty());
        assert_eq!(active_req.start_folder, Some(note_dir));

        let untitled_or_none = open_folder_request(None);
        assert!(untitled_or_none.directories);
        assert!(!untitled_or_none.multiple);
        assert!(untitled_or_none.filters.is_empty());
        assert_eq!(untitled_or_none.start_folder, None);
    }

    #[test]
    fn insert_image_dialog_uses_electron_title_filters_and_note_folder() {
        let (_, _, note, note_dir, _, _) = fixture_paths();
        let req = insert_image_request(Some(&note));
        assert!(!req.directories);
        assert!(!req.multiple);
        assert_eq!(
            req.title,
            Some("插入图片（复制到笔记旁的 assets 文件夹）")
        );
        assert_eq!(req.start_folder, Some(note_dir));
        assert_eq!(
            req.filters,
            vec![FileFilter {
                name: "图片",
                extensions: &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"],
            }]
        );
        assert_eq!(
            req.filters[0].win_spec(),
            "*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.svg"
        );

        let no_note = insert_image_request(None);
        assert_eq!(no_note.start_folder, None);
        assert_eq!(no_note.filters, req.filters);
    }

    #[test]
    fn save_as_dialog_follows_electron_start_folder_and_filter_precedence() {
        let (root, root_plain, target, target_dir, active, active_dir) = fixture_paths();
        let expected_filter = vec![FileFilter {
            name: "Markdown",
            extensions: &["md"],
        }];

        // Active saved note in a library -> note's folder.
        let saved_in_lib = save_as_request(
            Some(&target),
            Some(&target),
            Some(&root),
            "note.md".into(),
        );
        assert_eq!(saved_in_lib.start_folder, Some(target_dir));
        assert_eq!(saved_in_lib.filters, expected_filter);
        assert_eq!(saved_in_lib.filters[0].win_spec(), "*.md");

        // Untitled active tab with library -> first library root.
        let untitled_active = save_as_request(None, None, Some(&root), "未命名.md".into());
        assert_eq!(untitled_active.start_folder, Some(root_plain.clone()));
        assert_eq!(untitled_active.filters, expected_filter);

        // Untitled background tab while a saved note is active -> active tab's folder before root.
        let untitled_bg = save_as_request(
            None,
            Some(&active),
            Some(&root),
            "未命名.md".into(),
        );
        assert_eq!(untitled_bg.start_folder, Some(active_dir));
        assert_eq!(untitled_bg.filters, expected_filter);

        // Untitled tab with no saved active tab and no library -> None (never current_dir).
        let untitled_isolated = save_as_request(None, None, None, "未命名.md".into());
        assert_eq!(untitled_isolated.start_folder, None);
        assert_eq!(untitled_isolated.filters, expected_filter);

        // No tab open with library -> first library root; without library -> None.
        let no_tab_with_lib = save_as_request(None, None, Some(&root), "未命名.md".into());
        assert_eq!(no_tab_with_lib.start_folder, Some(root_plain));
        let no_tab_no_lib = save_as_request(None, None, None, "未命名.md".into());
        assert_eq!(no_tab_no_lib.start_folder, None);
    }

    #[test]
    fn shot_describe_formats_dialog_arguments() {
        let (_, _, note, _, active, _) = fixture_paths();
        let files_desc = open_files_request(false).describe();
        assert!(files_desc.contains("kind=open-files"));
        assert!(files_desc.contains("Markdown / Text (*.md;*.markdown;*.mdown;*.mkd;*.txt)"));
        assert!(files_desc.contains("start_folder=\"-\""));

        let folder_desc = open_folder_request(Some(&note)).describe();
        assert!(folder_desc.contains("kind=open-folder dirs=true multi=false"));
        assert!(folder_desc.contains("filters=[]"));

        let img_desc = insert_image_request(Some(&note)).describe();
        assert!(img_desc.contains("kind=insert-image"));
        assert!(img_desc.contains("图片 (*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.svg)"));

        let save_desc = save_as_request(None, Some(&active), None, "未命名.md".into()).describe();
        assert!(save_desc.contains("kind=save-as name=\"未命名.md\""));
        assert!(save_desc.contains("Markdown (*.md)"));
    }
}
