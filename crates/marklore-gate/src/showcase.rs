//! Gate-side state, data-source wiring, and conflict dialog for the built-in
//! showcase library (T198). Extraction runs off the UI thread in `marklore_core::showcase`.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{Task, WeakEntity};
use marklore_core::i18n::{t, tf};
use marklore_core::showcase::{ConflictReason, ShowcaseDataSource, ShowcaseLang};

use crate::desktop::{self, DataSource};
use crate::dialog::{ButtonTone, DialogButton, ModalDialog};
use crate::shell::Shell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShowcaseChoice {
    Cancel,
    OpenExisting,
    NewCopy,
}

#[derive(Clone, Debug)]
pub(crate) struct ShowcasePrompt {
    pub lang: ShowcaseLang,
    pub parent: PathBuf,
    pub existing: PathBuf,
    pub next_copy: PathBuf,
    pub reason: ConflictReason,
}

#[derive(Default)]
pub(crate) struct ShowcaseState {
    pub busy: bool,
    pub task: Option<Task<()>>,
    pub prompt: Option<ShowcasePrompt>,
    #[cfg(feature = "shot")]
    pub test_source: Option<(ShowcaseDataSource, Option<PathBuf>)>,
}

impl ShowcaseState {
    pub(crate) fn is_busy(&self) -> bool {
        self.busy
    }

    pub(crate) fn has_prompt(&self) -> bool {
        self.prompt.is_some()
    }
}

/// The library opened from the Start page or Settings: Chinese for a Chinese
/// interface, English for any other.
pub(crate) fn ui_showcase_lang() -> ShowcaseLang {
    ShowcaseLang::for_ui(marklore_core::i18n::lang())
}

pub(crate) fn map_data_source(source: DataSource) -> ShowcaseDataSource {
    match source {
        DataSource::Env => ShowcaseDataSource::Env,
        DataSource::Portable => ShowcaseDataSource::Portable,
        DataSource::ExeDir => ShowcaseDataSource::ExeDir,
        DataSource::AppData => ShowcaseDataSource::AppData,
    }
}

pub(crate) fn resolve_inputs(state: &ShowcaseState) -> (ShowcaseDataSource, Option<PathBuf>, Option<PathBuf>) {
    let docs = desktop::documents_dir();
    #[cfg(feature = "shot")]
    if let Some((source, exe_dir)) = &state.test_source {
        return (*source, exe_dir.clone(), docs);
    }
    let _ = state;
    let source = map_data_source(desktop::data_dir_info().source);
    let exe_dir = desktop::exe_dir();
    (source, exe_dir, docs)
}

pub(crate) fn build_conflict_dialog(prompt: &ShowcasePrompt, shell: WeakEntity<Shell>) -> ModalDialog {
    let existing_name = prompt
        .existing
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(prompt.lang.folder_name());
    let copy_name = prompt
        .next_copy
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_else(|| t("Marklore 示例 2"));
    let message = match &prompt.reason {
        ConflictReason::Edited => tf!(
            "“{existing_name}”已有改动，无法直接覆盖。可以直接打开现有文件夹，或在同目录下新建副本“{copy_name}”。",
            existing_name => existing_name,
            copy_name => copy_name,
        ),
        ConflictReason::DifferentVersion(found) => tf!(
            "“{existing_name}”由其他版本（{found}）创建。为保留原有内容，可以直接打开现有文件夹，或新建副本“{copy_name}”。",
            existing_name => existing_name,
            found => found,
            copy_name => copy_name,
        ),
        ConflictReason::Foreign => tf!(
            "目标位置已有同名文件夹“{existing_name}”，但不是当前版本的 Marklore 示例库。可以直接打开该文件夹，或新建副本“{copy_name}”。",
            existing_name => existing_name,
            copy_name => copy_name,
        ),
    };

    let make_btn = |id: &'static str, label: &'static str, tone: ButtonTone, choice: ShowcaseChoice| {
        let sh = shell.clone();
        DialogButton {
            id: id.into(),
            label: label.into(),
            tone,
            on_press: Rc::new(move |window, cx| {
                let sh = sh.clone();
                window.defer(cx, move |w, cx| {
                    let _ = sh.update(cx, |s, cx| s.answer_showcase_prompt(choice, w, cx));
                });
            }),
        }
    };

    ModalDialog {
        title: t("示例库已存在").into(),
        message: message.into(),
        buttons: vec![
            make_btn("showcase-cancel", t("取消"), ButtonTone::Secondary, ShowcaseChoice::Cancel),
            make_btn(
                "showcase-open-existing",
                t("打开现有"),
                ButtonTone::Secondary,
                ShowcaseChoice::OpenExisting,
            ),
            make_btn(
                "showcase-new-copy",
                t("新建副本"),
                ButtonTone::Primary,
                ShowcaseChoice::NewCopy,
            ),
        ],
        default_ix: 2,
        cancel_ix: 0,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::backlinks::store_link_status;
    use marklore_core::backlinks::LinkStatus;
    use marklore_index::store::{Store, read_note};
    use std::path::{Path, PathBuf};

    /// Every link and image target written in `text`, outside code.
    fn hrefs(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut fenced = false;
        for line in text.lines() {
            if line.trim_start().starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if fenced {
                continue;
            }
            // Drop inline code spans.
            let prose: String = line.split('`').step_by(2).collect::<Vec<_>>().join(" ");
            let mut rest = prose.as_str();
            while let Some(at) = rest.find("](") {
                rest = &rest[at + 2..];
                let href = if let Some(inner) = rest.strip_prefix('<') {
                    inner.split('>').next().unwrap_or("")
                } else {
                    rest.split(')').next().unwrap_or("").split(' ').next().unwrap_or("")
                };
                out.push(href.to_string());
            }
            let mut rest = prose.as_str();
            while let Some(at) = rest.find("src=\"") {
                rest = &rest[at + 5..];
                out.push(rest.split('"').next().unwrap_or("").to_string());
            }
        }
        out
    }

    fn extract(lang: ShowcaseLang, label: &str) -> PathBuf {
        // A fresh directory this test creates itself (create_dir fails if it
        // already exists), so cleanup never removes anything it did not make.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "marklore-gate-showcase-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let target = root.join(lang.folder_name());
        marklore_core::showcase::extract_showcase_to(&target, "test", lang.code(), lang.assets()).unwrap();
        target
    }

    /// Checks every link in the library with the app's own link check and
    /// returns the ones that are broken, as "note -> href".
    fn broken_links(lang: ShowcaseLang, label: &str) -> (usize, Vec<String>) {
        let dir = extract(lang, label);
        let notes: Vec<PathBuf> = lang
            .assets()
            .iter()
            .filter(|(rel, _)| rel.ends_with(".md"))
            .map(|(rel, _)| dir.join(rel))
            .collect();
        let mut store = Store::default();
        store.apply(notes.iter().map(|f| read_note(&f.to_string_lossy(), true, None)).collect());

        let mut checked = 0;
        let mut broken = Vec::new();
        for note in &notes {
            let text = std::fs::read_to_string(note).unwrap();
            for href in hrefs(&text) {
                if href.contains("://") || href.starts_with("mailto:") {
                    continue;
                }
                checked += 1;
                let path_part = href.split('#').next().unwrap_or("");
                let ok = if path_part.is_empty() || path_part.ends_with(".md") {
                    store_link_status(&store, note, &href) == LinkStatus::Ok
                } else {
                    marklore_index::js::decode_uri(path_part, "")
                        .is_ok_and(|rel| note.parent().is_some_and(|d| d.join(rel).is_file()))
                };
                if !ok {
                    let rel = note.strip_prefix(&dir).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
                    broken.push(format!("{rel} -> {href}"));
                }
            }
        }
        broken.sort();
        broken.dedup();
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        (checked, broken)
    }

    #[test]
    fn english_showcase_links_anchors_and_images_resolve() {
        let (checked, broken) = broken_links(ShowcaseLang::En, "en");
        assert!(checked > 40, "only {checked} links found");
        // The repair demo keeps one deliberately missing note (linked twice).
        assert_eq!(broken, vec!["01-Getting Started/Links and Backlinks.md -> Nonexistent%20Note.md".to_string()]);
    }

    #[test]
    fn chinese_showcase_links_anchors_and_images_resolve() {
        let (checked, broken) = broken_links(ShowcaseLang::Zh, "zh");
        assert!(checked > 40, "only {checked} links found");
        assert_eq!(broken.len(), 1, "{broken:?}");
        assert!(broken[0].starts_with("01-快速上手/链接与反向链接.md -> "), "{broken:?}");
    }

    #[test]
    fn showcase_follows_the_interface_language() {
        let ui = marklore_core::i18n::lang();
        assert_eq!(ui_showcase_lang(), ShowcaseLang::for_ui(ui));
    }

    /// Set in the child process `shell_new_copy_keeps_the_prompt_language_child`:
    /// the scratch folder the child works in.
    #[cfg(feature = "shot")]
    const SHELL_TEST_ROOT_ENV: &str = "MARKLORE_SHOWCASE_SHELL_TEST_ROOT";

    /// The sample-library command through a real Shell: an English interface
    /// opens the English library, finds an edited copy, the interface turns
    /// Chinese, and New copy still writes the English library beside it.
    /// Runs in a child process with its own scratch data folder, so the
    /// language switch and the Shell's data writes reach no other test.
    #[cfg(feature = "shot")]
    #[test]
    fn shell_new_copy_keeps_the_prompt_language() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("marklore-gate-showcase-shell-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let data = root.join("data");
        std::fs::create_dir(&data).unwrap();
        let name = format!("{}::shell_new_copy_keeps_the_prompt_language_child", module_path!().split_once("::").unwrap().1);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture", "--test-threads=1"])
            .env(SHELL_TEST_ROOT_ENV, &root)
            .env(crate::desktop::DATA_DIR_ENV, &data)
            .env_remove(crate::desktop::LEGACY_DATA_DIR_ENV)
            .env_remove("MARKLORE_SHOWCASE_DIR")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let _ = std::fs::remove_dir_all(&root);
        assert!(out.status.success(), "child failed\n{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "child ran no test\n{stdout}");
    }

    #[cfg(feature = "shot")]
    #[test]
    #[ignore = "child process for shell_new_copy_keeps_the_prompt_language"]
    fn shell_new_copy_keeps_the_prompt_language_child() {
        let root = std::env::var_os(SHELL_TEST_ROOT_ENV)
            .expect("MARKLORE_SHOWCASE_SHELL_TEST_ROOT must be set for the child test");
        shell_new_copy_in(Path::new(&root));
    }

    /// Shared headless `Shell` window fixture for `#[cfg(feature = "shot")]` tests.
    /// When `roots` is `Some`, installs a refreshed `Tree` with those roots and
    /// optionally runs `follow_disk` to arm watches.
    #[cfg(feature = "shot")]
    pub(crate) fn headless_shell(
        cx: &mut gpui::TestAppContext,
        settings: PathBuf,
        roots: Option<Vec<PathBuf>>,
        watch_disk: bool,
    ) -> gpui::WindowHandle<Shell> {
        cx.skip_drawing();
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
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
            page_scale: 1.0,
        };
        let shell = cx.add_window(move |window, cx| {
            Shell::new(None, Default::default(), style, "test", 18, settings, window, cx)
        });
        if let Some(roots) = roots {
            let mut lib_roots = crate::settings::LibraryRoots::default();
            for r in roots {
                lib_roots.add(r);
            }
            shell
                .update(cx, |s, _, cx| {
                    let mut tree = crate::tree::Tree::new(lib_roots, cx);
                    tree.refresh_all(&[], cx);
                    s.tree = Some(tree);
                    if watch_disk {
                        s.follow_disk(cx);
                    }
                })
                .unwrap();
            cx.run_until_parked();
        }
        shell
    }

    #[cfg(feature = "shot")]
    fn shell_new_copy_in(root: &Path) {
        use crate::settings::Language;
        use marklore_core::i18n::{Lang, lang};
        use marklore_core::showcase::{MANIFEST_FILE, SHOWCASE_VERSION, ShowcaseDataSource, extract_showcase_to, parse_manifest};

        let docs = root.join("docs");
        std::fs::create_dir(&docs).unwrap();
        let en = ShowcaseLang::En;
        let existing = docs.join(en.folder_name());
        extract_showcase_to(&existing, SHOWCASE_VERSION, en.code(), en.assets()).unwrap();
        let (edited_rel, _) = en.assets().iter().find(|(rel, _)| rel.ends_with(".md")).unwrap();
        let edited_text = b"# Edited by the owner\n";
        std::fs::write(existing.join(edited_rel), edited_text).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = headless_shell(&mut cx, root.join("settings"), None, false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.apply_language(Language::En, w, cx);
                s.showcase_mut().test_source = Some((ShowcaseDataSource::Portable, Some(docs.clone())));
                s.open_showcase(w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        shell
            .update(&mut cx, |s, w, cx| {
                let prompt = s.showcase().prompt.clone().expect("conflict prompt");
                assert_eq!(prompt.lang, ShowcaseLang::En);
                assert_eq!(prompt.existing, existing);
                assert_eq!(prompt.next_copy, docs.join("Marklore Sample 2"));
                assert_eq!(prompt.reason, ConflictReason::Edited);
                s.apply_language(Language::Zh, w, cx);
                assert_eq!(lang(), Lang::Zh);
                let collided = docs.join("Marklore Sample 2");
                std::fs::create_dir(&collided).unwrap();
                s.answer_showcase_prompt(ShowcaseChoice::NewCopy, w, cx);
            })
            .unwrap();
        cx.run_until_parked();

        let collided = docs.join("Marklore Sample 2");
        assert_eq!(std::fs::read_dir(&collided).unwrap().count(), 0, "colliding folder changed");
        let copy = docs.join("Marklore Sample 3");
        for (rel, bytes) in en.assets() {
            let want: &[u8] = if rel == edited_rel { edited_text } else { bytes };
            assert_eq!(std::fs::read(existing.join(rel)).unwrap().as_slice(), want, "original changed: {rel}");
            assert_eq!(std::fs::read(copy.join(rel)).unwrap().as_slice(), *bytes, "copy differs: {rel}");
        }
        let manifest = parse_manifest(&std::fs::read_to_string(copy.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(manifest.lang, "en");
        assert_eq!(manifest.version, SHOWCASE_VERSION);
        assert!(!docs.join(ShowcaseLang::Zh.folder_name()).exists());
        assert!(!docs.join("Marklore 示例 2").exists());
        assert!(!docs.join("Marklore 示例 3").exists());
        let opened = shell.update(&mut cx, |s, _, _| s.roots()).unwrap();
        let copy_root = copy.canonicalize().unwrap();
        assert!(opened.contains(&copy_root), "{opened:?}");
    }
}
