//! HTML folder export with shared `_assets/` and relative `.html` links (`marklore-core`, no GUI).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::backlinks::{MAX_DIRS, is_note_file, note_stem, path_key};
use crate::backups::sha256_hex;
use crate::export::{
    CachedExportImage, CodeHighlighter, ExportAssets, ExportContext, ExportDestination,
    ExportError, FmTitleMode, FootnoteState, FormulaRenderer, FragmentResolution, HeadingEntry,
    LinkAction, MAX_EXPORT_BYTES, build_export_css, build_toc_with_title, collect_used_text,
    escape_html, render_markdown_body, render_properties_card,
    render_properties_card_with_title_mode, resolve_exported_fragment, validate_css,
};
use crate::htmltarget::HtmlTargets;
use crate::i18n::{is_en, t, tf};
use crate::library::link;
use crate::linktarget::{LinkTarget, Place};
use crate::properties::{behind_front, split_front};
use crate::treeops::find_index_file;

use super::{
    MultiExportOptions, MultiExportPlan, NoteTitleSource, PlanItem, PlannedNote, PrescannedNote,
    is_web_or_contact, prescan_note, read_text_with_draft, resolve_fragment,
    resolve_local_target_keys,
};

pub const MULTI_FOLDER_MAX_NOTES: usize = 5_000;
pub const MULTI_FOLDER_MAX_BYTES: u64 = 1024 * 1024 * 1024;

static FOLDER_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct FolderExportResult {
    pub note_count: usize,
    pub html_files: usize,
    pub media_files: usize,
    pub unique_image_reads: usize,
    pub out_of_set_links: usize,
    pub warnings: Vec<String>,
    pub total_bytes: u64,
    pub output_dir: PathBuf,
}

/// Returns `true` if `dir` exists and contains any `.md`/`.markdown`/`.mdown`/`.mkd`
/// files anywhere beneath it (skipping symlinks/junctions, capped at `MAX_DIRS`).
pub fn dir_contains_markdown_notes(dir: &Path) -> Result<bool, ExportError> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(ExportError::new(tf!("无法访问目标文件夹：{}", e))),
    };
    if link(&meta) || !meta.is_dir() {
        return Err(ExportError::new(t("导出目标必须是普通文件夹")));
    }

    let mut stack = vec![dir.to_path_buf()];
    let mut visited = HashSet::new();
    let mut dirs_visited = 0usize;

    while let Some(cur) = stack.pop() {
        if dirs_visited >= MAX_DIRS {
            break;
        }
        let canon = fs::canonicalize(&cur).unwrap_or_else(|_| cur.clone());
        if !visited.insert(canon) {
            continue;
        }
        dirs_visited += 1;
        let rd = fs::read_dir(&cur)
            .map_err(|e| ExportError::new(tf!("无法读取目标文件夹：{}", e)))?;
        for entry in rd.flatten() {
            let path = entry.path();
            let Ok(emeta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if link(&emeta) {
                continue;
            }
            if emeta.is_dir() {
                stack.push(path);
            } else if emeta.is_file() {
                if is_note_file(entry.file_name()) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

pub(crate) struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    pub(crate) fn create_near(target: &Path) -> Result<Self, ExportError> {
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|e| ExportError::new(tf!("无法准备导出目录：{}", e)))?;
        let base_dir = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        for _ in 0..16 {
            let name = format!(
                ".folio-export-dir-{}-{}.tmp",
                std::process::id(),
                FOLDER_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let candidate = base_dir.join(name);
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate, armed: true }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ExportError::new(tf!("无法创建临时导出目录：{}", e))),
            }
        }
        Err(ExportError::new(t("无法创建临时导出目录")))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

const MAX_SEGMENT_CHARS: usize = 120;
const MAX_SEGMENT_BYTES: usize = 200;

fn fold_key(s: &str) -> String {
    s.to_lowercase()
}

fn is_reserved_dos_stem(stem: &str) -> bool {
    let trimmed = stem.trim_end_matches(' ');
    let upper = trimmed.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn truncate_segment(s: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for ch in s.chars() {
        if chars >= max_chars || out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    out.trim().trim_end_matches(['.', ' ']).to_string()
}

fn escape_reserved_dos_stem(s: &str) -> String {
    let dot_pos = s.find('.');
    let stem = &s[..dot_pos.unwrap_or(s.len())];
    if is_reserved_dos_stem(stem) {
        match dot_pos {
            Some(pos) => format!("{}_{}", &s[..pos], &s[pos..]),
            None => format!("{s}_"),
        }
    } else {
        s.to_string()
    }
}

fn safe_segment(raw: &str, fallback: &str) -> String {
    let replaced: String = raw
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
    let mut s = truncate_segment(&replaced, MAX_SEGMENT_CHARS, MAX_SEGMENT_BYTES);
    if s.is_empty() || s == "." || s == ".." {
        s = truncate_segment(fallback, MAX_SEGMENT_CHARS, MAX_SEGMENT_BYTES);
        if s.is_empty() || s == "." || s == ".." {
            s = "item".to_string();
        }
    }
    let escaped = escape_reserved_dos_stem(&s);
    if escaped.chars().count() > MAX_SEGMENT_CHARS || escaped.len() > MAX_SEGMENT_BYTES {
        truncate_segment(&escaped, MAX_SEGMENT_CHARS, MAX_SEGMENT_BYTES)
    } else {
        escaped
    }
}

fn format_segment_with_suffix(stem: &str, suffix: &str) -> String {
    let suffix_chars = suffix.chars().count();
    let max_stem_chars = MAX_SEGMENT_CHARS.saturating_sub(suffix_chars).max(1);
    let max_stem_bytes = 240usize.saturating_sub(suffix.len()).max(1);
    let mut trimmed = truncate_segment(stem, max_stem_chars, max_stem_bytes);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        trimmed = "item".to_string();
    }
    escape_reserved_dos_stem(&format!("{trimmed}{suffix}"))
}

fn common_ancestor_dir(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let mut prefix: Vec<Component<'_>> = first.components().collect();
    for p in &paths[1..] {
        let comps: Vec<Component<'_>> = p.components().collect();
        let common_len = prefix
            .iter()
            .zip(comps.iter())
            .take_while(|(a, b)| {
                #[cfg(windows)]
                {
                    a.as_os_str().to_string_lossy().to_ascii_lowercase()
                        == b.as_os_str().to_string_lossy().to_ascii_lowercase()
                }
                #[cfg(not(windows))]
                {
                    a == b
                }
            })
            .count();
        prefix.truncate(common_len);
    }
    if !prefix.iter().any(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let mut out = PathBuf::new();
    for c in prefix {
        out.push(c.as_os_str());
    }
    Some(out)
}

fn path_components_relative(path: &Path, base: Option<&Path>) -> Option<Vec<String>> {
    let base = base?;
    let rel_buf = if let Ok(r) = path.strip_prefix(base) {
        r.to_path_buf()
    } else {
        let cp = fs::canonicalize(path).ok()?;
        let cb = fs::canonicalize(base).ok()?;
        cp.strip_prefix(&cb).ok()?.to_path_buf()
    };

    let mut segs = Vec::new();
    for comp in rel_buf.components() {
        if let Component::Normal(s) = comp {
            segs.push(s.to_string_lossy().into_owned());
        }
    }
    (!segs.is_empty()).then_some(segs)
}

struct FolderIndexMeta {
    rel_dir: String,
    index_rel_path: String,
    title: String,
    source_dir: Option<PathBuf>,
    direct_subfolders: Vec<(String, String)>,
    direct_notes: Vec<(String, String, bool)>,
}

struct PlannedOutputLayout {
    note_rel_paths: Vec<String>,
    note_rel_dirs: Vec<String>,
    folders: Vec<FolderIndexMeta>,
    folder_path_to_rel: HashMap<String, String>,
    folder_titles_by_rel: HashMap<String, String>,
}

fn plan_folder_layout(
    plan: &MultiExportPlan,
    base_root: Option<&Path>,
    root_title: &str,
) -> PlannedOutputLayout {
    let notes: Vec<&PlannedNote> = plan
        .items
        .iter()
        .filter_map(|it| match it {
            PlanItem::Note(n) => Some(n),
            PlanItem::Folder(_) => None,
        })
        .collect();

    let effective_base: Option<PathBuf> = base_root.map(Path::to_path_buf).or_else(|| {
        let parents: Vec<PathBuf> = notes
            .iter()
            .filter_map(|n| n.path.as_deref().and_then(Path::parent).map(Path::to_path_buf))
            .collect();
        if parents.len() == notes.len() && !parents.is_empty() {
            common_ancestor_dir(&parents)
        } else {
            None
        }
    });

    let mut used_in_dir: HashMap<String, HashSet<String>> = HashMap::new();
    {
        let root_used = used_in_dir.entry(String::new()).or_default();
        root_used.insert("index.html".to_string());
        root_used.insert("_assets".to_string());
    }

    let mut note_raw_dirs: Vec<Vec<String>> = Vec::with_capacity(notes.len());
    let mut note_raw_stems: Vec<String> = Vec::with_capacity(notes.len());
    let mut raw_chains: Vec<Vec<String>> = Vec::new();
    let mut seen_chains: HashSet<Vec<String>> = HashSet::new();

    for note in &notes {
        let (chain, raw_stem) = match note.path.as_deref() {
            Some(p) => {
                let raw_stem = p
                    .file_name()
                    .map(|n| note_stem(&n.to_string_lossy()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| note.title.clone());
                if let Some(mut segs) = path_components_relative(p, effective_base.as_deref()) {
                    segs.pop();
                    (segs, raw_stem)
                } else if let Some(parent_name) = p.parent().and_then(|d| d.file_name()) {
                    (vec![parent_name.to_string_lossy().into_owned()], raw_stem)
                } else {
                    (Vec::new(), raw_stem)
                }
            }
            None => (Vec::new(), note.title.clone()),
        };
        if !chain.is_empty() && seen_chains.insert(chain.clone()) {
            raw_chains.push(chain.clone());
        }
        note_raw_dirs.push(chain);
        note_raw_stems.push(raw_stem);
    }

    let mut folder_chains: Vec<(Vec<String>, &super::PlannedFolder)> = Vec::new();
    for item in &plan.items {
        if let PlanItem::Folder(f) = item
            && let Some(segs) = path_components_relative(&f.path, effective_base.as_deref())
        {
            if !segs.is_empty() && seen_chains.insert(segs.clone()) {
                raw_chains.push(segs.clone());
            }
            folder_chains.push((segs, f));
        }
    }

    let is_assets_root_chain = |chain: &[String]| -> bool {
        chain
            .first()
            .is_some_and(|s| safe_segment(s, "folder").eq_ignore_ascii_case("_assets"))
    };
    let mut ordered_chains: Vec<Vec<String>> = Vec::with_capacity(raw_chains.len());
    ordered_chains.extend(raw_chains.iter().filter(|c| !is_assets_root_chain(c)).cloned());
    ordered_chains.extend(raw_chains.into_iter().filter(|c| is_assets_root_chain(c)));

    let mut allocated_dirs: HashMap<Vec<String>, String> = HashMap::new();
    let mut fallback_source_dirs: HashMap<String, PathBuf> = HashMap::new();
    for chain in &ordered_chains {
        for depth in 0..chain.len() {
            let prefix = &chain[..=depth];
            if allocated_dirs.contains_key(prefix) {
                continue;
            }
            let parent_rel = if depth == 0 {
                String::new()
            } else {
                allocated_dirs[&chain[..depth]].clone()
            };
            let base_seg = safe_segment(&chain[depth], "folder");
            let used = used_in_dir.entry(fold_key(&parent_rel)).or_default();
            let mut cand = base_seg.clone();
            let mut n = 2usize;
            while !used.insert(fold_key(&cand)) {
                cand = format_segment_with_suffix(&base_seg, &format!("-{n}"));
                n += 1;
            }
            let child_rel = if parent_rel.is_empty() {
                cand
            } else {
                format!("{parent_rel}/{cand}")
            };
            used_in_dir
                .entry(fold_key(&child_rel))
                .or_default()
                .insert("index.html".to_string());
            if let Some(ref base) = effective_base {
                let mut src = base.clone();
                for s in prefix {
                    src.push(s);
                }
                fallback_source_dirs.insert(child_rel.clone(), src);
            }
            allocated_dirs.insert(prefix.to_vec(), child_rel);
        }
    }

    let mut note_rel_paths = Vec::with_capacity(notes.len());
    let mut note_rel_dirs = Vec::with_capacity(notes.len());
    for (ix, chain) in note_raw_dirs.iter().enumerate() {
        let rel_dir = if chain.is_empty() {
            String::new()
        } else {
            allocated_dirs[chain].clone()
        };
        let used = used_in_dir.entry(fold_key(&rel_dir)).or_default();
        let safe_stem = safe_segment(&note_raw_stems[ix], "Untitled");
        let base_stem = if safe_stem.eq_ignore_ascii_case("index") {
            "index-note".to_string()
        } else {
            safe_stem
        };
        let mut candidate = format_segment_with_suffix(&base_stem, ".html");
        let mut n = 2usize;
        while !used.insert(fold_key(&candidate)) {
            candidate = format_segment_with_suffix(&base_stem, &format!("-{n}.html"));
            n += 1;
        }
        let rel_path = if rel_dir.is_empty() {
            candidate
        } else {
            format!("{rel_dir}/{candidate}")
        };
        note_rel_dirs.push(rel_dir);
        note_rel_paths.push(rel_path);
    }

    let mut folder_titles: HashMap<String, (String, Option<PathBuf>)> = HashMap::new();
    folder_titles.insert(
        String::new(),
        (root_title.to_string(), effective_base.clone()),
    );
    let mut folder_path_to_rel: HashMap<String, String> = HashMap::new();
    if let Some(ref base) = effective_base {
        folder_path_to_rel.insert(path_key(base), "index.html".to_string());
        if let Ok(canon) = fs::canonicalize(base) {
            folder_path_to_rel.insert(path_key(&canon), "index.html".to_string());
        }
        if let Some(idx) = find_index_file(base) {
            folder_path_to_rel.insert(path_key(&idx), "index.html".to_string());
            if let Ok(canon) = fs::canonicalize(&idx) {
                folder_path_to_rel.insert(path_key(&canon), "index.html".to_string());
            }
        }
    }

    for (segs, f) in folder_chains {
        let rel_dir = allocated_dirs[&segs].clone();
        let index_rel = if rel_dir.is_empty() {
            "index.html".to_string()
        } else {
            format!("{rel_dir}/index.html")
        };
        folder_titles
            .entry(rel_dir)
            .or_insert_with(|| (f.title.clone(), Some(f.path.clone())));
        folder_path_to_rel.insert(path_key(&f.path), index_rel.clone());
        if let Ok(canon) = fs::canonicalize(&f.path) {
            folder_path_to_rel.insert(path_key(&canon), index_rel.clone());
        }
        if let Some(idx) = find_index_file(&f.path) {
            folder_path_to_rel.insert(path_key(&idx), index_rel.clone());
            if let Ok(canon) = fs::canonicalize(&idx) {
                folder_path_to_rel.insert(path_key(&canon), index_rel);
            }
        }
    }

    let mut dir_map: BTreeMap<String, FolderIndexMeta> = BTreeMap::new();
    let ensure_folder_meta = |rel_dir: &str,
                              dir_map: &mut BTreeMap<String, FolderIndexMeta>,
                              folder_titles: &HashMap<String, (String, Option<PathBuf>)>| {
        if dir_map.contains_key(rel_dir) {
            return;
        }
        let index_rel_path = if rel_dir.is_empty() {
            "index.html".to_string()
        } else {
            format!("{rel_dir}/index.html")
        };
        let (title, source_dir) = folder_titles.get(rel_dir).cloned().unwrap_or_else(|| {
            let seg = rel_dir.rsplit('/').next().unwrap_or(root_title);
            let src = fallback_source_dirs
                .get(rel_dir)
                .cloned()
                .or_else(|| effective_base.as_deref().map(|b| b.join(rel_dir)));
            (seg.to_string(), src)
        });
        dir_map.insert(
            rel_dir.to_string(),
            FolderIndexMeta {
                rel_dir: rel_dir.to_string(),
                index_rel_path,
                title,
                source_dir,
                direct_subfolders: Vec::new(),
                direct_notes: Vec::new(),
            },
        );
    };

    ensure_folder_meta("", &mut dir_map, &folder_titles);
    let mut registered_subdirs: HashSet<(String, String)> = HashSet::new();

    for (note_ix, note) in notes.iter().enumerate() {
        let rel_dir = &note_rel_dirs[note_ix];
        let rel_path = &note_rel_paths[note_ix];
        let parts: Vec<&str> = if rel_dir.is_empty() {
            Vec::new()
        } else {
            rel_dir.split('/').collect()
        };
        let mut parent = String::new();
        for seg in &parts {
            let child = if parent.is_empty() {
                (*seg).to_string()
            } else {
                format!("{parent}/{seg}")
            };
            ensure_folder_meta(&parent, &mut dir_map, &folder_titles);
            ensure_folder_meta(&child, &mut dir_map, &folder_titles);
            if registered_subdirs.insert((parent.clone(), child.clone())) {
                let child_title = dir_map
                    .get(&child)
                    .map(|m| m.title.clone())
                    .unwrap_or_else(|| (*seg).to_string());
                let child_index = format!("{child}/index.html");
                if let Some(pm) = dir_map.get_mut(&parent) {
                    pm.direct_subfolders.push((child_title, child_index));
                }
            }
            parent = child;
        }
        ensure_folder_meta(rel_dir, &mut dir_map, &folder_titles);
        if let Some(fm) = dir_map.get_mut(rel_dir) {
            fm.direct_notes
                .push((note.title.clone(), rel_path.clone(), note.listed));
        }
    }

    let folder_titles_by_rel = dir_map
        .iter()
        .map(|(k, v)| (k.clone(), v.title.clone()))
        .collect();

    PlannedOutputLayout {
        note_rel_paths,
        note_rel_dirs,
        folders: dir_map.into_values().collect(),
        folder_path_to_rel,
        folder_titles_by_rel,
    }
}

fn encode_rel_url_path(rel: &str) -> String {
    rel.split('/')
        .map(|part| {
            let mut out = String::with_capacity(part.len());
            for ch in part.chars() {
                match ch {
                    ' ' => out.push_str("%20"),
                    '#' => out.push_str("%23"),
                    '?' => out.push_str("%3F"),
                    '%' => out.push_str("%25"),
                    '<' => out.push_str("%3C"),
                    '>' => out.push_str("%3E"),
                    '"' => out.push_str("%22"),
                    '\\' => out.push_str("%5C"),
                    c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                        out.push_str(&format!("%{:02X}", c as u32));
                    }
                    _ => out.push(ch),
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn relative_posix_href(from_rel: &str, to_rel: &str) -> String {
    let from_dir: Vec<&str> = match from_rel.rsplit_once('/') {
        Some((d, _)) if !d.is_empty() => d.split('/').collect(),
        _ => Vec::new(),
    };
    let to_parts: Vec<&str> = to_rel.split('/').collect();
    let to_dir_len = to_parts.len().saturating_sub(1);
    let mut common = 0usize;
    while common < from_dir.len()
        && common < to_dir_len
        && fold_key(from_dir[common]) == fold_key(to_parts[common])
    {
        common += 1;
    }
    let mut rel_parts: Vec<&str> = vec![".."; from_dir.len() - common];
    rel_parts.extend_from_slice(&to_parts[common..]);
    encode_rel_url_path(&rel_parts.join("/"))
}

fn root_prefix_for(rel_file: &str) -> String {
    "../".repeat(rel_file.matches('/').count())
}

fn write_bytes_checked(
    path: &Path,
    bytes: &[u8],
    total_bytes: &mut u64,
) -> Result<(), ExportError> {
    *total_bytes = total_bytes.saturating_add(bytes.len() as u64);
    if *total_bytes > MULTI_FOLDER_MAX_BYTES {
        return Err(ExportError::new(
            t("导出内容总体积超过 1 GB 上限，请减少所选笔记数量后重试"),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ExportError::new(tf!("无法创建导出子目录：{}", e)))?;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| ExportError::new(tf!("无法写入导出文件：{}", e)))?;
    f.write_all(bytes)
        .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)))?;
    Ok(())
}

fn format_folder_html_page(
    title: &str,
    root_prefix: &str,
    nav_html: &str,
    crumb_html: &str,
    article_html: &str,
    notices_href: Option<&str>,
    folds_expanded: bool,
) -> String {
    let title_clean: String = if title.trim().is_empty() {
        "Untitled".to_string()
    } else {
        title.chars().take(500).collect()
    };
    let css_href = encode_rel_url_path(&format!("{root_prefix}_assets/export.css"));
    // Same body classes as single-note export (`assemble_html_document`).
    let body_cls = match (!nav_html.is_empty(), folds_expanded) {
        (false, false) => "",
        (true, false) => " class=\"with-toc\"",
        (false, true) => " class=\"export-folds-expanded\"",
        (true, true) => " class=\"with-toc export-folds-expanded\"",
    };
    let footer = match notices_href {
        Some(href) => format!(
            "<footer class=\"export-folder-footer\"><a href=\"{}\">{}</a></footer>",
            escape_html(&encode_rel_url_path(href)),
            escape_html(t("开源字体与组件许可声明")),
        ),
        None => String::new(),
    };
    let html_lang = if is_en() { "en" } else { "zh-CN" };
    format!(
        r#"<!doctype html><html lang="{html_lang}"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{}</title><link rel="stylesheet" href="{css_href}"></head><body{body_cls}>{nav_html}<article>{crumb_html}{article_html}{footer}</article></body></html>"#,
        escape_html(&title_clean)
    )
}

fn is_dir_empty(dir: &Path) -> Result<bool, ExportError> {
    let mut rd = fs::read_dir(dir).map_err(|e| ExportError::new(tf!("无法读取目标文件夹：{}", e)))?;
    match rd.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(e)) => Err(ExportError::new(tf!("无法读取目标文件夹：{}", e))),
    }
}

fn unique_subfolder_path(parent: &Path, title: &str) -> Result<PathBuf, ExportError> {
    let mut existing = HashSet::new();
    let rd = fs::read_dir(parent).map_err(|e| ExportError::new(tf!("无法读取目标文件夹：{}", e)))?;
    for entry in rd.flatten() {
        existing.insert(fold_key(&entry.file_name().to_string_lossy()));
    }
    let base = safe_segment(title, t("导出笔记"));
    let mut candidate_name = base.clone();
    let mut n = 2usize;
    loop {
        let key = fold_key(&candidate_name);
        let cand_path = parent.join(&candidate_name);
        if !existing.contains(&key)
            && matches!(fs::symlink_metadata(&cand_path), Err(e) if e.kind() == ErrorKind::NotFound)
        {
            return Ok(cand_path);
        }
        candidate_name = format_segment_with_suffix(&base, &format!("-{n}"));
        n += 1;
    }
}

fn move_entry_no_overwrite(from: &Path, to: &Path) -> Result<(), ExportError> {
    let from_meta = fs::symlink_metadata(from)
        .map_err(|e| ExportError::new(tf!("检查临时导出文件失败：{}", e)))?;
    if link(&from_meta) {
        return Err(ExportError::new(t("导出内容包含符号链接或联接点，已中止")));
    }
    match fs::symlink_metadata(to) {
        Ok(m) if link(&m) => {
            return Err(ExportError::new(t("导出目标包含符号链接或联接点，已中止")));
        }
        Ok(_) => return Err(ExportError::new(t("导出目标存在同名文件或文件夹冲突"))),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(ExportError::new(tf!("检查导出目标失败：{}", e))),
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from_meta.is_dir() {
        fs::create_dir(to).map_err(|e| ExportError::new(tf!("无法创建导出目录：{}", e)))?;
        let res = (|| -> Result<(), ExportError> {
            let rd = fs::read_dir(from)
                .map_err(|e| ExportError::new(tf!("无法读取临时导出目录：{}", e)))?;
            for entry in rd {
                let entry = entry.map_err(|e| ExportError::new(tf!("读取临时导出目录失败：{}", e)))?;
                move_entry_no_overwrite(&entry.path(), &to.join(entry.file_name()))?;
            }
            let _ = fs::remove_dir(from);
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_dir_all(to);
        }
        res
    } else if from_meta.is_file() {
        let mut src_f =
            fs::File::open(from).map_err(|e| ExportError::new(tf!("读取临时导出文件失败：{}", e)))?;
        let mut dst_f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)
            .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)))?;
        let copied = std::io::copy(&mut src_f, &mut dst_f)
            .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)));
        drop(src_f);
        drop(dst_f);
        if let Err(e) = copied {
            let _ = fs::remove_file(to);
            return Err(e);
        }
        let _ = fs::remove_file(from);
        Ok(())
    } else {
        Err(ExportError::new(t("临时导出条目类型不受支持")))
    }
}

fn move_staging_into_empty_dir(src: &Path, dst: &Path) -> Result<(), ExportError> {
    let dst_meta = fs::symlink_metadata(dst)
        .map_err(|e| ExportError::new(tf!("无法访问目标文件夹：{}", e)))?;
    if link(&dst_meta) || !dst_meta.is_dir() {
        return Err(ExportError::new(t("导出目标必须是普通文件夹")));
    }
    if !is_dir_empty(dst)? {
        return Err(ExportError::new(t("导出目标文件夹在导出期间变为非空，已中止")));
    }
    let rd = fs::read_dir(src).map_err(|e| ExportError::new(tf!("无法读取临时导出目录：{}", e)))?;
    let mut created: Vec<PathBuf> = Vec::new();
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                for p in created.into_iter().rev() {
                    if let Ok(m) = fs::symlink_metadata(&p) {
                        if m.is_dir() && !link(&m) {
                            let _ = fs::remove_dir_all(&p);
                        } else {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
                return Err(ExportError::new(tf!("读取临时导出目录失败：{}", e)));
            }
        };
        let to = dst.join(entry.file_name());
        if let Err(err) = move_entry_no_overwrite(&entry.path(), &to) {
            for p in created.into_iter().rev() {
                if let Ok(m) = fs::symlink_metadata(&p) {
                    if m.is_dir() && !link(&m) {
                        let _ = fs::remove_dir_all(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            return Err(err);
        }
        created.push(to);
    }
    Ok(())
}

fn check_no_open_note_under_dest(
    dest: &Path,
    open_note_paths: &[PathBuf],
) -> Result<(), ExportError> {
    let dest_key = path_key(dest);
    let canon_dest = fs::canonicalize(dest).ok().map(|p| path_key(&p));
    for open in open_note_paths {
        if open.as_os_str().is_empty() {
            continue;
        }
        let canon = fs::canonicalize(open).unwrap_or_else(|_| open.clone());
        let ok_raw = path_key(&canon);
        let matches_raw = ok_raw == dest_key || ok_raw.starts_with(&format!("{dest_key}/"));
        let matches_canon = canon_dest.as_ref().is_some_and(|cd| {
            ok_raw == *cd || ok_raw.starts_with(&format!("{cd}/"))
        });
        if matches_raw || matches_canon {
            return Err(ExportError::new(t("不能导出到包含已打开笔记的文件夹")));
        }
    }
    Ok(())
}

const FOLDER_CRUMB_CSS: &str = "\n.export-folder-crumb{margin:0 0 1.2em;font-family:var(--exp-ui-font);font-size:12px;line-height:16px;color:#68716e}\n.export-folder-crumb a{color:#68716e;text-decoration:none}\n.export-folder-crumb a:hover{color:#20675d;text-decoration:underline}\n.export-index-list{margin:1em 0;padding-left:1.4em}\n.export-index-list li{margin:.4em 0}\n.export-folder-footer{margin-top:3em;padding-top:1em;border-top:1px solid #d9ddda;font-family:var(--exp-ui-font);font-size:12px;color:#68716e}\n.export-folder-footer a{color:#68716e;text-decoration:none}\n.export-folder-footer a:hover{color:#20675d;text-decoration:underline}\n@media print{.export-folder-crumb,.export-folder-footer{display:none}}\n";

// Folder/ZIP pages have no per-note ID prefix (`id_prefix: None`), so body headings
// use raw slugs from `heading_slug` (which never emits `:`), footnotes use `fn*`/`fnref*`,
// and TOC chrome uses `export-toc-panel`. `note:title` cannot collide with any of them.
const SYNTHESIZED_TITLE_ID: &str = "note:title";

fn resolve_folder_frag(target: &PrescannedNote, anchor: Option<&str>) -> String {
    let resolved = resolve_fragment(target, anchor);
    resolved.strip_prefix('-').unwrap_or(&resolved).to_string()
}

struct MediaSinkState<'a> {
    staging_dir: &'a Path,
    media_by_hash: HashMap<String, String>,
    used_media_names: HashSet<String>,
    written_bytes: u64,
}

impl<'a> MediaSinkState<'a> {
    fn new(staging_dir: &'a Path) -> Self {
        Self {
            staging_dir,
            media_by_hash: HashMap::new(),
            used_media_names: HashSet::new(),
            written_bytes: 0,
        }
    }

    fn store(
        &mut self,
        bytes: &[u8],
        orig_name: Option<&str>,
        mime: &str,
    ) -> Result<String, ExportError> {
        if mime.eq_ignore_ascii_case("image/svg+xml")
            || orig_name.is_some_and(|n| {
                Path::new(n)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            })
        {
            return Err(ExportError::new(t("SVG 图片不得写入独立媒体文件")));
        }
        let hash = sha256_hex(bytes);
        let rel_media = if let Some(existing) = self.media_by_hash.get(&hash) {
            existing.clone()
        } else {
            let raw_name = orig_name.unwrap_or_else(|| match mime {
                "image/png" => "image.png",
                "image/jpeg" => "image.jpg",
                "image/gif" => "image.gif",
                "image/webp" => "image.webp",
                _ => "image.bin",
            });
            let safe_name = safe_segment(raw_name, "image.bin");
            let prefix12 = &hash[..12];
            let mut file_seg =
                truncate_segment(&format!("{prefix12}-{safe_name}"), MAX_SEGMENT_CHARS, MAX_SEGMENT_BYTES);
            let mut n = 2usize;
            while !self.used_media_names.insert(fold_key(&file_seg)) {
                file_seg = truncate_segment(
                    &format!("{prefix12}-{n}-{safe_name}"),
                    MAX_SEGMENT_CHARS,
                    MAX_SEGMENT_BYTES,
                );
                n += 1;
            }
            let rel = format!("_assets/media/{file_seg}");
            let out_path = self.staging_dir.join(&rel);
            write_bytes_checked(&out_path, bytes, &mut self.written_bytes)?;
            self.media_by_hash.insert(hash, rel.clone());
            rel
        };
        Ok(encode_rel_url_path(&rel_media))
    }
}

/// Text supplied by the plan already has a stable lifetime. Other pages
/// occupy consecutive byte ranges in one staging file.
enum NoteText<'a> {
    Inline(&'a str),
    Stored(u64, usize),
}

impl NoteText<'_> {
    fn read(&self, file: &mut fs::File) -> Result<String, ExportError> {
        match self {
            Self::Inline(text) => Ok((*text).to_owned()),
            Self::Stored(offset, len) => {
                let mut bytes = vec![0; *len];
                file.seek(SeekFrom::Start(*offset))
                    .and_then(|_| file.read_exact(&mut bytes))
                    .map_err(|e| ExportError::new(tf!("读取临时导出文件失败：{}", e)))?;
                String::from_utf8(bytes)
                    .map_err(|e| ExportError::new(tf!("读取临时导出文件失败：{}", e)))
            }
        }
    }
}

pub(crate) fn stage_html_folder_with_assets(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    opts: &MultiExportOptions,
    base_root: Option<&Path>,
    staging_dir: &Path,
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
    assets: &mut dyn ExportAssets,
    cancel: Option<&AtomicBool>,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<FolderExportResult, ExportError> {
    if plan.note_count == 0 {
        return Err(ExportError::new(t("没有可导出的笔记")));
    }
    if plan.note_count > MULTI_FOLDER_MAX_NOTES {
        return Err(ExportError::new(tf!(
            "超出 HTML 文件夹导出上限（最多 {max} 篇笔记），请减少所选笔记数量",
            max => MULTI_FOLDER_MAX_NOTES
        )));
    }

    let layout = plan_folder_layout(plan, base_root, &opts.title);

    struct NoteMeta<'a> {
        note: &'a PlannedNote,
        stub: PrescannedNote,
        text: NoteText<'a>,
    }

    let mut notes_meta: Vec<NoteMeta<'_>> = Vec::with_capacity(plan.note_count);
    let mut note_footnotes: Vec<Option<crate::footnotes::FootnoteIndex>> =
        Vec::with_capacity(plan.note_count);
    let mut in_set_notes: HashMap<String, usize> = HashMap::new();
    // Both folder and zip exports own this directory through StagingGuard.
    // Failure (including failure to remove the snapshot) cancels publication.
    let snapshot_path = staging_dir.join(".folio-export-source.tmp");
    let mut snapshot = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&snapshot_path)
        .map_err(|e| ExportError::new(tf!("无法创建临时导出文件：{}", e)))?;
    let mut offset = 0u64;
    let mut note_seq = 0usize;

    for item in &plan.items {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ExportError::cancelled());
        }
        if let PlanItem::Note(n) = item {
            note_seq += 1;
            let mut pre: PrescannedNote = prescan_note(n, note_seq, open_drafts)?;
            let text = if let Some(inline) = n.inline_markdown.as_deref() {
                NoteText::Inline(inline)
            } else {
                snapshot.write_all(pre.markdown.as_bytes())
                    .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)))?;
                let saved = NoteText::Stored(offset, pre.markdown.len());
                offset += pre.markdown.len() as u64;
                saved
            };
            // Drop markdown and parsed doc from Pass 1 immediately to keep RAM bounded on large trees.
            pre.markdown = String::new();
            pre.prefix = String::new();
            pre.doc = None;
            note_footnotes.push(pre.footnote_index.take());
            let idx = notes_meta.len();
            if let Some(ref p) = n.path {
                in_set_notes.insert(path_key(p), idx);
                if let Ok(canon) = fs::canonicalize(p) {
                    in_set_notes.insert(path_key(&canon), idx);
                }
            }
            notes_meta.push(NoteMeta { note: n, stub: pre, text });
        }
    }

    let mut used_text: BTreeSet<char> = BTreeSet::new();
    let mut heavy_text: BTreeSet<char> = BTreeSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut left_out_images = 0usize;
    let mut out_of_set_links = 0usize;
    let mut unique_image_reads = 0usize;
    let mut html_files = 0usize;
    let mut total_bytes = 0u64;
    let mut image_cache: HashMap<PathBuf, CachedExportImage> = HashMap::new();
    let mut media_state = MediaSinkState::new(staging_dir);

    let notices_rel = opts
        .export
        .include_notices
        .then_some("_assets/THIRD-PARTY-NOTICES.txt");

    for (note_idx, meta) in notes_meta.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ExportError::cancelled());
        }
        let from_rel = &layout.note_rel_paths[note_idx];
        let rel_dir = &layout.note_rel_dirs[note_idx];
        let root_prefix = root_prefix_for(from_rel);
        let markdown = meta.text.read(&mut snapshot)?;

        let doc = crate::Document::open(&markdown);
        let footnote_index = note_footnotes[note_idx].take();
        let cur_stub = &meta.stub;

        let (front, rest_src) = (split_front(&markdown), behind_front(&markdown));

        let mut synthesized_heading_html = String::new();
        let mut synthesized_entry: Option<HeadingEntry> = None;
        if !matches!(cur_stub.title_source, NoteTitleSource::LeadingH1(_)) {
            let title_text = cur_stub.title_source.text();
            let esc = escape_html(title_text);
            synthesized_heading_html =
                format!("<h1 id=\"{SYNTHESIZED_TITLE_ID}\" class=\"note-title\">{esc}</h1>\n");
            synthesized_entry = Some(HeadingEntry {
                id: SYNTHESIZED_TITLE_ID.to_string(),
                level: 1,
                label_html: esc,
            });
        }

        let mut note_opts = opts.export.clone();
        note_opts.note_path = meta.note.path.clone();
        note_opts.folded_headings = meta.note.folded_headings.clone();
        let cur_note_path = meta.note.path.as_deref();

        let mut link_fn = |raw_href: &str| -> LinkAction {
            let link = LinkTarget::read(raw_href);
            if is_web_or_contact(&link) {
                return LinkAction::Keep(raw_href.to_string());
            }
            let anchor = link.anchor.as_deref();
            if link.place == Place::Own {
                return LinkAction::Keep(format!("#{}", resolve_folder_frag(cur_stub, anchor)));
            }
            let keys = resolve_local_target_keys(cur_note_path, &link);
            for k in &keys {
                if let Some(&target_ix) = in_set_notes.get(k) {
                    let target_rel = &layout.note_rel_paths[target_ix];
                    let base_href = relative_posix_href(from_rel, target_rel);
                    let frag = resolve_folder_frag(&notes_meta[target_ix].stub, anchor);
                    return if frag.is_empty() {
                        LinkAction::Keep(base_href)
                    } else {
                        LinkAction::Keep(format!("{base_href}#{frag}"))
                    };
                }
            }
            for k in &keys {
                if let Some(target_folder_rel) = layout.folder_path_to_rel.get(k) {
                    return LinkAction::Keep(relative_posix_href(from_rel, target_folder_rel));
                }
            }
            LinkAction::Unwrap
        };

        let prev_media_written = media_state.written_bytes;
        let mut media_sink = |bytes: &[u8], orig_name: Option<&str>, mime: &str| {
            media_state.store(bytes, orig_name, mime)
        };

        assets.set_note_prefix("");
        let section_spans =
            crate::export::body_section_spans_from_doc(&note_opts, &doc, &markdown, rest_src);
        let mut ctx = ExportContext {
            opts: &note_opts,
            formulas,
            highlighter,
            assets,
            heading_table: Some(Arc::clone(&cur_stub.heading_table)),
            body_line_base: crate::properties::front_lines(&markdown),
            note_src: Some(&markdown),
            note_doc: Some(doc),
            footnote_index,
            own_html_targets: HtmlTargets::default(),
            headings: Vec::new(),
            warnings: std::mem::take(&mut warnings),
            left_out_images,
            embedded_images: 0,
            unique_image_reads,
            total_html_bytes: 0,
            starts_with_h1: false,
            id_prefix: None,
            heading_title_level: None,
            heading_shift: 0,
            footnotes: FootnoteState::default(),
            link_resolver: Some(&mut link_fn),
            out_of_set_links: 0,
            image_auth: Some((&opts.image_grants, &opts.library_roots)),
            image_cache: Some(&mut image_cache),
            media_sink: Some(&mut media_sink),
            media_root_prefix: root_prefix.clone(),
            max_images: usize::MAX,
            max_html_bytes: MAX_EXPORT_BYTES,
            note_label: Some(meta.note.title.clone()),
            left_out_closers: Vec::new(),
            section_spans,
        };

        let body_html = render_markdown_body(rest_src, &mut ctx)?;
        unique_image_reads = ctx.unique_image_reads;
        out_of_set_links += ctx.out_of_set_links;
        warnings = std::mem::take(&mut ctx.warnings);
        left_out_images = ctx.left_out_images;
        let mut page_headings = Vec::new();
        if let Some(entry) = synthesized_entry {
            page_headings.push(entry);
        }
        page_headings.append(&mut ctx.headings);
        drop(ctx);

        total_bytes = total_bytes.saturating_add(media_state.written_bytes - prev_media_written);
        if total_bytes > MULTI_FOLDER_MAX_BYTES {
            return Err(ExportError::new(
                t("导出内容总体积超过 1 GB 上限，请减少所选笔记数量后重试"),
            ));
        }

        let fm_html = if let Some(front) = front {
            let open = !opts.export.interactive_folds();
            if matches!(cur_stub.title_source, NoteTitleSource::LeadingH1(_)) {
                render_properties_card(front.yaml, true, open)
            } else {
                render_properties_card_with_title_mode(front.yaml, FmTitleMode::Omit, open)
            }
        } else {
            String::new()
        };

        let nav_html = if opts.export.toc {
            build_toc_with_title(&page_headings, t("大纲")).unwrap_or_default()
        } else {
            String::new()
        };
        let crumb_aria = escape_html(t("目录"));
        let crumb_html = if rel_dir.is_empty() {
            format!(
                "<nav class=\"export-folder-crumb\" aria-label=\"{crumb_aria}\"><a href=\"{}index.html\">{}</a></nav>",
                encode_rel_url_path(&root_prefix),
                escape_html(&opts.title)
            )
        } else {
            let sub_title = layout
                .folder_titles_by_rel
                .get(rel_dir)
                .map(String::as_str)
                .unwrap_or(rel_dir);
            format!(
                "<nav class=\"export-folder-crumb\" aria-label=\"{crumb_aria}\"><a href=\"{}index.html\">{}</a> · <a href=\"index.html\">{}</a></nav>",
                encode_rel_url_path(&root_prefix),
                escape_html(&opts.title),
                escape_html(sub_title)
            )
        };
        let article_html = format!("{fm_html}{synthesized_heading_html}{body_html}");
        let notices_href = notices_rel.map(|r| format!("{root_prefix}{r}"));
        let page_html = format_folder_html_page(
            cur_stub.title_source.text(),
            &root_prefix,
            &nav_html,
            &crumb_html,
            &article_html,
            notices_href.as_deref(),
            !opts.export.interactive_folds(),
        );
        let (u, h) = collect_used_text(&format!("{crumb_html}{article_html}"), &nav_html);
        used_text.extend(u);
        heavy_text.extend(h);

        write_bytes_checked(
            &staging_dir.join(from_rel),
            page_html.as_bytes(),
            &mut total_bytes,
        )?;
        html_files += 1;
        on_progress(note_idx + 1, plan.note_count);
    }

    // Generate `index.html` for root and every exported folder.
    for fm in &layout.folders {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(ExportError::cancelled());
        }
        let from_rel = &fm.index_rel_path;
        let root_prefix = root_prefix_for(from_rel);
        let idx_source = fm
            .source_dir
            .as_deref()
            .and_then(find_index_file)
            .and_then(|p| {
                let in_set_idx = in_set_notes.get(&path_key(&p)).copied().or_else(|| {
                    fs::canonicalize(&p)
                        .ok()
                        .and_then(|c| in_set_notes.get(&path_key(&c)).copied())
                });
                if let Some(idx) = in_set_idx {
                    Some(notes_meta[idx].text.read(&mut snapshot).map(|s| (p, s)))
                } else {
                    read_text_with_draft(&p, open_drafts).map(|s| Ok((p, s)))
                }
            })
            .transpose()?;

        let mut nav_html = String::new();
        let article_html = if let Some((idx_path, idx_md)) = idx_source {
            let (front, rest_src) = (split_front(&idx_md), behind_front(&idx_md));
            let idx_doc = crate::Document::open(&idx_md);
            let idx_table = Arc::new(crate::slug::HeadingTable::from_doc_and_source(&idx_doc, &idx_md));
            let idx_fn_index = crate::footnotes::FootnoteIndex::build(&idx_doc);
            let idx_fn_counts: Vec<u32> = idx_fn_index
                .entries
                .iter()
                .map(|e| e.refs.len() as u32)
                .collect();
            let idx_html_targets = HtmlTargets::of_with_footnotes(&idx_doc, &idx_fn_index);
            let cur_idx_path = Some(idx_path.as_path());
            let mut link_fn = |raw_href: &str| -> LinkAction {
                let link = LinkTarget::read(raw_href);
                if is_web_or_contact(&link) {
                    return LinkAction::Keep(raw_href.to_string());
                }
                if link.place == Place::Own {
                    let trimmed = link.anchor.as_deref().unwrap_or_default().trim();
                    if !trimmed.is_empty()
                        && let FragmentResolution::Exact(id) = resolve_exported_fragment(
                            &idx_html_targets,
                            |a| crate::footnotes::is_footnote_anchor(&idx_fn_counts, a),
                            &idx_table,
                            trimmed,
                        )
                    {
                        return LinkAction::Keep(format!("#{id}"));
                    }
                    return LinkAction::Keep(LinkTarget::address(raw_href).to_string());
                }
                let keys = resolve_local_target_keys(cur_idx_path, &link);
                for k in &keys {
                    if let Some(&target_ix) = in_set_notes.get(k) {
                        let base_href =
                            relative_posix_href(from_rel, &layout.note_rel_paths[target_ix]);
                        let frag = resolve_folder_frag(&notes_meta[target_ix].stub, link.anchor.as_deref());
                        return if frag.is_empty() {
                            LinkAction::Keep(base_href)
                        } else {
                            LinkAction::Keep(format!("{base_href}#{frag}"))
                        };
                    }
                }
                for k in &keys {
                    if let Some(target_folder_rel) = layout.folder_path_to_rel.get(k) {
                        return LinkAction::Keep(relative_posix_href(from_rel, target_folder_rel));
                    }
                }
                LinkAction::Unwrap
            };

            // An index exported as a page of its own has told already what it leaves out.
            let told = in_set_notes
                .contains_key(&path_key(&idx_path))
                .then(|| (warnings.clone(), left_out_images));
            let prev_media_written = media_state.written_bytes;
            let mut idx_opts = opts.export.clone();
            idx_opts.note_path = Some(idx_path.clone());
            let mut media_sink = |bytes: &[u8], orig_name: Option<&str>, mime: &str| {
                media_state.store(bytes, orig_name, mime)
            };
            assets.set_note_prefix("");
            let idx_section_spans =
                crate::export::body_section_spans_from_doc(&idx_opts, &idx_doc, &idx_md, rest_src);
            let mut ctx = ExportContext {
                opts: &idx_opts,
                formulas,
                highlighter,
                assets,
                heading_table: Some(Arc::clone(&idx_table)),
                body_line_base: crate::properties::front_lines(&idx_md),
                note_src: Some(&idx_md),
                note_doc: Some(idx_doc),
                footnote_index: Some(idx_fn_index),
                own_html_targets: HtmlTargets::default(),
                headings: Vec::new(),
                warnings: std::mem::take(&mut warnings),
                left_out_images,
                embedded_images: 0,
                unique_image_reads,
                total_html_bytes: 0,
                starts_with_h1: false,
                id_prefix: None,
                heading_title_level: None,
                heading_shift: 0,
                footnotes: FootnoteState::default(),
                link_resolver: Some(&mut link_fn),
                out_of_set_links: 0,
                image_auth: Some((&opts.image_grants, &opts.library_roots)),
                image_cache: Some(&mut image_cache),
                media_sink: Some(&mut media_sink),
                media_root_prefix: root_prefix.clone(),
                max_images: usize::MAX,
                max_html_bytes: MAX_EXPORT_BYTES,
                note_label: Some(fm.title.clone()),
                left_out_closers: Vec::new(),
                section_spans: idx_section_spans,
            };
            let body_html = render_markdown_body(rest_src, &mut ctx)?;
            unique_image_reads = ctx.unique_image_reads;
            warnings = std::mem::take(&mut ctx.warnings);
            left_out_images = ctx.left_out_images;
            let starts_h1 = ctx.starts_with_h1;
            let mut idx_headings = std::mem::take(&mut ctx.headings);
            drop(ctx);
            if let Some(told) = told {
                (warnings, left_out_images) = told;
            }
            total_bytes = total_bytes.saturating_add(media_state.written_bytes - prev_media_written);
            if total_bytes > MULTI_FOLDER_MAX_BYTES {
                return Err(ExportError::new(
                    t("导出内容总体积超过 1 GB 上限，请减少所选笔记数量后重试"),
                ));
            }
            let fm_html = if let Some(front) = front {
                render_properties_card(front.yaml, starts_h1, !opts.export.interactive_folds())
            } else {
                String::new()
            };
            let heading_html = if starts_h1 {
                String::new()
            } else {
                let esc = escape_html(&fm.title);
                idx_headings.insert(
                    0,
                    HeadingEntry {
                        id: SYNTHESIZED_TITLE_ID.to_string(),
                        level: 1,
                        label_html: esc.clone(),
                    },
                );
                format!("<h1 id=\"{SYNTHESIZED_TITLE_ID}\" class=\"note-title\">{esc}</h1>\n")
            };
            if opts.export.toc {
                nav_html = build_toc_with_title(&idx_headings, t("大纲")).unwrap_or_default();
            }
            let unlisted: Vec<_> = fm
                .direct_notes
                .iter()
                .filter(|(_, _, listed)| !listed)
                .collect();
            let mut unlisted_html = String::new();
            if !unlisted.is_empty() {
                unlisted_html.push_str(&format!(
                    "<section class=\"export-unlisted\"><h2>{}</h2><ul class=\"export-index-list\">",
                    escape_html(t("其他笔记")),
                ));
                for (title, rel, _) in unlisted {
                    let href = relative_posix_href(from_rel, rel);
                    unlisted_html.push_str(&format!(
                        "<li><a href=\"{}\">{}</a></li>",
                        escape_html(&href),
                        escape_html(title)
                    ));
                }
                unlisted_html.push_str("</ul></section>");
            }
            format!("{fm_html}{heading_html}{body_html}{unlisted_html}")
        } else {
            let mut out = format!("<h1 class=\"note-title\">{}</h1>\n<ul class=\"export-index-list\">\n", escape_html(&fm.title));
            for (title, rel) in &fm.direct_subfolders {
                let href = relative_posix_href(from_rel, rel);
                out.push_str(&format!(
                    "<li><a href=\"{}\">{}/</a></li>\n",
                    escape_html(&href),
                    escape_html(title)
                ));
            }
            for (title, rel, _) in &fm.direct_notes {
                let href = relative_posix_href(from_rel, rel);
                out.push_str(&format!(
                    "<li><a href=\"{}\">{}</a></li>\n",
                    escape_html(&href),
                    escape_html(title)
                ));
            }
            out.push_str("</ul>\n");
            out
        };

        let crumb_html = if fm.rel_dir.is_empty() {
            String::new()
        } else {
            format!(
                "<nav class=\"export-folder-crumb\" aria-label=\"{}\"><a href=\"{}index.html\">{}</a></nav>",
                escape_html(t("目录")),
                encode_rel_url_path(&root_prefix),
                escape_html(&opts.title)
            )
        };
        let notices_href = notices_rel.map(|r| format!("{root_prefix}{r}"));
        let page_html = format_folder_html_page(
            &fm.title,
            &root_prefix,
            &nav_html,
            &crumb_html,
            &article_html,
            notices_href.as_deref(),
            !opts.export.interactive_folds(),
        );
        let (u, h) = collect_used_text(&format!("{crumb_html}{article_html}"), &nav_html);
        used_text.extend(u);
        heavy_text.extend(h);
        write_bytes_checked(
            &staging_dir.join(from_rel),
            page_html.as_bytes(),
            &mut total_bytes,
        )?;
        html_files += 1;
    }

    drop(snapshot);
    fs::remove_file(snapshot_path)
        .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)))?;

    // Write shared `_assets/` once.
    let (mut math_fonts, extra_css) = formulas.extra_font_files();
    let mut font_files = assets.font_files(&opts.export, &used_text, &heavy_text);
    font_files.append(&mut math_fonts);

    let mut font_css = String::new();
    let mut written_fonts: HashSet<String> = HashSet::new();
    for ff in font_files {
        if written_fonts.insert(fold_key(&ff.file_name)) {
            let path = staging_dir.join("_assets/fonts").join(&ff.file_name);
            write_bytes_checked(&path, &ff.bytes, &mut total_bytes)?;
        }
        font_css.push_str(&ff.css_rule);
        font_css.push('\n');
    }

    let mut full_css = build_export_css(&opts.export, &extra_css, &font_css)?;
    full_css.push_str(FOLDER_CRUMB_CSS);
    validate_css(&full_css)?;
    write_bytes_checked(
        &staging_dir.join("_assets/export.css"),
        full_css.as_bytes(),
        &mut total_bytes,
    )?;

    if opts.export.include_notices {
        let mut notices = opts.export.notices.clone();
        if let Some(extra) = formulas.extra_notices() {
            if !notices.is_empty() {
                notices.push_str("\n\n");
            }
            notices.push_str(extra);
        }
        if !notices.is_empty() {
            write_bytes_checked(
                &staging_dir.join("_assets/THIRD-PARTY-NOTICES.txt"),
                notices.as_bytes(),
                &mut total_bytes,
            )?;
        }
    }

    Ok(FolderExportResult {
        note_count: plan.note_count,
        html_files,
        media_files: media_state.media_by_hash.len(),
        unique_image_reads,
        out_of_set_links,
        warnings,
        total_bytes,
        output_dir: staging_dir.to_path_buf(),
    })
}

pub fn export_multi_html_folder_with_assets(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest_dir: &Path,
    opts: &MultiExportOptions,
    base_root: Option<&Path>,
    open_note_paths: &[PathBuf],
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
    assets: &mut dyn ExportAssets,
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<FolderExportResult, ExportError> {
    if dest_dir.as_os_str().is_empty() {
        return Err(ExportError::new(t("无效的导出目录")));
    }
    let (actual_dest, into_existing_empty) = match fs::symlink_metadata(dest_dir) {
        Ok(m) => {
            if link(&m) || !m.is_dir() {
                return Err(ExportError::new(t("导出目标必须是普通文件夹")));
            }
            if dir_contains_markdown_notes(dest_dir)? {
                return Err(ExportError::new(
                    t("导出目标文件夹包含 Markdown 笔记，请选择空白文件夹或新建子文件夹"),
                ));
            }
            check_no_open_note_under_dest(dest_dir, open_note_paths)?;
            if is_dir_empty(dest_dir)? {
                (dest_dir.to_path_buf(), true)
            } else {
                (unique_subfolder_path(dest_dir, &opts.title)?, false)
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            check_no_open_note_under_dest(dest_dir, open_note_paths)?;
            (dest_dir.to_path_buf(), false)
        }
        Err(e) => return Err(ExportError::new(tf!("无法访问目标文件夹：{}", e))),
    };

    let mut staging = StagingGuard::create_near(&actual_dest)?;
    let mut res = stage_html_folder_with_assets(
        plan,
        open_drafts,
        opts,
        base_root,
        staging.path(),
        formulas,
        highlighter,
        assets,
        cancel,
        on_progress,
    )?;

    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(ExportError::cancelled());
    }
    if into_existing_empty {
        if dir_contains_markdown_notes(&actual_dest)? {
            return Err(ExportError::new(
                t("导出目标文件夹包含 Markdown 笔记，请选择空白文件夹或新建子文件夹"),
            ));
        }
        move_staging_into_empty_dir(staging.path(), &actual_dest)?;
    } else {
        if let Some(parent) = actual_dest.parent().filter(|p| !p.as_os_str().is_empty())
            && let Ok(pm) = fs::symlink_metadata(parent)
            && (link(&pm) || !pm.is_dir())
        {
            return Err(ExportError::new(t("导出目标必须是普通文件夹")));
        }
        match fs::symlink_metadata(&actual_dest) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                fs::rename(staging.path(), &actual_dest)
                    .map_err(|e| ExportError::new(tf!("保存导出文件夹失败：{}", e)))?;
                staging.disarm();
            }
            Ok(_) => {
                return Err(ExportError::new(t("导出目标在导出期间已存在，已中止")));
            }
            Err(e) => return Err(ExportError::new(tf!("无法访问目标文件夹：{}", e))),
        }
    }

    res.output_dir = actual_dest;
    Ok(res)
}

pub fn export_multi_html_zip_with_assets(
    plan: &MultiExportPlan,
    open_drafts: &HashMap<String, String>,
    dest_zip: &Path,
    opts: &MultiExportOptions,
    base_root: Option<&Path>,
    open_note_paths: &[PathBuf],
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
    assets: &mut dyn ExportAssets,
    cancel: Option<&AtomicBool>,
    on_progress: impl FnMut(usize, usize),
) -> Result<FolderExportResult, ExportError> {
    if !dest_zip
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return Err(ExportError::new(t("导出目标必须使用 .zip 扩展名")));
    }
    if let Some(parent) = dest_zip.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| ExportError::new(tf!("无法访问 ZIP 导出目录：{}", e)))?;
    }
    let destination =
        ExportDestination::capture_with_max_bytes(dest_zip, open_note_paths, MULTI_FOLDER_MAX_BYTES)?;
    let staging = StagingGuard::create_near(dest_zip)?;
    let mut res = stage_html_folder_with_assets(
        plan,
        open_drafts,
        opts,
        base_root,
        staging.path(),
        formulas,
        highlighter,
        assets,
        cancel,
        on_progress,
    )?;
    let zip_bytes =
        super::export_zip::write_directory_to_zip_with_destination(staging.path(), destination, cancel)?;
    res.total_bytes = zip_bytes;
    res.output_dir = dest_zip.to_path_buf();
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::{heading_id_for_label, html_snippet_around};
    use crate::export::{
        ExportFontFile, ExportOptions, NoopHighlighter, PlainFormulaRenderer, export_html_document,
    };
    use crate::export_multi::{plan_folder_export, plan_tab_group_export};
    use crate::images::ImageGrants;
    use std::cell::Cell;

    fn folder_test_opts(title: &str, root: &Path) -> MultiExportOptions {
        MultiExportOptions {
            title: title.to_string(),
            page_breaks: false,
            paged: false,
            library_roots: vec![root.to_path_buf()],
            image_grants: ImageGrants::default(),
            export: ExportOptions {
                name: title.to_string(),
                notices: "MIT Notice".to_string(),
                toc: true,
                ..Default::default()
            },
        }
    }

    #[test]
    fn folder_export_handles_collisions_rewrites_links_and_shares_assets() {
        let root = std::env::temp_dir().join(format!("marklore-folder-exp-{}", std::process::id()));
        let src = root.join("src");
        let out = root.join("out");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(src.join("_assets")).unwrap();

        let png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
            0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 4, 0, 0, 0, 4, 8, 2, 0, 0, 0,
        ];
        fs::write(src.join("shared.png"), &png).unwrap();
        fs::write(src.join("_目录.md"), "- [甲](a.md)\n- [子目录](sub/)\n").unwrap();
        fs::write(src.join("index.md"), "# Index Note\n\nBody.\n").unwrap();
        fs::write(
            src.join("a.md"),
            "# Alpha\n\n[To Sub](sub/b.md#target-sec) [To Dir](sub/) [Web](https://example.com) [Out](../ext.md)\n\n![img](shared.png)\n",
        )
        .unwrap();
        fs::write(src.join("a.txt"), "# Alpha Txt\n\nPlain text note.\n").unwrap();
        fs::write(
            src.join("sub/b.md"),
            "# Beta\n\n## Target Sec\n\n[Back](../a.md#alpha) ![img](../shared.png)\n",
        )
        .unwrap();
        fs::write(src.join("_assets/extra.md"), "# In Assets Folder\n").unwrap();

        struct FontSpy {
            font_calls: Cell<usize>,
        }
        impl ExportAssets for FontSpy {
            fn font_files(
                &self,
                _: &ExportOptions,
                text: &BTreeSet<char>,
                _: &BTreeSet<char>,
            ) -> Vec<ExportFontFile> {
                self.font_calls.set(self.font_calls.get() + 1);
                assert!(text.contains(&'A'));
                vec![ExportFontFile {
                    file_name: "test.woff2".to_string(),
                    bytes: b"wOF2".to_vec(),
                    css_rule: "@font-face{font-family:'Test';src:url(\"fonts/test.woff2\") format('woff2');}".to_string(),
                }]
            }
        }

        let drafts = HashMap::new();
        let plan = plan_folder_export(&src, true, true, &drafts);
        let mut spy = FontSpy { font_calls: Cell::new(0) };
        let res = export_multi_html_folder_with_assets(
            &plan,
            &drafts,
            &out,
            &folder_test_opts("书稿", &src),
            Some(&src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut spy,
            None,
            |_, _| {},
        )
        .unwrap();

        assert_eq!(spy.font_calls.get(), 1);
        assert_eq!(res.note_count, 5);
        assert_eq!(res.media_files, 1);
        assert_eq!(res.unique_image_reads, 1);
        assert_eq!(res.out_of_set_links, 1);

        assert!(out.join("index.html").is_file());
        assert!(out.join("index-note.html").is_file());
        assert!(out.join("a.html").is_file());
        assert!(out.join("a-2.html").is_file());
        assert!(out.join("sub/b.html").is_file());
        assert!(out.join("sub/index.html").is_file());
        assert!(out.join("_assets-2/extra.html").is_file());
        assert!(out.join("_assets/export.css").is_file());
        assert!(out.join("_assets/fonts/test.woff2").is_file());
        assert!(out.join("_assets/THIRD-PARTY-NOTICES.txt").is_file());

        let a_html = fs::read_to_string(out.join("a.html")).unwrap();
        assert!(a_html.contains("style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:"));
        assert!(a_html.contains(r#"href="_assets/export.css""#));
        assert!(a_html.contains(r#"href="sub/b.html#target-sec""#));
        assert!(a_html.contains(r#"href="sub/index.html""#));
        assert!(a_html.contains(r#"href="https://example.com""#));
        assert!(!a_html.contains("ext.md"));
        assert!(a_html.contains("_assets/media/"));

        let b_html = fs::read_to_string(out.join("sub/b.html")).unwrap();
        assert!(b_html.contains(r#"href="../_assets/export.css""#));
        assert!(b_html.contains(r#"href="../a.html#alpha""#));
        assert!(b_html.contains("../_assets/media/"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_export_expanded_opens_front_matter() {
        let root = std::env::temp_dir().join(format!("marklore-folder-fm-open-{}", std::process::id()));
        let src = root.join("src");
        let out = root.join("out");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.md"), "---\ntags: [review]\n---\n\n# Example\n\nBody\n").unwrap();
        let drafts = HashMap::new();
        let plan = plan_folder_export(&src, true, true, &drafts);
        let mut opts = folder_test_opts("Book", &src);
        opts.export.interactive_folds = false;
        export_multi_html_folder_with_assets(
            &plan,
            &drafts,
            &out,
            &opts,
            Some(&src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        let a_html = fs::read_to_string(out.join("a.html")).unwrap();
        assert!(a_html.contains(r#"<details class="front-matter" open=""><summary>"#), "{a_html}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_pages_carry_the_expanded_body_class_like_single_export() {
        let root = std::env::temp_dir().join(format!("marklore-folder-body-cls-{}", std::process::id()));
        let src = root.join("src");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.md"), "# Example\n\n<details>\n<summary>Closed</summary>\n\nBody\n\n</details>\n").unwrap();
        fs::write(src.join("sub/b.md"), "# Beta\n\nBody\n").unwrap();
        let drafts = HashMap::new();
        let plan = plan_folder_export(&src, true, true, &drafts);
        for (interactive, toc) in [(true, true), (false, true), (true, false), (false, false)] {
            let out = root.join(format!("out-{interactive}-{toc}"));
            let mut opts = folder_test_opts("Book", &src);
            opts.export.interactive_folds = interactive;
            opts.export.toc = toc;
            export_multi_html_folder_with_assets(
                &plan, &drafts, &out, &opts, Some(&src), &[], &mut PlainFormulaRenderer,
                &NoopHighlighter, &mut (), None, |_, _| {},
            )
            .unwrap();
            let mut pages = 0;
            for entry in fs::read_dir(&out).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_none_or(|e| e != "html") {
                    continue;
                }
                pages += 1;
                let html = fs::read_to_string(&path).unwrap();
                let body = html[html.find("<body").unwrap()..].split('>').next().unwrap();
                assert_eq!(body.contains("export-folds-expanded"), !interactive, "{path:?} {body}");
            }
            assert!(pages >= 2, "{out:?}");
            let a_html = fs::read_to_string(out.join("a.html")).unwrap();
            assert_eq!(a_html.contains("<details data-export-fold=\"\">\n<summary>Closed"), interactive, "{a_html}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_export_refuses_dir_with_markdown_notes_and_cleans_cancel_staging() {
        let root = std::env::temp_dir().join(format!("marklore-folder-refuse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let target = root.join("notes_dir");
        fs::create_dir_all(target.join("nested")).unwrap();
        fs::write(target.join("nested/existing.md"), "# Keep\n").unwrap();

        let plan = plan_tab_group_export(vec![(None, "A".into(), "# A\n".into())]);
        let err = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &target,
            &folder_test_opts("合集", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap_err();
        assert!(err.0.contains("Markdown"));
        assert!(!target.join("index.html").exists());

        let cancel_out = root.join("cancel_out");
        let cancel = AtomicBool::new(true);
        let cerr = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &cancel_out,
            &folder_test_opts("取消", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            Some(&cancel),
            |_, _| {},
        )
        .unwrap_err();
        assert!(cerr.0.contains("取消"));
        assert!(!cancel_out.exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".folio-export-dir-"))
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pictures_left_out_of_a_folder_come_first_and_count_once_for_an_index() {
        let root = std::env::temp_dir().join(format!("marklore-folder-left-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        for name in ["big1.png", "big2.png"] {
            fs::File::create(src.join(name)).unwrap().set_len(crate::export::MAX_IMAGE_BYTES as u64 + 1).unwrap();
        }
        let index = "# Index\n\n![r](https://example.com/a.png)\n\n![1](big1.png)\n";
        fs::write(src.join("_目录.md"), index).unwrap();
        let note = "# Note\n\n![2](big2.png)\n";
        let export = |out: &str, notes: Vec<(&str, &str)>| {
            let tabs = notes.into_iter().map(|(name, md)| (Some(src.join(name)), name.into(), md.into())).collect();
            export_multi_html_folder_with_assets(
                &plan_tab_group_export(tabs),
                &HashMap::new(),
                &root.join(out),
                &folder_test_opts("合集", &src),
                None,
                &[],
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap()
            .warnings
        };
        assert_eq!(
            export("both", vec![("_目录.md", index), ("n.md", note)]),
            [
                "Index：单张导出图片上限为 20 MB：big1.png",
                "Note：单张导出图片上限为 20 MB：big2.png",
                "Index：r（远程图片默认禁用）",
            ]
        );
        // The index stands on the start page only: what is missing there is told too.
        assert_eq!(export("one", vec![("n.md", note)]).len(), 3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn non_empty_folder_exports_to_unique_subfolder_without_overwriting() {
        let root = std::env::temp_dir().join(format!("marklore-folder-nonempty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dest = root.join("desktop");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), "precious").unwrap();
        fs::write(dest.join("index.html"), "<h1>Original</h1>").unwrap();

        let plan = plan_tab_group_export(vec![(None, "A".into(), "# A\n".into())]);
        let r1 = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &dest,
            &folder_test_opts("My Export", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(r1.output_dir, dest.join("My Export"));
        assert!(r1.output_dir.join("index.html").is_file());
        assert_eq!(fs::read_to_string(dest.join("keep.txt")).unwrap(), "precious");
        assert_eq!(fs::read_to_string(dest.join("index.html")).unwrap(), "<h1>Original</h1>");

        let r2 = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &dest,
            &folder_test_opts("My Export", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(r2.output_dir, dest.join("My Export-2"));
        assert!(r2.output_dir.join("index.html").is_file());
        assert!(r1.output_dir.join("index.html").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_export_mid_error_leaves_empty_dest_clean() {
        let root = std::env::temp_dir().join(format!("marklore-folder-miderr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dest = root.join("empty_target");
        fs::create_dir_all(&dest).unwrap();

        let plan = plan_tab_group_export(vec![(None, "A".into(), "# A\n".into())]);
        let err = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &dest,
            &folder_test_opts("Mid", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {
                let _ = fs::write(dest.join("appeared.txt"), "race");
            },
        )
        .unwrap_err();
        assert!(err.0.contains("非空"));
        assert_eq!(fs::read_to_string(dest.join("appeared.txt")).unwrap(), "race");
        assert!(!dest.join("index.html").exists());
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".folio-export-dir-"))
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn folder_and_zip_export_reject_symlinks() {
        let root = std::env::temp_dir().join(format!("marklore-symlink-exp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let real_outside = root.join("outside");
        fs::create_dir_all(&real_outside).unwrap();
        let sym_dest = root.join("sym_dest");
        std::os::unix::fs::symlink(&real_outside, &sym_dest).unwrap();

        let plan = plan_tab_group_export(vec![(None, "A".into(), "# A\n".into())]);
        let err = export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &sym_dest,
            &folder_test_opts("Sym", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap_err();
        assert!(err.0.contains("普通文件夹"));
        assert!(fs::read_dir(&real_outside).unwrap().next().is_none());

        let stage = root.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let stage_sym = stage.join("sub");
        std::os::unix::fs::symlink(&real_outside, &stage_sym).unwrap();
        let clean_dst = root.join("clean_dst");
        fs::create_dir_all(&clean_dst).unwrap();
        let move_err = move_staging_into_empty_dir(&stage, &clean_dst).unwrap_err();
        assert!(move_err.0.contains("符号链接"));
        assert!(fs::read_dir(&clean_dst).unwrap().next().is_none());

        let real_zip = root.join("real.zip");
        fs::write(&real_zip, b"keep").unwrap();
        let sym_zip = root.join("sym.zip");
        std::os::unix::fs::symlink(&real_zip, &sym_zip).unwrap();
        let zerr = export_multi_html_zip_with_assets(
            &plan,
            &HashMap::new(),
            &sym_zip,
            &folder_test_opts("SymZip", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap_err();
        assert!(zerr.0.contains("普通文件"));
        assert_eq!(fs::read(&real_zip).unwrap(), b"keep");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_export_captures_destination_before_staging_and_refuses_modified_file() {
        let root = std::env::temp_dir().join(format!("marklore-zip-toctou-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dest_zip = root.join("out.zip");
        fs::write(&dest_zip, b"before").unwrap();

        let plan = plan_tab_group_export(vec![(None, "A".into(), "# A\n".into())]);
        let err = export_multi_html_zip_with_assets(
            &plan,
            &HashMap::new(),
            &dest_zip,
            &folder_test_opts("Zip", &root),
            None,
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {
                let _ = fs::write(&dest_zip, b"modified externally");
            },
        )
        .unwrap_err();
        assert!(err.0.contains("改变"));
        assert_eq!(fs::read(&dest_zip).unwrap(), b"modified externally");
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.contains(".folio-export-dir-") || n.contains(".folio-export-zip-")
            })
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_export_keeps_local_svg_as_inline_data_uri() {
        let root = std::env::temp_dir().join(format!("marklore-folder-svg-{}", std::process::id()));
        let src = root.join("src");
        let out = root.join("out");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&src).unwrap();

        let png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
            0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 2, 0, 0, 0, 2, 8, 2, 0, 0, 0,
        ];
        fs::write(src.join("ok.png"), &png).unwrap();
        fs::write(
            src.join("evil.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
        )
        .unwrap();
        fs::write(src.join("one.md"), "# One\n\n![xss](evil.svg) ![ok](ok.png)\n").unwrap();
        fs::write(src.join("two.md"), "# Two\n\n![xss2](evil.svg)\n").unwrap();

        let drafts = HashMap::new();
        let plan = plan_folder_export(&src, true, true, &drafts);
        let res = export_multi_html_folder_with_assets(
            &plan,
            &drafts,
            &out,
            &folder_test_opts("SVG", &src),
            Some(&src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();

        assert_eq!(res.media_files, 1);
        let one_html = fs::read_to_string(out.join("one.html")).unwrap();
        let two_html = fs::read_to_string(out.join("two.html")).unwrap();
        assert!(one_html.contains(r#"src="data:image/svg+xml;base64,"#), "{one_html}");
        assert!(two_html.contains(r#"src="data:image/svg+xml;base64,"#), "{two_html}");
        assert!(one_html.contains("_assets/media/"));
        assert!(!one_html.contains("evil.svg"));
        assert!(!two_html.contains("evil.svg"));

        let media_dir = out.join("_assets/media");
        for entry in fs::read_dir(&media_dir).unwrap().flatten() {
            assert!(
                !entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".svg"),
                "unexpected svg file written: {:?}",
                entry.path()
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_layout_handles_unicode_case_folder_file_collisions_dos_stems_and_long_titles() {
        let root = std::env::temp_dir().join(format!("marklore-folder-names-{}", std::process::id()));
        let src = root.join("src");
        let out = root.join("out");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(src.join("foo.html")).unwrap();
        fs::create_dir_all(src.join("_assets")).unwrap();
        fs::create_dir_all(src.join("_assets-2")).unwrap();
        fs::create_dir_all(src.join("_assets-3")).unwrap();

        fs::write(src.join("foo.md"), "# Foo Note\n").unwrap();
        fs::write(src.join("foo.html/bar.md"), "# Bar In FooHtml Dir\n").unwrap();
        // Windows refuses files named after DOS devices, so a library there
        // never holds them; elsewhere they export under a changed name.
        let dos = !cfg!(windows);
        if dos {
            fs::create_dir_all(src.join("CON.v1")).unwrap();
            fs::write(src.join("CON.v1.md"), "# Con Note\n").unwrap();
            fs::write(src.join("COM0.md"), "# Com0 Note\n").unwrap();
            fs::write(src.join("LPT0.md"), "# Lpt0 Note\n").unwrap();
            fs::write(src.join("NUL.a.b.md"), "# Nul Note\n").unwrap();
            fs::write(src.join("CON.v1/sub.md"), "# Sub Con\n").unwrap();
        }
        fs::write(src.join("_assets/a.md"), "# In Assets\n").unwrap();
        fs::write(src.join("_assets-2/b.md"), "# In Assets 2\n").unwrap();
        fs::write(src.join("_assets-3/c.md"), "# In Assets 3\n").unwrap();

        let drafts = HashMap::new();
        let mut plan = plan_folder_export(&src, true, true, &drafts);
        // Simulate Unicode case collision (e.g. case-sensitive FS with Ä.md + ä.md)
        // plus a 300-char ASCII title and a 300-char CJK title.
        let long_ascii = "A".repeat(300);
        let long_cjk = "记".repeat(300);
        for (title, md) in [
            ("Ä", "# Ä\n"),
            ("ä", "# ä\n"),
            (long_ascii.as_str(), "# Long ASCII\n"),
            (long_cjk.as_str(), "# Long CJK\n"),
        ] {
            plan.items.push(PlanItem::Note(super::super::PlannedNote {
                path: None,
                title: title.to_string(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: Some(md.to_string()),
                est_bytes: md.len() as u64,
                folded_headings: Default::default(),
            }));
            plan.note_count += 1;
        }

        let layout = plan_folder_layout(&plan, Some(&src), "Names");
        let lowered: HashSet<String> = layout
            .note_rel_paths
            .iter()
            .map(|p| p.to_lowercase())
            .collect();
        assert_eq!(lowered.len(), layout.note_rel_paths.len());
        assert!(layout.note_rel_paths.iter().any(|p| p == "Ä.html"), "{:?}", layout.note_rel_paths);
        assert!(layout.note_rel_paths.iter().any(|p| p == "ä-2.html"), "{:?}", layout.note_rel_paths);
        assert!(layout.note_rel_paths.iter().any(|p| p == "foo.html/bar.html"), "{:?}", layout.note_rel_paths);
        assert!(layout.note_rel_paths.iter().any(|p| p == "foo-2.html"), "{:?}", layout.note_rel_paths);
        for name in ["CON_.v1.html", "COM0_.html", "LPT0_.html", "NUL_.a.b.html", "CON_.v1/sub.html"] {
            assert_eq!(layout.note_rel_paths.iter().any(|p| p == name), dos, "{:?}", layout.note_rel_paths);
        }
        assert!(layout.note_rel_paths.iter().any(|p| p == "_assets-2/b.html"), "{:?}", layout.note_rel_paths);
        assert!(layout.note_rel_paths.iter().any(|p| p == "_assets-3/c.html"), "{:?}", layout.note_rel_paths);
        assert!(layout.note_rel_paths.iter().any(|p| p == "_assets-4/a.html"), "{:?}", layout.note_rel_paths);

        for rel in &layout.note_rel_paths {
            for seg in rel.split('/') {
                assert!(seg.chars().count() <= MAX_SEGMENT_CHARS, "segment too long: {seg}");
                assert!(seg.len() <= 240, "segment bytes too long: {seg}");
            }
        }

        let res = export_multi_html_folder_with_assets(
            &plan,
            &drafts,
            &out,
            &folder_test_opts("Names", &src),
            Some(&src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(res.note_count, plan.note_count);
        assert!(out.join("Ä.html").is_file());
        assert!(out.join("ä-2.html").is_file());
        assert!(out.join("foo.html/bar.html").is_file());
        assert!(out.join("foo-2.html").is_file());
        assert_eq!(out.join("CON_.v1.html").is_file(), dos);
        assert!(out.join("_assets-4/a.html").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn synthesized_title_does_not_take_heading_slug_and_links_stay_accurate() {
        let root = std::env::temp_dir().join(format!("marklore-folder-title-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        for (case, title_text) in [("same-title", "Methods"), ("dropped-mark", "Ⓐ Methods")] {
            let src = root.join(case).join("src");
            let out = root.join(case).join("out");
            fs::create_dir_all(&src).unwrap();
            let first_md = format!(
                "---\ntitle: {title_text}\n---\n\n## Methods\n\n[Self heading](#methods)\n\n## -title\n"
            );
            fs::write(src.join("first.md"), &first_md).unwrap();
            fs::write(
                src.join("second.md"),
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
            let single_dash_id = heading_id_for_label(&single.html, "h2", "-title");
            assert_eq!(single_dash_id, "-title");

            let plan = plan_folder_export(&src, false, true, &HashMap::new());
            export_multi_html_folder_with_assets(
                &plan,
                &HashMap::new(),
                &out,
                &folder_test_opts("Book", &src),
                Some(&src),
                &[],
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap();

            let first_html = fs::read_to_string(out.join("first.html")).unwrap();
            let second_html = fs::read_to_string(out.join("second.html")).unwrap();

            assert_eq!(heading_id_for_label(&first_html, "h2", "Methods"), single_heading_id, "{case}");
            assert_eq!(heading_id_for_label(&first_html, "h2", "-title"), single_dash_id, "{case}");
            assert!(
                first_html.contains(&format!(r#"<h1 id="note:title" class="note-title">{title_text}</h1>"#)),
                "{case}: {}",
                html_snippet_around(&first_html, title_text)
            );
            assert!(
                first_html.contains(&format!(r##"<li class="toc-l1"><a href="#note:title">{title_text}</a></li>"##)),
                "{case}: {}",
                html_snippet_around(&first_html, title_text)
            );
            assert!(
                first_html.contains(r##"<a href="#methods" rel="noreferrer">Self heading</a>"##),
                "{case}: {}",
                html_snippet_around(&first_html, "Self heading")
            );
            assert!(
                !first_html.contains(r#"id="methods-1""#),
                "{case}: {}",
                html_snippet_around(&first_html, "methods-1")
            );

            // Leading `# H1` title keeps its normal heading slug.
            assert!(
                second_html.contains(r#"<h1 id="second" class="note-title">Second</h1>"#),
                "{case}: {}",
                html_snippet_around(&second_html, "Second")
            );
            assert!(
                !second_html.contains(r#"id="note:title""#),
                "{case}: {}",
                html_snippet_around(&second_html, "note:title")
            );
            assert!(
                second_html.contains(r#"<a href="first.html#methods" rel="noreferrer">To heading</a>"#),
                "{case}: {}",
                html_snippet_around(&second_html, "To heading")
            );
            assert!(
                second_html.contains(r#"<a href="first.html" rel="noreferrer">To note</a>"#),
                "{case}: {}",
                html_snippet_around(&second_html, "To note")
            );
            assert!(
                second_html.contains(r#"<a href="first.html#-title" rel="noreferrer">To dash</a>"#),
                "{case}: {}",
                html_snippet_around(&second_html, "To dash")
            );
        }

        // Filename fallback title matching a body heading behaves identically.
        let fb_src = root.join("fallback").join("src");
        let fb_out = root.join("fallback").join("out");
        fs::create_dir_all(&fb_src).unwrap();
        let fb_first_md = "## Methods\n\nBody\n";
        fs::write(fb_src.join("Methods.md"), fb_first_md).unwrap();
        fs::write(
            fb_src.join("second.md"),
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

        let fb_plan = plan_folder_export(&fb_src, false, true, &HashMap::new());
        export_multi_html_folder_with_assets(
            &fb_plan,
            &HashMap::new(),
            &fb_out,
            &folder_test_opts("Book", &fb_src),
            Some(&fb_src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        let fb_first_html = fs::read_to_string(fb_out.join("Methods.html")).unwrap();
        let fb_second_html = fs::read_to_string(fb_out.join("second.html")).unwrap();
        assert_eq!(heading_id_for_label(&fb_first_html, "h2", "Methods"), fb_single_id);
        assert!(
            fb_first_html.contains(r#"<h1 id="note:title" class="note-title">Methods</h1>"#),
            "{}",
            html_snippet_around(&fb_first_html, "Methods")
        );
        assert!(
            fb_first_html.contains(r##"<li class="toc-l1"><a href="#note:title">Methods</a></li>"##),
            "{}",
            html_snippet_around(&fb_first_html, "Methods")
        );
        assert!(
            fb_second_html.contains(r#"<a href="Methods.html#methods" rel="noreferrer">To heading</a>"#),
            "{}",
            html_snippet_around(&fb_second_html, "To heading")
        );
        assert!(
            fb_second_html.contains(r#"<a href="Methods.html" rel="noreferrer">To note</a>"#),
            "{}",
            html_snippet_around(&fb_second_html, "To note")
        );

        // Folder index file without a leading `# H1` also uses the reserved title ID
        // instead of colliding with a body heading of the same text.
        let idx_src = root.join("index-page").join("src");
        let idx_out = root.join("index-page").join("out");
        fs::create_dir_all(&idx_src).unwrap();
        fs::write(idx_src.join("SUMMARY.md"), "## Methods\n\n[Self heading](#methods)\n\n- [First](first.md)\n")
            .unwrap();
        fs::write(idx_src.join("first.md"), "# First\n\nBody\n").unwrap();
        let idx_plan = plan_folder_export(&idx_src, false, true, &HashMap::new());
        export_multi_html_folder_with_assets(
            &idx_plan,
            &HashMap::new(),
            &idx_out,
            &folder_test_opts("Methods", &idx_src),
            Some(&idx_src),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        let idx_html = fs::read_to_string(idx_out.join("index.html")).unwrap();
        assert_eq!(heading_id_for_label(&idx_html, "h2", "Methods"), "methods");
        assert!(
            idx_html.contains(r#"<h1 id="note:title" class="note-title">Methods</h1>"#),
            "{}",
            html_snippet_around(&idx_html, "Methods")
        );
        assert!(
            idx_html.contains(r##"<li class="toc-l1"><a href="#note:title">Methods</a></li>"##),
            "{}",
            html_snippet_around(&idx_html, "Methods")
        );
        assert!(
            idx_html.contains(r##"<a href="#methods" rel="noreferrer">Self heading</a>"##),
            "{}",
            html_snippet_around(&idx_html, "Self heading")
        );
        assert_eq!(
            idx_html.matches(r#"id="methods""#).count(),
            1,
            "{}",
            html_snippet_around(&idx_html, "Methods")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_note_error_strips_verbatim_prefix() {
        let dir = std::env::temp_dir().join(format!("marklore-export-folder-err-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out");
        let missing = PathBuf::from(r"\\?\D:\nonexistent-marklore-export\note.md");
        let plan = MultiExportPlan {
            items: vec![PlanItem::Note(PlannedNote {
                path: Some(missing),
                title: "note".to_string(),
                index_label: None,
                depth: 0,
                listed: true,
                inline_markdown: None,
                folded_headings: Default::default(),
                est_bytes: 0,
            })],
            note_count: 1,
            has_index: false,
            unlisted_count: 0,
            estimated_bytes: 0,
        };
        let err = match export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &out,
            &folder_test_opts("Book", &dir),
            Some(&dir),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        ) {
            Ok(_) => panic!("expected read error for missing note"),
            Err(e) => e.to_string(),
        };
        assert_eq!(err, r"无法读取笔记：D:\nonexistent-marklore-export\note.md");
        assert!(!err.contains(r"\\?\"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A page and the page of a folder's own index file.
    #[test]
    fn folder_export_shows_front_matter_as_a_card_and_rules_as_text() {
        let root = std::env::temp_dir().join(format!("marklore-folder-front-{}", std::process::id()));
        let (src, out) = (root.join("src"), root.join("out"));
        let drafts = HashMap::new();
        for (note, end, inner) in crate::properties::front_samples() {
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join("SUMMARY.md"), &note).unwrap();
            fs::write(src.join("a.md"), &note).unwrap();
            let plan = plan_folder_export(&src, false, true, &drafts);
            export_multi_html_folder_with_assets(
                &plan,
                &drafts,
                &out,
                &folder_test_opts("Book", &src),
                Some(&src),
                &[],
                &mut PlainFormulaRenderer,
                &NoopHighlighter,
                &mut (),
                None,
                |_, _| {},
            )
            .unwrap();
            for page in ["index.html", "a.html"] {
                let html = fs::read_to_string(out.join(page)).unwrap();
                assert_eq!(html.contains(r#"<details class="front-matter""#), end > 0, "{page} {note:?}");
                assert_eq!(html.contains(r#"id="in-front""#), inner, "{page} {note:?}");
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
}
