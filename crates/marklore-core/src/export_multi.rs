//! Multi-note export planning and single-file HTML assembly (`marklore-core`, no GUI).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pulldown_cmark::{Event, HeadingLevel, Tag};

use crate::backlinks::{MAX_BYTES as PLAN_INDEX_MAX_BYTES, MAX_DIRS, has_uri_scheme, is_environment, note_stem, path_key, percent_decode, skipped_name};
use crate::excluded::{excluded_keys, is_excluded_by_keys};
use crate::export::{
    CachedExportImage, CodeHighlighter, ExportAssets, ExportContext, ExportError, ExportOptions,
    FormulaRenderer, HeadingEntry, LinkAction, MAX_EXPORT_BYTES, MAX_IMAGES, PreparedExport,
    assemble_html_document, build_toc_with_title, escape_html, front_matter_length, html_too_large,
    heading_plain_text, is_anchor_only_inline,
    render_markdown_body, render_properties_card_with_title_mode, skip_event, split_tags_and_text,
    unmask, with_export_events,
};
use crate::slug::Slugger;

#[path = "export_folder.rs"]
mod export_folder;
#[path = "export_zip.rs"]
pub mod export_zip;
pub use export_folder::{
    FolderExportResult, MULTI_FOLDER_MAX_BYTES, MULTI_FOLDER_MAX_NOTES,
    dir_contains_markdown_notes, export_multi_html_folder_with_assets,
    export_multi_html_zip_with_assets,
};
use crate::i18n::{t, tf};
use crate::images::ImageGrants;
use crate::index_list::scan_index;
use crate::library::{link, name_order, read_text_capped, read_text_capped_limit};
use crate::properties::{PropKind, read_properties, split_frontmatter_block};
use crate::treeops::{find_index_file, is_index_name, is_markdown_path, parse_destination};

pub const MULTI_WARN_NOTES: usize = 50;
pub const MULTI_MAX_NOTES: usize = 200;
pub const MULTI_WARN_BYTES: usize = 32 * 1024 * 1024;
pub const MULTI_MAX_BYTES: usize = MAX_EXPORT_BYTES;
/// Maximum bytes read from a note header during export planning (64 KiB, 2,048x
/// below `MAX_NOTE_BYTES` = 128 MB): enough to parse YAML frontmatter and
/// distinguish a single leading H1 from multi-H1 notes without reading huge files.
pub const PLAN_TITLE_READ_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct PlannedNote {
    pub path: Option<PathBuf>,
    pub title: String,
    pub index_label: Option<String>,
    pub depth: usize,
    pub listed: bool,
    pub inline_markdown: Option<String>,
    /// This note's folded section headings (see `ExportOptions::folded_headings`).
    pub folded_headings: HashSet<usize>,
    pub est_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct PlannedFolder {
    pub path: PathBuf,
    pub title: String,
    pub depth: usize,
}

#[derive(Debug, Clone)]
pub enum PlanItem {
    Folder(PlannedFolder),
    Note(PlannedNote),
}

#[derive(Debug, Clone, Default)]
pub struct MultiExportPlan {
    pub items: Vec<PlanItem>,
    pub note_count: usize,
    pub has_index: bool,
    pub unlisted_count: usize,
    pub estimated_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct MultiExportOptions {
    pub title: String,
    pub page_breaks: bool,
    pub paged: bool,
    pub library_roots: Vec<PathBuf>,
    pub image_grants: ImageGrants,
    pub export: ExportOptions,
}

#[derive(Debug, Clone)]
pub struct MultiExportResult {
    pub html: String,
    pub warnings: Vec<String>,
    pub embedded_images: usize,
    pub unique_image_reads: usize,
    pub out_of_set_links: usize,
    pub note_count: usize,
    pub size_warning: bool,
}

fn draft_for_path<'a>(path: &Path, open_drafts: &'a HashMap<String, String>) -> Option<&'a str> {
    let key = path_key(path);
    if let Some(s) = open_drafts.get(&key) {
        return Some(s.as_str());
    }
    if let Ok(canon) = fs::canonicalize(path) {
        let ckey = path_key(&canon);
        if let Some(s) = open_drafts.get(&ckey) {
            return Some(s.as_str());
        }
    }
    None
}

pub(crate) fn read_text_with_draft(path: &Path, open_drafts: &HashMap<String, String>) -> Option<String> {
    if let Some(draft) = draft_for_path(path, open_drafts) {
        return Some(draft.to_string());
    }
    read_text_capped(path).ok()
}

pub(crate) fn require_note_text_with_draft(
    path: &Path,
    open_drafts: &HashMap<String, String>,
) -> Result<String, ExportError> {
    read_text_with_draft(path, open_drafts)
        .ok_or_else(|| ExportError::new(tf!("无法读取笔记：{}", crate::paths::display_path(path))))
}

fn note_fallback_name(path: &Path) -> Option<String> {
    crate::library::index_page_name(path, None).or_else(|| {
        path.file_name()
            .map(|n| note_stem(&n.to_string_lossy()))
            .filter(|s| !s.is_empty())
    })
}

fn read_index_text_with_draft(path: &Path, open_drafts: &HashMap<String, String>) -> Option<String> {
    if let Some(draft) = draft_for_path(path, open_drafts) {
        return Some(draft.to_string());
    }
    read_text_capped_limit(path, PLAN_INDEX_MAX_BYTES).ok()
}

/// Reads up to `max_bytes` from the start of `path` as UTF-8, trimming any
/// partial trailing multi-byte sequence when the read hits `max_bytes`.
pub fn read_note_head_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let limit = max_bytes.min(usize::MAX as u64);
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 == limit
        && let Err(err) = std::str::from_utf8(&bytes)
        && err.error_len().is_none()
    {
        bytes.truncate(err.valid_up_to());
    }
    String::from_utf8(bytes).ok()
}

fn frontmatter_title(yaml: &str) -> Option<String> {
    read_properties(yaml)
        .into_iter()
        .find(|f| {
            f.key.eq_ignore_ascii_case("title")
                && !matches!(f.kind, PropKind::List | PropKind::Bool | PropKind::Complex)
                && !f.text.trim().is_empty()
        })
        .map(|f| f.text.trim().to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoteTitleSource {
    LeadingH1(String),
    Frontmatter(String),
    Fallback(String),
}

impl NoteTitleSource {
    fn text(&self) -> &str {
        match self {
            Self::LeadingH1(s) | Self::Frontmatter(s) | Self::Fallback(s) => s,
        }
    }
}

fn leading_single_h1_plain(
    prep: &PreparedExport,
    events: &[(Event<'_>, std::ops::Range<usize>)],
) -> Option<String> {
    let mut h1_count = 0usize;
    let mut first_h1_range: Option<(usize, usize)> = None;
    let mut first_non_anchor_is_h1: Option<bool> = None;
    let mut depth = 0usize;
    let mut i = 0usize;

    while i < events.len() {
        let ev = &events[i].0;
        if depth == 0 {
            match ev {
                Event::Start(Tag::Heading { level, .. }) => {
                    let end = skip_event(events, i);
                    if *level == HeadingLevel::H1 {
                        h1_count += 1;
                        if first_h1_range.is_none() {
                            first_h1_range = Some((i + 1, end - 1));
                        }
                    }
                    if first_non_anchor_is_h1.is_none() {
                        first_non_anchor_is_h1 = Some(*level == HeadingLevel::H1);
                    }
                    i = end;
                    continue;
                }
                Event::Start(Tag::Paragraph) => {
                    let end = skip_event(events, i);
                    if first_non_anchor_is_h1.is_none() {
                        let is_anchor = is_anchor_only_events(&events[i + 1..end - 1]);
                        if !is_anchor {
                            first_non_anchor_is_h1 = Some(false);
                        }
                    }
                    i = end;
                    continue;
                }
                Event::Start(_) => {
                    if first_non_anchor_is_h1.is_none() {
                        first_non_anchor_is_h1 = Some(false);
                    }
                    depth += 1;
                }
                Event::Rule | Event::Html(_) | Event::DisplayMath(_) => {
                    if first_non_anchor_is_h1.is_none() {
                        first_non_anchor_is_h1 = Some(false);
                    }
                }
                _ => {}
            }
        } else {
            match ev {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        i += 1;
    }

    if h1_count == 1 && first_non_anchor_is_h1 == Some(true) {
        let (from, to) = first_h1_range?;
        let plain = heading_plain_text(&events[from..to], prep.marker, Some(&prep.math_tokens));
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn is_anchor_only_events(inner: &[(Event<'_>, std::ops::Range<usize>)]) -> bool {
    if inner.is_empty() {
        return false;
    }
    let mut joined = String::new();
    for (ev, _) in inner {
        match ev {
            Event::InlineHtml(h) => joined.push_str(h),
            Event::SoftBreak => {}
            Event::Text(t) if t.trim().is_empty() => {}
            _ => return false,
        }
    }
    is_anchor_only_inline(&joined)
}

fn resolve_note_title(
    fm_block: &str,
    leading_h1: Option<String>,
    index_label: Option<&str>,
    fallback_name: &str,
) -> NoteTitleSource {
    if let Some(h1) = leading_h1 {
        return NoteTitleSource::LeadingH1(h1);
    }
    if !fm_block.is_empty() {
        let parts = split_frontmatter_block(fm_block.trim_end_matches(['\r', '\n']));
        if let Some(fm) = frontmatter_title(parts.yaml) {
            return NoteTitleSource::Frontmatter(fm);
        }
    }
    if let Some(lbl) = index_label.map(str::trim).filter(|s| !s.is_empty()) {
        return NoteTitleSource::Fallback(lbl.to_string());
    }
    NoteTitleSource::Fallback(fallback_name.to_string())
}

fn preview_note_title(markdown: &str, index_label: Option<&str>, fallback_name: &str) -> NoteTitleSource {
    let source = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let (fm_block, rest_src) = source.split_at(front_matter_length(source));
    let leading_h1 = with_export_events(rest_src, leading_single_h1_plain);
    resolve_note_title(fm_block, leading_h1, index_label, fallback_name)
}

fn preview_note_info(
    path: &Path,
    index_label: Option<&str>,
    open_drafts: &HashMap<String, String>,
) -> (String, u64) {
    let fallback = note_fallback_name(path).unwrap_or_else(|| "Untitled".to_string());
    if let Some(draft) = draft_for_path(path, open_drafts) {
        let title = preview_note_title(draft, index_label, &fallback)
            .text()
            .to_string();
        return (title, draft.len() as u64);
    }
    let est_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let title = read_note_head_utf8(path, PLAN_TITLE_READ_BYTES)
        .map(|s| preview_note_title(&s, index_label, &fallback).text().to_string())
        .unwrap_or_else(|| index_label.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&fallback).to_string());
    (title, est_bytes)
}

pub fn note_has_subpages(
    folder: &Path,
    note_name: &str,
    open_drafts: &HashMap<String, String>,
) -> bool {
    let Some(idx_path) = find_index_file(folder) else {
        return false;
    };
    let Some(text) = read_text_with_draft(&idx_path, open_drafts) else {
        return false;
    };
    let scan = scan_index(&text);
    let wanted = note_name.to_lowercase();
    scan.entries
        .iter()
        .find(|e| e.name.as_deref().is_some_and(|n| n.to_lowercase() == wanted))
        .is_some_and(|e| !e.children.is_empty())
}

struct DirEntryItem {
    name: String,
    path: PathBuf,
    is_dir: bool,
}

fn read_folder_children(folder: &Path, is_root: bool, excluded_keys: &[String]) -> Vec<DirEntryItem> {
    let Ok(rd) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    let mut raw_names = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        raw_names.push(name.clone());
        raw.push((name, entry.path()));
    }
    if !is_root && is_environment(&raw_names) {
        return Vec::new();
    }
    let mut items = Vec::new();
    for (name, path) in raw {
        if skipped_name(&name) || is_index_name(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if link(&meta) {
            continue;
        }
        if meta.is_dir() {
            if is_excluded_by_keys(excluded_keys, &path) {
                continue;
            }
            items.push(DirEntryItem {
                name,
                path,
                is_dir: true,
            });
        } else if meta.is_file() && is_markdown_path(&path) {
            items.push(DirEntryItem {
                name,
                path,
                is_dir: false,
            });
        }
    }
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| name_order(&a.name, &b.name))
    });
    items
}

struct PlanWalkCtx<'a> {
    include_subfolders: bool,
    include_unlisted: bool,
    open_drafts: &'a HashMap<String, String>,
    excluded_keys: &'a [String],
    visited: HashSet<PathBuf>,
    dirs_visited: usize,
    cancel: Option<&'a AtomicBool>,
    scanned: Option<&'a AtomicUsize>,
}

impl<'a> PlanWalkCtx<'a> {
    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    fn note_scanned(&self) {
        if let Some(counter) = self.scanned {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn collect_folder_items(
    folder: &Path,
    base_depth: usize,
    ctx: &mut PlanWalkCtx<'_>,
    out_items: &mut Vec<PlanItem>,
    stats: &mut MultiExportPlan,
    count_only: bool,
) -> bool {
    if ctx.cancelled() {
        return true;
    }
    if ctx.dirs_visited >= MAX_DIRS {
        return false;
    }
    let is_root = base_depth == 0 && ctx.visited.is_empty();
    let canon = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    if !ctx.visited.insert(canon) {
        return false;
    }
    ctx.dirs_visited += 1;

    let children = read_folder_children(folder, is_root, ctx.excluded_keys);
    let by_lower: HashMap<String, &DirEntryItem> = children
        .iter()
        .map(|c| (c.name.to_lowercase(), c))
        .collect();

    let mut seen: HashSet<String> = HashSet::new();

    if let Some(idx_path) = find_index_file(folder) {
        if let Some(idx_text) = read_index_text_with_draft(&idx_path, ctx.open_drafts) {
            stats.has_index = true;
            let scan = scan_index(&idx_text);
            for e in &scan.entries {
                if ctx.cancelled() {
                    return true;
                }
                let Some(ref child_name) = e.name else {
                    continue;
                };
                let lower = child_name.to_lowercase();
                if !seen.insert(lower.clone()) {
                    continue;
                }
                let Some(child) = by_lower.get(&lower) else {
                    continue;
                };
                let item_depth = base_depth + e.depth;
                if child.is_dir {
                    if ctx.include_subfolders {
                        let mut sub_items = Vec::new();
                        let before_notes = stats.note_count;
                        if collect_folder_items(
                            &child.path,
                            item_depth + 1,
                            ctx,
                            &mut sub_items,
                            stats,
                            count_only,
                        ) {
                            return true;
                        }
                        if !count_only && stats.note_count > before_notes {
                            let title = if e.label.trim().is_empty() {
                                child.name.clone()
                            } else {
                                e.label.clone()
                            };
                            out_items.push(PlanItem::Folder(PlannedFolder {
                                path: child.path.clone(),
                                title,
                                depth: item_depth,
                            }));
                            out_items.extend(sub_items);
                        }
                    }
                } else if !count_only {
                    let lbl = (!e.label.trim().is_empty()).then(|| e.label.clone());
                    let (title, est_bytes) =
                        preview_note_info(&child.path, lbl.as_deref(), ctx.open_drafts);
                    ctx.note_scanned();
                    stats.note_count += 1;
                    stats.estimated_bytes = stats.estimated_bytes.saturating_add(est_bytes);
                    out_items.push(PlanItem::Note(PlannedNote {
                        path: Some(child.path.clone()),
                        title,
                        index_label: lbl,
                        depth: item_depth,
                        listed: true,
                        inline_markdown: None,
                        est_bytes,
                        folded_headings: Default::default(),
                    }));
                }
            }

            // Handle unlisted entries in this indexed folder.
            for child in &children {
                if ctx.cancelled() {
                    return true;
                }
                let lower = child.name.to_lowercase();
                if seen.contains(&lower) {
                    continue;
                }
                if child.is_dir {
                    if ctx.include_subfolders {
                        let mut sub_items = Vec::new();
                        let sub_only_count = count_only || !ctx.include_unlisted;
                        let before_notes = stats.note_count;
                        if collect_folder_items(
                            &child.path,
                            base_depth + 1,
                            ctx,
                            &mut sub_items,
                            stats,
                            sub_only_count,
                        ) {
                            return true;
                        }
                        if !sub_only_count && stats.note_count > before_notes {
                            out_items.push(PlanItem::Folder(PlannedFolder {
                                path: child.path.clone(),
                                title: child.name.clone(),
                                depth: base_depth,
                            }));
                            out_items.extend(sub_items);
                        }
                    }
                } else {
                    stats.unlisted_count += 1;
                    if !count_only && ctx.include_unlisted {
                        let (title, est_bytes) =
                            preview_note_info(&child.path, None, ctx.open_drafts);
                        ctx.note_scanned();
                        stats.note_count += 1;
                        stats.estimated_bytes = stats.estimated_bytes.saturating_add(est_bytes);
                        out_items.push(PlanItem::Note(PlannedNote {
                            path: Some(child.path.clone()),
                            title,
                            index_label: None,
                            depth: base_depth,
                            listed: false,
                            inline_markdown: None,
                            est_bytes,
                            folded_headings: Default::default(),
                        }));
                    }
                }
            }
            return false;
        }
    }

    // No index file in this folder: follow tree order (folders first, numeric name sort).
    for child in &children {
        if ctx.cancelled() {
            return true;
        }
        if child.is_dir {
            if ctx.include_subfolders {
                let mut sub_items = Vec::new();
                let before_notes = stats.note_count;
                if collect_folder_items(
                    &child.path,
                    base_depth + 1,
                    ctx,
                    &mut sub_items,
                    stats,
                    count_only,
                ) {
                    return true;
                }
                if !count_only && stats.note_count > before_notes {
                    out_items.push(PlanItem::Folder(PlannedFolder {
                        path: child.path.clone(),
                        title: child.name.clone(),
                        depth: base_depth,
                    }));
                    out_items.extend(sub_items);
                }
            }
        } else if count_only {
            stats.unlisted_count += 1;
        } else {
            let (title, est_bytes) = preview_note_info(&child.path, None, ctx.open_drafts);
            ctx.note_scanned();
            stats.note_count += 1;
            stats.estimated_bytes = stats.estimated_bytes.saturating_add(est_bytes);
            out_items.push(PlanItem::Note(PlannedNote {
                path: Some(child.path.clone()),
                title,
                index_label: None,
                depth: base_depth,
                listed: true,
                inline_markdown: None,
                est_bytes,
                folded_headings: Default::default(),
            }));
        }
    }
    false
}

pub fn plan_folder_export(
    folder: &Path,
    include_subfolders: bool,
    include_unlisted: bool,
    open_drafts: &HashMap<String, String>,
) -> MultiExportPlan {
    plan_folder_export_cancellable(
        folder,
        include_subfolders,
        include_unlisted,
        open_drafts,
        &[],
        None,
        None,
    )
    .unwrap_or_default()
}

pub fn plan_folder_export_cancellable(
    folder: &Path,
    include_subfolders: bool,
    include_unlisted: bool,
    open_drafts: &HashMap<String, String>,
    excluded: &[String],
    cancel: Option<&AtomicBool>,
    scanned: Option<&AtomicUsize>,
) -> Option<MultiExportPlan> {
    let excl = excluded_keys(excluded);
    let mut plan = MultiExportPlan::default();
    let mut items = Vec::new();
    let mut ctx = PlanWalkCtx {
        include_subfolders,
        include_unlisted,
        open_drafts,
        excluded_keys: &excl,
        visited: HashSet::new(),
        dirs_visited: 0,
        cancel,
        scanned,
    };
    if collect_folder_items(folder, 0, &mut ctx, &mut items, &mut plan, false) {
        return None;
    }
    plan.items = items;
    Some(plan)
}

pub fn plan_subpages_export(
    folder: &Path,
    note_path: &Path,
    note_name: &str,
    include_subfolders: bool,
    open_drafts: &HashMap<String, String>,
) -> MultiExportPlan {
    plan_subpages_export_cancellable(
        folder,
        note_path,
        note_name,
        include_subfolders,
        open_drafts,
        &[],
        None,
        None,
    )
    .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
pub fn plan_subpages_export_cancellable(
    folder: &Path,
    note_path: &Path,
    note_name: &str,
    include_subfolders: bool,
    open_drafts: &HashMap<String, String>,
    excluded: &[String],
    cancel: Option<&AtomicBool>,
    scanned: Option<&AtomicUsize>,
) -> Option<MultiExportPlan> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return None;
    }
    let excl = excluded_keys(excluded);
    let mut plan = MultiExportPlan::default();
    let Some(idx_path) = find_index_file(folder) else {
        let (title, est_bytes) = preview_note_info(note_path, None, open_drafts);
        if let Some(c) = scanned {
            c.fetch_add(1, Ordering::Relaxed);
        }
        plan.note_count = 1;
        plan.estimated_bytes = est_bytes;
        plan.items.push(PlanItem::Note(PlannedNote {
            path: Some(note_path.to_path_buf()),
            title,
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: None,
            est_bytes,
            folded_headings: Default::default(),
        }));
        return Some(plan);
    };
    let Some(idx_text) = read_index_text_with_draft(&idx_path, open_drafts) else {
        return Some(plan);
    };
    let scan = scan_index(&idx_text);
    let wanted = note_name.to_lowercase();
    let Some(root_ix) = scan
        .entries
        .iter()
        .position(|e| e.name.as_deref().is_some_and(|n| n.to_lowercase() == wanted))
    else {
        return Some(plan);
    };

    plan.has_index = true;
    let root_depth = scan.entries[root_ix].depth;
    let children = read_folder_children(folder, true, &excl);
    let by_lower: HashMap<String, &DirEntryItem> = children
        .iter()
        .map(|c| (c.name.to_lowercase(), c))
        .collect();
    let mut seen = HashSet::new();
    let mut ctx = PlanWalkCtx {
        include_subfolders,
        include_unlisted: false,
        open_drafts,
        excluded_keys: &excl,
        visited: HashSet::new(),
        dirs_visited: 0,
        cancel,
        scanned,
    };
    if let Ok(canon) = fs::canonicalize(folder) {
        ctx.visited.insert(canon);
    }

    for (ix, e) in scan.entries.iter().enumerate().skip(root_ix) {
        if ctx.cancelled() {
            return None;
        }
        if ix > root_ix && e.depth <= root_depth {
            break;
        }
        let Some(ref child_name) = e.name else {
            continue;
        };
        let lower = child_name.to_lowercase();
        if !seen.insert(lower.clone()) {
            continue;
        }
        let rel_depth = e.depth - root_depth;
        if ix == root_ix {
            let lbl = (!e.label.trim().is_empty()).then(|| e.label.clone());
            let (title, est_bytes) = preview_note_info(note_path, lbl.as_deref(), open_drafts);
            ctx.note_scanned();
            plan.note_count += 1;
            plan.estimated_bytes = plan.estimated_bytes.saturating_add(est_bytes);
            plan.items.push(PlanItem::Note(PlannedNote {
                path: Some(note_path.to_path_buf()),
                title,
                index_label: lbl,
                depth: 0,
                listed: true,
                inline_markdown: None,
                est_bytes,
                folded_headings: Default::default(),
            }));
            continue;
        }
        let Some(child) = by_lower.get(&lower) else {
            continue;
        };
        if child.is_dir {
            if include_subfolders {
                let mut sub_items = Vec::new();
                let before = plan.note_count;
                if collect_folder_items(
                    &child.path,
                    rel_depth + 1,
                    &mut ctx,
                    &mut sub_items,
                    &mut plan,
                    false,
                ) {
                    return None;
                }
                if plan.note_count > before {
                    let title = if e.label.trim().is_empty() {
                        child.name.clone()
                    } else {
                        e.label.clone()
                    };
                    plan.items.push(PlanItem::Folder(PlannedFolder {
                        path: child.path.clone(),
                        title,
                        depth: rel_depth,
                    }));
                    plan.items.extend(sub_items);
                }
            }
        } else {
            let lbl = (!e.label.trim().is_empty()).then(|| e.label.clone());
            let (title, est_bytes) = preview_note_info(&child.path, lbl.as_deref(), open_drafts);
            ctx.note_scanned();
            plan.note_count += 1;
            plan.estimated_bytes = plan.estimated_bytes.saturating_add(est_bytes);
            plan.items.push(PlanItem::Note(PlannedNote {
                path: Some(child.path.clone()),
                title,
                index_label: lbl,
                depth: rel_depth,
                listed: true,
                inline_markdown: None,
                est_bytes,
                folded_headings: Default::default(),
            }));
        }
    }
    Some(plan)
}

pub fn plan_tab_group_export(tabs: Vec<(Option<PathBuf>, String, String)>) -> MultiExportPlan {
    let mut plan = MultiExportPlan::default();
    for (path, display_title, markdown) in tabs {
        let est_bytes = markdown.len() as u64;
        let title = preview_note_title(&markdown, None, &display_title)
            .text()
            .to_string();
        plan.note_count += 1;
        plan.estimated_bytes = plan.estimated_bytes.saturating_add(est_bytes);
        plan.items.push(PlanItem::Note(PlannedNote {
            path,
            title,
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: Some(markdown),
            est_bytes,
            folded_headings: Default::default(),
        }));
    }
    plan
}

pub fn plan_library_picker_cancellable(
    roots: &[PathBuf],
    open_tabs: &[(Option<PathBuf>, String, String)],
    open_drafts: &HashMap<String, String>,
    excluded: &[String],
    cancel: Option<&AtomicBool>,
    scanned: Option<&AtomicUsize>,
) -> Option<MultiExportPlan> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return None;
    }
    if roots.is_empty() {
        return Some(plan_tab_group_export(open_tabs.to_vec()));
    }
    if roots.len() == 1 {
        return plan_folder_export_cancellable(
            &roots[0],
            true,
            true,
            open_drafts,
            excluded,
            cancel,
            scanned,
        );
    }
    let excl = excluded_keys(excluded);
    let mut plan = MultiExportPlan::default();
    let mut items = Vec::new();
    let mut ctx = PlanWalkCtx {
        include_subfolders: true,
        include_unlisted: true,
        open_drafts,
        excluded_keys: &excl,
        visited: HashSet::new(),
        dirs_visited: 0,
        cancel,
        scanned,
    };
    for root in roots {
        if ctx.cancelled() {
            return None;
        }
        let mut sub_items = Vec::new();
        let before = plan.note_count;
        if collect_folder_items(root, 1, &mut ctx, &mut sub_items, &mut plan, false) {
            return None;
        }
        if plan.note_count > before {
            let title = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| crate::paths::display_path(root));
            items.push(PlanItem::Folder(PlannedFolder {
                path: root.clone(),
                title,
                depth: 0,
            }));
            items.extend(sub_items);
        }
    }
    plan.items = items;
    Some(plan)
}

pub fn folder_descendant_notes(items: &[PlanItem], folder_ix: usize) -> Vec<usize> {
    let folder_depth = match items.get(folder_ix) {
        Some(PlanItem::Folder(f)) => f.depth,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for (ix, item) in items.iter().enumerate().skip(folder_ix + 1) {
        let depth = match item {
            PlanItem::Folder(f) => f.depth,
            PlanItem::Note(n) => n.depth,
        };
        if depth <= folder_depth {
            break;
        }
        if matches!(item, PlanItem::Note(_)) {
            out.push(ix);
        }
    }
    out
}

pub fn visible_picker_indices(items: &[PlanItem], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (0..items.len()).collect();
    }
    let mut visible = vec![false; items.len()];
    let mut ancestors: Vec<(usize, usize)> = Vec::new();
    let mut force_until_depth: Option<usize> = None;

    for (ix, item) in items.iter().enumerate() {
        let depth = match item {
            PlanItem::Folder(f) => f.depth,
            PlanItem::Note(n) => n.depth,
        };
        if let Some(fd) = force_until_depth
            && depth <= fd
        {
            force_until_depth = None;
        }
        while ancestors.last().is_some_and(|&(_, d)| d >= depth) {
            ancestors.pop();
        }
        match item {
            PlanItem::Folder(f) => {
                let name_match = f.title.to_lowercase().contains(&q)
                    || f.path
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase().contains(&q));
                if force_until_depth.is_some() || name_match {
                    visible[ix] = true;
                    for &(anc_ix, _) in &ancestors {
                        visible[anc_ix] = true;
                    }
                    if force_until_depth.is_none() {
                        force_until_depth = Some(depth);
                    }
                }
                ancestors.push((ix, depth));
            }
            PlanItem::Note(n) => {
                let note_match = n.title.to_lowercase().contains(&q)
                    || n.path
                        .as_deref()
                        .and_then(|p| p.file_name())
                        .is_some_and(|name| name.to_string_lossy().to_lowercase().contains(&q));
                if force_until_depth.is_some() || note_match {
                    visible[ix] = true;
                    for &(anc_ix, _) in &ancestors {
                        visible[anc_ix] = true;
                    }
                }
            }
        }
    }

    visible
        .into_iter()
        .enumerate()
        .filter_map(|(ix, ok)| ok.then_some(ix))
        .collect()
}

pub fn filter_plan_by_checked(plan: &MultiExportPlan, checked: &[bool]) -> MultiExportPlan {
    let mut out = MultiExportPlan {
        items: Vec::new(),
        note_count: 0,
        has_index: plan.has_index,
        unlisted_count: 0,
        estimated_bytes: 0,
    };
    for (ix, item) in plan.items.iter().enumerate() {
        match item {
            PlanItem::Folder(f) => {
                let has_checked = folder_descendant_notes(&plan.items, ix)
                    .into_iter()
                    .any(|nix| checked.get(nix).copied().unwrap_or(false));
                if has_checked {
                    out.items.push(PlanItem::Folder(f.clone()));
                }
            }
            PlanItem::Note(n) => {
                if checked.get(ix).copied().unwrap_or(false) {
                    out.note_count += 1;
                    out.estimated_bytes = out.estimated_bytes.saturating_add(n.est_bytes);
                    out.items.push(PlanItem::Note(n.clone()));
                }
            }
        }
    }
    out
}

pub(crate) struct PrescannedNote {
    pub(crate) prefix: String,
    pub(crate) markdown: String,
    pub(crate) fm_len: usize,
    pub(crate) title_source: NoteTitleSource,
    pub(crate) min_body_heading: u8,
    pub(crate) heading_slugs: HashMap<String, String>,
    pub(crate) authored_ids: HashSet<String>,
}

fn collect_authored_ids_from_html(raw_html: &str, out: &mut HashSet<String>) {
    for part in split_tags_and_text(raw_html) {
        if !(part.starts_with('<') && part.ends_with('>')) {
            continue;
        }
        let inner = &part[1..part.len() - 1];
        if inner.trim_start().starts_with('/') {
            continue;
        }
        let Some(after_name) = inner.split_once(char::is_whitespace).map(|(_, r)| r) else {
            continue;
        };
        let bytes = after_name.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let n_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
                i += 1;
            }
            let name = &after_name[n_start..i];
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut val: Option<&str> = None;
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let q = bytes[i];
                    i += 1;
                    let vs = i;
                    while i < bytes.len() && bytes[i] != q {
                        i += 1;
                    }
                    val = Some(&after_name[vs..i]);
                    if i < bytes.len() {
                        i += 1;
                    }
                } else {
                    let vs = i;
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    val = Some(&after_name[vs..i]);
                }
            }
            if name.eq_ignore_ascii_case("id") {
                if let Some(v) = val.map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(v.to_string());
                }
            }
        }
    }
}

pub(crate) fn prescan_note(
    note: &PlannedNote,
    note_ix: usize,
    open_drafts: &HashMap<String, String>,
) -> Result<PrescannedNote, ExportError> {
    let prefix = format!("n{note_ix}");
    let markdown = if let Some(ref inline) = note.inline_markdown {
        inline.clone()
    } else if let Some(ref path) = note.path {
        require_note_text_with_draft(path, open_drafts)?
    } else {
        String::new()
    };

    let source = markdown.strip_prefix('\u{feff}').unwrap_or(&markdown);
    let fm_len = front_matter_length(source);
    let rest_src = &source[fm_len..];
    let fallback_name = note
        .path
        .as_deref()
        .and_then(note_fallback_name)
        .unwrap_or_else(|| note.title.clone());
    let (title_source, heading_slugs, authored_ids, min_body_heading) = with_export_events(rest_src, |prep, events| {
        let title_source = resolve_note_title(
            &source[..fm_len],
            leading_single_h1_plain(prep, events),
            note.index_label.as_deref(),
            &fallback_name,
        );

        let mut slugger = Slugger::default();
        let mut heading_slugs = HashMap::new();
        let mut authored_ids = HashSet::new();
        let mut min_body_heading = 6u8;
        let mut skipped_leading_h1 = false;
        let mut i = 0usize;
        let mut depth = 0usize;

        while i < events.len() {
            match &events[i].0 {
                Event::Start(Tag::Heading { level, .. }) => {
                    let end = skip_event(events, i);
                    let lvl = *level as u8;
                    let plain = heading_plain_text(
                        &events[i + 1..end - 1],
                        prep.marker,
                        Some(&prep.math_tokens),
                    );
                    for (ev, _) in &events[i + 1..end - 1] {
                        if let Event::InlineHtml(h) = ev {
                            collect_authored_ids_from_html(&unmask(h, prep.marker), &mut authored_ids);
                        }
                    }
                    let slug = slugger.next(&plain);
                    heading_slugs.entry(slug.clone()).or_insert(slug);
                    let is_leading_title = matches!(title_source, NoteTitleSource::LeadingH1(_))
                        && depth == 0
                        && lvl == 1
                        && !skipped_leading_h1;
                    if is_leading_title {
                        skipped_leading_h1 = true;
                    } else {
                        min_body_heading = min_body_heading.min(lvl);
                    }
                    i = end;
                    continue;
                }
                Event::Html(h) | Event::InlineHtml(h) => {
                    collect_authored_ids_from_html(&unmask(h, prep.marker), &mut authored_ids);
                }
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
            i += 1;
        }
        (title_source, heading_slugs, authored_ids, min_body_heading)
    });

    Ok(PrescannedNote {
        prefix,
        markdown,
        fm_len,
        title_source,
        min_body_heading,
        heading_slugs,
        authored_ids,
    })
}

pub(crate) fn is_web_or_contact_href(href: &str) -> bool {
    let h = href.trim_start();
    h.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("http:"))
        || h.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("https:"))
        || h.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
        || h.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("tel:"))
}

pub(crate) fn resolve_fragment(target: &PrescannedNote, raw_frag: &str) -> String {
    let frag = raw_frag.strip_prefix('#').unwrap_or(raw_frag);
    let decoded = percent_decode(frag).unwrap_or_else(|_| frag.to_string());
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return target.prefix.clone();
    }
    if target.authored_ids.contains(trimmed) {
        return format!("{}-{trimmed}", target.prefix);
    }
    let slug = crate::slug::heading_slug(trimmed);
    if let Some(real) = target.heading_slugs.get(&slug) {
        return format!("{}-{real}", target.prefix);
    }
    format!("{}-{slug}", target.prefix)
}

pub(crate) fn resolve_local_target_keys(base_file: Option<&Path>, raw_path: &str) -> Vec<String> {
    if crate::export::is_unc_target(raw_path) {
        return Vec::new();
    }
    let decoded = percent_decode(raw_path).unwrap_or_else(|_| raw_path.to_string());
    let mut trimmed = decoded.trim();
    if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.len() >= 2 {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    if trimmed.is_empty() || crate::export::is_unc_target(trimmed) {
        return Vec::new();
    }
    let resolved = if trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file:"))
    {
        let mut rest = &trimmed[5..];
        if rest
            .as_bytes()
            .get(..12)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"//localhost/"))
        {
            rest = &rest["//localhost".len()..];
        } else if let Some(r) = rest.strip_prefix("//") {
            rest = r;
        }
        let no_lead = rest.trim_start_matches('/');
        if no_lead.len() >= 2
            && no_lead.as_bytes()[0].is_ascii_alphabetic()
            && no_lead.as_bytes()[1] == b':'
        {
            #[cfg(windows)]
            {
                PathBuf::from(no_lead.replace('/', "\\"))
            }
            #[cfg(not(windows))]
            {
                PathBuf::from(no_lead)
            }
        } else if rest.starts_with('/') {
            PathBuf::from(rest)
        } else {
            return Vec::new();
        }
    } else if trimmed.starts_with('/') || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':') {
        PathBuf::from(trimmed)
    } else if let Some(dir) = base_file.and_then(|p| p.parent()) {
        dir.join(trimmed)
    } else {
        return Vec::new();
    };
    let mut keys = vec![path_key(&resolved)];
    if let Ok(canon) = fs::canonicalize(&resolved) {
        let ck = path_key(&canon);
        if ck != keys[0] {
            keys.push(ck);
        }
    }
    keys
}

pub fn export_multi_html_document_with_assets(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    opts: &MultiExportOptions,
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
    assets: &mut dyn ExportAssets,
    cancel: Option<&AtomicBool>,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<MultiExportResult, ExportError> {
    if plan.note_count == 0 {
        return Err(ExportError::new(t("没有可导出的笔记")));
    }
    if plan.note_count > MULTI_MAX_NOTES {
        return Err(ExportError::new(
            t("超出单文件导出上限（最多 200 篇笔记），请减少所选笔记数量后重试"),
        ));
    }

    let paged = opts.paged && !opts.export.pdf;
    let mut notes: Vec<PrescannedNote> = Vec::with_capacity(plan.note_count);
    let mut item_targets: Vec<Option<usize>> = Vec::with_capacity(plan.items.len());
    let mut in_set_notes: HashMap<String, usize> = HashMap::new();
    let mut in_set_folders: HashMap<String, String> = HashMap::new();
    let mut folder_ids: Vec<String> = Vec::with_capacity(plan.items.len());

    let mut folder_seq = 0usize;
    let mut note_seq = 0usize;
    for item in &plan.items {
        match item {
            PlanItem::Folder(_) => {
                folder_seq += 1;
                folder_ids.push(format!("f{folder_seq}"));
                item_targets.push(None);
            }
            PlanItem::Note(n) => {
                note_seq += 1;
                let prescanned = prescan_note(n, note_seq, open_drafts)?;
                let note_idx = notes.len();
                if let Some(ref p) = n.path {
                    in_set_notes.insert(path_key(p), note_idx);
                    if let Ok(canon) = fs::canonicalize(p) {
                        in_set_notes.insert(path_key(&canon), note_idx);
                    }
                }
                notes.push(prescanned);
                folder_ids.push(String::new());
                item_targets.push(Some(note_idx));
            }
        }
    }

    let mut folder_first_note_prefix: Vec<Option<String>> = vec![None; plan.items.len()];
    let default_note_prefix = notes.first().map(|n| n.prefix.clone());
    for (item_ix, item) in plan.items.iter().enumerate() {
        let PlanItem::Folder(f) = item else {
            continue;
        };
        let mut target_prefix = None;
        for (sub_ix, sub) in plan.items.iter().enumerate().skip(item_ix + 1) {
            match sub {
                PlanItem::Folder(f2) if f2.depth <= f.depth => break,
                PlanItem::Note(n2) if n2.depth <= f.depth => break,
                PlanItem::Note(_) => {
                    if let Some(note_idx) = item_targets[sub_ix] {
                        target_prefix = Some(notes[note_idx].prefix.clone());
                        break;
                    }
                }
                PlanItem::Folder(_) => {}
            }
        }
        let target_id = if paged {
            target_prefix.clone().or_else(|| default_note_prefix.clone())
        } else {
            None
        };
        let resolved_id = target_id.unwrap_or_else(|| folder_ids[item_ix].clone());
        folder_first_note_prefix[item_ix] = target_prefix.or_else(|| default_note_prefix.clone());
        in_set_folders.insert(path_key(&f.path), resolved_id.clone());
        if let Ok(canon) = fs::canonicalize(&f.path) {
            in_set_folders.insert(path_key(&canon), resolved_id.clone());
        }
        if let Some(idx_path) = find_index_file(&f.path) {
            in_set_folders.insert(path_key(&idx_path), resolved_id.clone());
            if let Ok(canon) = fs::canonicalize(&idx_path) {
                in_set_folders.insert(path_key(&canon), resolved_id.clone());
            }
        }
    }

    let mut article_html = String::new();
    let mut all_headings: Vec<HeadingEntry> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut left_out_images = 0usize;
    let mut embedded_images = 0usize;
    let mut unique_image_reads = 0usize;
    let mut out_of_set_links = 0usize;
    let mut image_cache: HashMap<PathBuf, CachedExportImage> = HashMap::new();
    let mut emitted_top_unit = false;
    let mut done_notes = 0usize;
    let mut folder_stack: Vec<(usize, String)> = Vec::new();

    for (item_ix, item) in plan.items.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ExportError::cancelled());
        }
        match item {
            PlanItem::Folder(f) => {
                while folder_stack.last().is_some_and(|(d, _)| *d >= f.depth) {
                    folder_stack.pop();
                }
                folder_stack.push((f.depth, f.title.clone()));

                let fid = &folder_ids[item_ix];
                let lvl = 1usize.saturating_add(f.depth).min(6) as u8;
                let break_cls = if opts.page_breaks && f.depth == 0 && emitted_top_unit {
                    " export-page-break"
                } else {
                    ""
                };
                if f.depth == 0 {
                    emitted_top_unit = true;
                }
                let title_esc = escape_html(&f.title);
                article_html.push_str(&format!(
                    "<section class=\"export-folder depth-{}{break_cls}\" id=\"{fid}\"><h{lvl} id=\"{fid}-title\" class=\"export-folder-title\">{title_esc}</h{lvl}></section>\n",
                    f.depth
                ));
                let toc_id = if paged {
                    folder_first_note_prefix[item_ix]
                        .clone()
                        .unwrap_or_else(|| fid.clone())
                } else {
                    fid.clone()
                };
                all_headings.push(HeadingEntry {
                    id: toc_id,
                    level: lvl,
                    label_html: title_esc,
                });
            }
            PlanItem::Note(n) => {
                while folder_stack.last().is_some_and(|(d, _)| *d >= n.depth) {
                    folder_stack.pop();
                }
                let Some(note_idx) = item_targets[item_ix] else {
                    continue;
                };
                let pre = &notes[note_idx];
                let prefix = pre.prefix.clone();
                assets.set_note_prefix(&prefix);

                let title_lvl = 1usize.saturating_add(n.depth).min(6) as u8;
                let body_min_lvl = 2usize.saturating_add(n.depth).min(6) as u8;
                let shift = body_min_lvl.saturating_sub(pre.min_body_heading);

                let source = pre.markdown.strip_prefix('\u{feff}').unwrap_or(&pre.markdown);
                let (fm_block, rest_src) = if pre.fm_len > 0 {
                    (&source[..pre.fm_len], &source[pre.fm_len..])
                } else {
                    ("", source)
                };

                let mut synthesized_heading_html = String::new();
                let mut synthesized_entry: Option<HeadingEntry> = None;
                if !matches!(pre.title_source, NoteTitleSource::LeadingH1(_)) {
                    let title_text = pre.title_source.text();
                    // In-note headings, footnotes, and authored IDs all use `{prefix}-...`
                    // (and slugs never contain `:`), so `{prefix}:title` cannot collide
                    // with any body anchor (unlike `{prefix}--title` vs `## -title`).
                    let id = format!("{prefix}:title");
                    let esc = escape_html(title_text);
                    synthesized_heading_html =
                        format!("<h{title_lvl} id=\"{}\" class=\"note-title\">{esc}</h{title_lvl}>\n", escape_html(&id));
                    synthesized_entry = Some(HeadingEntry {
                        id,
                        level: title_lvl,
                        label_html: esc,
                    });
                }

                let mut note_opts = opts.export.clone();
                note_opts.note_path = n.path.clone();
                note_opts.folded_headings = n.folded_headings.clone();

                let cur_note_path = n.path.as_deref();
                let cur_note_pre = &notes[note_idx];
                let mut link_fn = |raw_href: &str| -> LinkAction {
                    let trimmed = raw_href.trim();
                    if is_web_or_contact_href(trimmed) {
                        return LinkAction::Keep(raw_href.to_string());
                    }
                    if trimmed.starts_with('#') {
                        return LinkAction::Keep(format!("#{}", resolve_fragment(cur_note_pre, trimmed)));
                    }
                    let (_, path_part, suffix) = parse_destination(trimmed);
                    if has_uri_scheme(path_part) && !path_part.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
                        return LinkAction::Unwrap;
                    }
                    let frag = suffix.split('?').next().unwrap_or(suffix);
                    if path_part.is_empty() {
                        return LinkAction::Keep(format!("#{}", resolve_fragment(cur_note_pre, frag)));
                    }
                    let keys = resolve_local_target_keys(cur_note_path, path_part);
                    for k in &keys {
                        if let Some(&target_ix) = in_set_notes.get(k) {
                            let target = &notes[target_ix];
                            let id = if frag.is_empty() || frag == "#" {
                                target.prefix.clone()
                            } else {
                                resolve_fragment(target, frag)
                            };
                            return LinkAction::Keep(format!("#{id}"));
                        }
                    }
                    for k in &keys {
                        if let Some(fid) = in_set_folders.get(k) {
                            return LinkAction::Keep(format!("#{fid}"));
                        }
                    }
                    LinkAction::Unwrap
                };

                let mut ctx = ExportContext {
                    opts: &note_opts,
                    formulas,
                    highlighter,
                    assets,
                    slugger: Slugger::default(),
                    headings: Vec::new(),
                    warnings: std::mem::take(&mut warnings),
                    left_out_images,
                    embedded_images,
                    unique_image_reads,
                    total_html_bytes: article_html.len(),
                    seen_first_non_anchor: false,
                    single_h1: false,
                    starts_with_h1: false,
                    id_prefix: Some(prefix.clone()),
                    heading_title_level: Some(title_lvl),
                    heading_shift: shift,
                    footnotes: Default::default(),
                    link_resolver: Some(&mut link_fn),
                    out_of_set_links: 0,
                    image_auth: Some((&opts.image_grants, &opts.library_roots)),
                    image_cache: Some(&mut image_cache),
                    media_sink: None,
                    media_root_prefix: String::new(),
                    max_images: MAX_IMAGES,
                    max_html_bytes: MAX_EXPORT_BYTES,
                    note_label: Some(n.title.clone()),
                    left_out_closers: Vec::new(),
                    section_spans: crate::export::body_section_spans(&note_opts, source, rest_src),
                };

                let body_html = render_markdown_body(rest_src, &mut ctx)?;
                let fm_html = if pre.fm_len > 0 {
                    let parts = split_frontmatter_block(fm_block.trim_end_matches(['\r', '\n']));
                    render_properties_card_with_title_mode(
                        parts.yaml,
                        crate::export::FmTitleMode::Omit,
                        !ctx.interactive_folds(),
                    )
                } else {
                    String::new()
                };

                embedded_images = ctx.embedded_images;
                unique_image_reads = ctx.unique_image_reads;
                out_of_set_links += ctx.out_of_set_links;
                warnings = ctx.warnings;
                left_out_images = ctx.left_out_images;

                if let Some(entry) = synthesized_entry {
                    all_headings.push(entry);
                }
                all_headings.extend(ctx.headings);

                let break_cls = if opts.page_breaks && n.depth == 0 && emitted_top_unit {
                    " export-page-break"
                } else {
                    ""
                };
                if n.depth == 0 {
                    emitted_top_unit = true;
                }

                let first_cls = if paged && note_idx == 0 {
                    " export-note-first"
                } else {
                    ""
                };
                let crumb_html = if paged {
                    let group_label = if folder_stack.is_empty() {
                        opts.title.clone()
                    } else {
                        folder_stack
                            .iter()
                            .map(|(_, t)| t.as_str())
                            .collect::<Vec<_>>()
                            .join(" / ")
                    };
                    format!(
                        "<div class=\"export-paged-crumb\">{} · {} / {}</div>\n",
                        escape_html(&group_label),
                        note_idx + 1,
                        notes.len()
                    )
                } else {
                    String::new()
                };
                let pager_html = if paged && notes.len() > 1 {
                    let mut links = String::new();
                    if note_idx > 0 {
                        let prev = &notes[note_idx - 1];
                        links.push_str(&format!(
                            "<a class=\"export-pager-prev\" href=\"#{}\">← {}</a>",
                            escape_html(&prev.prefix),
                            escape_html(prev.title_source.text()),
                        ));
                    }
                    if note_idx + 1 < notes.len() {
                        let next = &notes[note_idx + 1];
                        links.push_str(&format!(
                            "<a class=\"export-pager-next\" href=\"#{}\">{} →</a>",
                            escape_html(&next.prefix),
                            escape_html(next.title_source.text()),
                        ));
                    }
                    format!(
                        "<nav class=\"export-pager\" aria-label=\"{}\">{links}</nav>\n",
                        escape_html(t("翻页")),
                    )
                } else {
                    String::new()
                };

                let section = format!(
                    "<section class=\"export-note depth-{}{first_cls}{break_cls}\" id=\"{prefix}\">\n{crumb_html}{fm_html}{synthesized_heading_html}{body_html}{pager_html}</section>\n",
                    n.depth
                );
                article_html.push_str(&section);
                if article_html.len() > MULTI_MAX_BYTES {
                    return Err(html_too_large(false));
                }

                done_notes += 1;
                on_progress(done_notes, plan.note_count);
            }
        }
    }

    let nav_html = if opts.export.toc && !opts.export.pdf {
        build_toc_with_title(&all_headings, t("大纲")).unwrap_or_default()
    } else {
        String::new()
    };

    let mut body_extra_parts = Vec::new();
    if opts.page_breaks {
        body_extra_parts.push("export-page-breaks");
    }
    if paged {
        body_extra_parts.push("export-paged");
    }
    let body_extra_str = body_extra_parts.join(" ");
    let body_extra = (!body_extra_str.is_empty()).then_some(body_extra_str.as_str());
    let html = assemble_html_document(
        false,
        &opts.title,
        &article_html,
        &nav_html,
        body_extra,
        &opts.export,
        formulas,
        assets,
    )?;

    let size_warning = plan.note_count > MULTI_WARN_NOTES || html.len() > MULTI_WARN_BYTES;
    Ok(MultiExportResult {
        html,
        warnings,
        embedded_images,
        unique_image_reads,
        out_of_set_links,
        note_count: plan.note_count,
        size_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{NoopHighlighter, PlainFormulaRenderer, export_html_document};
    use std::cell::Cell;
    use std::collections::BTreeSet;

    fn test_multi_opts(title: &str, root: &Path) -> MultiExportOptions {
        MultiExportOptions {
            title: title.to_string(),
            page_breaks: true,
            paged: false,
            library_roots: vec![root.to_path_buf()],
            image_grants: ImageGrants::default(),
            export: ExportOptions {
                name: title.to_string(),
                notices: "MIT License".to_string(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn folder_index_order_depth_subpages_unlisted_and_heading_shift() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(
            dir.join("_目录.md"),
            "- [第一章](a.md)\n  - [1.1 小节](b.md)\n- [子目录](sub/)\n",
        )
        .unwrap();
        fs::write(dir.join("a.md"), "# 章节一\n\n## 背景\n").unwrap();
        fs::write(dir.join("b.md"), "---\ntitle: 子页属性标题\n---\n\n# 不会成为主标题\n\n# 另一一级\n\n## 二级\n").unwrap();
        fs::write(dir.join("sub/c.md"), "无标题正文\n\n### 原本三级\n").unwrap();
        fs::write(dir.join("unlisted.md"), "# 未列入\n").unwrap();

        let drafts = HashMap::new();
        assert!(note_has_subpages(&dir, "a.md", &drafts));
        assert!(!note_has_subpages(&dir, "b.md", &drafts));

        let plan_off = plan_folder_export(&dir, true, false, &drafts);
        assert!(plan_off.has_index);
        assert_eq!(plan_off.note_count, 3);
        assert_eq!(plan_off.unlisted_count, 1);
        let labels: Vec<(usize, &str)> = plan_off
            .items
            .iter()
            .map(|it| match it {
                PlanItem::Folder(f) => (f.depth, f.title.as_str()),
                PlanItem::Note(n) => (n.depth, n.title.as_str()),
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                (0, "章节一"),
                (1, "子页属性标题"),
                (0, "子目录"),
                (1, "c"),
            ]
        );

        let plan_on = plan_folder_export(&dir, true, true, &drafts);
        assert_eq!(plan_on.note_count, 4);

        let sub_plan = plan_subpages_export(&dir, &dir.join("a.md"), "a.md", true, &drafts);
        assert_eq!(sub_plan.note_count, 2);

        let res = export_multi_html_document_with_assets(
            &plan_off,
            &drafts,
            &test_multi_opts("书稿", &dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(res.html.contains(r#"<h1 id="n1-章节一" class="note-title">章节一</h1>"#));
        assert!(res.html.contains(r#"<h2 id="n1-背景">背景</h2>"#));
        assert!(res.html.contains(r#"<h2 id="n2:title" class="note-title">子页属性标题</h2>"#));
        assert!(res.html.contains(r#"<h3 id="n2-不会成为主标题">不会成为主标题</h3>"#));
        assert!(res.html.contains(r#"<h1 id="f1-title" class="export-folder-title">子目录</h1>"#));
        assert!(res.html.contains(r#"<h2 id="n3:title" class="note-title">c</h2>"#));
        assert!(res.html.contains(r#"<h3 id="n3-原本三级">原本三级</h3>"#));
        assert!(!res.html.contains("未列入"));
        assert!(!res.html.contains("1.1 小节</a>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_ids_footnotes_union_fonts_drafts_and_image_grants() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-links-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("marklore-multi-outside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
            0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 10, 0, 0, 0, 10, 8, 2, 0, 0, 0,
        ];
        fs::write(dir.join("shared.png"), &png).unwrap();
        fs::write(outside.join("ext.png"), &png).unwrap();
        fs::write(
            dir.join("one.md"),
            "# 同名\n\n[跳二](two.md#同名) [外链](https://example.com) [缺失](../missing.md) <a id=\"pin\"></a>[^1]\n\n![img](shared.png)\n\n[^1]: 注一\n",
        )
        .unwrap();
        fs::write(
            dir.join("two.md"),
            "# 同名\n\n[回锚](one.md#pin) <a id=\"pin\"></a>[^1]\n\n![img](shared.png)\n\n![ext](ext_placeholder)\n\n[^1]: 注二\n",
        )
        .unwrap();

        let ext_abs = outside.join("ext.png").to_string_lossy().replace('\\', "/");
        let mut drafts = HashMap::new();
        drafts.insert(
            path_key(&dir.join("two.md")),
            format!("# 同名\n\n草稿独有字甲\n\n[回锚](one.md#pin) <a id=\"pin\"></a>[^1]\n\n![img](shared.png)\n\n![ext]({ext_abs})\n\n[^1]: 注二\n"),
        );

        struct UnionSpy {
            font_calls: Cell<usize>,
            saw_draft_char: Cell<bool>,
        }
        impl ExportAssets for UnionSpy {
            fn font_css(&self, _: &ExportOptions, text: &BTreeSet<char>, _: &BTreeSet<char>) -> String {
                self.font_calls.set(self.font_calls.get() + 1);
                if text.contains(&'甲') && text.contains(&'跳') {
                    self.saw_draft_char.set(true);
                }
                "/* union-font */".to_string()
            }
        }

        let plan = plan_folder_export(&dir, true, true, &drafts);
        let mut spy = UnionSpy {
            font_calls: Cell::new(0),
            saw_draft_char: Cell::new(false),
        };
        let res = export_multi_html_document_with_assets(
            &plan,
            &drafts,
            &test_multi_opts("合集", &dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut spy,
            None,
            |_, _| {},
        )
        .unwrap();

        assert_eq!(spy.font_calls.get(), 1);
        assert!(spy.saw_draft_char.get());
        assert_eq!(res.html.matches(r#"<template id="folio-resource-licenses">"#).count(), 1);
        assert!(res.html.contains(r##"href="#n2-同名""##));
        assert!(res.html.contains(r##"href="#n1-pin""##));
        assert!(res.html.contains(r#"href="https://example.com""#));
        assert!(!res.html.contains("missing.md"));
        assert!(!res.html.contains("two.md"));
        assert_eq!(res.out_of_set_links, 1);
        assert!(res.html.contains(r#"id="n1-pin""#));
        assert!(res.html.contains(r#"id="n2-pin""#));
        assert!(res.html.contains(r#"id="n1-fn1""#));
        assert!(res.html.contains(r#"id="n2-fn1""#));
        assert_eq!(res.embedded_images, 2);
        assert_eq!(res.unique_image_reads, 1);
        assert!(res.html.contains("未授权访问图片"));
        assert_eq!(res.warnings.len(), 1);

        // Now grant the external directory and re-run: external image embeds cleanly.
        let mut opts_granted = test_multi_opts("合集", &dir);
        opts_granted
            .image_grants
            .directories
            .insert(fs::canonicalize(&outside).unwrap());
        let res2 = export_multi_html_document_with_assets(
            &plan,
            &drafts,
            &opts_granted,
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(res2.embedded_images, 3);
        assert_eq!(res2.unique_image_reads, 2);
        assert!(res2.warnings.is_empty());

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn enforces_max_200_notes_and_cancel() {
        let tabs: Vec<_> = (0..201)
            .map(|i| (None, format!("Note {i}"), format!("# Note {i}\n")))
            .collect();
        let over_plan = plan_tab_group_export(tabs);
        let err = export_multi_html_document_with_assets(
            &over_plan,
            &HashMap::new(),
            &test_multi_opts("太多", Path::new(".")),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap_err();
        assert!(err.0.contains("200"));
        assert!(err.0.contains("减少"));

        let small_plan = plan_tab_group_export(vec![
            (None, "A".into(), "# A\n".into()),
            (None, "B".into(), "# B\n".into()),
        ]);
        let cancel = AtomicBool::new(true);
        let cancelled = export_multi_html_document_with_assets(
            &small_plan,
            &HashMap::new(),
            &test_multi_opts("取消", Path::new(".")),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            Some(&cancel),
            |_, _| {},
        )
        .unwrap_err();
        assert!(cancelled.0.contains("取消"));
    }

    #[test]
    fn anchor_only_malformed_and_cjk_folder_export_do_not_panic() {
        assert!(!is_anchor_only_events(&[(Event::InlineHtml("<a </a>".into()), 0..1)]));
        assert!(!is_anchor_only_events(&[(Event::InlineHtml("<a 法</a>".into()), 0..1)]));
        assert!(is_anchor_only_events(&[(Event::InlineHtml("<a id=\"x\"></a>".into()), 0..1)]));

        let root = std::env::temp_dir().join(format!("marklore-multi-cjk-{}", std::process::id()));
        let folder = root.join("法");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&folder).unwrap();

        let png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
            0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0,
        ];
        fs::write(folder.join("图.png"), &png).unwrap();
        fs::write(root.join("法.md"), "# 外部同名\n").unwrap();
        fs::write(
            folder.join("笔记 一.md"),
            "---\ntitle: 属性一\n---\n\n<p align=\"left\"</p>\n\n$x^2$ [跳转](%231%20%E8%8D%89%E6%A1%88.md)[^1]\n\n[^1]: 注\n",
        )
        .unwrap();
        fs::write(
            folder.join("#1 草案.md"),
            "# 仅标题\n\n<details><summary>折</summary>\n\n内\n\n</details>\n\n![图](图.png)\n",
        )
        .unwrap();
        fs::write(folder.join("空.md"), "").unwrap();

        let drafts = HashMap::new();
        let plan = plan_folder_export(&folder, true, true, &drafts);
        assert_eq!(plan.note_count, 3);
        let res = export_multi_html_document_with_assets(
            &plan,
            &drafts,
            &test_multi_opts("法", &root),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(res.note_count, 3);
        assert_eq!(res.embedded_images, 1);

        // Deep nesting depth (>= 255) must clamp to <h6> without u8 wrap to <h0>.
        let deep_plan = MultiExportPlan {
            items: vec![
                PlanItem::Folder(PlannedFolder {
                    path: folder.clone(),
                    title: "深目录".to_string(),
                    depth: 300,
                }),
                PlanItem::Note(PlannedNote {
                    path: None,
                    title: "深笔记".to_string(),
                    index_label: None,
                    depth: 300,
                    listed: true,
                    inline_markdown: Some("# 深笔记\n\n正文\n".to_string()),
                    est_bytes: 16,
                    folded_headings: Default::default(),
                }),
            ],
            note_count: 1,
            has_index: false,
            unlisted_count: 0,
            estimated_bytes: 16,
        };
        let deep_res = export_multi_html_document_with_assets(
            &deep_plan,
            &drafts,
            &test_multi_opts("深", &root),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(!deep_res.html.contains("<h0"));
        assert!(deep_res.html.contains("<h6"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_plan_skips_venv_skipped_excluded_and_non_notes_and_caps_reads() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("venv")).unwrap();
        fs::create_dir_all(dir.join("conda_env")).unwrap();
        fs::create_dir_all(dir.join("site-packages")).unwrap();
        fs::create_dir_all(dir.join("__pycache__")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::create_dir_all(dir.join("ignored")).unwrap();

        fs::write(dir.join("a.md"), "# 正常笔记\n\n正文\n").unwrap();
        fs::write(dir.join("b.txt"), "# 文本笔记\n\n内容\n").unwrap();
        fs::write(dir.join("sub/c.markdown"), "# 子目录笔记\n").unwrap();
        fs::write(dir.join("big.bin"), vec![0u8; 256 * 1024]).unwrap();
        fs::write(dir.join("venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        fs::write(dir.join("venv/env.md"), "# 环境内\n").unwrap();
        fs::write(dir.join("conda_env/conda-meta"), "").unwrap();
        fs::write(dir.join("conda_env/c.md"), "# Conda\n").unwrap();
        fs::write(dir.join("site-packages/pkg.md"), "# 包\n").unwrap();
        fs::write(dir.join("__pycache__/cache.md"), "# 缓存\n").unwrap();
        fs::write(dir.join(".hidden/secret.md"), "# 隐藏\n").unwrap();
        fs::write(dir.join("ignored/out.md"), "# 排除目录\n").unwrap();

        // Oversized note (> PLAN_TITLE_READ_BYTES) with multi-byte UTF-8 boundary split.
        let mut huge = String::from("# 大笔记标题\n\n");
        while huge.len() < (PLAN_TITLE_READ_BYTES as usize) + 1024 {
            huge.push_str("中文测试段落内容。\n");
        }
        huge.push_str("\n# 尾部标题\n");
        let huge_path = dir.join("huge.md");
        fs::write(&huge_path, &huge).unwrap();
        let head = read_note_head_utf8(&huge_path, PLAN_TITLE_READ_BYTES).unwrap();
        assert!(head.len() <= PLAN_TITLE_READ_BYTES as usize);
        assert!(head.starts_with("# 大笔记标题"));

        let drafts = HashMap::new();
        let excluded = vec![dir.join("ignored").to_string_lossy().into_owned()];
        let scanned = AtomicUsize::new(0);
        let plan = plan_folder_export_cancellable(
            &dir,
            true,
            true,
            &drafts,
            &excluded,
            None,
            Some(&scanned),
        )
        .unwrap();

        let titles: Vec<&str> = plan
            .items
            .iter()
            .filter_map(|it| match it {
                PlanItem::Note(n) => Some(n.title.as_str()),
                PlanItem::Folder(_) => None,
            })
            .collect();
        assert_eq!(plan.note_count, 4);
        assert_eq!(scanned.load(Ordering::Relaxed), 4);
        assert!(titles.contains(&"正常笔记"));
        assert!(titles.contains(&"文本笔记"));
        assert!(titles.contains(&"子目录笔记"));
        assert!(titles.contains(&"大笔记标题"));
        assert!(!titles.contains(&"环境内"));
        assert!(!titles.contains(&"Conda"));
        assert!(!titles.contains(&"包"));
        assert!(!titles.contains(&"缓存"));
        assert!(!titles.contains(&"隐藏"));
        assert!(!titles.contains(&"排除目录"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_plan_cancellable_stops_and_reports_progress() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("one.md"), "# 一\n").unwrap();
        fs::write(dir.join("two.md"), "# 二\n").unwrap();

        let drafts = HashMap::new();
        let cancel = AtomicBool::new(true);
        let scanned = AtomicUsize::new(0);
        assert!(
            plan_folder_export_cancellable(
                &dir,
                true,
                false,
                &drafts,
                &[],
                Some(&cancel),
                Some(&scanned),
            )
            .is_none()
        );
        assert_eq!(scanned.load(Ordering::Relaxed), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_export_omits_fm_title_row_and_keeps_multi_anchor_title() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-f7-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.md"), "---\ntitle: FmTitle\nauthor: Bob\n---\n\nBody\n").unwrap();
        fs::write(dir.join("b.md"), "<a id=\"x\"></a> <a id=\"y\"></a>\n\n# AnchorTitle\n").unwrap();
        let plan = plan_folder_export(&dir, false, true, &HashMap::new());
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &test_multi_opts("Book", &dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(res.html.contains(r#"<h1 id="n1:title" class="note-title">FmTitle</h1>"#), "{}", res.html);
        assert!(!res.html.contains(r#"<div class="fm-title""#), "{}", res.html);
        assert!(!res.html.contains(r#"title="title""#), "{}", res.html);
        assert!(res.html.contains("Bob"), "{}", res.html);
        assert_eq!(res.html.matches("AnchorTitle").count(), 2, "{}", res.html); // TOC + 1 heading (no duplicate synthesized h1)
        assert!(res.html.contains(r#"<h1 id="n2-anchortitle" class="note-title">AnchorTitle</h1>"#), "{}", res.html);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_export_front_matter_follows_fold_mode() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-fm-open-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.md"), "---\ntags: [review]\n---\n\n# Example\n\nBody\n").unwrap();
        let plan = plan_folder_export(&dir, false, true, &HashMap::new());
        let render = |opts: &MultiExportOptions| {
            export_multi_html_document_with_assets(
                &plan,
                &HashMap::new(),
                opts,
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap()
            .html
        };
        let mut pdf_opts = test_multi_opts("Book", &dir);
        pdf_opts.export.pdf = true;
        let pdf = render(&pdf_opts);
        assert!(pdf.contains(r#"<details class="front-matter" open=""><summary>"#), "{pdf}");
        assert!(pdf.contains("review"), "{pdf}");
        let html = render(&test_multi_opts("Book", &dir));
        assert!(html.contains(r#"<details class="front-matter"><summary>"#), "{html}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn combined_pdf_keeps_closed_folds_only_when_expand_is_off() {
        let root = std::env::temp_dir();
        let md = "# Note\n\n<details>\n<summary>Closed</summary>\n\nHidden\n\n</details>\n";
        let plan = plan_tab_group_export(vec![
            (Some(root.join("example.md")), "example".to_string(), md.to_string()),
        ]);
        let render = |pdf: bool, expand: bool| {
            let mut opts = test_multi_opts("Book", &root);
            opts.export.pdf = pdf;
            opts.export.pdf_expand_folds = expand;
            export_multi_html_document_with_assets(
                &plan,
                &HashMap::new(),
                &opts,
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap()
            .html
        };
        let closed = "<details data-export-fold=\"\">\n<summary>Closed</summary>";
        let body_tag = |h: &str| h[h.find("<body").unwrap()..].split('>').next().unwrap().to_string();
        let kept = render(true, false);
        assert!(kept.contains(closed), "{kept}");
        assert!(!body_tag(&kept).contains("export-folds-expanded"), "{kept}");
        let expanded = render(true, true);
        assert!(!expanded.contains(closed), "{expanded}");
        assert!(body_tag(&expanded).contains("export-folds-expanded"), "{expanded}");
        assert!(render(false, true).contains(closed));
    }

    #[test]
    fn combined_export_prescans_headings_around_math_that_crosses_html() {
        let root = std::env::temp_dir();
        let md = "# First\n\nEquation: \\(a\n<div>\nb\\)\n# Second\n\n<!-- note -->\n";
        let plan = plan_tab_group_export(vec![
            (Some(root.join("example.md")), "example".to_string(), md.to_string()),
        ]);
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &test_multi_opts("Book", &root),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(res.html.contains(r#"<h1 id="n1:title" class="note-title">example</h1>"#), "{}", res.html);
        assert!(res.html.contains(r#"<h2 id="n1-first">First</h2>"#), "{}", res.html);
        assert!(res.html.contains(r#"<h2 id="n1-second">Second</h2>"#), "{}", res.html);
    }

    #[test]
    fn multi_export_cjk_punct_heading_prescan_matches_body() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-f10-16-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.md"), "# **定义：**foo\n\nC\\\nD\n---\n\n[jump](a.md#C%20D)\n").unwrap();

        let res = crate::read::with_cjk_emphasis(true, || {
            let plan = plan_folder_export(&dir, false, true, &HashMap::new());
            assert_eq!(plan.items.len(), 1);
            if let PlanItem::Note(n) = &plan.items[0] {
                assert_eq!(n.title, "**定义：**foo");
            } else {
                panic!("expected note");
            }
            export_multi_html_document_with_assets(
                &plan,
                &HashMap::new(),
                &test_multi_opts("Book", &dir),
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap()
        });
        assert!(res.html.contains("**定义：**foo"), "{}", res.html);
        assert!(res.html.contains(r#"<h2 id="n1-c-d">"#), "{}", res.html);
        assert!(res.html.contains(r##"href="#n1-c-d""##), "{}", res.html);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_picker_plan_filter_and_descendant_selection() {
        let dir = std::env::temp_dir().join(format!("marklore-picker-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("alpha")).unwrap();
        fs::create_dir_all(dir.join("beta")).unwrap();
        fs::write(dir.join("alpha/one.md"), "# First Note\n\nBody 1\n").unwrap();
        fs::write(dir.join("alpha/two.md"), "# Second Match\n\nBody 2\n").unwrap();
        fs::write(dir.join("beta/three.md"), "# Third Note\n\nBody 3\n").unwrap();

        let plan = plan_library_picker_cancellable(
            &[dir.clone()],
            &[],
            &HashMap::new(),
            &[],
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan.note_count, 3);
        let alpha_ix = plan
            .items
            .iter()
            .position(|it| matches!(it, PlanItem::Folder(f) if f.title == "alpha"))
            .unwrap();
        let desc = folder_descendant_notes(&plan.items, alpha_ix);
        assert_eq!(desc.len(), 2);

        let vis_match = visible_picker_indices(&plan.items, "Second");
        assert!(vis_match.contains(&alpha_ix));
        assert_eq!(vis_match.len(), 2); // alpha folder + Second Match note

        let vis_folder = visible_picker_indices(&plan.items, "beta");
        assert_eq!(vis_folder.len(), 2); // beta folder + Third Note

        let mut checked = vec![false; plan.items.len()];
        for ix in desc {
            checked[ix] = true;
        }
        let filtered = filter_plan_by_checked(&plan, &checked);
        assert_eq!(filtered.note_count, 2);
        assert!(filtered.items.iter().any(|it| matches!(it, PlanItem::Folder(f) if f.title == "alpha")));
        assert!(!filtered.items.iter().any(|it| matches!(it, PlanItem::Folder(f) if f.title == "beta")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn paged_single_html_redirects_folders_adds_crumb_pager_and_respects_pdf() {
        let dir = std::env::temp_dir().join(format!("marklore-paged-html-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("chap")).unwrap();
        fs::write(dir.join("intro.md"), "# 导言\n\n前往 [章节](chap/) 或 [正文](chap/body.md#细节)[^f]。\n\n[^f]: 脚注内容\n").unwrap();
        fs::write(dir.join("chap/body.md"), "# 正文\n\n## 细节\n\n回到 [导言](../intro.md)。\n").unwrap();
        fs::write(dir.join("_目录.md"), "- [导言](intro.md)\n- [章节](chap/)\n  - [正文](chap/body.md)\n").unwrap();

        let plan = plan_folder_export(&dir, true, false, &HashMap::new());
        let mut opts = test_multi_opts("合集", &dir);
        opts.paged = true;
        opts.export.toc = true;
        struct TestAssets;
        impl ExportAssets for TestAssets {
            fn font_css(&self, _: &ExportOptions, _: &BTreeSet<char>, _: &BTreeSet<char>) -> String {
                String::new()
            }
        }
        let mut formulas = PlainFormulaRenderer;
        let mut assets = TestAssets;
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &opts,
            &mut formulas,
            &NoopHighlighter,
            &mut assets,
            None,
            |_, _| {},
        )
        .unwrap();

        assert!(res.html.contains(r#"class="with-toc export-page-breaks export-paged""#));
        assert!(res.html.contains(r#"class="export-note depth-0 export-note-first export-page-break" id="n1""#)
            || res.html.contains(r#"class="export-note depth-0 export-note-first" id="n1""#));
        assert!(res.html.contains(r#"<div class="export-paged-crumb">合集 · 1 / 2</div>"#));
        assert!(res.html.contains(r#"<div class="export-paged-crumb">章节 · 2 / 2</div>"#));
        assert!(res.html.contains(r##"<a class="export-pager-next" href="#n2">正文 →</a>"##));
        assert!(res.html.contains(r##"<a class="export-pager-prev" href="#n1">← 导言</a>"##));
        // Folder links and TOC entries redirect to first note inside folder (#n2), never #f1.
        assert!(res.html.contains(r##"href="#n2""##));
        assert!(res.html.contains(r##"href="#n2-细节""##));
        assert!(res.html.contains(r##"href="#n1-fn1""##));
        assert!(!res.html.contains(r##"href="#f1""##));

        // When PDF mode is enabled, export-paged is disabled even if paged=true.
        let mut pdf_opts = opts;
        pdf_opts.export.pdf = true;
        let pdf_res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &pdf_opts,
            &mut formulas,
            &NoopHighlighter,
            &mut assets,
            None,
            |_, _| {},
        )
        .unwrap();
        let pdf_body = pdf_res.html.split("<body").nth(1).unwrap();
        assert!(!pdf_body.contains("export-paged"));
        assert!(!pdf_body.contains("export-pager"));
        assert!(!pdf_body.contains("export-note-first"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unc_links_and_images_are_rejected_without_filesystem_access() {
        let unc_inputs = [
            "//nonexistent.invalid/share/a.md",
            r"\\nonexistent.invalid\share\a.md",
            r"file:///\\nonexistent.invalid\share\a.md",
            "file://///nonexistent.invalid/share/a.md",
            "file:////nonexistent.invalid/share/a.md",
            "file://nonexistent.invalid/share/a.md",
            "FILE:////nonexistent.invalid/share/a.md",
            "file://localhost///nonexistent.invalid/share/a.md",
            "%2F%2Fnonexistent.invalid/share/a.md",
        ];
        let base = Path::new("/tmp/notes/main.md");
        for target in unc_inputs {
            assert!(crate::export::is_unc_target(target), "expected UNC: {target}");
            assert!(
                resolve_local_target_keys(Some(base), target).is_empty(),
                "expected empty keys for UNC: {target}"
            );
        }
        assert!(!crate::export::is_unc_target("file:///C:/notes/a.md"));
        assert!(!crate::export::is_unc_target("file:///tmp/notes/a.md"));
        assert!(!resolve_local_target_keys(Some(base), "file:///C:/notes/a.md").is_empty());
        assert!(!resolve_local_target_keys(Some(base), "file:///tmp/notes/a.md").is_empty());

        let md = concat!(
            "# UNC\n\n",
            "[smb](//nonexistent.invalid/share/a.md)\n\n",
            "[smb2](file:///\\\\nonexistent.invalid\\share\\b.md)\n\n",
            "![img1](//nonexistent.invalid/share/a.png)\n\n",
            "![img2](file://///nonexistent.invalid/share/b.png)\n",
        );
        let plan = plan_tab_group_export(vec![(Some(base.to_path_buf()), "UNC".into(), md.into())]);
        let opts = MultiExportOptions {
            title: "UNC".into(),
            page_breaks: false,
            paged: false,
            library_roots: vec![PathBuf::from("/tmp/notes")],
            image_grants: ImageGrants::default(),
            export: ExportOptions {
                name: "UNC".into(),
                toc: false,
                ..Default::default()
            },
        };
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &opts,
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(!res.html.contains("nonexistent.invalid/share/a.md"));
        assert!(!res.html.contains("nonexistent.invalid\\share\\b.md"));
        assert_eq!(res.embedded_images, 0);
        assert_eq!(res.warnings.len(), 2);
    }

    #[test]
    fn pictures_left_out_are_named_before_the_other_warnings_of_all_notes() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-left-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["big1.png", "big2.png", "big3.png"] {
            fs::File::create(dir.join(name)).unwrap().set_len(crate::export::MAX_IMAGE_BYTES as u64 + 1).unwrap();
        }
        let remote = "![r](https://example.com/a.png)\n\n";
        let plan = plan_tab_group_export(vec![
            (Some(dir.join("a.md")), "A".into(), format!("{remote}![1](big1.png)\n\n![2](big2.png)\n")),
            (Some(dir.join("b.md")), "B".into(), format!("{remote}![3](big3.png)\n")),
        ]);
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &test_multi_opts("合集", &dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            res.warnings,
            [
                "A：单张导出图片上限为 20 MB：big1.png",
                "A：单张导出图片上限为 20 MB：big2.png",
                "B：单张导出图片上限为 20 MB：big3.png",
                "A：r（远程图片默认禁用）",
                "B：r（远程图片默认禁用）",
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_counts_once_against_the_size_limit() {
        let dir = std::env::temp_dir().join(format!("marklore-multi-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // About 26 MB each in the page, which may hold 96 MB.
        let picture = fs::File::create(dir.join("near.png")).unwrap();
        picture.set_len(crate::export::MAX_IMAGE_BYTES as u64 - 1).unwrap();
        let export = |pictures: usize| {
            let notes = (0..pictures).map(|i| {
                (Some(dir.join(format!("{i}.md"))), i.to_string(), "![N](near.png)\n".to_string())
            });
            export_multi_html_document_with_assets(
                &plan_tab_group_export(notes.collect()),
                &HashMap::new(),
                &test_multi_opts("合集", &dir),
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
        };
        assert_eq!(export(3).unwrap().embedded_images, 3);
        assert_eq!(export(4).unwrap_err().0, html_too_large(false).0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn combined_pdf_folded_h5_keeps_h6_child_inside_fold() {
        // Leading H2 at depth 1 sets body_min_lvl=3, heading_shift=1, so H5 and H6 both clamp to <h6>.
        let md = "## Intro\n\n##### Parent\n\nParent body\n\n###### Child\n\nChild body\n";
        let mut folded = HashSet::new();
        folded.insert(1usize); // Parent (H5)
        let plan = MultiExportPlan {
            items: vec![
                PlanItem::Folder(PlannedFolder {
                    path: PathBuf::from("/tmp/folder"),
                    title: "Folder".into(),
                    depth: 0,
                }),
                PlanItem::Note(PlannedNote {
                    path: Some(PathBuf::from("/tmp/folder/note.md")),
                    title: "Note".into(),
                    index_label: None,
                    depth: 1,
                    listed: true,
                    inline_markdown: Some(md.into()),
                    folded_headings: folded,
                    est_bytes: md.len() as u64,
                }),
            ],
            note_count: 1,
            ..Default::default()
        };
        let mut export = ExportOptions {
            name: "Combined".into(),
            pdf: true,
            pdf_expand_folds: false,
            toc: false,
            ..Default::default()
        };
        export.interactive_folds = true;
        let opts = MultiExportOptions {
            title: "Combined".into(),
            page_breaks: false,
            paged: false,
            library_roots: vec![PathBuf::from("/tmp")],
            image_grants: ImageGrants::default(),
            export,
        };
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &opts,
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        let art = &res.html[res.html.find("<article>").unwrap()..res.html.find("</article>").unwrap()];
        // Both headings clamp to <h6>, but Parent (H5) is closed and must contain Child (H6) inside its <details>.
        let parent_start = art.find("<details class=\"note-section\"><summary class=\"section-head\"><h6").unwrap();
        let after_parent = &art[parent_start..];
        let child_pos = after_parent.find(">Child</h6>").unwrap();
        let first_close = after_parent.find("</details>").unwrap();
        assert!(
            child_pos < first_close,
            "H6 child escaped folded H5 parent: {after_parent}"
        );
    }

    pub(super) fn html_snippet_around(html: &str, needle: &str) -> String {
        if let Some(pos) = html.find(needle) {
            let mut start = pos.saturating_sub(150);
            while start > 0 && !html.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = (pos + needle.len() + 150).min(html.len());
            while end < html.len() && !html.is_char_boundary(end) {
                end += 1;
            }
            html[start..end].to_string()
        } else {
            let base = html.find("<article").unwrap_or(0);
            let mut end = (base + 300).min(html.len());
            while end < html.len() && !html.is_char_boundary(end) {
                end += 1;
            }
            format!("(missing {needle:?}; article={:?})", &html[base..end])
        }
    }

    pub(super) fn heading_id_for_label(html: &str, tag: &str, label: &str) -> String {
        let prefix = format!("<{tag} id=\"");
        let suffix = format!(">{label}</{tag}>");
        let mut rest = html;
        while let Some(pos) = rest.find(&prefix) {
            let after = &rest[pos + prefix.len()..];
            if let Some(q) = after.find('"') {
                let id = &after[..q];
                if after[q + 1..].starts_with(&suffix) {
                    return id.to_string();
                }
            }
            rest = &rest[pos + prefix.len()..];
        }
        panic!(
            "missing <{tag} id=\"...\">{label}</{tag}> near: {}",
            html_snippet_around(html, label)
        );
    }

    #[test]
    fn synthesized_title_does_not_take_heading_slug_and_links_stay_accurate() {
        let root = std::env::temp_dir().join(format!("marklore-multi-title-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        for (case, title_text) in [("same-title", "Methods"), ("dropped-mark", "Ⓐ Methods")] {
            let dir = root.join(case);
            fs::create_dir_all(&dir).unwrap();
            let first_md = format!("---\ntitle: {title_text}\n---\n\n## Methods\n\nBody\n\n## -title\n");
            fs::write(dir.join("first.md"), &first_md).unwrap();
            fs::write(
                dir.join("second.md"),
                "# Second\n\n[To heading](first.md#methods) [To note](first.md) [To dash](first.md#-title)\n",
            )
            .unwrap();

            let single = export_html_document(
                &first_md,
                &ExportOptions {
                    name: "first".into(),
                    ..Default::default()
                },
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
            )
            .unwrap();
            let single_heading_id = heading_id_for_label(&single.html, "h2", "Methods");
            assert_eq!(single_heading_id, "methods");

            let plan = plan_folder_export(&dir, false, true, &HashMap::new());
            let res = export_multi_html_document_with_assets(
                &plan,
                &HashMap::new(),
                &test_multi_opts("Book", &dir),
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap();

            let combined_heading_id = heading_id_for_label(&res.html, "h2", "Methods");
            assert_eq!(combined_heading_id, format!("n1-{single_heading_id}"), "{case}");
            assert!(
                res.html.contains(&format!(r#"<h1 id="n1:title" class="note-title">{title_text}</h1>"#)),
                "{case}: {}",
                html_snippet_around(&res.html, title_text)
            );
            assert!(
                res.html.contains(&format!(r##"<li class="toc-l1"><a href="#n1:title">{title_text}</a></li>"##)),
                "{case}: {}",
                html_snippet_around(&res.html, title_text)
            );
            assert!(
                res.html.contains(&format!(r##"<a href="#{combined_heading_id}" rel="noreferrer">To heading</a>"##)),
                "{case}: {}",
                html_snippet_around(&res.html, "To heading")
            );
            assert!(
                res.html.contains(r##"<a href="#n1" rel="noreferrer">To note</a>"##),
                "{case}: {}",
                html_snippet_around(&res.html, "To note")
            );
            assert!(
                res.html.contains(r#"<section class="export-note depth-0" id="n1">"#),
                "{case}: {}",
                html_snippet_around(&res.html, "export-note")
            );
            assert!(
                res.html.contains(r#"<h2 id="n1--title">-title</h2>"#),
                "{case}: {}",
                html_snippet_around(&res.html, "-title")
            );
            assert!(
                res.html.contains(r##"<a href="#n1--title" rel="noreferrer">To dash</a>"##),
                "{case}: {}",
                html_snippet_around(&res.html, "To dash")
            );
        }

        // Filename fallback title matching a body heading behaves identically.
        let fb_dir = root.join("fallback");
        fs::create_dir_all(&fb_dir).unwrap();
        let fb_first_md = "## Methods\n\nBody\n";
        fs::write(fb_dir.join("Methods.md"), fb_first_md).unwrap();
        fs::write(
            fb_dir.join("second.md"),
            "# Second\n\n[To heading](Methods.md#methods) [To note](Methods.md)\n",
        )
        .unwrap();
        let fb_single = export_html_document(
            fb_first_md,
            &ExportOptions {
                name: "Methods".into(),
                ..Default::default()
            },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap();
        let fb_single_id = heading_id_for_label(&fb_single.html, "h2", "Methods");
        assert_eq!(fb_single_id, "methods");

        let fb_plan = plan_folder_export(&fb_dir, false, true, &HashMap::new());
        let fb_res = export_multi_html_document_with_assets(
            &fb_plan,
            &HashMap::new(),
            &test_multi_opts("Book", &fb_dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(heading_id_for_label(&fb_res.html, "h2", "Methods"), format!("n1-{fb_single_id}"));
        assert!(
            fb_res.html.contains(r#"<h1 id="n1:title" class="note-title">Methods</h1>"#),
            "{}",
            html_snippet_around(&fb_res.html, "Methods")
        );
        assert!(
            fb_res.html.contains(r##"<a href="#n1-methods" rel="noreferrer">To heading</a>"##),
            "{}",
            html_snippet_around(&fb_res.html, "To heading")
        );
        assert!(
            fb_res.html.contains(r##"<a href="#n1" rel="noreferrer">To note</a>"##),
            "{}",
            html_snippet_around(&fb_res.html, "To note")
        );
        assert!(
            fb_res.html.contains(r#"<section class="export-note depth-0" id="n1">"#),
            "{}",
            html_snippet_around(&fb_res.html, "export-note")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_page_without_heading_uses_folder_name_not_index_stem_and_strips_verbatim_errors() {
        let dir = std::env::temp_dir().join(format!("marklore-export-multi-idx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let guide = dir.join("Guide");
        fs::create_dir_all(&guide).unwrap();
        let idx = guide.join("_目录.md");
        fs::write(&idx, "- [A](a.md)\n").unwrap();

        let (plain_title, _) = preview_note_info(&idx, None, &HashMap::new());
        assert_eq!(plain_title, "Guide");

        let plan = plan_tab_group_export(vec![(
            Some(idx.clone()),
            "_目录".to_string(),
            "- [A](a.md)\n".to_string(),
        )]);
        let res = export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &test_multi_opts("Book", &dir),
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(res.html.contains(r#"<h1 id="n1:title" class="note-title">Guide</h1>"#), "{}", html_snippet_around(&res.html, "note-title"));
        assert!(!res.html.contains(r#"<h1 id="n1:title" class="note-title">_目录</h1>"#));

        fs::write(&idx, "# 自定义标题\n\n- [A](a.md)\n").unwrap();
        let (heading_title, _) = preview_note_info(&idx, None, &HashMap::new());
        assert_eq!(heading_title, "自定义标题");

        let missing = PlannedNote {
            path: Some(PathBuf::from(r"\\?\D:\missing\note.md")),
            title: "note".to_string(),
            index_label: None,
            depth: 0,
            listed: true,
            inline_markdown: None,
            folded_headings: Default::default(),
            est_bytes: 0,
        };
        let err = match prescan_note(&missing, 1, &HashMap::new()) {
            Ok(_) => panic!("expected read error for missing note"),
            Err(e) => e.to_string(),
        };
        assert_eq!(err, r"无法读取笔记：D:\missing\note.md");
        assert!(!err.contains(r"\\?\"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
