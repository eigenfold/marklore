//! Export toolbar button, native save dialog (`prompt_for_new_path`), and
//! background export runner.
//!
//! Adapted from:
//! - Marklore Electron (`src/icons.js`, `src/menus.js`, `src/app.js`, `desktop/export.mjs`, MIT)
//! - Velotype (`src/editor/export.rs`, Apache-2.0): `prompt_for_new_path` + worker export flow

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, MouseButton, Window};
#[cfg(feature = "shot")]
use marklore_core::export::{ExportError, ExportResult};
#[cfg(any(feature = "shot", test))]
use marklore_core::export::ExportOptions;
use marklore_core::i18n::{t, tf};

use crate::export::LiveNote;
#[cfg(any(feature = "shot", test))]
use crate::export::export_options_for_index_title;
#[cfg(feature = "shot")]
use crate::export::{export_note_to_file, export_note_to_pdf, pdf_print::find_chromium};
use crate::icons::{Icon, topbar_icon_box};
#[cfg(all(windows, feature = "shot"))]
use crate::pdf_save_dialog;
use crate::shell::Shell;

#[path = "export_dialog/mod.rs"]
mod multi_ui;

pub(crate) use multi_ui::{MultiExportDialog, MultiExportSource};
#[cfg(feature = "shot")]
pub(crate) use multi_ui::MultiExportFormat;

pub fn bind_keys(cx: &mut App) {
    multi_ui::bind_keys(cx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportAction {
    Pdf,
    Html,
}

impl ExportAction {
    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Html => "html",
        }
    }

    #[cfg(any(windows, feature = "shot", test))]
    pub(crate) fn dialog_title(self) -> &'static str {
        match self {
            Self::Pdf => t("导出 PDF"),
            Self::Html => t("导出独立 HTML"),
        }
    }

    pub(super) fn filter_name(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Html => "HTML",
        }
    }

    pub(super) fn filter_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Pdf => &["pdf"],
            Self::Html => &["html"],
        }
    }

    #[cfg(test)]
    pub(super) fn save_request(
        self,
        default_dir: &Path,
        suggested_name: String,
    ) -> crate::pickers::SaveDialogRequest {
        crate::pickers::SaveDialogRequest {
            start_folder: (!default_dir.as_os_str().is_empty())
                .then(|| crate::appshell::plain_path(default_dir)),
            suggested_name,
            filters: vec![crate::pickers::FileFilter {
                name: self.filter_name(),
                extensions: self.filter_extensions(),
            }],
        }
    }

    #[cfg(feature = "shot")]
    fn write(
        self,
        markdown: &str,
        dest: &Path,
        options: &ExportOptions,
        open_paths: &[PathBuf],
    ) -> Result<ExportResult, ExportError> {
        match self {
            Self::Pdf => {
                let chromium = find_chromium()
                    .ok_or_else(|| ExportError::new(t("找不到可用的 PDF 导出浏览器")))?;
                export_note_to_pdf(&chromium, markdown, dest, options, open_paths, None)
            }
            Self::Html => export_note_to_file(markdown, dest, options, open_paths, None),
        }
    }
}

/// Appends the default extension if omitted (preserving dotted stems such as
/// `Section 1.2`), rejects mismatched file extensions, and refuses to silently
/// overwrite an existing file when the extension was appended after the picker.
pub(super) fn finalize_export_path_ext(path: PathBuf, ext: &str) -> Result<PathBuf, String> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        return Ok(path);
    }
    let wrong_ext = path.extension().is_some_and(|e| {
        e.to_str()
            .is_some_and(|s| s.len() >= 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
    });
    if wrong_ext {
        return Err(tf!("请选择 .{ext} 导出文件", ext => ext));
    }
    let mut os = path.into_os_string();
    os.push(".");
    os.push(ext);
    let appended = PathBuf::from(os);
    if std::fs::symlink_metadata(&appended).is_ok() {
        let name = appended
            .file_name()
            .unwrap_or(appended.as_os_str())
            .to_string_lossy();
        return Err(tf!(
            "“{name}”已存在，请带上 .{ext} 后缀再选择覆盖",
            name => name,
            ext => ext
        ));
    }
    Ok(appended)
}

pub(super) fn finalize_export_path(
    path: PathBuf,
    action: ExportAction,
) -> Result<PathBuf, String> {
    finalize_export_path_ext(path, action.extension())
}

#[cfg(feature = "shot")]
thread_local! {
    static SCRIPT_EXPORT_ANSWERS: std::cell::RefCell<std::collections::VecDeque<Option<PathBuf>>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[cfg(feature = "shot")]
pub(crate) fn push_script_export_answer(answer: Option<PathBuf>) {
    SCRIPT_EXPORT_ANSWERS.with(|q| q.borrow_mut().push_back(answer));
}

pub(super) fn pick_save_path_scripted(
    default_dir: &Path,
    suggested_name: String,
    filter_name: &'static str,
    extensions: &'static [&'static str],
) -> Option<Option<PathBuf>> {
    if !crate::appshell::scripted() {
        return None;
    }
    #[cfg(feature = "shot")]
    {
        let req = crate::pickers::SaveDialogRequest {
            start_folder: (!default_dir.as_os_str().is_empty())
                .then(|| crate::appshell::plain_path(default_dir)),
            suggested_name,
            filters: vec![crate::pickers::FileFilter {
                name: filter_name,
                extensions,
            }],
        };
        crate::pickers::record_save(&req);
        Some(SCRIPT_EXPORT_ANSWERS.with(|q| q.borrow_mut().pop_front()).flatten())
    }
    #[cfg(not(feature = "shot"))]
    {
        let _ = (default_dir, suggested_name, filter_name, extensions);
        Some(None)
    }
}

pub(super) fn pick_export_path_scripted(
    action: ExportAction,
    default_dir: &Path,
    suggested_name: &str,
) -> Option<Option<PathBuf>> {
    pick_save_path_scripted(
        default_dir,
        suggested_name.to_string(),
        action.filter_name(),
        action.filter_extensions(),
    )
}

pub(super) fn pick_export_folder_scripted(
    req: &crate::pickers::OpenDialogRequest,
) -> Option<Option<PathBuf>> {
    if !crate::appshell::scripted() {
        return None;
    }
    #[cfg(feature = "shot")]
    {
        crate::pickers::record_open(req);
        Some(SCRIPT_EXPORT_ANSWERS.with(|q| q.borrow_mut().pop_front()).flatten())
    }
    #[cfg(not(feature = "shot"))]
    {
        let _ = req;
        Some(None)
    }
}

/// Computes `(default_dir, suggested_filename)` matching Electron `desktop/export.mjs`
/// and Velotype `src/editor/export.rs`.
#[cfg(any(feature = "shot", test))]
fn suggested_export_target(note_path: Option<&Path>, action: ExportAction) -> (PathBuf, String) {
    let non_empty = note_path.filter(|p| !p.as_os_str().is_empty());
    let dir = non_empty
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(crate::appshell::plain_path)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let stem = non_empty
        .and_then(|p| {
            marklore_core::library::index_page_label(p)
                .or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled".to_string());
    (dir, format!("{stem}.{}", action.extension()))
}

fn single_export_title(note_path: Option<&Path>, raw: &str) -> String {
    let heading = marklore_core::treeops::leading_heading(raw)
        .map(|h| marklore_core::treeops::plain_title(&h.raw))
        .filter(|s| !s.is_empty());
    if let Some(path) = note_path
        && let Some(name) = marklore_core::library::index_page_name(path, heading.as_deref())
    {
        return name;
    }
    heading
        .or_else(|| {
            note_path
                .and_then(Path::file_stem)
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Untitled".to_string())
}

#[cfg(feature = "shot")]
fn format_export_toast(action: ExportAction, res: &ExportResult) -> String {
    if res.warnings.is_empty() {
        tf!("已导出 {}", action.extension().to_ascii_uppercase())
    } else {
        tf!(
            "已导出；{} 项内容无法完整嵌入：{}",
            res.warnings.len(),
            res.warnings[0]
        )
    }
}

/// Builds the Markdown text and fold options for direct single-note export
/// from the live document (`raw_text` = `ed.note_text()`, including pending
/// Source edits) and its live fold states.
#[cfg(any(feature = "shot", test))]
pub(crate) fn quick_export_payload(
    action: ExportAction,
    doc: &marklore_core::Document,
    folded: &std::collections::HashSet<String>,
    raw_text: String,
    mut options: ExportOptions,
) -> (String, ExportOptions) {
    let interactive = multi_ui::effective_interactive_folds(
        action == ExportAction::Pdf,
        options.interactive_folds,
        options.pdf_expand_folds,
    );
    options.interactive_folds = interactive;
    if interactive {
        let live = LiveNote::of(doc, folded, raw_text);
        options.folded_headings = live.folded_headings;
        (live.markdown, options)
    } else {
        options.folded_headings.clear();
        (raw_text, options)
    }
}

/// The folded section headings of each open note, by `path_key`.
type LiveFolds = std::collections::HashMap<String, std::collections::HashSet<usize>>;

impl Shell {
    pub(crate) fn export_button(cx: &Context<Self>) -> AnyElement {
        let p = crate::theme::palette();
        topbar_icon_box("export-open", Icon::Export, false)
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .active(move |s| s.bg(p.pressed))
            .tooltip(crate::tooltip::Tooltip::text(t("导出")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|shell, _, window, cx| shell.export_from_button(window, cx)))
            .into_any_element()
    }

    /// The toolbar Export button opens the export dialog directly.
    pub(crate) fn export_from_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_dialog_blocked(cx) {
            return;
        }
        self.tree_menu = None;
        self.tab_ext.menu = None;
        self.hide_tab_preview(None, cx);
        self.open_export_dialog(window, cx);
    }

    /// `dpr`: the window's live scale (the editor's stored one lags in Source mode).
    #[cfg(feature = "shot")]
    pub(crate) fn export_via_prompt(&mut self, action: ExportAction, dpr: f32, cx: &mut Context<Self>) {
        if self.exporting {
            self.show_export_toast(t("正在导出，请稍候"), cx);
            return;
        }
        if self.has_l3_modal(cx) {
            return;
        }
        let Some(ed_entity) = self.editor().cloned() else {
            self.show_export_toast(t("没有可导出的笔记"), cx);
            return;
        };
        let library_roots = self.roots();
        let image_grants = (*crate::images::grants_snapshot(cx)).clone();
        let (doc, folded, raw_text, note_path, options) = {
            let ed = ed_entity.read(cx);
            let raw_text = ed.note_text();
            let title = single_export_title(Some(&ed.file), &raw_text);
            let mut options = export_options_for_index_title(
                Some(&ed.file),
                Some(&title),
                &crate::settings::current(),
                dpr,
            );
            options.image_grants = image_grants;
            options.library_roots = library_roots;
            (
                ed.doc.clone(),
                ed.modes.folds.folded.clone(),
                raw_text,
                ed.file.clone(),
                options,
            )
        };
        let open_paths = self.open_note_paths();
        let (default_dir, suggested_name) = suggested_export_target(Some(&note_path), action);

        self.exporting = true;
        cx.notify();

        if let Some(scripted_choice) = pick_export_path_scripted(action, &default_dir, &suggested_name) {
            let Some(raw) = scripted_choice else {
                self.exporting = false;
                cx.notify();
                return;
            };
            let path = match finalize_export_path(raw, action) {
                Ok(path) => path,
                Err(err) => {
                    self.exporting = false;
                    self.show_export_toast(tf!("导出失败：{}", err), cx);
                    cx.notify();
                    return;
                }
            };
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let (markdown, options) =
                            quick_export_payload(action, &doc, &folded, raw_text, options);
                        action.write(&markdown, &path, &options, &open_paths)
                    })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.exporting = false;
                    match res {
                        Ok(ok) => shell.show_export_toast(format_export_toast(action, &ok), cx),
                        Err(err) => shell.show_export_toast(tf!("导出失败：{}", err), cx),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        #[cfg(not(windows))]
        let prompt = cx.prompt_for_new_path(&default_dir, Some(&suggested_name));
        #[cfg(windows)]
        let owner = pdf_save_dialog::active_window();
        #[cfg(windows)]
        let dir = crate::appshell::plain_path(&default_dir);

        cx.spawn(async move |this, cx| {
            #[cfg(windows)]
            let chosen = pdf_save_dialog::choose_async(
                owner,
                dir,
                suggested_name,
                action.dialog_title().to_string(),
                action.filter_name().to_string(),
                action.extension().to_string(),
            )
            .await;
            #[cfg(not(windows))]
            let chosen = match prompt.await {
                Ok(result) => result.map_err(|err| err.to_string()),
                Err(_) => Ok(None),
            };
            let raw = match chosen {
                Ok(Some(path)) => path,
                Ok(None) => {
                    let _ = this.update(cx, |shell, cx| {
                        shell.exporting = false;
                        cx.notify();
                    });
                    return;
                }
                Err(err) => {
                    let msg = tf!("导出失败：{}", err);
                    let _ = this.update(cx, |shell, cx| {
                        shell.exporting = false;
                        shell.show_export_toast(msg, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let path = match finalize_export_path(raw, action) {
                Ok(path) => path,
                Err(err) => {
                    let msg = tf!("导出失败：{}", err);
                    let _ = this.update(cx, |shell, cx| {
                        shell.exporting = false;
                        shell.show_export_toast(msg, cx);
                        cx.notify();
                    });
                    return;
                }
            };

            let res = cx
                .background_executor()
                .spawn(async move {
                    let (markdown, options) =
                        quick_export_payload(action, &doc, &folded, raw_text, options);
                    action.write(&markdown, &path, &options, &open_paths)
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                shell.exporting = false;
                match res {
                    Ok(ok) => shell.show_export_toast(format_export_toast(action, &ok), cx),
                    Err(err) => shell.show_export_toast(tf!("导出失败：{}", err), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn export_html_to_path(
        &mut self,
        dest: &Path,
        dpr: f32,
        cx: &mut Context<Self>,
    ) -> Result<ExportResult, String> {
        self.export_to_path(ExportAction::Html, dest, dpr, cx)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn export_to_path(
        &mut self,
        action: ExportAction,
        dest: &Path,
        dpr: f32,
        cx: &mut Context<Self>,
    ) -> Result<ExportResult, String> {
        let ed_entity = self
            .editor()
            .cloned()
            .ok_or_else(|| t("没有可导出的笔记").to_string())?;
        let library_roots = self.roots();
        let image_grants = (*crate::images::grants_snapshot(cx)).clone();
        let (markdown, options) = {
            let ed = ed_entity.read(cx);
            let raw_text = ed.note_text();
            let title = single_export_title(Some(&ed.file), &raw_text);
            let mut options = export_options_for_index_title(
                Some(&ed.file),
                Some(&title),
                &crate::settings::current(),
                dpr,
            );
            options.image_grants = image_grants;
            options.library_roots = library_roots;
            quick_export_payload(action, &ed.doc, &ed.modes.folds.folded, raw_text, options)
        };
        let open_paths = self.open_note_paths();
        match action.write(&markdown, dest, &options, &open_paths) {
            Ok(res) => {
                self.show_export_toast(format_export_toast(action, &res), cx);
                Ok(res)
            }
            Err(err) => {
                self.show_export_toast(tf!("导出失败：{}", err), cx);
                Err(err.0)
            }
        }
    }

    fn show_export_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        if let Some(ed) = self.editor().cloned() {
            ed.update(cx, |e, cx| e.show_toast(msg, cx));
        } else {
            self.message = Some(msg);
            cx.notify();
        }
    }

    /// Open notes as they look now, by `path_key`: Markdown with live folds,
    /// and folded section headings.
    fn collect_live_drafts(
        &self,
        cx: &gpui::App,
    ) -> (std::collections::HashMap<String, String>, LiveFolds) {
        let mut drafts = self.collect_open_drafts(cx);
        let mut folds = std::collections::HashMap::new();
        for (tab, ed) in self
            .tabs
            .iter()
            .filter_map(|t| (!t.untitled && !t.path.as_os_str().is_empty()).then(|| (t, t.editor()))?.1.map(|e| (t, e.read(cx))))
        {
            let live = LiveNote::of(&ed.doc, &ed.modes.folds.folded, ed.note_text());
            let key = marklore_core::backlinks::path_key(&tab.path);
            drafts.insert(key.clone(), live.markdown);
            folds.insert(key, live.folded_headings);
        }
        (drafts, folds)
    }

    pub(crate) fn open_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor().is_none() {
            if !self.roots().is_empty() || self.note_tab_count() > 1 {
                self.open_multi_export_picker(window, cx);
            } else {
                self.show_export_toast(t("没有可导出的笔记"), cx);
            }
            return;
        }
        let Some(ed_entity) = self.editor().cloned() else {
            return;
        };
        let can_pick_multi = !self.roots().is_empty() || self.note_tab_count() > 1;
        let (note_path, title, raw_markdown, live_markdown, folded_headings) = {
            let ed = ed_entity.read(cx);
            let note_path = (!ed.file.as_os_str().is_empty()).then(|| ed.file.clone());
            let raw = ed.note_text();
            let live = LiveNote::of(&ed.doc, &ed.modes.folds.folded, raw.clone());
            let title = single_export_title(note_path.as_deref(), &raw);
            (note_path, title, raw, live.markdown, live.folded_headings)
        };
        self.open_multi_export_dialog(
            MultiExportSource::SingleNote {
                note_path,
                title,
                raw_markdown,
                live_markdown,
                folded_headings,
                can_pick_multi,
            },
            window,
            cx,
        );
    }

    /// Whether a question, the settings or a running export keep the export
    /// dialog from opening.
    fn export_dialog_blocked(&self, cx: &gpui::App) -> bool {
        self.blocks_shell_keys(cx) || self.exporting
    }

    fn open_multi_export_dialog(
        &mut self,
        source: MultiExportSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_dialog_blocked(cx) {
            return;
        }
        self.before_shell_modal_open(true, window, cx);
        self.toast = None;
        let open_drafts = self.collect_open_drafts(cx);
        let (live_drafts, live_folds) = self.collect_live_drafts(cx);
        let open_note_paths = self.open_note_paths();
        let library_roots = self.roots();
        let image_grants = crate::images::grants_snapshot(cx);
        let settings = crate::settings::current();
        let settings_path = self.settings_path().to_path_buf();
        let dpr = window.scale_factor();
        let weak = cx.weak_entity();
        let on_close: Rc<dyn Fn(Option<String>, &mut Window, &mut App)> =
            Rc::new(move |toast, w, cx| {
                let weak = weak.clone();
                w.defer(cx, move |w, cx| {
                    let _ = weak.update(cx, |shell, cx| shell.close_multi_export(toast, w, cx));
                });
            });
        let can_switch = matches!(
            source,
            MultiExportSource::SingleNote {
                can_pick_multi: true,
                ..
            }
        );
        let on_switch_multi: Option<Rc<dyn Fn(&mut Window, &mut App)>> = can_switch.then(|| {
            let weak = cx.weak_entity();
            Rc::new(move |w: &mut Window, cx: &mut App| {
                let weak = weak.clone();
                w.defer(cx, move |w, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.close_multi_export(None, w, cx);
                        shell.open_multi_export_picker(w, cx);
                    });
                });
            }) as Rc<dyn Fn(&mut Window, &mut App)>
        });
        let dlg = cx.new(|cx| {
            MultiExportDialog::new(
                source,
                open_drafts,
                live_drafts,
                live_folds,
                open_note_paths,
                library_roots,
                image_grants,
                settings,
                settings_path,
                dpr,
                on_close,
                on_switch_multi,
                cx,
            )
        });
        self.set_multi_export(Some(dlg.clone()));
        self.sync_shell_modal_open(cx);
        dlg.update(cx, |d, cx| {
            d.focus.open_focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn open_multi_export_folder(
        &mut self,
        folder: PathBuf,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = if name.trim().is_empty() {
            folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| t("文件夹").to_string())
        } else {
            name
        };
        self.open_multi_export_dialog(
            MultiExportSource::Folder { folder, name: label },
            window,
            cx,
        );
    }

    pub(crate) fn open_multi_export_subpages(
        &mut self,
        folder: PathBuf,
        note_path: PathBuf,
        note_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fallback = marklore_core::library::index_page_name(&note_path, None)
            .unwrap_or_else(|| marklore_core::backlinks::note_stem(&note_name));
        let display_name = self
            .tabs
            .iter()
            .find(|t| t.path == note_path)
            .and_then(|t| t.editor().map(|e| e.read(cx).note_text()))
            .or_else(|| {
                marklore_core::library::read_text_head(
                    &note_path,
                    marklore_core::export_multi::PLAN_TITLE_READ_BYTES,
                )
                .ok()
            })
            .and_then(|text| {
                marklore_core::treeops::leading_heading(&text)
                    .map(|h| marklore_core::treeops::plain_title(&h.raw))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(fallback);
        self.open_multi_export_dialog(
            MultiExportSource::Subpages {
                folder,
                note_path,
                note_name,
                display_name,
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_multi_export_group(
        &mut self,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_dialog_blocked(cx) {
            return;
        }
        let Some(group_name) = self
            .tab_groups
            .iter()
            .find(|g| g.id == group_id)
            .map(|g| g.name.clone())
        else {
            return;
        };
        let failed = self.load_lazy_tabs(Some(group_id), window, cx);
        let (tabs, live): (Vec<(Option<PathBuf>, String, String)>, Vec<LiveNote>) = self
            .tabs
            .iter()
            .filter(|t| !t.is_start() && t.editor().is_some() && t.group_id.as_deref() == Some(group_id))
            .map(|t| tab_export_entry(t, cx))
            .unzip();
        if tabs.is_empty() {
            self.show_toast(failed.unwrap_or_else(|| t("当前分组没有可导出的笔记").to_string()), false, cx);
            return;
        }
        self.open_multi_export_dialog(
            MultiExportSource::TabGroup { group_name, tabs, live },
            window,
            cx,
        );
        // Opening the dialog clears the message shown before it.
        if let Some(e) = failed {
            self.show_toast(e, false, cx);
        }
    }

    /// Loads the tabs restored at start and not opened yet (of one group, or
    /// all), without showing them. Returns how many could not be loaded, and
    /// why the first of them could not.
    pub(crate) fn load_lazy_tabs(
        &mut self,
        group_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (mut failed, mut first) = (0, String::new());
        for ix in 0..self.tabs.len() {
            let tab = &self.tabs[ix];
            if tab.is_lazy()
                && (group_id.is_none() || tab.group_id.as_deref() == group_id)
                && let Err(e) = self.hydrate_tab(ix, window, cx)
            {
                failed += 1;
                if failed == 1 {
                    // Most of these errors begin with the path.
                    let path = &self.tabs[ix].path;
                    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                    first = if e.contains(name.as_ref()) { e } else { format!("{name}: {e}") };
                }
            }
        }
        (failed > 0).then(|| tf!("{n} 个标签页无法打开，未列入导出：{e}", n => failed, e => first))
    }

    pub(crate) fn open_multi_export_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_dialog_blocked(cx) {
            return;
        }
        let roots = self.roots();
        // Without a library the list is made of the open tabs.
        let failed = if roots.is_empty() { self.load_lazy_tabs(None, window, cx) } else { None };
        let (open_tabs, open_live): (Vec<(Option<PathBuf>, String, String)>, Vec<LiveNote>) = self
            .tabs
            .iter()
            .filter(|t| !t.is_start() && t.editor().is_some())
            .map(|t| tab_export_entry(t, cx))
            .unzip();
        if roots.is_empty() && open_tabs.is_empty() {
            self.show_toast(failed.unwrap_or_else(|| t("没有可导出的笔记").to_string()), false, cx);
            return;
        }
        let initial_active = self.editor().and_then(|ed| {
            let p = &ed.read(cx).file;
            (!p.as_os_str().is_empty()).then(|| p.clone())
        });
        self.open_multi_export_dialog(
            MultiExportSource::LibraryPicker {
                roots,
                open_tabs,
                open_live,
                initial_active,
            },
            window,
            cx,
        );
        // Opening the dialog clears the message shown before it.
        if let Some(e) = failed {
            self.show_toast(e, false, cx);
        }
    }

    pub(crate) fn close_multi_export(
        &mut self,
        toast: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dlg) = self.take_multi_export() {
            dlg.update(cx, |d, _| {
                d.focus.close();
            });
            self.finish_shell_modal_close(window, cx);
            if let Some(msg) = toast {
                self.show_toast(msg, false, cx);
            }
            cx.notify();
        }
    }
}

/// A tab as an export entry `(path, title, saved Markdown)` and as it looks
/// now (empty for a tab not loaded).
fn tab_export_entry(t: &crate::tabs::Tab, cx: &gpui::App) -> ((Option<PathBuf>, String, String), LiveNote) {
    let path = (!t.untitled && !t.path.as_os_str().is_empty()).then(|| t.path.clone());
    let title = crate::tabbar_ext::tab_display_name(t);
    let (md, live) = t
        .editor()
        .map(|e| {
            let ed = e.read(cx);
            let md = ed.note_text();
            (md.clone(), LiveNote::of(&ed.doc, &ed.modes.folds.folded, md))
        })
        .unwrap_or_default();
    ((path, title, md), live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::export_options_for;

    #[test]
    fn suggested_html_target_strips_extension_and_handles_empty() {
        let path = Some(Path::new("notes/a.b.md"));
        let (dir, name) = suggested_export_target(path, ExportAction::Html);
        assert_eq!(dir, PathBuf::from("notes"));
        assert_eq!(name, "a.b.html");

        let (_, pdf_name) = suggested_export_target(path, ExportAction::Pdf);
        assert_eq!(pdf_name, "a.b.pdf");
        let (_, empty_name) = suggested_export_target(None, ExportAction::Html);
        assert_eq!(empty_name, "Untitled.html");
    }

    #[test]
    fn index_page_without_heading_export_title_and_target_use_folder_name() {
        let dir = std::env::temp_dir().join(format!("marklore-export-ui-idx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let guide = dir.join("Guide");
        let titled = dir.join("Titled");
        std::fs::create_dir_all(&guide).unwrap();
        std::fs::create_dir_all(&titled).unwrap();
        let guide_idx = guide.join("_目录.md");
        let titled_idx = titled.join("SUMMARY.md");
        let note = dir.join("note.md");
        std::fs::write(&guide_idx, "- [A](a.md)\n").unwrap();
        std::fs::write(&titled_idx, "# Heading\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&note, "Body\n").unwrap();

        assert_eq!(single_export_title(Some(&guide_idx), "- [A](a.md)\n"), "Guide");
        assert_eq!(single_export_title(Some(&titled_idx), "# Heading\n\n- [A](a.md)\n"), "Heading");
        assert_eq!(single_export_title(Some(&titled_idx), "- [A](a.md)\n"), "Titled");
        assert_eq!(single_export_title(Some(&note), "Body\n"), "note");

        let (g_dir, g_name) = suggested_export_target(Some(&guide_idx), ExportAction::Html);
        assert_eq!(g_dir, crate::appshell::plain_path(&guide));
        assert_eq!(g_name, "Guide.html");
        let (_, t_name) = suggested_export_target(Some(&titled_idx), ExportAction::Pdf);
        assert_eq!(t_name, "Heading.pdf");
        let (_, n_name) = suggested_export_target(Some(&note), ExportAction::Html);
        assert_eq!(n_name, "note.html");

        let settings = crate::settings::Settings::default();
        assert_eq!(export_options_for(Some(&guide_idx), &settings, 1.0).name, "Guide");
        assert_eq!(export_options_for(Some(&titled_idx), &settings, 1.0).name, "Heading");
        assert_eq!(export_options_for(Some(&note), &settings, 1.0).name, "note.md");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsaved_index_page_export_options_use_draft_title_not_disk() {
        let dir = std::env::temp_dir().join(format!("marklore-export-ui-draft-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let titled = dir.join("Titled");
        std::fs::create_dir_all(&titled).unwrap();
        let idx = titled.join("SUMMARY.md");
        let note = dir.join("note.md");
        std::fs::write(&idx, "# Old Disk Title\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&note, "# Old Note\n\nBody\n").unwrap();

        let settings = crate::settings::Settings::default();

        let renamed_draft = "# Draft Title\n\n- [A](a.md)\n";
        let renamed_title = single_export_title(Some(&idx), renamed_draft);
        let renamed_opts = export_options_for_index_title(Some(&idx), Some(&renamed_title), &settings, 1.0);
        assert_eq!(renamed_opts.name, "Draft Title");
        let renamed_html = crate::export::render_pdf_html(renamed_draft, &renamed_opts).unwrap().html;
        assert!(renamed_html.contains("<title>Draft Title</title>"), "{renamed_html}");
        assert!(!renamed_html.contains("Old Disk Title"), "{renamed_html}");

        let deleted_draft = "- [A](a.md)\n";
        let deleted_title = single_export_title(Some(&idx), deleted_draft);
        let deleted_opts = export_options_for_index_title(Some(&idx), Some(&deleted_title), &settings, 1.0);
        assert_eq!(deleted_opts.name, "Titled");
        let deleted_html = crate::export::render_pdf_html(deleted_draft, &deleted_opts).unwrap().html;
        assert!(deleted_html.contains("<title>Titled</title>"), "{deleted_html}");
        assert!(!deleted_html.contains("Old Disk Title"), "{deleted_html}");

        let note_draft = "# Draft Note\n\nBody\n";
        let note_title = single_export_title(Some(&note), note_draft);
        let note_opts = export_options_for_index_title(Some(&note), Some(&note_title), &settings, 1.0);
        assert_eq!(note_opts.name, "note.md");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_save_request_uses_electron_titles_and_filters() {
        let dir = Path::new(r"\\?\D:\notes");
        let html = ExportAction::Html.save_request(dir, "a.html".into());
        assert_eq!(ExportAction::Html.dialog_title(), "导出独立 HTML");
        assert_eq!(html.start_folder, Some(crate::appshell::plain_path(dir)));
        assert_eq!(html.suggested_name, "a.html");
        assert_eq!(html.filters.len(), 1);
        assert_eq!(html.filters[0].name, "HTML");
        assert_eq!(html.filters[0].win_spec(), "*.html");

        let pdf = ExportAction::Pdf.save_request(dir, "a.pdf".into());
        assert_eq!(ExportAction::Pdf.dialog_title(), "导出 PDF");
        assert_eq!(pdf.filters.len(), 1);
        assert_eq!(pdf.filters[0].name, "PDF");
        assert_eq!(pdf.filters[0].win_spec(), "*.pdf");
    }

    #[test]
    fn finalize_export_path_adds_missing_ext_and_rejects_mismatch() {
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note"), ExportAction::Html).unwrap(),
            PathBuf::from("out/note.html")
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.HTML"), ExportAction::Html).unwrap(),
            PathBuf::from("out/note.HTML")
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.md"), ExportAction::Html),
            Err("请选择 .html 导出文件".to_string())
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.htm"), ExportAction::Html),
            Err("请选择 .html 导出文件".to_string())
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note"), ExportAction::Pdf).unwrap(),
            PathBuf::from("out/note.pdf")
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.PDF"), ExportAction::Pdf).unwrap(),
            PathBuf::from("out/note.PDF")
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.html"), ExportAction::Pdf),
            Err("请选择 .pdf 导出文件".to_string())
        );
        assert_eq!(
            finalize_export_path(PathBuf::from("out/note.md"), ExportAction::Pdf),
            Err("请选择 .pdf 导出文件".to_string())
        );
    }

    #[test]
    fn finalize_export_path_guards_unconfirmed_overwrite_and_dotted_stems() {
        let dir = std::env::temp_dir().join(format!("marklore-export-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("report.html"), "old").unwrap();
        std::fs::write(dir.join("report.pdf"), "old").unwrap();
        std::fs::write(dir.join("Section 1.2.html"), "old").unwrap();

        assert!(finalize_export_path(dir.join("report"), ExportAction::Html).is_err());
        assert!(finalize_export_path(dir.join("report"), ExportAction::Pdf).is_err());
        assert!(finalize_export_path(dir.join("Section 1.2"), ExportAction::Html).is_err());
        assert_eq!(
            finalize_export_path(dir.join("Section 1.2.html"), ExportAction::Html).unwrap(),
            dir.join("Section 1.2.html")
        );
        assert_eq!(
            finalize_export_path(dir.join("Section 2.3"), ExportAction::Html).unwrap(),
            dir.join("Section 2.3.html")
        );
        assert_eq!(
            finalize_export_path(dir.join("report.html"), ExportAction::Html).unwrap(),
            dir.join("report.html")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_export_payload_uses_live_text_and_folds() {
        let src = "## A\n\nBody A\n\n<details>\n<summary>More</summary>\n\nHidden\n\n</details>\n";
        let mut doc = marklore_core::Document::open(src);
        let p_det = marklore_core::edit::TextPath { block: 2, steps: Vec::new(), cell: None };
        assert!(doc.set_folded(&p_det, false)); // Live open state differs from saved Markdown.
        let folded: std::collections::HashSet<String> = ["a".to_string()].into_iter().collect();

        // HTML with interactive folds keeps live details state and folded headings.
        let html_opts = export_options_for(None, &crate::settings::Settings::default(), 1.0);
        let (md_html, opts_html) =
            quick_export_payload(ExportAction::Html, &doc, &folded, doc.save(), html_opts);
        assert!(md_html.contains("<details open>"), "{md_html}");
        assert_eq!(opts_html.folded_headings, [0].into_iter().collect());

        // Pending Source edit (live text differs from doc.save()) flows through for both HTML and PDF.
        let live_source = format!("## New\n\nPending\n\n{src}");
        let mut pdf_settings = crate::settings::Settings::default();
        pdf_settings.export_pdf_expand_folds = true;
        let pdf_opts = export_options_for(None, &pdf_settings, 1.0);
        let (md_pdf_exp, opts_pdf_exp) =
            quick_export_payload(ExportAction::Pdf, &doc, &folded, live_source.clone(), pdf_opts);
        assert_eq!(md_pdf_exp, live_source);
        assert!(!opts_pdf_exp.interactive_folds);
        assert!(opts_pdf_exp.folded_headings.is_empty());

        // PDF with pdf_expand_folds unchecked keeps live folds and folded headings.
        pdf_settings.export_pdf_expand_folds = false;
        let pdf_kept_opts = export_options_for(None, &pdf_settings, 1.0);
        assert!(!pdf_kept_opts.pdf_expand_folds);
        let (md_pdf_kept, opts_pdf_kept) =
            quick_export_payload(ExportAction::Pdf, &doc, &folded, doc.save(), pdf_kept_opts);
        assert!(md_pdf_kept.contains("<details open>"), "{md_pdf_kept}");
        assert!(opts_pdf_kept.interactive_folds);
        assert_eq!(opts_pdf_kept.folded_headings, [0].into_iter().collect());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_notes_to_export_include_tabs_not_loaded_yet() {
        let dir = std::env::temp_dir().join(format!("marklore-export-lazy-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let notes = ["a.md", "b.md", "c.md"].map(|name| dir.join(name));
        for path in &notes {
            std::fs::write(path, format!("# {}\n", path.file_stem().unwrap().to_string_lossy())).unwrap();
        }
        let gone = dir.join("gone.md");
        let diff = dir.join("old.diff");
        std::fs::write(&diff, "--- a\n+++ b\n").unwrap();
        let state = |path: &Path, group_id: Option<String>| crate::session::TabState {
            path: path.to_path_buf(),
            mode: crate::modes::Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id,
            draft: None,
            file_draft: None,
        };

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(&mut cx, dir.join("settings"), Some(Vec::new()), false);
        shell
            .update(&mut cx, |s, w, cx| {
                s.open_paths(vec![notes[1].clone()], w, cx);
                let at = s.tabs.iter().position(|t| t.path.ends_with("b.md")).unwrap();
                let active = s.tabs[at].id;
                s.tab_groups.push(crate::tabgroups::TabGroup {
                    id: "g".into(),
                    name: "G".into(),
                    color: Default::default(),
                    collapsed: false,
                });
                for (ix, path, group) in
                    [(at, &notes[0], None), (at + 2, &notes[2], Some("g")), (at + 3, &gone, Some("g"))]
                {
                    let tab = s.make_lazy_tab(path.clone(), state(path, group.map(String::from)), cx);
                    s.tabs.insert(ix, tab);
                }
                s.active = s.index_of_tab(active);
                assert!(s.roots().is_empty());

                // Nothing loads while an export keeps the dialog closed.
                s.exporting = true;
                s.open_multi_export_group("g", w, cx);
                s.open_multi_export_picker(w, cx);
                assert!(s.multi_export_dialog().is_none());
                assert_eq!(s.tabs.iter().filter(|t| t.is_lazy()).count(), 3);
                s.exporting = false;

                // A group: its missing file is named in the message and not exported as an empty note.
                s.open_multi_export_group("g", w, cx);
                let dialog = s.multi_export_dialog().unwrap();
                let MultiExportSource::TabGroup { tabs, live, .. } = &dialog.read(cx).source else {
                    panic!("the notes of the group");
                };
                let listed: Vec<&str> = tabs.iter().map(|(_, _, markdown)| markdown.as_str()).collect();
                assert_eq!(listed, ["# c\n"]);
                assert_eq!(live.len(), 1);
                assert!(s.toast.as_ref().is_some_and(|toast| toast.message.contains("gone.md")));
                assert!(s.tabs[at].is_lazy());
                s.close_multi_export(None, w, cx);

                // Two that cannot be opened: how many, and the first by its name.
                let other = crate::settings::Settings { other_formats: false, ..crate::settings::current() };
                crate::settings::set(other);
                let tab = s.make_lazy_tab(diff.clone(), state(&diff, Some("g".into())), cx);
                s.tabs.insert(at + 2, tab);
                s.open_multi_export_group("g", w, cx);
                let message = s.toast.as_ref().map(|toast| toast.message.to_string()).unwrap();
                assert!(message.starts_with("2 个标签页无法打开，未列入导出：old.diff: "), "{message}");
                s.close_multi_export(None, w, cx);
                s.tabs.remove(at + 2);

                s.open_multi_export_picker(w, cx);

                let dialog = s.multi_export_dialog().unwrap();
                let MultiExportSource::LibraryPicker { open_tabs, open_live, .. } = &dialog.read(cx).source else {
                    panic!("the list of notes");
                };
                // Without a library, all tabs in their order.
                let listed: Vec<&str> = open_tabs.iter().map(|(_, _, markdown)| markdown.as_str()).collect();
                assert_eq!(listed, ["# a\n", "# b\n", "# c\n"]);
                assert_eq!(open_live.len(), 3);
                assert_eq!(s.active, s.index_of_tab(active));
                assert!(s.toast.as_ref().is_some_and(|toast| toast.message.contains("gone.md")));
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn export_html_to_path_includes_pending_source_edits() {
        let dir = std::env::temp_dir().join(format!("marklore-quick-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.md");
        let dest = dir.join("note.html");
        std::fs::write(&note, "## A\n\nSaved body\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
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
        let settings = dir.join("settings");
        let note_for_shell = note.clone();
        let shell = cx.add_window(move |window, cx| {
            Shell::new(Some(note_for_shell), Default::default(), style, "test", 18, settings, window, cx)
        });
        shell
            .update(&mut cx, |s, _, cx| {
                let ed = s.editor().cloned().expect("active editor");
                ed.update(cx, |e, _| {
                    e.modes.mark_source_pending();
                    *e.modes.source_text.borrow_mut() = "## A\n\nPending source edit\n".to_string();
                    assert_eq!(e.doc.save(), "## A\n\nSaved body\n");
                    assert_eq!(e.note_text(), "## A\n\nPending source edit\n");
                });
                s.export_html_to_path(&dest, 1.0, cx).unwrap();
            })
            .unwrap();
        let html = std::fs::read_to_string(&dest).unwrap();
        assert!(html.contains("Pending source edit"), "{html}");
        assert!(!html.contains("Saved body"), "{html}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn export_html_refuses_to_overwrite_open_note_across_spellings_and_non_ascii_capitals() {
        let dir = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-export-open-overwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("Sub");
        let other = dir.join("Other");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let active_note = sub.join("main.md");
        std::fs::write(&active_note, "# Main\n\nBody\n").unwrap();
        let open_html = sub.join("Übung.html");
        std::fs::write(&open_html, "<p>keep me</p>\n").unwrap();

        let mut settings_val = crate::settings::current();
        settings_val.other_formats = true;
        crate::settings::set(settings_val);

        let mut cx = gpui::TestAppContext::single();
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
        let settings = dir.join("settings");
        let note_for_shell = active_note.clone();
        let shell = cx.add_window(move |window, cx| {
            Shell::new(Some(note_for_shell), Default::default(), style, "test", 18, settings, window, cx)
        });

        let open_tab_spelling = other.join("..").join("Sub").join("Übung.html");
        let unwritten_tab_spelling = other.join("..").join("Sub").join("Draft.html");
        shell
            .update(&mut cx, |s, _, cx| {
                let active_ix = s.active.expect("active main.md tab");
                let ed_open = crate::editor::state_tests::test_editor(
                    open_tab_spelling.clone(),
                    "<p>keep me</p>\n",
                    cx,
                );
                s.insert_tab(open_tab_spelling, ed_open, false, cx);
                let ed_draft = crate::editor::state_tests::test_editor(
                    unwritten_tab_spelling.clone(),
                    "<p>unsaved</p>\n",
                    cx,
                );
                s.insert_tab(unwritten_tab_spelling, ed_draft, false, cx);
                s.active = Some(active_ix);

                let err = s.export_html_to_path(&open_html, 1.0, cx).unwrap_err();
                assert!(err.0.contains("不能覆盖已打开的笔记"), "unexpected error: {}", err.0);

                let err_draft = s.export_html_to_path(&sub.join("Draft.html"), 1.0, cx).unwrap_err();
                assert!(
                    err_draft.0.contains("不能覆盖已打开的笔记"),
                    "unexpected error for unwritten open tab: {}",
                    err_draft.0
                );

                #[cfg(windows)]
                {
                    let lower_dest = sub.join("übung.html");
                    let err_ci = s.export_html_to_path(&lower_dest, 1.0, cx).unwrap_err();
                    assert!(
                        err_ci.0.contains("不能覆盖已打开的笔记"),
                        "unexpected error for non-ASCII case variant: {}",
                        err_ci.0
                    );
                }
            })
            .unwrap();
        assert_eq!(std::fs::read_to_string(&open_html).unwrap(), "<p>keep me</p>\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
