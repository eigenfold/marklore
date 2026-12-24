use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gpui::{Context, Window};
use marklore_core::export::{ExportError, ExportOptions, ExportResult, ExportTheme};
use marklore_core::export_multi::{
    FolderExportResult, MULTI_FOLDER_MAX_BYTES, MULTI_FOLDER_MAX_NOTES, MULTI_MAX_BYTES,
    MULTI_MAX_NOTES, MULTI_WARN_BYTES, MULTI_WARN_NOTES, MultiExportOptions, MultiExportPlan,
    MultiExportResult, PlanItem, filter_plan_by_checked,
    plan_tab_group_export,
};
use marklore_core::backlinks::path_key;
use marklore_core::i18n::{t, t_plural, tf};

use crate::export::{
    export_multi_to_file, export_multi_to_folder, export_multi_to_pdf, export_multi_to_zip,
    export_note_to_file, export_note_to_pdf, export_options_for, export_options_for_index_title,
    pdf_print::find_chromium, render_multi_pdf_html, render_pdf_html, LiveNote,
};
use crate::export_ui::{
    ExportAction, finalize_export_path, finalize_export_path_ext, pick_export_folder_scripted,
    pick_export_path_scripted, pick_save_path_scripted,
};
#[cfg(windows)]
use crate::pdf_save_dialog;
use crate::settings::ExportPrefs;
use crate::shell_style::motion;

use super::{MultiExportDialog, MultiExportFormat, MultiExportSource, RunningExport};

/// Format-specific fold policy shared by the export dialog and direct export:
/// HTML follows the interactive-folds preference, PDF keeps folds only when
/// `pdf_expand_folds` is off.
pub(crate) fn effective_interactive_folds(
    is_pdf: bool,
    interactive_folds: bool,
    pdf_expand_folds: bool,
) -> bool {
    if is_pdf { !pdf_expand_folds } else { interactive_folds }
}

#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub(crate) struct MultiExportSyncSummary {
    pub(crate) bytes: usize,
    pub(crate) note_count: usize,
    pub(crate) embedded_images: usize,
    pub(crate) unique_image_reads: usize,
    pub(crate) out_of_set_links: usize,
    pub(crate) warnings: usize,
}

enum ExportRunResult {
    SingleNote(ExportResult),
    MultiSingle(MultiExportResult),
    Folder(FolderExportResult),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputKind {
    Pdf,
    SingleHtml,
    HtmlFolder,
    HtmlZip,
}

impl MultiExportDialog {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn prompt_dialog_title(&self) -> &'static str {
        match self.output_kind() {
            OutputKind::Pdf => t("导出 PDF"),
            OutputKind::SingleHtml => t("导出独立 HTML"),
            OutputKind::HtmlZip => t("导出 ZIP 压缩包"),
            OutputKind::HtmlFolder => t("选择导出文件夹"),
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn prompt_extension(&self) -> &'static str {
        match self.output_kind() {
            OutputKind::Pdf => "pdf",
            OutputKind::SingleHtml => "html",
            OutputKind::HtmlZip => "zip",
            OutputKind::HtmlFolder => "dir",
        }
    }

    fn output_kind(&self) -> OutputKind {
        match self.format {
            MultiExportFormat::Pdf => OutputKind::Pdf,
            MultiExportFormat::Html if self.single_file => OutputKind::SingleHtml,
            MultiExportFormat::Html if self.as_zip => OutputKind::HtmlZip,
            MultiExportFormat::Html => OutputKind::HtmlFolder,
        }
    }

    pub(super) fn resolved_theme(&self) -> ExportTheme {
        self.theme_pref.resolve(crate::theme::current())
    }

    pub(crate) fn effective_interactive_folds(&self) -> bool {
        effective_interactive_folds(
            self.format == MultiExportFormat::Pdf,
            self.interactive_folds,
            self.pdf_expand_folds,
        )
    }

    pub(super) fn current_prefs(&self) -> ExportPrefs {
        ExportPrefs {
            format: self.format.to_pref(),
            toc: self.include_toc,
            interactive_folds: self.interactive_folds,
            pdf_expand_folds: self.pdf_expand_folds,
            single_file: self.single_file,
            paged_html: self.paged_html,
            as_zip: self.as_zip,
            page_breaks: self.page_breaks,
            include_subfolders: self.include_subfolders,
            include_unlisted: self.include_unlisted,
            theme: self.theme_pref,
            paper_size: self.paper_size,
        }
    }

    pub(super) fn persist_export_prefs(&self) {
        let _ = crate::settings::save_export_prefs(&self.settings_path, self.current_prefs());
    }

    pub(super) fn limit_error(&self) -> Option<String> {
        if self.is_planning() {
            return None;
        }
        let (note_count, estimated_bytes) = self.effective_counts();
        if note_count == 0 {
            return Some(if self.is_picker() {
                t("请至少勾选一篇笔记").to_string()
            } else {
                t("没有可导出的笔记").to_string()
            });
        }
        if self.is_html_folder_mode() {
            if note_count > MULTI_FOLDER_MAX_NOTES {
                return Some(tf!(
                    "超过 HTML 文件夹导出上限（{note_count} 篇 / 最多 {max} 篇），请减少所选笔记数量",
                    note_count => note_count,
                    max => MULTI_FOLDER_MAX_NOTES
                ));
            }
            if estimated_bytes > MULTI_FOLDER_MAX_BYTES {
                return Some(t("预计体积超过 1 GB 上限，请减少所选笔记数量").to_string());
            }
            return None;
        }
        if note_count > MULTI_MAX_NOTES {
            return Some(tf!(
                "超过单文件导出上限（{note_count} 篇 / 最多 {max} 篇），可取消勾选“打包为单个文件”或减少所选笔记数量",
                note_count => note_count,
                max => MULTI_MAX_NOTES
            ));
        }
        if estimated_bytes > MULTI_MAX_BYTES as u64 {
            return Some(
                t("预计体积超过 96 MB 上限，可取消勾选“打包为单个文件”或减少所选笔记数量")
                    .to_string(),
            );
        }
        None
    }

    pub(super) fn limit_warning(&self) -> Option<String> {
        if self.is_planning() || self.limit_error().is_some() {
            return None;
        }
        let (note_count, estimated_bytes) = self.effective_counts();
        if self.is_html_folder_mode() {
            if note_count > 500 {
                return Some(tf!(
                    "笔记较多（{note_count} 篇），生成文件夹可能需要更长时间",
                    note_count => note_count
                ));
            }
            return None;
        }
        if note_count > MULTI_WARN_NOTES || estimated_bytes > MULTI_WARN_BYTES as u64 {
            return Some(tf!(
                "笔记较多（{note_count} 篇），生成和排版可能需要更长时间",
                note_count => note_count
            ));
        }
        None
    }

    pub(super) fn can_export(&self) -> bool {
        can_start_multi_export(
            self.is_planning(),
            self.running.is_some(),
            self.prompting,
            self.limit_error().is_some(),
        )
    }

    fn build_single_export_options(&self, note_path: Option<&Path>, title: &str, folded: HashSet<usize>) -> ExportOptions {
        let mut export = export_options_for_index_title(note_path, Some(title), &self.settings, self.dpr);
        export.toc = self.include_toc;
        export.interactive_folds = self.effective_interactive_folds();
        export.pdf_expand_folds = self.pdf_expand_folds;
        export.folded_headings = if export.interactive_folds {
            folded
        } else {
            HashSet::new()
        };
        export.theme = self.resolved_theme();
        export.paper_size = self.paper_size;
        export.image_grants = (*self.image_grants).clone();
        export.library_roots = self.library_roots.clone();
        export
    }

    /// Folded headings come per note, on the plan (`export_plan`).
    fn build_multi_options(&self) -> MultiExportOptions {
        let mut export = export_options_for(None, &self.settings, self.dpr);
        export.toc = self.include_toc;
        export.name = self.title.clone();
        export.interactive_folds = self.effective_interactive_folds();
        export.pdf_expand_folds = self.pdf_expand_folds;
        export.theme = self.resolved_theme();
        export.paper_size = self.paper_size;
        MultiExportOptions {
            title: self.title.clone(),
            page_breaks: self.page_breaks,
            paged: self.format == MultiExportFormat::Html && self.single_file && self.paged_html,
            library_roots: self.library_roots.clone(),
            image_grants: (*self.image_grants).clone(),
            export,
        }
    }

    /// The plan to export. While folds are kept, each open note brings its
    /// folded headings, and each tab entry its live Markdown.
    pub(super) fn export_plan(&self) -> MultiExportPlan {
        if !self.effective_interactive_folds() {
            return self.effective_plan();
        }
        let tabs = match &self.source {
            MultiExportSource::TabGroup { live, .. } => Some(live.as_slice()),
            MultiExportSource::LibraryPicker { roots, open_live, .. } if roots.is_empty() => {
                Some(open_live.as_slice())
            }
            _ => None,
        };
        let mut plan = self.plan.clone();
        apply_live_notes(&mut plan, tabs, &self.live_folds);
        if self.is_picker() {
            filter_plan_by_checked(&plan, &self.checked)
        } else {
            plan
        }
    }

    fn single_note_payload(&self) -> Option<(Option<PathBuf>, String, String, HashSet<usize>)> {
        let MultiExportSource::SingleNote {
            note_path,
            title,
            raw_markdown,
            live_markdown,
            folded_headings,
            ..
        } = &self.source
        else {
            return None;
        };
        let interactive = self.effective_interactive_folds();
        let md = if interactive {
            live_markdown.clone()
        } else {
            raw_markdown.clone()
        };
        let folded = if interactive {
            folded_headings.clone()
        } else {
            HashSet::new()
        };
        Some((note_path.clone(), title.clone(), md, folded))
    }

    fn suggested_target_ext(&self, ext: &str) -> (PathBuf, String) {
        let dir = self.source.default_dir();
        let raw_stem = match &self.source {
            MultiExportSource::SingleNote { note_path, title, .. } => note_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty())
                .filter(|p| marklore_core::library::index_page_name(p, None).is_none())
                .and_then(Path::file_stem)
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| title.clone()),
            _ => self.title.clone(),
        };
        let stem: String = raw_stem
            .chars()
            .map(|c| {
                if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                    || c.is_control()
                {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let stem = stem.trim().trim_matches('.');
        let stem = if stem.is_empty() { t("导出笔记") } else { stem };
        (dir, format!("{stem}.{ext}"))
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn export_sync_to_path(&self, dest: &Path) -> Result<MultiExportSyncSummary, String> {
        self.persist_export_prefs();
        let kind = self.output_kind();
        let interactive = self.effective_interactive_folds();

        if let Some((note_path, title, markdown, folded)) = self.single_note_payload() {
            match kind {
                OutputKind::Pdf => {
                    let chromium = find_chromium()
                        .ok_or_else(|| t("找不到可用的 PDF 导出浏览器").to_string())?;
                    let opts = self.build_single_export_options(note_path.as_deref(), &title, folded);
                    return export_note_to_pdf(&chromium, &markdown, dest, &opts, &self.open_note_paths, None)
                        .map(|r| MultiExportSyncSummary {
                            bytes: r.html.len(),
                            note_count: 1,
                            embedded_images: r.embedded_images,
                            unique_image_reads: r.embedded_images,
                            out_of_set_links: 0,
                            warnings: r.warnings.len(),
                        })
                        .map_err(|e| e.0);
                }
                OutputKind::SingleHtml => {
                    let opts = self.build_single_export_options(note_path.as_deref(), &title, folded);
                    return export_note_to_file(&markdown, dest, &opts, &self.open_note_paths, None)
                        .map(|r| MultiExportSyncSummary {
                            bytes: r.html.len(),
                            note_count: 1,
                            embedded_images: r.embedded_images,
                            unique_image_reads: r.embedded_images,
                            out_of_set_links: 0,
                            warnings: r.warnings.len(),
                        })
                        .map_err(|e| e.0);
                }
                OutputKind::HtmlZip | OutputKind::HtmlFolder => {
                    let plan = single_note_plan(note_path, title, markdown, folded);
                    let opts = self.build_multi_options();
                    let res = if kind == OutputKind::HtmlZip {
                        export_multi_to_zip(
                            &plan,
                            &HashMap::new(),
                            dest,
                            &opts,
                            self.source.base_root(),
                            &self.open_note_paths,
                            None,
                            |_, _| {},
                        )
                    } else {
                        export_multi_to_folder(
                            &plan,
                            &HashMap::new(),
                            dest,
                            &opts,
                            self.source.base_root(),
                            &self.open_note_paths,
                            None,
                            |_, _| {},
                        )
                    };
                    return res
                        .map(|r| MultiExportSyncSummary {
                            bytes: r.total_bytes as usize,
                            note_count: r.note_count,
                            embedded_images: r.media_files,
                            unique_image_reads: r.unique_image_reads,
                            out_of_set_links: r.out_of_set_links,
                            warnings: r.warnings.len(),
                        })
                        .map_err(|e| e.0);
                }
            }
        }

        let opts = self.build_multi_options();
        let plan = self.export_plan();
        let drafts = if interactive {
            &self.live_drafts
        } else {
            &self.open_drafts
        };
        match kind {
            OutputKind::Pdf => {
                let chromium = find_chromium()
                    .ok_or_else(|| t("找不到可用的 PDF 导出浏览器").to_string())?;
                export_multi_to_pdf(
                    &chromium,
                    &plan,
                    drafts,
                    dest,
                    &opts,
                    &self.open_note_paths,
                    None,
                    |_, _| {},
                )
                .map(|r| MultiExportSyncSummary {
                    bytes: r.html.len(),
                    note_count: r.note_count,
                    embedded_images: r.embedded_images,
                    unique_image_reads: r.unique_image_reads,
                    out_of_set_links: r.out_of_set_links,
                    warnings: r.warnings.len(),
                })
                .map_err(|e| e.0)
            }
            OutputKind::SingleHtml => export_multi_to_file(
                &plan,
                drafts,
                dest,
                &opts,
                &self.open_note_paths,
                None,
                |_, _| {},
            )
            .map(|r| MultiExportSyncSummary {
                bytes: r.html.len(),
                note_count: r.note_count,
                embedded_images: r.embedded_images,
                unique_image_reads: r.unique_image_reads,
                out_of_set_links: r.out_of_set_links,
                warnings: r.warnings.len(),
            })
            .map_err(|e| e.0),
            OutputKind::HtmlZip => export_multi_to_zip(
                &plan,
                drafts,
                dest,
                &opts,
                self.source.base_root(),
                &self.open_note_paths,
                None,
                |_, _| {},
            )
            .map(|r| MultiExportSyncSummary {
                bytes: r.total_bytes as usize,
                note_count: r.note_count,
                embedded_images: r.media_files,
                unique_image_reads: r.unique_image_reads,
                out_of_set_links: r.out_of_set_links,
                warnings: r.warnings.len(),
            })
            .map_err(|e| e.0),
            OutputKind::HtmlFolder => export_multi_to_folder(
                &plan,
                drafts,
                dest,
                &opts,
                self.source.base_root(),
                &self.open_note_paths,
                None,
                |_, _| {},
            )
            .map(|r| MultiExportSyncSummary {
                bytes: r.total_bytes as usize,
                note_count: r.note_count,
                embedded_images: r.media_files,
                unique_image_reads: r.unique_image_reads,
                out_of_set_links: r.out_of_set_links,
                warnings: r.warnings.len(),
            })
            .map_err(|e| e.0),
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn export_pdf_html_sync_to_path(&self, dest: &Path) -> Result<MultiExportSyncSummary, String> {
        let interactive = self.effective_interactive_folds();
        if let Some((note_path, title, markdown, folded)) = self.single_note_payload() {
            let opts = self.build_single_export_options(note_path.as_deref(), &title, folded);
            let res = render_pdf_html(&markdown, &opts).map_err(|e| e.0)?;
            marklore_core::export::validate_and_write_html(dest, &res.html, &self.open_note_paths)
                .map_err(|e| e.0)?;
            return Ok(MultiExportSyncSummary {
                bytes: res.html.len(),
                note_count: 1,
                embedded_images: res.embedded_images,
                unique_image_reads: res.embedded_images,
                out_of_set_links: 0,
                warnings: res.warnings.len(),
            });
        }
        let opts = self.build_multi_options();
        let plan = self.export_plan();
        let drafts = if interactive {
            &self.live_drafts
        } else {
            &self.open_drafts
        };
        let res = render_multi_pdf_html(&plan, drafts, &opts, None, |_, _| {}).map_err(|e| e.0)?;
        marklore_core::export::validate_and_write_html(dest, &res.html, &self.open_note_paths)
            .map_err(|e| e.0)?;
        Ok(MultiExportSyncSummary {
            bytes: res.html.len(),
            note_count: res.note_count,
            embedded_images: res.embedded_images,
            unique_image_reads: res.unique_image_reads,
            out_of_set_links: res.out_of_set_links,
            warnings: res.warnings.len(),
        })
    }

    fn format_result_toast(kind: OutputKind, res: &ExportRunResult) -> String {
        if let ExportRunResult::SingleNote(r) = res {
            let ext = match kind {
                OutputKind::Pdf => "PDF",
                _ => "HTML",
            };
            return if r.warnings.is_empty() {
                tf!("已导出 {}", ext)
            } else {
                tf!(
                    "已导出；{} 项内容无法完整嵌入：{}",
                    r.warnings.len(),
                    r.warnings[0]
                )
            };
        }
        let (note_count, out_of_set_links, warnings) = match res {
            ExportRunResult::SingleNote(_) => unreachable!(),
            ExportRunResult::MultiSingle(r) => (r.note_count, r.out_of_set_links, &r.warnings),
            ExportRunResult::Folder(r) => (r.note_count, r.out_of_set_links, &r.warnings),
        };
        let mut msg = match kind {
            OutputKind::Pdf => t_plural(
                note_count,
                "已导出 {n} 篇笔记为 PDF",
                "Exported {n} note to PDF",
                "Exported {n} notes to PDF",
            ),
            OutputKind::SingleHtml => t_plural(
                note_count,
                "已导出 {n} 篇笔记为 HTML",
                "Exported {n} note to HTML",
                "Exported {n} notes to HTML",
            ),
            OutputKind::HtmlZip => t_plural(
                note_count,
                "已导出 {n} 篇笔记为 ZIP 压缩包",
                "Exported {n} note to ZIP archive",
                "Exported {n} notes to ZIP archive",
            ),
            OutputKind::HtmlFolder => {
                if let ExportRunResult::Folder(r) = res
                    && let Some(name) = r.output_dir.file_name().and_then(|n| n.to_str())
                {
                    tf!(
                        "已导出 {note_count} 篇笔记到 HTML 文件夹“{name}”",
                        note_count => note_count,
                        name => name
                    )
                } else {
                    t_plural(
                        note_count,
                        "已导出 {n} 篇笔记到 HTML 文件夹",
                        "Exported {n} note to HTML folder",
                        "Exported {n} notes to HTML folder",
                    )
                }
            }
        };
        if out_of_set_links > 0 {
            msg.push_str(&t_plural(
                out_of_set_links,
                "（{n} 处集合外链接已转为纯文本）",
                " ({n} external link converted to plain text)",
                " ({n} external links converted to plain text)",
            ));
        }
        if !warnings.is_empty() {
            msg.push_str(&tf!(
                "；{} 项内容无法完整嵌入：{}",
                warnings.len(),
                warnings[0]
            ));
        }
        msg
    }

    pub(super) fn cancel_or_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompting {
            return;
        }
        if self.open_dropdown.take().is_some() {
            cx.notify();
            return;
        }
        if self.active_info.is_some() {
            self.dismiss_info();
            cx.notify();
            return;
        }
        if self.planning.take().is_some() || self.plan_dirty {
            self.plan_dirty = false;
            (self.on_close)(None, window, cx);
            return;
        }
        if let Some(run) = &mut self.running {
            run.cancel.store(true, Ordering::Relaxed);
            run.cancelling = true;
            self.sanitize_focus();
            cx.notify();
            return;
        }
        (self.on_close)(None, window, cx);
    }

    pub(crate) fn prompt_and_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_export() {
            return;
        }
        self.open_dropdown = None;
        self.dismiss_info();
        let kind = self.output_kind();

        if kind == OutputKind::HtmlFolder {
            let start_dir = crate::appshell::plain_path(&self.source.default_dir());
            let req = crate::pickers::OpenDialogRequest {
                kind: crate::pickers::OpenDialogKind::OpenFolder,
                directories: true,
                multiple: false,
                title: Some(t("选择导出文件夹")),
                start_folder: (!start_dir.as_os_str().is_empty()).then_some(start_dir),
                filters: Vec::new(),
            };
            if let Some(scripted_choice) = pick_export_folder_scripted(&req) {
                let Some(dir) = scripted_choice else {
                    return;
                };
                self.start_export(kind, dir, window, cx);
                return;
            }
            #[cfg(not(windows))]
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: req.title.map(Into::into),
            });
            #[cfg(windows)]
            let owner = crate::save_dialog_pre::active_window();

            self.prompting = true;
            cx.notify();

            cx.spawn_in(window, async move |this, cx| {
                #[cfg(windows)]
                let chosen = cx
                    .background_executor()
                    .spawn(async move { crate::save_dialog_pre::choose_open(owner, req) })
                    .await
                    .map(|opt| opt.and_then(|v| v.into_iter().next()));
                #[cfg(not(windows))]
                let chosen = match rx.await {
                    Ok(Ok(Some(v))) => Ok(v.into_iter().next()),
                    Ok(Ok(None)) => Ok(None),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Ok(None),
                };
                let _ = this.update_in(cx, |dlg, window, cx| {
                    dlg.prompting = false;
                    match chosen {
                        Ok(Some(dir)) => dlg.start_export(kind, dir, window, cx),
                        Ok(None) => cx.notify(),
                        Err(err) => (dlg.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                    }
                });
            })
            .detach();
            return;
        }

        if kind == OutputKind::HtmlZip {
            let (default_dir, suggested_name) = self.suggested_target_ext("zip");
            if let Some(scripted_choice) =
                pick_save_path_scripted(&default_dir, suggested_name.clone(), "ZIP", &["zip"])
            {
                let Some(raw) = scripted_choice else {
                    return;
                };
                match finalize_export_path_ext(raw, "zip") {
                    Ok(path) => self.start_export(kind, path, window, cx),
                    Err(err) => (self.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                }
                return;
            }

            #[cfg(not(windows))]
            let prompt = cx.prompt_for_new_path(&default_dir, Some(&suggested_name));
            #[cfg(windows)]
            let owner = pdf_save_dialog::active_window();
            #[cfg(windows)]
            let dir = crate::appshell::plain_path(&default_dir);

            self.prompting = true;
            cx.notify();

            cx.spawn_in(window, async move |this, cx| {
                #[cfg(windows)]
                let chosen = pdf_save_dialog::choose_async(
                    owner,
                    dir,
                    suggested_name,
                    t("导出 ZIP 压缩包").to_string(),
                    "ZIP".to_string(),
                    "zip".to_string(),
                )
                .await;
                #[cfg(not(windows))]
                let chosen = match prompt.await {
                    Ok(result) => result.map_err(|err| err.to_string()),
                    Err(_) => Ok(None),
                };
                let _ = this.update_in(cx, |dlg, window, cx| {
                    dlg.prompting = false;
                    match chosen {
                        Ok(Some(raw)) => match finalize_export_path_ext(raw, "zip") {
                            Ok(path) => dlg.start_export(kind, path, window, cx),
                            Err(err) => (dlg.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                        },
                        Ok(None) => cx.notify(),
                        Err(err) => (dlg.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                    }
                });
            })
            .detach();
            return;
        }

        let action = match kind {
            OutputKind::Pdf => ExportAction::Pdf,
            OutputKind::SingleHtml | OutputKind::HtmlFolder | OutputKind::HtmlZip => {
                ExportAction::Html
            }
        };
        let (default_dir, suggested_name) = self.suggested_target_ext(action.extension());

        if let Some(scripted_choice) =
            pick_export_path_scripted(action, &default_dir, &suggested_name)
        {
            let Some(raw) = scripted_choice else {
                return;
            };
            match finalize_export_path(raw, action) {
                Ok(path) => self.start_export(kind, path, window, cx),
                Err(err) => (self.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
            }
            return;
        }

        #[cfg(not(windows))]
        let prompt = cx.prompt_for_new_path(&default_dir, Some(&suggested_name));
        #[cfg(windows)]
        let owner = pdf_save_dialog::active_window();
        #[cfg(windows)]
        let dir = crate::appshell::plain_path(&default_dir);

        self.prompting = true;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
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
            let _ = this.update_in(cx, |dlg, window, cx| {
                dlg.prompting = false;
                match chosen {
                    Ok(Some(raw)) => match finalize_export_path(raw, action) {
                        Ok(path) => dlg.start_export(kind, path, window, cx),
                        Err(err) => (dlg.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                    },
                    Ok(None) => cx.notify(),
                    Err(err) => (dlg.on_close)(Some(tf!("导出失败：{}", err)), window, cx),
                }
            });
        })
        .detach();
    }

    fn start_export(
        &mut self,
        kind: OutputKind,
        dest: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.persist_export_prefs();

        let single_payload = self.single_note_payload();
        let interactive = self.effective_interactive_folds();
        let single_opts = single_payload
            .as_ref()
            .map(|(p, title, _, folded)| self.build_single_export_options(p.as_deref(), title, folded.clone()));
        let multi_plan = if let Some((note_path, title, md, folded)) = &single_payload {
            single_note_plan(note_path.clone(), title.clone(), md.clone(), folded.clone())
        } else {
            self.export_plan()
        };
        let multi_opts = self.build_multi_options();
        let drafts = if single_payload.is_some() {
            HashMap::new()
        } else if interactive {
            self.live_drafts.clone()
        } else {
            self.open_drafts.clone()
        };
        let base_root = self.source.base_root().map(Path::to_path_buf);
        let open_paths = self.open_note_paths.clone();
        let total = if single_payload.is_some() {
            1
        } else {
            multi_plan.note_count
        };
        let done = Arc::new(AtomicUsize::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome: Arc<Mutex<Option<Result<ExportRunResult, ExportError>>>> =
            Arc::new(Mutex::new(None));

        let bg_done = done.clone();
        let bg_cancel = cancel.clone();
        let bg_outcome = outcome.clone();
        cx.background_executor()
            .spawn(async move {
                let res = if let (Some((_, _, markdown, _)), Some(opts)) =
                    (single_payload, single_opts)
                {
                    match kind {
                        OutputKind::Pdf => match find_chromium() {
                            Some(chromium) => export_note_to_pdf(
                                &chromium,
                                &markdown,
                                &dest,
                                &opts,
                                &open_paths,
                                Some(&bg_cancel),
                            )
                            .map(ExportRunResult::SingleNote),
                            None => Err(ExportError::new(t("找不到可用的 PDF 导出浏览器"))),
                        },
                        OutputKind::SingleHtml => {
                            export_note_to_file(&markdown, &dest, &opts, &open_paths, Some(&bg_cancel))
                                .map(ExportRunResult::SingleNote)
                        }
                        OutputKind::HtmlZip => export_multi_to_zip(
                            &multi_plan,
                            &drafts,
                            &dest,
                            &multi_opts,
                            base_root.as_deref(),
                            &open_paths,
                            Some(&bg_cancel),
                            |k, _| {
                                bg_done.store(k, Ordering::Relaxed);
                            },
                        )
                        .map(ExportRunResult::Folder),
                        OutputKind::HtmlFolder => export_multi_to_folder(
                            &multi_plan,
                            &drafts,
                            &dest,
                            &multi_opts,
                            base_root.as_deref(),
                            &open_paths,
                            Some(&bg_cancel),
                            |k, _| {
                                bg_done.store(k, Ordering::Relaxed);
                            },
                        )
                        .map(ExportRunResult::Folder),
                    }
                } else {
                    match kind {
                        OutputKind::Pdf => match find_chromium() {
                            Some(chromium) => export_multi_to_pdf(
                                &chromium,
                                &multi_plan,
                                &drafts,
                                &dest,
                                &multi_opts,
                                &open_paths,
                                Some(&bg_cancel),
                                |k, _| {
                                    bg_done.store(k, Ordering::Relaxed);
                                },
                            )
                            .map(ExportRunResult::MultiSingle),
                            None => Err(ExportError::new(t("找不到可用的 PDF 导出浏览器"))),
                        },
                        OutputKind::SingleHtml => export_multi_to_file(
                            &multi_plan,
                            &drafts,
                            &dest,
                            &multi_opts,
                            &open_paths,
                            Some(&bg_cancel),
                            |k, _| {
                                bg_done.store(k, Ordering::Relaxed);
                            },
                        )
                        .map(ExportRunResult::MultiSingle),
                        OutputKind::HtmlZip => export_multi_to_zip(
                            &multi_plan,
                            &drafts,
                            &dest,
                            &multi_opts,
                            base_root.as_deref(),
                            &open_paths,
                            Some(&bg_cancel),
                            |k, _| {
                                bg_done.store(k, Ordering::Relaxed);
                            },
                        )
                        .map(ExportRunResult::Folder),
                        OutputKind::HtmlFolder => export_multi_to_folder(
                            &multi_plan,
                            &drafts,
                            &dest,
                            &multi_opts,
                            base_root.as_deref(),
                            &open_paths,
                            Some(&bg_cancel),
                            |k, _| {
                                bg_done.store(k, Ordering::Relaxed);
                            },
                        )
                        .map(ExportRunResult::Folder),
                    }
                };
                if let Ok(mut slot) = bg_outcome.lock() {
                    *slot = Some(res);
                }
            })
            .detach();

        let poll_done = done.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut last = 0usize;
            loop {
                cx.background_executor().timer(motion::FAST).await;
                let finished = outcome.lock().ok().and_then(|mut g| g.take());
                if let Some(res) = finished {
                    let _ = this.update_in(cx, |dlg, window, cx| {
                        dlg.running = None;
                        let toast = match res {
                            Ok(ok) => Self::format_result_toast(kind, &ok),
                            Err(err) => format_export_error_toast(err),
                        };
                        (dlg.on_close)(Some(toast), window, cx);
                    });
                    break;
                }
                let cur = poll_done.load(Ordering::Relaxed);
                if cur != last {
                    last = cur;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        });

        self.running = Some(RunningExport {
            done,
            total,
            cancel,
            cancelling: false,
            _task: task,
        });
        self.sanitize_focus();
        cx.notify();
    }
}

/// A one-note plan carrying that note's folded headings.
fn single_note_plan(
    note_path: Option<PathBuf>,
    title: String,
    markdown: String,
    folded: HashSet<usize>,
) -> MultiExportPlan {
    let mut plan = plan_tab_group_export(vec![(note_path, title, markdown)]);
    if let Some(PlanItem::Note(n)) = plan.items.first_mut() {
        n.folded_headings = folded;
    }
    plan
}

/// Gives the plan's notes their live state: `tabs` (a tab-built plan, in
/// order) brings each entry's live Markdown and folded headings, `folds` the
/// folded headings of notes open from a file.
pub(super) fn apply_live_notes(
    plan: &mut MultiExportPlan,
    tabs: Option<&[LiveNote]>,
    folds: &HashMap<String, HashSet<usize>>,
) {
    let mut tabs = tabs.map(|t| t.iter());
    for item in &mut plan.items {
        let PlanItem::Note(n) = item else { continue };
        if let Some(live) = tabs.as_mut().and_then(Iterator::next) {
            n.inline_markdown = Some(live.markdown.clone());
            n.folded_headings = live.folded_headings.clone();
        } else if let Some(f) = n.path.as_deref().and_then(|p| folds.get(&path_key(p))) {
            n.folded_headings = f.clone();
        }
    }
}

pub(super) fn format_export_error_toast(err: ExportError) -> String {
    if err.is_cancelled() {
        err.0
    } else {
        tf!("导出失败：{}", err.0)
    }
}

pub(super) fn can_start_multi_export(
    planning: bool,
    running: bool,
    prompting: bool,
    has_limit_error: bool,
) -> bool {
    !planning && !running && !prompting && !has_limit_error
}
