//! Shared export modal dialog for 1–N notes (single note, folder, subpages,
//! tab group, or library picker -> HTML single-file / HTML folder / ZIP / PDF).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Entity, Focusable, KeyBinding, Pixels, Task, UniformListScrollHandle,
    Window, actions,
};
use marklore_core::backlinks::path_key;
use marklore_core::export::PaperSize;
use marklore_core::export_multi::{
    MultiExportPlan, PlanItem, filter_plan_by_checked, folder_descendant_notes,
    plan_folder_export_cancellable, plan_library_picker_cancellable,
    plan_subpages_export_cancellable, plan_tab_group_export, visible_picker_indices,
};
use marklore_core::i18n::t;
use marklore_core::images::ImageGrants;

use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
use crate::dialog::DialogFocus;
use crate::export::pdf_print::find_chromium;
use crate::export::LiveNote;
use crate::find::{FindInput, SearchEvent};
use crate::indexrow::{Disclosure, HierarchyList, HierarchyRow, RowRole};
use crate::settings::{ExportFormatPref, ExportThemePref, Settings};
use crate::shell_style::motion;

mod render;
mod runner;
pub(super) use runner::effective_interactive_folds;
#[cfg(test)]
mod tests;

actions!(
    multi_export,
    [
        MultiExportTab,
        MultiExportShiftTab,
        MultiExportUp,
        MultiExportDown,
        MultiExportLeft,
        MultiExportRight,
        MultiExportHome,
        MultiExportEnd,
        MultiExportSpace,
        MultiExportConfirm,
        MultiExportCancel
    ]
);

pub(super) fn bind_keys(cx: &mut App) {
    let c = Some("MultiExportDialog");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", MultiExportTab, c),
        KeyBinding::new("shift-tab", MultiExportShiftTab, c),
        KeyBinding::new("up", MultiExportUp, c),
        KeyBinding::new("down", MultiExportDown, c),
        KeyBinding::new("left", MultiExportLeft, c),
        KeyBinding::new("right", MultiExportRight, c),
        KeyBinding::new("home", MultiExportHome, c),
        KeyBinding::new("end", MultiExportEnd, c),
        KeyBinding::new("space", MultiExportSpace, c),
        KeyBinding::new("enter", MultiExportConfirm, c),
        KeyBinding::new("escape", MultiExportCancel, c),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultiExportFormat {
    Html,
    Pdf,
}

impl MultiExportFormat {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
        }
    }

    pub(crate) fn to_pref(self) -> ExportFormatPref {
        match self {
            Self::Html => ExportFormatPref::Html,
            Self::Pdf => ExportFormatPref::Pdf,
        }
    }

    pub(crate) fn from_pref(pref: ExportFormatPref, pdf_available: bool) -> Self {
        match pref {
            ExportFormatPref::Pdf if pdf_available => Self::Pdf,
            _ => Self::Html,
        }
    }

    pub(crate) fn primary_button_label(self) -> &'static str {
        match self {
            Self::Html => t("导出 HTML…"),
            Self::Pdf => t("导出 PDF…"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdvancedDropdown {
    Theme,
    PaperSize,
}

impl AdvancedDropdown {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::PaperSize => "paper",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExportInfoTip {
    Folds,
    SingleFile,
    Paged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultiExportFocus {
    SwitchToMulti,
    Format,
    Subfolders,
    Unlisted,
    Toc,
    Folds,
    FoldsInfo,
    SingleFile,
    SingleFileInfo,
    Paged,
    PagedInfo,
    Zip,
    PageBreaks,
    AdvancedToggle,
    Theme,
    PaperSize,
    Search,
    SelectAll,
    Checklist,
    Cancel,
    Export,
}

impl MultiExportFocus {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SwitchToMulti => "switch_multi",
            Self::Format => "format",
            Self::Subfolders => "subfolders",
            Self::Unlisted => "unlisted",
            Self::Toc => "toc",
            Self::Folds => "folds",
            Self::FoldsInfo => "folds_info",
            Self::SingleFile => "single_file",
            Self::SingleFileInfo => "single_file_info",
            Self::Paged => "paged",
            Self::PagedInfo => "paged_info",
            Self::Zip => "zip",
            Self::PageBreaks => "page_breaks",
            Self::AdvancedToggle => "advanced",
            Self::Theme => "theme",
            Self::PaperSize => "paper",
            Self::Search => "search",
            Self::SelectAll => "select_all",
            Self::Checklist => "checklist",
            Self::Cancel => "cancel",
            Self::Export => "export",
        }
    }
}

pub(super) const INFO_TIP_MAX_W: f32 = 280.0;
pub(super) const PICKER_DIALOG_W: f32 = 520.0;

pub(super) const HTML_FOLDS_INFO_TEXT: &str = "保留标题和折叠块的展开与收起交互，并沿用当前折叠状态；取消勾选则全部展开为静态正文"; // i18n-key
pub(super) const PDF_FOLDS_INFO_TEXT: &str = "导出 PDF 时自动展开所有折叠块与标题章节，避免纸面遗漏内容；取消勾选则保留当前折叠状态"; // i18n-key
pub(super) const SINGLE_FILE_INFO_TEXT: &str = "将图片和字体嵌入单个 HTML 文件便于分享；取消勾选则导出为包含共享资源文件夹的网页目录"; // i18n-key
pub(super) const PAGED_INFO_TIP_TEXT: &str = "像翻页一样一次只显示一篇笔记，目录和笔记间链接自动切页；打印时仍输出全部笔记，浏览器页内查找仅搜索当前篇"; // i18n-key

pub(super) const PAPER_SIZES: [PaperSize; 3] = [PaperSize::A4, PaperSize::Letter, PaperSize::B5];

pub(super) fn theme_pref_label(pref: ExportThemePref) -> &'static str {
    match pref {
        ExportThemePref::Light => t("浅色"),
        ExportThemePref::Dark => t("深色"),
        ExportThemePref::Follow => t("跟随界面"),
    }
}

pub(super) fn paper_size_label(size: PaperSize) -> &'static str {
    size.css_value()
}

pub(super) fn format_bytes_est(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[derive(Clone, Copy)]
pub(super) struct FocusOrderParams {
    pub is_single: bool,
    pub can_switch_multi: bool,
    pub is_folder: bool,
    pub is_picker: bool,
    pub has_visible_rows: bool,
    pub show_subfolders: bool,
    pub has_index: bool,
    pub unlisted_count: usize,
    pub format: MultiExportFormat,
    pub single_file: bool,
    pub advanced_open: bool,
    pub can_export: bool,
    pub busy: bool,
    pub prompting: bool,
    pub cancelling: bool,
}

pub(super) fn compute_focus_order(p: FocusOrderParams) -> Vec<MultiExportFocus> {
    if p.prompting || p.cancelling {
        return Vec::new();
    }
    if p.busy {
        return vec![MultiExportFocus::Cancel];
    }
    let mut order = Vec::with_capacity(16);
    if p.is_single && p.can_switch_multi {
        order.push(MultiExportFocus::SwitchToMulti);
    }
    order.push(MultiExportFocus::Format);
    if p.show_subfolders {
        order.push(MultiExportFocus::Subfolders);
    }
    if p.is_folder && p.has_index && p.unlisted_count > 0 {
        order.push(MultiExportFocus::Unlisted);
    }
    match p.format {
        MultiExportFormat::Html => {
            order.push(MultiExportFocus::Toc);
            order.push(MultiExportFocus::Folds);
            order.push(MultiExportFocus::FoldsInfo);
            order.push(MultiExportFocus::SingleFile);
            order.push(MultiExportFocus::SingleFileInfo);
            if !p.is_single {
                if p.single_file {
                    order.push(MultiExportFocus::Paged);
                }
                order.push(MultiExportFocus::PagedInfo);
            }
            if !p.single_file {
                order.push(MultiExportFocus::Zip);
            }
        }
        MultiExportFormat::Pdf => {
            order.push(MultiExportFocus::Folds);
            order.push(MultiExportFocus::FoldsInfo);
            if !p.is_single {
                order.push(MultiExportFocus::PageBreaks);
            }
        }
    }
    order.push(MultiExportFocus::AdvancedToggle);
    if p.advanced_open {
        order.push(MultiExportFocus::Theme);
        order.push(MultiExportFocus::PaperSize);
    }
    if p.is_picker {
        order.push(MultiExportFocus::Search);
        if p.has_visible_rows {
            order.push(MultiExportFocus::SelectAll);
            order.push(MultiExportFocus::Checklist);
        }
    }
    order.push(MultiExportFocus::Cancel);
    if p.can_export {
        order.push(MultiExportFocus::Export);
    }
    order
}

pub(super) fn step_focus_target(
    order: &[MultiExportFocus],
    current: Option<MultiExportFocus>,
    back: bool,
) -> Option<MultiExportFocus> {
    let cur = current.and_then(|c| order.iter().position(|&f| f == c));
    step_list_cursor(cur, ListStep::By(if back { -1 } else { 1 }), order.len(), |_| true, ListEdge::Wrap)
        .map(|ix| order[ix])
}

pub(super) fn step_choice_index(len: usize, current: usize, delta: isize) -> usize {
    step_list_cursor(Some(current), ListStep::By(delta), len, |_| true, ListEdge::Wrap).unwrap_or(0)
}

pub(super) fn switch_footer_button(
    order: &[MultiExportFocus],
    current: MultiExportFocus,
    right: bool,
) -> MultiExportFocus {
    const FOOTER: [MultiExportFocus; 2] = [MultiExportFocus::Cancel, MultiExportFocus::Export];
    let Some(cur) = FOOTER.iter().position(|&f| f == current) else {
        return current;
    };
    let step = ListStep::By(if right { 1 } else { -1 });
    step_list_cursor(Some(cur), step, FOOTER.len(), |i| order.contains(&FOOTER[i]), ListEdge::Clamp)
        .map_or(current, |i| FOOTER[i])
}

#[derive(Clone, Debug)]
pub(crate) enum MultiExportSource {
    SingleNote {
        note_path: Option<PathBuf>,
        title: String,
        raw_markdown: String,
        live_markdown: String,
        /// Folded section headings, as `ExportOptions::folded_headings`.
        folded_headings: HashSet<usize>,
        can_pick_multi: bool,
    },
    Folder {
        folder: PathBuf,
        name: String,
    },
    Subpages {
        folder: PathBuf,
        note_path: PathBuf,
        note_name: String,
        display_name: String,
    },
    TabGroup {
        group_name: String,
        tabs: Vec<(Option<PathBuf>, String, String)>,
        /// Each tab as it looks now, in `tabs` order.
        live: Vec<LiveNote>,
    },
    LibraryPicker {
        roots: Vec<PathBuf>,
        open_tabs: Vec<(Option<PathBuf>, String, String)>,
        /// Each open tab as it looks now, in `open_tabs` order.
        open_live: Vec<LiveNote>,
        initial_active: Option<PathBuf>,
    },
}

impl MultiExportSource {
    pub(super) fn title(&self) -> String {
        match self {
            Self::SingleNote { title, .. } => title.clone(),
            Self::Folder { name, .. } => name.clone(),
            Self::Subpages { display_name, .. } => display_name.clone(),
            Self::TabGroup { group_name, .. } => group_name.clone(),
            Self::LibraryPicker { .. } => t("导出多篇笔记").to_string(),
        }
    }

    pub(super) fn plan_cancellable(
        &self,
        include_subfolders: bool,
        include_unlisted: bool,
        open_drafts: &HashMap<String, String>,
        excluded: &[String],
        cancel: Option<&AtomicBool>,
        scanned: Option<&AtomicUsize>,
    ) -> Option<MultiExportPlan> {
        match self {
            Self::SingleNote {
                note_path,
                title,
                raw_markdown,
                ..
            } => Some(plan_tab_group_export(vec![(
                note_path.clone(),
                title.clone(),
                raw_markdown.clone(),
            )])),
            Self::Folder { folder, .. } => plan_folder_export_cancellable(
                folder,
                include_subfolders,
                include_unlisted,
                open_drafts,
                excluded,
                cancel,
                scanned,
            ),
            Self::Subpages {
                folder,
                note_path,
                note_name,
                ..
            } => plan_subpages_export_cancellable(
                folder,
                note_path,
                note_name,
                include_subfolders,
                open_drafts,
                excluded,
                cancel,
                scanned,
            ),
            Self::TabGroup { tabs, .. } => Some(plan_tab_group_export(tabs.clone())),
            Self::LibraryPicker {
                roots, open_tabs, ..
            } => plan_library_picker_cancellable(
                roots,
                open_tabs,
                open_drafts,
                excluded,
                cancel,
                scanned,
            ),
        }
    }

    pub(super) fn default_dir(&self) -> PathBuf {
        match self {
            Self::SingleNote { note_path, .. } => note_path
                .as_deref()
                .filter(|p| !p.as_os_str().is_empty())
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(crate::appshell::plain_path)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
            Self::Folder { folder, .. } => folder
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(folder)
                .to_path_buf(),
            Self::Subpages { folder, .. } => folder.clone(),
            Self::TabGroup { tabs, .. } => tabs
                .iter()
                .find_map(|(p, _, _)| p.as_deref().and_then(Path::parent))
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
            Self::LibraryPicker {
                roots, open_tabs, ..
            } => roots
                .first()
                .and_then(|r| {
                    r.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .or(Some(r))
                })
                .map(Path::to_path_buf)
                .or_else(|| {
                    open_tabs
                        .iter()
                        .find_map(|(p, _, _)| p.as_deref().and_then(Path::parent))
                        .map(Path::to_path_buf)
                })
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
        }
    }

    pub(super) fn base_root(&self) -> Option<&Path> {
        match self {
            Self::SingleNote { note_path, .. } => note_path
                .as_deref()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty()),
            Self::Folder { folder, .. } | Self::Subpages { folder, .. } => Some(folder.as_path()),
            Self::LibraryPicker { roots, .. } if roots.len() == 1 => Some(roots[0].as_path()),
            Self::TabGroup { .. } | Self::LibraryPicker { .. } => None,
        }
    }
}

pub(super) struct PlanningState {
    pub scanned: Arc<AtomicUsize>,
    pub cancel: Arc<AtomicBool>,
    pub _task: Task<()>,
}

impl Drop for PlanningState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) struct RunningExport {
    pub done: Arc<AtomicUsize>,
    pub total: usize,
    pub cancel: Arc<AtomicBool>,
    pub cancelling: bool,
    pub _task: Task<()>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FolderCheckState {
    pub all_checked: bool,
    pub partial: bool,
}

#[derive(Default)]
pub(super) struct PickerCheckCache {
    pub folder_states: Vec<FolderCheckState>,
    pub selected_notes: usize,
    pub total_notes: usize,
    pub est_bytes: u64,
    pub all_visible_checked: bool,
}

pub(super) fn rebuild_picker_cache(
    items: &[PlanItem],
    checked: &[bool],
    visible_rows: &[usize],
    filter_active: bool,
) -> PickerCheckCache {
    let mut folder_totals = vec![0usize; items.len()];
    let mut folder_ticked = vec![0usize; items.len()];
    let mut active_folders: Vec<(usize, usize)> = Vec::new();
    let vis_mask = if filter_active {
        let mut mask = vec![false; items.len()];
        for &ix in visible_rows {
            if let Some(slot) = mask.get_mut(ix) {
                *slot = true;
            }
        }
        mask
    } else {
        Vec::new()
    };

    let mut selected_notes = 0usize;
    let mut total_notes = 0usize;
    let mut est_bytes = 0u64;

    for (ix, item) in items.iter().enumerate() {
        let depth = match item {
            PlanItem::Folder(f) => f.depth,
            PlanItem::Note(n) => n.depth,
        };
        while active_folders.last().is_some_and(|&(_, d)| d >= depth) {
            active_folders.pop();
        }
        match item {
            PlanItem::Folder(_) => {
                active_folders.push((ix, depth));
            }
            PlanItem::Note(n) => {
                let is_checked = checked.get(ix).copied().unwrap_or(false);
                total_notes += 1;
                if is_checked {
                    selected_notes += 1;
                    est_bytes = est_bytes.saturating_add(n.est_bytes);
                }
                let is_vis = !filter_active || vis_mask.get(ix).copied().unwrap_or(false);
                if is_vis {
                    for &(fix, _) in &active_folders {
                        folder_totals[fix] += 1;
                        if is_checked {
                            folder_ticked[fix] += 1;
                        }
                    }
                }
            }
        }
    }

    let folder_states = (0..items.len())
        .map(|ix| {
            let total = folder_totals[ix];
            let ticked = folder_ticked[ix];
            if total == 0 {
                FolderCheckState::default()
            } else {
                FolderCheckState {
                    all_checked: ticked == total,
                    partial: ticked > 0 && ticked < total,
                }
            }
        })
        .collect();

    let mut saw_vis_note = false;
    let mut all_visible_checked = true;
    for &ix in visible_rows {
        if matches!(items.get(ix), Some(PlanItem::Note(_))) {
            saw_vis_note = true;
            if !checked.get(ix).copied().unwrap_or(false) {
                all_visible_checked = false;
                break;
            }
        }
    }

    PickerCheckCache {
        folder_states,
        selected_notes,
        total_notes,
        est_bytes,
        all_visible_checked: saw_vis_note && all_visible_checked,
    }
}

fn project_export_rows(items: &[PlanItem], visible_rows: &[usize]) -> Vec<HierarchyRow> {
    visible_rows
        .iter()
        .filter_map(|&ix| {
            let k = ix.to_string();
            Some(match items.get(ix)? {
                PlanItem::Folder(f) => HierarchyRow::node(k.clone(), k.clone(), f.depth, Disclosure::Open, Some(k), RowRole::Group),
                PlanItem::Note(n) => HierarchyRow::meta(k.clone(), k, n.depth, RowRole::Item),
            })
        })
        .collect()
}

pub(crate) struct MultiExportDialog {
    pub(crate) source: MultiExportSource,
    pub(crate) title: String,
    pub(crate) format: MultiExportFormat,
    pub(crate) pdf_available: bool,
    pub(crate) include_subfolders: bool,
    pub(crate) include_unlisted: bool,
    pub(crate) show_subfolders_toggle: bool,
    pub(crate) include_toc: bool,
    pub(crate) interactive_folds: bool,
    pub(crate) pdf_expand_folds: bool,
    pub(crate) single_file: bool,
    pub(crate) paged_html: bool,
    pub(crate) as_zip: bool,
    pub(crate) page_breaks: bool,
    pub(crate) advanced_open: bool,
    pub(crate) theme_pref: ExportThemePref,
    pub(crate) paper_size: PaperSize,
    pub(crate) open_dropdown: Option<AdvancedDropdown>,
    pub(crate) dropdown_highlight: usize,
    pub(crate) kb_focus: Option<MultiExportFocus>,
    reveal_focus: bool,
    pub(super) theme_select_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) paper_select_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) active_info: Option<ExportInfoTip>,
    pub(super) info_hover: bool,
    pub(super) folds_info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) single_file_info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) paged_info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) info_timer: Option<Task<()>>,
    pub(crate) search_input: Option<Entity<FindInput>>,
    pub(crate) search_query: String,
    pub(crate) checked: Vec<bool>,
    pub(crate) visible_rows: Vec<usize>,
    pub(super) hierarchy: HierarchyList,
    pub(crate) list_cursor: Option<usize>,
    pub(crate) plan: MultiExportPlan,
    pub(super) picker_cache: PickerCheckCache,
    pub(super) scroll: UniformListScrollHandle,
    pub(crate) focus: DialogFocus,
    pub(super) open_drafts: HashMap<String, String>,
    pub(super) live_drafts: HashMap<String, String>,
    /// Open notes' folded section headings, by `path_key`.
    pub(super) live_folds: HashMap<String, HashSet<usize>>,
    pub(super) open_note_paths: Vec<PathBuf>,
    pub(super) library_roots: Vec<PathBuf>,
    pub(super) image_grants: Arc<ImageGrants>,
    pub(super) settings: Settings,
    pub(super) settings_path: PathBuf,
    pub(super) dpr: f32,
    pub(super) prompting: bool,
    pub(super) planning: Option<PlanningState>,
    pub(super) plan_gen: u64,
    pub(super) plan_dirty: bool,
    pub(super) running: Option<RunningExport>,
    pub(super) on_close: Rc<dyn Fn(Option<String>, &mut Window, &mut App)>,
    pub(super) on_switch_multi: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

impl MultiExportDialog {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        source: MultiExportSource,
        open_drafts: HashMap<String, String>,
        live_drafts: HashMap<String, String>,
        live_folds: HashMap<String, HashSet<usize>>,
        open_note_paths: Vec<PathBuf>,
        library_roots: Vec<PathBuf>,
        image_grants: Arc<ImageGrants>,
        settings: Settings,
        settings_path: PathBuf,
        dpr: f32,
        on_close: Rc<dyn Fn(Option<String>, &mut Window, &mut App)>,
        on_switch_multi: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = source.title();
        let pdf_available = find_chromium().is_some();
        let format = MultiExportFormat::from_pref(settings.export_format, pdf_available);
        let include_subfolders = settings.export_include_subfolders;
        let include_unlisted = settings.export_include_unlisted;
        let include_toc = settings.export_toc;
        let interactive_folds = settings.export_interactive_folds;
        let pdf_expand_folds = settings.export_pdf_expand_folds;
        let single_file = settings.export_single_file;
        let paged_html = settings.export_paged_html;
        let as_zip = settings.export_as_zip;
        let page_breaks = settings.export_page_breaks;
        let theme_pref = settings.export_theme;
        let paper_size = settings.export_paper_size;

        let plan = match &source {
            MultiExportSource::SingleNote {
                note_path,
                title,
                raw_markdown,
                ..
            } => plan_tab_group_export(vec![(
                note_path.clone(),
                title.clone(),
                raw_markdown.clone(),
            )]),
            MultiExportSource::TabGroup { tabs, .. } => plan_tab_group_export(tabs.clone()),
            MultiExportSource::LibraryPicker {
                roots, open_tabs, ..
            } if roots.is_empty() => plan_tab_group_export(open_tabs.clone()),
            MultiExportSource::Folder { .. }
            | MultiExportSource::Subpages { .. }
            | MultiExportSource::LibraryPicker { .. } => MultiExportPlan::default(),
        };
        let show_subfolders_toggle = matches!(source, MultiExportSource::Folder { .. });
        let needs_async_plan = matches!(
            source,
            MultiExportSource::Folder { .. } | MultiExportSource::Subpages { .. }
        ) || matches!(&source, MultiExportSource::LibraryPicker { roots, .. } if !roots.is_empty());

        let search_input = matches!(source, MultiExportSource::LibraryPicker { .. }).then(|| {
            let weak = cx.weak_entity();
            cx.new(|cx| {
                FindInput::new_search(
                    "multi-export-search",
                    "TreeInput",
                    t("搜索笔记或文件夹…"),
                    true,
                    move |ev, window, cx| {
                        let _ = weak.update(cx, |dlg, cx| dlg.on_search_input_event(ev, window, cx));
                    },
                    cx,
                )
            })
        });

        let mut dlg = Self {
            source,
            title,
            format,
            pdf_available,
            include_subfolders,
            include_unlisted,
            show_subfolders_toggle,
            include_toc,
            interactive_folds,
            pdf_expand_folds,
            single_file,
            paged_html,
            as_zip,
            page_breaks,
            advanced_open: false,
            theme_pref,
            paper_size,
            open_dropdown: None,
            dropdown_highlight: 0,
            kb_focus: None,
            reveal_focus: false,
            theme_select_bounds: Rc::new(Cell::new(None)),
            paper_select_bounds: Rc::new(Cell::new(None)),
            active_info: None,
            info_hover: false,
            folds_info_bounds: Rc::new(Cell::new(None)),
            single_file_info_bounds: Rc::new(Cell::new(None)),
            paged_info_bounds: Rc::new(Cell::new(None)),
            info_timer: None,
            search_input,
            search_query: String::new(),
            checked: Vec::new(),
            visible_rows: Vec::new(),
            hierarchy: HierarchyList::default(),
            list_cursor: None,
            plan,
            picker_cache: PickerCheckCache::default(),
            scroll: UniformListScrollHandle::new(),
            focus: DialogFocus::new(cx),
            open_drafts,
            live_drafts,
            live_folds,
            open_note_paths,
            library_roots,
            image_grants,
            settings,
            settings_path,
            dpr,
            prompting: false,
            planning: None,
            plan_gen: 0,
            plan_dirty: false,
            running: None,
            on_close,
            on_switch_multi,
        };
        if !needs_async_plan {
            dlg.init_picker_selection();
        } else {
            dlg.start_plan(cx);
        }
        dlg
    }

    pub(crate) fn is_single(&self) -> bool {
        matches!(self.source, MultiExportSource::SingleNote { .. })
    }

    pub(crate) fn can_switch_to_multi(&self) -> bool {
        matches!(
            self.source,
            MultiExportSource::SingleNote {
                can_pick_multi: true,
                ..
            }
        ) && self.on_switch_multi.is_some()
    }

    pub(crate) fn is_picker(&self) -> bool {
        matches!(self.source, MultiExportSource::LibraryPicker { .. })
    }

    pub(super) fn is_html_folder_mode(&self) -> bool {
        self.format == MultiExportFormat::Html && !self.single_file
    }

    pub(super) fn init_picker_selection(&mut self) {
        self.checked = vec![false; self.plan.items.len()];
        if let MultiExportSource::LibraryPicker {
            roots,
            initial_active,
            ..
        } = &self.source
        {
            if roots.is_empty() {
                for (ix, item) in self.plan.items.iter().enumerate() {
                    if matches!(item, PlanItem::Note(_)) {
                        self.checked[ix] = true;
                    }
                }
            } else if let Some(active) = initial_active {
                let target_key = path_key(active);
                for (ix, item) in self.plan.items.iter().enumerate() {
                    if let PlanItem::Note(n) = item
                        && n.path.as_deref().is_some_and(|p| path_key(p) == target_key)
                    {
                        self.checked[ix] = true;
                    }
                }
            }
        }
        self.refresh_visible_rows();
    }

    pub(super) fn refresh_picker_cache(&mut self) {
        self.picker_cache = rebuild_picker_cache(
            &self.plan.items,
            &self.checked,
            &self.visible_rows,
            !self.search_query.trim().is_empty(),
        );
    }

    pub(super) fn refresh_visible_rows(&mut self) {
        self.visible_rows = visible_picker_indices(&self.plan.items, &self.search_query);
        self.hierarchy = HierarchyList::uniform(
            self.scroll.clone(),
            project_export_rows(&self.plan.items, &self.visible_rows),
        );
        let len = self.hierarchy.len();
        self.list_cursor = (len > 0).then(|| self.list_cursor.map_or(0, |c| c.min(len - 1)));
        self.hierarchy.scroll_to_top();
        self.refresh_picker_cache();
    }

    pub(crate) fn picker_stats(&self) -> (usize, usize, u64) {
        (
            self.picker_cache.selected_notes,
            self.picker_cache.total_notes,
            self.picker_cache.est_bytes,
        )
    }

    pub(super) fn effective_counts(&self) -> (usize, u64) {
        if self.is_single() {
            let bytes = match &self.source {
                MultiExportSource::SingleNote { raw_markdown, .. } => raw_markdown.len() as u64,
                _ => self.plan.estimated_bytes,
            };
            (1, bytes)
        } else if self.is_picker() {
            let (sel, _, est) = self.picker_stats();
            (sel, est)
        } else {
            (self.plan.note_count, self.plan.estimated_bytes)
        }
    }

    pub(super) fn effective_plan(&self) -> MultiExportPlan {
        if self.is_picker() {
            filter_plan_by_checked(&self.plan, &self.checked)
        } else {
            self.plan.clone()
        }
    }

    pub(super) fn folder_check_state(&self, folder_ix: usize) -> (bool, bool) {
        let st = self
            .picker_cache
            .folder_states
            .get(folder_ix)
            .copied()
            .unwrap_or_default();
        (st.all_checked, st.partial)
    }

    pub(crate) fn toggle_picker_row(&mut self, item_ix: usize) {
        match self.plan.items.get(item_ix) {
            Some(PlanItem::Note(_)) => {
                if let Some(c) = self.checked.get_mut(item_ix) {
                    *c = !*c;
                }
            }
            Some(PlanItem::Folder(_)) => {
                let (all_on, _) = self.folder_check_state(item_ix);
                let next = !all_on;
                let filter_active = !self.search_query.trim().is_empty();
                for nix in folder_descendant_notes(&self.plan.items, item_ix) {
                    if filter_active && self.visible_rows.binary_search(&nix).is_err() {
                        continue;
                    }
                    if let Some(c) = self.checked.get_mut(nix) {
                        *c = next;
                    }
                }
            }
            None => {}
        }
        self.refresh_picker_cache();
        self.sanitize_focus();
    }

    pub(super) fn all_visible_checked(&self) -> bool {
        self.picker_cache.all_visible_checked
    }

    pub(crate) fn toggle_select_all_visible(&mut self) {
        let next = !self.all_visible_checked();
        for &ix in &self.visible_rows {
            if matches!(self.plan.items.get(ix), Some(PlanItem::Note(_)))
                && let Some(c) = self.checked.get_mut(ix)
            {
                *c = next;
            }
        }
        self.refresh_picker_cache();
        self.sanitize_focus();
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn set_search_query_for_script(&mut self, query: &str, cx: &mut Context<Self>) {
        self.search_query = query.to_string();
        if let Some(input) = &self.search_input {
            input.update(cx, |inp, cx| inp.set_text(query, cx));
        }
        self.refresh_visible_rows();
        self.sanitize_focus();
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn select_picker_for_script(&mut self, mode: &str) -> Result<(), String> {
        match mode {
            "all" => {
                for &ix in &self.visible_rows {
                    if matches!(self.plan.items.get(ix), Some(PlanItem::Note(_)))
                        && let Some(c) = self.checked.get_mut(ix)
                    {
                        *c = true;
                    }
                }
                self.refresh_picker_cache();
            }
            "none" => {
                for c in &mut self.checked {
                    *c = false;
                }
                self.refresh_picker_cache();
            }
            _ => {
                let vis_pos: usize = mode
                    .parse()
                    .map_err(|_| format!("invalid select target {mode:?}"))?;
                let &item_ix = self
                    .visible_rows
                    .get(vis_pos)
                    .ok_or_else(|| format!("picker row {vis_pos} out of range"))?;
                self.toggle_picker_row(item_ix);
            }
        }
        self.sanitize_focus();
        Ok(())
    }

    fn on_search_input_event(
        &mut self,
        ev: SearchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            SearchEvent::Query(q) => {
                self.search_query = q;
                self.refresh_visible_rows();
                self.sanitize_focus();
                cx.notify();
            }
            SearchEvent::Cleared => {
                self.search_query.clear();
                self.refresh_visible_rows();
                self.sanitize_focus();
                cx.notify();
            }
            SearchEvent::Tab => {
                window.focus(&self.focus.handle, cx);
                self.kb_focus = Some(MultiExportFocus::Search);
                self.step_focus(false, Some(window), cx);
                cx.notify();
            }
            SearchEvent::Submit(_) => {
                window.focus(&self.focus.handle, cx);
                self.prompt_and_start(window, cx);
            }
            SearchEvent::Cancel => {
                window.focus(&self.focus.handle, cx);
                self.cancel_or_close(window, cx);
            }
            SearchEvent::StepList(_) => {}
        }
    }

    pub(super) fn start_plan(&mut self, cx: &mut Context<Self>) {
        if let MultiExportSource::TabGroup { tabs, .. } = &self.source {
            self.planning = None;
            self.plan_dirty = false;
            self.plan = plan_tab_group_export(tabs.clone());
            self.refresh_visible_rows();
            return;
        }
        if matches!(self.source, MultiExportSource::SingleNote { .. }) {
            self.planning = None;
            self.plan_dirty = false;
            return;
        }
        self.planning = None;
        self.plan_dirty = false;
        self.plan_gen = self.plan_gen.wrapping_add(1);
        let generation = self.plan_gen;
        self.plan = MultiExportPlan::default();
        self.hierarchy = HierarchyList::default();

        let source = self.source.clone();
        let include_subfolders = self.include_subfolders;
        let include_unlisted = self.include_unlisted;
        let open_drafts = self.open_drafts.clone();
        let excluded = self.settings.search_exclude.clone();

        let scanned = Arc::new(AtomicUsize::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome: Arc<Mutex<Option<Option<MultiExportPlan>>>> = Arc::new(Mutex::new(None));

        let bg_scanned = scanned.clone();
        let bg_cancel = cancel.clone();
        let bg_outcome = outcome.clone();
        cx.background_executor()
            .spawn(async move {
                let res = source.plan_cancellable(
                    include_subfolders,
                    include_unlisted,
                    &open_drafts,
                    &excluded,
                    Some(&bg_cancel),
                    Some(&bg_scanned),
                );
                if let Ok(mut slot) = bg_outcome.lock() {
                    *slot = Some(res);
                }
            })
            .detach();

        let poll_scanned = scanned.clone();
        let poll_cancel = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut last = 0usize;
            loop {
                cx.background_executor().timer(motion::FAST / 4).await;
                if poll_cancel.load(Ordering::Relaxed) {
                    break;
                }
                let finished = outcome.lock().ok().and_then(|mut g| g.take());
                if let Some(plan_opt) = finished {
                    let _ = this.update(cx, |dlg, cx| {
                        if dlg.plan_gen != generation {
                            return;
                        }
                        dlg.planning = None;
                        if let Some(plan) = plan_opt {
                            if matches!(dlg.source, MultiExportSource::Subpages { .. })
                                && dlg.include_subfolders
                            {
                                dlg.show_subfolders_toggle = plan
                                    .items
                                    .iter()
                                    .any(|it| matches!(it, PlanItem::Folder(_)));
                            }
                            dlg.plan = plan;
                        }
                        dlg.init_picker_selection();
                        dlg.sanitize_focus();
                        cx.notify();
                    });
                    break;
                }
                let cur = poll_scanned.load(Ordering::Relaxed);
                if cur != last {
                    last = cur;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
        });

        self.planning = Some(PlanningState {
            scanned,
            cancel,
            _task: task,
        });
    }

    pub(super) fn rebuild_plan(&mut self) {
        if let MultiExportSource::TabGroup { tabs, .. } = &self.source {
            self.plan = plan_tab_group_export(tabs.clone());
            self.refresh_visible_rows();
            self.plan_dirty = false;
        } else if matches!(self.source, MultiExportSource::SingleNote { .. }) {
            self.plan_dirty = false;
        } else {
            self.planning = None;
            self.plan = MultiExportPlan::default();
            self.hierarchy = HierarchyList::default();
            self.plan_dirty = true;
        }
    }

    pub(crate) fn set_format(&mut self, fmt: MultiExportFormat) {
        if fmt == MultiExportFormat::Pdf && !self.pdf_available {
            return;
        }
        self.format = fmt;
        self.open_dropdown = None;
        self.dismiss_info();
        self.sanitize_focus();
    }

    pub(super) fn format_choices(&self) -> Vec<(MultiExportFormat, &'static str)> {
        let mut opts = Vec::with_capacity(2);
        opts.push((MultiExportFormat::Html, "HTML"));
        if self.pdf_available {
            opts.push((MultiExportFormat::Pdf, "PDF"));
        }
        opts
    }

    pub(crate) fn set_advanced_open(&mut self, open: bool) {
        if self.advanced_open != open {
            self.advanced_open = open;
            if !open {
                self.open_dropdown = None;
            }
            self.sanitize_focus();
        }
    }

    pub(crate) fn set_theme_pref(&mut self, pref: ExportThemePref) {
        self.theme_pref = pref;
        self.open_dropdown = None;
    }

    pub(crate) fn set_paper_size(&mut self, size: PaperSize) {
        self.paper_size = size;
        self.open_dropdown = None;
    }

    pub(super) fn focus_order(&self) -> Vec<MultiExportFocus> {
        let busy = self.running.is_some() || self.is_planning();
        let cancelling = self.running.as_ref().is_some_and(|r| r.cancelling);
        compute_focus_order(FocusOrderParams {
            is_single: self.is_single(),
            can_switch_multi: self.can_switch_to_multi(),
            is_folder: matches!(self.source, MultiExportSource::Folder { .. }),
            is_picker: self.is_picker(),
            has_visible_rows: !self.visible_rows.is_empty(),
            show_subfolders: self.show_subfolders_toggle,
            has_index: self.plan.has_index,
            unlisted_count: self.plan.unlisted_count,
            format: self.format,
            single_file: self.single_file,
            advanced_open: self.advanced_open,
            can_export: self.can_export(),
            busy,
            prompting: self.prompting,
            cancelling,
        })
    }

    pub(super) fn sanitize_focus(&mut self) {
        if let Some(cur) = self.kb_focus
            && !self.focus_order().contains(&cur)
        {
            self.kb_focus = None;
        }
    }

    pub(super) fn focus_info_tip(focus: Option<MultiExportFocus>) -> Option<ExportInfoTip> {
        match focus {
            Some(MultiExportFocus::FoldsInfo) => Some(ExportInfoTip::Folds),
            Some(MultiExportFocus::SingleFileInfo) => Some(ExportInfoTip::SingleFile),
            Some(MultiExportFocus::PagedInfo) => Some(ExportInfoTip::Paged),
            _ => None,
        }
    }

    pub(super) fn step_focus(&mut self, back: bool, window: Option<&mut Window>, cx: &mut App) {
        self.open_dropdown = None;
        let prev = self.kb_focus;
        let order = self.focus_order();
        self.kb_focus = step_focus_target(&order, self.kb_focus, back);
        self.reveal_focus = true;
        if self.kb_focus == Some(MultiExportFocus::Checklist) && let Some(ix) = self.list_cursor {
            self.hierarchy.reveal_index(ix);
        }
        if let Some(tip) = Self::focus_info_tip(self.kb_focus) {
            self.info_timer = None;
            self.info_hover = false;
            self.active_info = Some(tip);
        } else if Self::focus_info_tip(prev).is_some() {
            self.dismiss_info();
        }
        if let Some(w) = window {
            if self.kb_focus == Some(MultiExportFocus::Search)
                && let Some(input) = &self.search_input
            {
                let fh = input.read(cx).focus_handle(cx);
                w.focus(&fh, cx);
            } else {
                w.focus(&self.focus.handle, cx);
            }
        }
    }

    pub(super) fn step_list_cursor(&mut self, delta: isize) -> bool {
        self.move_list_cursor(ListStep::By(delta))
    }

    pub(super) fn set_list_edge(&mut self, last: bool) -> bool {
        self.move_list_cursor(ListStep::Edge(last))
    }

    fn move_list_cursor(&mut self, step: ListStep) -> bool {
        if !self.is_picker() {
            return false;
        }
        let Some(next) = self.hierarchy.step_and_reveal(Some(self.list_cursor.unwrap_or(0)), step, ListEdge::Wrap) else {
            return false;
        };
        self.list_cursor = Some(next);
        self.reveal_focus = true;
        true
    }

    pub(super) fn open_advanced_dropdown(&mut self, kind: AdvancedDropdown) {
        if self.running.is_some() || self.prompting || self.is_planning() {
            return;
        }
        self.dismiss_info();
        self.dropdown_highlight = match kind {
            AdvancedDropdown::Theme => ExportThemePref::ALL
                .iter()
                .position(|&t| t == self.theme_pref)
                .unwrap_or(0),
            AdvancedDropdown::PaperSize => PAPER_SIZES
                .iter()
                .position(|&s| s == self.paper_size)
                .unwrap_or(0),
        };
        self.open_dropdown = Some(kind);
    }

    pub(super) fn step_choice_or_dropdown(&mut self, delta: isize) -> bool {
        if self.running.is_some() || self.prompting || self.is_planning() {
            return false;
        }
        self.reveal_focus = true;
        if let Some(dd) = self.open_dropdown {
            let len = match dd {
                AdvancedDropdown::Theme => ExportThemePref::ALL.len(),
                AdvancedDropdown::PaperSize => PAPER_SIZES.len(),
            };
            self.dropdown_highlight = step_choice_index(len, self.dropdown_highlight, delta);
            return true;
        }
        match self.kb_focus {
            Some(MultiExportFocus::Format) => {
                let opts = self.format_choices();
                if opts.len() > 1 {
                    let cur = opts.iter().position(|(f, _)| *f == self.format).unwrap_or(0);
                    let next = step_choice_index(opts.len(), cur, delta);
                    self.set_format(opts[next].0);
                    return true;
                }
                false
            }
            Some(MultiExportFocus::Theme) => {
                let cur = ExportThemePref::ALL
                    .iter()
                    .position(|&t| t == self.theme_pref)
                    .unwrap_or(0);
                let next = step_choice_index(ExportThemePref::ALL.len(), cur, delta);
                self.set_theme_pref(ExportThemePref::ALL[next]);
                true
            }
            Some(MultiExportFocus::PaperSize) => {
                let cur = PAPER_SIZES
                    .iter()
                    .position(|&s| s == self.paper_size)
                    .unwrap_or(0);
                let next = step_choice_index(PAPER_SIZES.len(), cur, delta);
                self.set_paper_size(PAPER_SIZES[next]);
                true
            }
            _ => false,
        }
    }

    pub(super) fn set_choice_edge(&mut self, last: bool) -> bool {
        if self.running.is_some() || self.prompting || self.is_planning() {
            return false;
        }
        self.reveal_focus = true;
        if let Some(dd) = self.open_dropdown {
            let len = match dd {
                AdvancedDropdown::Theme => ExportThemePref::ALL.len(),
                AdvancedDropdown::PaperSize => PAPER_SIZES.len(),
            };
            self.dropdown_highlight =
                step_list_cursor(None, ListStep::Edge(last), len, |_| true, ListEdge::Wrap).unwrap_or(0);
            return true;
        }
        match self.kb_focus {
            Some(MultiExportFocus::Format) => {
                let opts = self.format_choices();
                if let Some(&(fmt, _)) = if last { opts.last() } else { opts.first() } {
                    self.set_format(fmt);
                    return true;
                }
                false
            }
            Some(MultiExportFocus::Theme) => {
                let ix = if last { ExportThemePref::ALL.len() - 1 } else { 0 };
                self.set_theme_pref(ExportThemePref::ALL[ix]);
                true
            }
            Some(MultiExportFocus::PaperSize) => {
                let ix = if last { PAPER_SIZES.len() - 1 } else { 0 };
                self.set_paper_size(PAPER_SIZES[ix]);
                true
            }
            _ => false,
        }
    }

    pub(super) fn commit_dropdown_highlight(&mut self) {
        let Some(dd) = self.open_dropdown else {
            return;
        };
        match dd {
            AdvancedDropdown::Theme => {
                if let Some(&pref) = ExportThemePref::ALL.get(self.dropdown_highlight) {
                    self.set_theme_pref(pref);
                } else {
                    self.open_dropdown = None;
                }
            }
            AdvancedDropdown::PaperSize => {
                if let Some(&sz) = PAPER_SIZES.get(self.dropdown_highlight) {
                    self.set_paper_size(sz);
                } else {
                    self.open_dropdown = None;
                }
            }
        }
    }

    pub(super) fn toggle_focused_control(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.running.is_some() || self.prompting || self.is_planning() {
            return false;
        }
        match self.kb_focus {
            Some(MultiExportFocus::SwitchToMulti) if self.can_switch_to_multi() => {
                if let Some(cb) = self.on_switch_multi.clone() {
                    cb(window, cx);
                    return true;
                }
                false
            }
            Some(MultiExportFocus::Format) => self.step_choice_or_dropdown(1),
            Some(MultiExportFocus::Subfolders) if self.show_subfolders_toggle => {
                self.set_include_subfolders(!self.include_subfolders);
                true
            }
            Some(MultiExportFocus::Unlisted)
                if matches!(self.source, MultiExportSource::Folder { .. })
                    && self.plan.has_index
                    && self.plan.unlisted_count > 0 =>
            {
                self.set_include_unlisted(!self.include_unlisted);
                true
            }
            Some(MultiExportFocus::Toc) if self.format == MultiExportFormat::Html => {
                self.set_include_toc(!self.include_toc);
                true
            }
            Some(MultiExportFocus::Folds) => {
                match self.format {
                    MultiExportFormat::Html => self.set_interactive_folds(!self.interactive_folds),
                    MultiExportFormat::Pdf => self.set_pdf_expand_folds(!self.pdf_expand_folds),
                }
                true
            }
            Some(MultiExportFocus::FoldsInfo) => {
                self.toggle_info_tip(ExportInfoTip::Folds);
                true
            }
            Some(MultiExportFocus::SingleFile) if self.format == MultiExportFormat::Html => {
                self.set_single_file(!self.single_file);
                true
            }
            Some(MultiExportFocus::SingleFileInfo) if self.format == MultiExportFormat::Html => {
                self.toggle_info_tip(ExportInfoTip::SingleFile);
                true
            }
            Some(MultiExportFocus::Paged)
                if self.format == MultiExportFormat::Html && !self.is_single() && self.single_file =>
            {
                self.set_paged_html(!self.paged_html);
                true
            }
            Some(MultiExportFocus::PagedInfo)
                if self.format == MultiExportFormat::Html && !self.is_single() =>
            {
                self.toggle_info_tip(ExportInfoTip::Paged);
                true
            }
            Some(MultiExportFocus::Zip)
                if self.format == MultiExportFormat::Html && !self.single_file =>
            {
                self.set_as_zip(!self.as_zip);
                true
            }
            Some(MultiExportFocus::PageBreaks)
                if self.format == MultiExportFormat::Pdf && !self.is_single() =>
            {
                self.set_page_breaks(!self.page_breaks);
                true
            }
            Some(MultiExportFocus::AdvancedToggle) => {
                self.set_advanced_open(!self.advanced_open);
                true
            }
            Some(MultiExportFocus::Theme) if self.advanced_open => {
                self.open_advanced_dropdown(AdvancedDropdown::Theme);
                true
            }
            Some(MultiExportFocus::PaperSize) if self.advanced_open => {
                self.open_advanced_dropdown(AdvancedDropdown::PaperSize);
                true
            }
            Some(MultiExportFocus::SelectAll) if self.is_picker() => {
                self.toggle_select_all_visible();
                true
            }
            Some(MultiExportFocus::Checklist) if self.is_picker() => {
                if let Some(cur) = self.list_cursor
                    && let Some(&item_ix) = self.visible_rows.get(cur)
                {
                    self.toggle_picker_row(item_ix);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    pub(super) fn step_footer_lr(&mut self, right: bool) -> bool {
        let Some(cur) = self.kb_focus else {
            return false;
        };
        if !matches!(cur, MultiExportFocus::Cancel | MultiExportFocus::Export) {
            return false;
        }
        let order = self.focus_order();
        let next = switch_footer_button(&order, cur, right);
        if next != cur {
            self.kb_focus = Some(next);
            true
        } else {
            false
        }
    }

    pub(crate) fn set_include_subfolders(&mut self, on: bool) {
        if self.include_subfolders != on {
            self.include_subfolders = on;
            self.rebuild_plan();
        }
    }

    pub(crate) fn set_include_unlisted(&mut self, on: bool) {
        if self.include_unlisted != on {
            self.include_unlisted = on;
            self.rebuild_plan();
        }
    }

    pub(crate) fn set_page_breaks(&mut self, on: bool) {
        self.page_breaks = on;
    }

    pub(crate) fn set_include_toc(&mut self, on: bool) {
        self.include_toc = on;
    }

    pub(crate) fn set_interactive_folds(&mut self, on: bool) {
        self.interactive_folds = on;
    }

    pub(crate) fn set_pdf_expand_folds(&mut self, on: bool) {
        self.pdf_expand_folds = on;
    }

    pub(crate) fn set_single_file(&mut self, on: bool) {
        self.single_file = on;
        self.sanitize_focus();
    }

    pub(crate) fn set_paged_html(&mut self, on: bool) {
        self.paged_html = on;
    }

    pub(crate) fn set_as_zip(&mut self, on: bool) {
        self.as_zip = on;
    }

    pub(super) fn dismiss_info(&mut self) {
        self.active_info = None;
        self.info_hover = false;
        self.info_timer = None;
    }

    pub(super) fn toggle_info_tip(&mut self, tip: ExportInfoTip) {
        self.info_timer = None;
        if self.active_info == Some(tip) && !self.info_hover {
            self.active_info = None;
        } else {
            self.active_info = Some(tip);
        }
        self.info_hover = false;
    }

    pub(super) fn on_info_hover(&mut self, tip: ExportInfoTip, hovered: bool, cx: &mut Context<Self>) {
        self.info_timer = None;
        if hovered {
            if self.active_info == Some(tip) {
                return;
            }
            let delay = Duration::from_millis(motion::INFO_TOOLTIP_HOVER_MS);
            self.info_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |dlg, cx| {
                    dlg.info_timer = None;
                    dlg.active_info = Some(tip);
                    dlg.info_hover = true;
                    cx.notify();
                });
            }));
        } else if self.info_hover && self.active_info == Some(tip) {
            self.active_info = None;
            self.info_hover = false;
            cx.notify();
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn set_paged_info_for_script(&mut self, open: bool) {
        self.info_timer = None;
        self.info_hover = false;
        self.active_info = open.then_some(ExportInfoTip::Paged);
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn is_planning(&self) -> bool {
        self.planning.is_some() || self.plan_dirty
    }

    #[cfg(feature = "shot")]
    pub(crate) fn list_bounds(&self) -> Bounds<Pixels> {
        self.scroll.0.borrow().base_handle.bounds()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn cancel_for_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_or_close(window, cx);
    }
}
