//! Library-wide backlinks index, link-picker ranking, broken-link repair, and
//! snippet generation, ported from Marklore Electron (`desktop/link-index.mjs`,
//! `desktop/snippet.mjs`, `desktop/link-rewrite.mjs`, `desktop/note-repair.mjs`,
//! `src/backlinks.js`, `src/link-picker.js`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::doc::Document;
use crate::edit::TextPath;
use crate::i18n::t;
use crate::model::{Block, RawKind};
use crate::srcmap::{MappedLeaf, block_source_ranges, map_block};
use crate::treeops::{
    find_destinations, parse_destination, rewrite_destination, splice_byte_edits, unescape_md_punct,
    DestKind, InlineSpan, RewriteResult,
};
// Link targets (`.txt` included) and folder index names, as `treeops` decides them.
pub use crate::treeops::{is_index_name, is_markdown_path};

pub const MAX_FILES: usize = 5000;
pub const MAX_DIRS: usize = 20000;
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const SCAN_BATCH: usize = 200;

// ---------------------------------------------------------------------------
// Path, scan rules, and encoding helpers
// ---------------------------------------------------------------------------

/// Notes read during a library walk (`desktop/scan-rules.mjs::NOTE`: excludes `.txt`).
pub fn is_note_file(name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "mdown" | "mkd"
    )
}

fn within_unskipped_root(roots: &[PathBuf], path: &Path) -> bool {
    let p_split = split_str_path(&path.to_string_lossy());
    roots.iter().any(|root| {
        if !is_within(root, path) {
            return false;
        }
        let r_split = split_str_path(&root.to_string_lossy());
        p_split.parts.len() > r_split.parts.len()
            && p_split.parts[r_split.parts.len()..].iter().all(|seg| !skipped_name(seg))
    })
}

/// Whether `path` satisfies the library scanner's path admission rules:
/// within one of `roots`, not user-excluded, note extension (`is_note_file`,
/// excluding `.txt`), and no skipped component (`.git`, `node_modules`, ...)
/// below the containing root.
pub fn is_admitted_note_path(roots: &[PathBuf], excluded: &[String], path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
        return false;
    };
    if !is_note_file(&name) || crate::excluded::is_excluded_path(excluded, path) {
        return false;
    }
    within_unskipped_root(roots, path)
}

pub fn skipped_name(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "__pycache__" | "site-packages")
}

pub fn is_environment(names: &[String]) -> bool {
    names
        .iter()
        .any(|n| n == "conda-meta" || n == "pyvenv.cfg")
}

pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitPath {
    pub(crate) root: String,
    pub(crate) parts: Vec<String>,
}

pub(crate) fn split_str_path(p: &str) -> SplitPath {
    let s = crate::paths::strip_verbatim_prefix(p).replace('\\', "/");
    let mut root = String::new();
    let mut rest = s.as_str();
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/')
    {
        root = s[..2].to_string();
        rest = &s[2..];
    } else if let Some(after) = s.strip_prefix("//") {
        let segs: Vec<&str> = after.split('/').collect();
        if segs.len() >= 2 && !segs[0].is_empty() && !segs[1].is_empty() {
            root = format!("//{}/{}", segs[0], segs[1]);
            rest = &s[root.len()..];
        }
    }
    let mut parts = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            parts.pop();
        } else {
            parts.push(part.to_string());
        }
    }
    SplitPath { root, parts }
}

pub(crate) fn join_split(sp: &SplitPath) -> String {
    if sp.parts.is_empty() {
        if sp.root.is_empty() {
            "/".to_string()
        } else {
            format!("{}/", sp.root)
        }
    } else {
        format!("{}/{}", sp.root, sp.parts.join("/"))
    }
}

/// Case-insensitive normalized key matching `desktop/link-rewrite.mjs::pathKey`.
pub fn path_key(p: &Path) -> String {
    join_split(&split_str_path(&p.to_string_lossy())).to_lowercase()
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

pub fn is_within(root: &Path, p: &Path) -> bool {
    let a = path_key(p);
    let b = path_key(root);
    let b_slash = if b.ends_with('/') { b.clone() } else { format!("{b}/") };
    a == b || a.starts_with(&b_slash)
}

pub(crate) fn relative_split(dir: &SplitPath, target: &SplitPath) -> Option<String> {
    if dir.root.to_lowercase() != target.root.to_lowercase() {
        return None;
    }
    let mut common = 0;
    while common < dir.parts.len()
        && common < target.parts.len()
        && dir.parts[common].to_lowercase() == target.parts[common].to_lowercase()
    {
        common += 1;
    }
    let mut segs: Vec<&str> = vec![".."; dir.parts.len() - common];
    for p in &target.parts[common..] {
        segs.push(p.as_str());
    }
    Some(segs.join("/"))
}

/// Relative `/` path from `from_file`'s folder to `to_file`.
pub fn relative_href(from_file: &Path, to_file: &Path) -> Option<String> {
    let mut from_sp = split_str_path(&from_file.to_string_lossy());
    from_sp.parts.pop();
    let to_sp = split_str_path(&to_file.to_string_lossy());
    relative_split(&from_sp, &to_sp)
}

/// Absolute `file:///` URI for a Windows drive-letter target when a relative path
/// across drives cannot be formed (`links.rs::strip_file_drive_prefix` opens these).
pub fn drive_file_uri(target: &Path) -> Option<String> {
    let sp = split_str_path(&target.to_string_lossy());
    let b = sp.root.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some(format!("file:///{}", join_split(&sp)))
    } else {
        None
    }
}

/// Link destination relative to `from` (or `file:///X:/...` across Windows drives).
/// Returns `Some("")` for `from` itself, and `None` when no resolvable link exists
/// (untitled notes or UNC paths outside drive roots).
pub fn link_picker_rel(from: &Path, target: &Path) -> Option<String> {
    if from.as_os_str().is_empty() || target.as_os_str().is_empty() {
        return None;
    }
    if same_path(from, target) {
        return Some(String::new());
    }
    relative_href(from, target).or_else(|| drive_file_uri(target))
}

/// `src/link-picker.js::encodePath`: each of `[ ()<>%]` through
/// `encodeURIComponent`, which leaves `(` and `)` as they are.
pub fn encode_link_path(rel: &str) -> String {
    rel.split('/')
        .map(|part| {
            let mut out = String::with_capacity(part.len());
            for ch in part.chars() {
                match ch {
                    ' ' => out.push_str("%20"),
                    '<' => out.push_str("%3C"),
                    '>' => out.push_str("%3E"),
                    '%' => out.push_str("%25"),
                    _ => out.push(ch),
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn percent_decode(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let h1 = (bytes[i + 1] as char).to_digit(16).ok_or(())?;
            let h2 = (bytes[i + 2] as char).to_digit(16).ok_or(())?;
            out.push((h1 * 16 + h2) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

pub(crate) fn has_uri_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

pub fn note_stem(name: &str) -> String {
    for ext in [".markdown", ".mdown", ".mkd", ".md", ".txt"] {
        let cut = name.len().wrapping_sub(ext.len());
        if name.len() >= ext.len() && name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(ext) {
            return name[..cut].to_string();
        }
    }
    name.to_string()
}

/// Case-insensitive substring match (adapted from Quiet.md `src/search.rs`).
pub fn contains_ci(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle.is_ascii() {
        let hb = hay.as_bytes();
        let nb = needle.as_bytes();
        return hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    hay.to_lowercase().contains(&needle.to_lowercase())
}

/// Scans `<tag ... id="...">` anchors on a code-blanked line. Returns `(full_range, id)` pairs.
fn scan_explicit_anchors(line: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_alphabetic()
        {
            if let Some(gt_rel) = line[i..].find('>') {
                let tag_end = i + gt_rel + 1;
                let tag = &line[i..tag_end];
                let tag_lower = &lower[i..tag_end];
                // Find id="..." or id='...'
                let mut pos = 0;
                while let Some(rel) = tag_lower[pos..].find("id") {
                    let abs = pos + rel;
                    let before_ws = abs > 0 && tag.as_bytes()[abs - 1].is_ascii_whitespace();
                    if before_ws {
                        let mut k = abs + 2;
                        while k < tag.len() && tag.as_bytes()[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < tag.len() && tag.as_bytes()[k] == b'=' {
                            k += 1;
                            while k < tag.len() && tag.as_bytes()[k].is_ascii_whitespace() {
                                k += 1;
                            }
                            if k < tag.len() && (tag.as_bytes()[k] == b'"' || tag.as_bytes()[k] == b'\'') {
                                let q = tag.as_bytes()[k];
                                k += 1;
                                if let Some(qend) = tag[k..].find(q as char) {
                                    let val = &tag[k..k + qend];
                                    if !val.is_empty() {
                                        out.push((i..tag_end, val.to_string()));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    pos = abs + 2;
                }
                i = tag_end;
                continue;
            }
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// Port of `src/backlinks.js::tidySnippet`.
pub fn tidy_snippet(text: &str) -> String {
    let mut s = text;
    let lead = if let Some(rest) = s.strip_prefix('…') {
        s = rest;
        "…"
    } else {
        ""
    };
    s = s.trim_start_matches([' ', '\t']);
    while let Some(after) = s.strip_prefix('>') {
        s = after.trim_start_matches([' ', '\t']);
    }
    if s.starts_with("- ") || s.starts_with("* ") || s.starts_with("+ ") {
        s = s[2..].trim_start_matches([' ', '\t']);
    } else {
        let d = s.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=9).contains(&d) && (s[d..].starts_with(". ") || s[d..].starts_with(") ")) {
            s = s[d + 2..].trim_start_matches([' ', '\t']);
        }
    }
    for task in ["[ ] ", "[x] ", "[X] "] {
        if let Some(after) = s.strip_prefix(task) {
            s = after.trim_start_matches([' ', '\t']);
            break;
        }
    }
    let joined = format!("{lead}{s}");
    // Replace inline ` - [ ] ` / ` 1. [x] ` transitions with ` · `
    let mut out = String::with_capacity(joined.len());
    let bytes = joined.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b' ' | b'\t') {
            let mut k = i;
            while k < bytes.len() && matches!(bytes[k], b' ' | b'\t') {
                k += 1;
            }
            let marker_end = if k < bytes.len() && matches!(bytes[k], b'-' | b'*' | b'+') {
                Some(k + 1)
            } else {
                let d = joined[k..].bytes().take_while(|b| b.is_ascii_digit()).count();
                if (1..=9).contains(&d) && k + d < bytes.len() && matches!(bytes[k + d], b'.' | b')') {
                    Some(k + d + 1)
                } else {
                    None
                }
            };
            if let Some(mut m_end) = marker_end {
                let ws1 = m_end;
                while m_end < bytes.len() && matches!(bytes[m_end], b' ' | b'\t') {
                    m_end += 1;
                }
                if m_end > ws1
                    && (joined[m_end..].starts_with("[ ] ")
                        || joined[m_end..].starts_with("[x] ")
                        || joined[m_end..].starts_with("[X] "))
                {
                    let mut end = m_end + 3;
                    while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
                        end += 1;
                    }
                    out.push_str(" · ");
                    i = end;
                    continue;
                }
            }
        }
        let ch = joined[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// A link destination's note path and fragment, both decoded (`<…>` taken
/// off); `None` for a web address, a bad escape or a file that is no note.
fn note_link_parts(dest: &str) -> Option<(String, String)> {
    let href = dest.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(dest);
    if has_uri_scheme(href) {
        return None;
    }
    let (target, fragment) = href.split_once('#').unwrap_or((href, ""));
    let (target, fragment) = (percent_decode(target).ok()?, percent_decode(fragment).ok()?);
    (target.is_empty() || is_markdown_path(&target)).then_some((target, fragment))
}

/// Resolves a Markdown note link `href` from `from` into `(target_file, decoded_fragment)`.
/// Returns `None` for empty links, URI schemes, malformed percent escapes, or non-note extensions.
pub fn resolve_note_link(from: &Path, href: &str) -> Option<(PathBuf, String)> {
    let (target_dec, frag_dec) = note_link_parts(href)?;
    let file = if target_dec.is_empty() {
        from.to_path_buf()
    } else {
        let base_dir = from.parent().unwrap_or_else(|| Path::new("."));
        let joined = format!("{}/{}", base_dir.to_string_lossy(), target_dec);
        PathBuf::from(join_split(&split_str_path(&joined)))
    };
    Some((file, frag_dec))
}

// ---------------------------------------------------------------------------
// Backlinks DTOs, BFS Scanner, Status & Link Targets
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorKind {
    Heading,
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorInfo {
    pub id: String,
    pub kind: AnchorKind,
    pub level: u8,
    pub label: String,
    pub heading: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklinkEntry {
    pub source: PathBuf,
    pub name: String,
    pub fragment: String,
    pub section: String,
    pub snippet: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStatus {
    Ok,
    MissingFile,
    MissingAnchor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPickerNote {
    pub name: String,
    pub rel: String, // "" for current note
    pub anchors: Vec<AnchorInfo>,
    pub unavailable: bool,
}

/// Parses a `#L12` or `#L12C5` anchor (case-insensitive).
pub fn parse_line_col_anchor(anchor: &str) -> Option<(usize, usize)> {
    let rest = anchor.strip_prefix('L').or_else(|| anchor.strip_prefix('l'))?;
    let (line_str, col_str) = match rest.find(['C', 'c']) {
        Some(ix) => (&rest[..ix], Some(&rest[ix + 1..])),
        None => (rest, None),
    };
    if line_str.is_empty() || !line_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let line: usize = line_str.parse().ok()?;
    let col: usize = match col_str {
        Some(cs) if !cs.is_empty() && cs.bytes().all(|b| b.is_ascii_digit()) => cs.parse().ok()?,
        Some(_) => return None,
        None => 1,
    };
    Some((line, col))
}

/// Breadth-first library walk respecting `MAX_FILES`, `MAX_DIRS`, `skipped_name`,
/// `is_environment`, symlinks/junctions, and user-excluded folders (`desktop/link-index.mjs::scan`).
pub fn scan_library_bfs_excluding(
    roots: &[PathBuf],
    excluded: &[String],
    mut on_batch: impl FnMut(&[PathBuf]) -> bool,
) -> Vec<PathBuf> {
    let excluded_keys = crate::excluded::excluded_keys(excluded);
    let mut queue: VecDeque<(PathBuf, bool)> = roots
        .iter()
        .filter(|r| !crate::excluded::is_excluded_by_keys(&excluded_keys, r))
        .map(|r| (r.clone(), true))
        .collect();
    let mut all_files = Vec::new();
    let mut notes_found = 0usize;
    let mut visited = 0usize;

    while let Some((folder, is_root)) = queue.pop_front() {
        if notes_found >= MAX_FILES || visited >= MAX_DIRS {
            break;
        }
        if crate::excluded::is_excluded_by_keys(&excluded_keys, &folder) {
            continue;
        }
        visited += 1;
        let Ok(rd) = fs::read_dir(&folder) else {
            continue;
        };
        let mut raw_entries = Vec::new();
        let mut names = Vec::new();
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            names.push(name.clone());
            raw_entries.push((name, item.path()));
        }
        if !is_root && is_environment(&names) {
            continue;
        }
        let mut batch = Vec::new();
        for (name, full) in raw_entries {
            if skipped_name(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                if !crate::excluded::is_excluded_by_keys(&excluded_keys, &full) {
                    queue.push_back((full, false));
                }
            } else if meta.is_file() && is_note_file(&name) && notes_found < MAX_FILES {
                notes_found += 1;
                all_files.push(full.clone());
                batch.push(full);
                if batch.len() >= SCAN_BATCH {
                    let cont = on_batch(&batch);
                    batch.clear();
                    if !cont {
                        return all_files;
                    }
                }
            }
        }
        if !batch.is_empty() && !on_batch(&batch) {
            return all_files;
        }
    }
    all_files
}

// ---------------------------------------------------------------------------
// Link Picker (`src/link-picker.js`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPickerKind {
    Note,
    Heading,
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPickerItem {
    pub href: String,
    pub label: String,
    pub kind: LinkPickerKind,
    pub title: String,
    pub detail: String,
    pub level: u8,
    pub unavailable: bool,
}

pub fn merge_live_self_target(
    mut targets: Vec<LinkPickerNote>,
    live_self: LinkPickerNote,
) -> Vec<LinkPickerNote> {
    if let Some(slot) = targets.iter_mut().find(|n| !n.unavailable && n.rel.is_empty()) {
        *slot = live_self;
    } else {
        targets.insert(0, live_self);
    }
    targets
}

pub fn filter_link_picker(targets: &[LinkPickerNote], raw_query: &str) -> Vec<LinkPickerItem> {
    let query = raw_query.trim();
    if targets.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    // An anchor's entry; the `note#part` list and the search list differ in
    // label, detail and level.
    let anchor_item = |note: &LinkPickerNote, anchor: &AnchorInfo, label: String, detail: String, level: u8| {
        let (kind, prefix) = match anchor.kind {
            AnchorKind::Heading => (LinkPickerKind::Heading, ""),
            AnchorKind::Explicit => (LinkPickerKind::Explicit, "◇ "),
        };
        let text = if anchor.label.is_empty() { &anchor.id } else { &anchor.label };
        LinkPickerItem {
            href: format!("{}#{}", encode_link_path(&note.rel), anchor.id),
            label,
            kind,
            title: format!("{prefix}{text}"),
            detail,
            level,
            unavailable: false,
        }
    };

    if let Some((path, part)) = query.split_once('#') {
        let Some(note) = targets.iter().find(|n| {
            !n.unavailable
                && (n.rel == path || encode_link_path(&n.rel) == path || (path.is_empty() && n.rel.is_empty()))
        }) else {
            return Vec::new();
        };
        for anchor in &note.anchors {
            let lbl = if anchor.label.is_empty() {
                anchor.id.as_str()
            } else {
                anchor.label.as_str()
            };
            if !part.is_empty() && !contains_ci(lbl, part) && !contains_ci(&anchor.id, part) {
                continue;
            }
            let label = if anchor.label.is_empty() { note_stem(&note.name) } else { anchor.label.clone() };
            let level = if anchor.kind == AnchorKind::Heading { anchor.level } else { 3 };
            items.push(anchor_item(note, anchor, label, String::new(), level));
        }
        return items;
    }

    if has_uri_scheme(query) {
        return Vec::new();
    }

    // A link in a note names its target with the spaces encoded.
    let decoded = percent_decode(query).ok().filter(|d| d != query);
    for note in targets.iter().filter(|n| {
        (n.unavailable || !n.rel.is_empty())
            && (query.is_empty()
                || contains_ci(&note_stem(&n.name), query)
                || (!n.unavailable
                    && (contains_ci(&n.rel, query) || decoded.as_ref().is_some_and(|d| contains_ci(&n.rel, d)))))
    }).take(8) {
        let stem = note_stem(&note.name);
        if note.unavailable {
            items.push(LinkPickerItem {
                href: String::new(),
                label: stem.clone(),
                kind: LinkPickerKind::Note,
                title: stem,
                detail: t("不可链接").to_string(),
                level: 0,
                unavailable: true,
            });
        } else {
            items.push(LinkPickerItem {
                href: encode_link_path(&note.rel),
                label: stem.clone(),
                kind: LinkPickerKind::Note,
                title: stem,
                detail: note.rel.clone(),
                level: 0,
                unavailable: false,
            });
        }
    }

    if !query.is_empty() {
        'outer: for note in targets.iter().filter(|n| !n.unavailable) {
            for anchor in &note.anchors {
                if items.len() >= 16 {
                    break 'outer;
                }
                if anchor.kind == AnchorKind::Heading && anchor.level == 1 {
                    continue;
                }
                if anchor.label.is_empty() || !contains_ci(&anchor.label, query) {
                    continue;
                }
                let detail = if note.rel.is_empty() { t("本笔记").to_string() } else { note_stem(&note.name) };
                items.push(anchor_item(note, anchor, anchor.label.clone(), detail, 0));
            }
        }
    }
    items
}

// ---------------------------------------------------------------------------
// Link Rewriting & Broken Link Repair (`desktop/link-rewrite.mjs`, `note-repair.mjs`)
// ---------------------------------------------------------------------------

pub(crate) fn indent_width(line: &str) -> usize {
    let mut w = 0;
    for c in line.chars() {
        match c {
            ' ' => w += 1,
            '\t' => w += 4 - (w % 4),
            _ => break,
        }
    }
    w
}

pub(crate) fn is_list_item_prefix(rest: &str) -> bool {
    let mut spaces = 0;
    let mut t = rest;
    while let Some(r) = t.strip_prefix(' ') {
        spaces += 1;
        if spaces > 3 {
            return false;
        }
        t = r;
    }
    if t.starts_with(['-', '*', '+']) && t[1..].chars().next().is_none_or(|c| c == ' ' || c == '\t') {
        return true;
    }
    let d = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&d) && matches!(t.as_bytes().get(d), Some(b'.' | b')')) {
        return t[d + 1..].chars().next().is_none_or(|c| c == ' ' || c == '\t');
    }
    false
}

pub(crate) fn is_escaped(bytes: &[u8], i: usize) -> bool {
    let mut n = 0;
    while i > n && bytes[i - 1 - n] == b'\\' {
        n += 1;
    }
    n % 2 == 1
}

fn resolve_destination(raw: &str, kind: DestKind, dir: &SplitPath) -> Option<String> {
    let (_, target, _) = parse_destination(raw);
    if target.is_empty() || has_uri_scheme(target) || target.starts_with(['/', '\\']) {
        return None;
    }
    let plain = if kind == DestKind::Html {
        target.to_string()
    } else {
        unescape_md_punct(target)
    };
    let dec = percent_decode(&plain).ok()?;
    Some(join_split(&split_str_path(&format!("{}/{}", join_split(dir), dec))))
}

/// Rewrites links inside `text` after `moves` (`[(old_path, new_path)]`),
/// matching `desktop/link-rewrite.mjs::rewriteLinks`; None when two edits
/// overlap (a link inside another's destination).
pub fn rewrite_links(text: &str, file: &Path, from: &Path, moves: &[(PathBuf, PathBuf)]) -> Option<RewriteResult> {
    let split = |p: &Path| split_str_path(&p.to_string_lossy());
    let mut old_dir = split(from);
    old_dir.parts.pop();
    let mut new_dir = split(file);
    new_dir.parts.pop();
    let key = |dir: &SplitPath| path_key(Path::new(&join_split(dir)));
    let moved_to = (key(&old_dir) != key(&new_dir)).then_some(&new_dir);
    let mut mapped_list: Vec<(SplitPath, SplitPath)> = moves.iter().map(|(a, b)| (split(a), split(b))).collect();
    mapped_list.sort_by(|a, b| b.0.parts.len().cmp(&a.0.parts.len()));
    let no_anchors = HashMap::new();
    let edits: Vec<(usize, usize, String)> = find_destinations(text)
        .into_iter()
        .filter_map(|d| {
            let raw = &text[d.from..d.to];
            rewrite_destination(raw, d.kind, &old_dir, moved_to, &mapped_list, &no_anchors, "")
                .map(|insert| (d.from, d.to, insert))
        })
        .collect();
    Some(RewriteResult { count: edits.len(), text: splice_byte_edits(text, edits)? })
}

/// Removes inline links & images pointing to `target`, keeping link label text
/// (`desktop/link-rewrite.mjs::unlinkTarget`); None as for `rewrite_links`.
pub fn unlink_target(text: &str, file: &Path, target: &Path) -> Option<RewriteResult> {
    let mut dir = split_str_path(&file.to_string_lossy());
    dir.parts.pop();
    let want = path_key(target);

    let mut links: Vec<InlineSpan> = find_destinations(text)
        .into_iter()
        .filter_map(|d| {
            if d.kind != DestKind::Inline {
                return None;
            }
            let resolved = resolve_destination(&text[d.from..d.to], d.kind, &dir)?;
            if resolved.to_lowercase() == want {
                d.inline
            } else {
                None
            }
        })
        .collect();
    links.sort_by(|a, b| a.from.cmp(&b.from).then(b.to.cmp(&a.to)));

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for sp in links {
        if edits.iter().any(|(ef, et, _)| sp.from < *et && sp.to > *ef) {
            continue;
        }
        let kept = if sp.image {
            String::new()
        } else {
            unlink_target(&text[sp.label_from..sp.label_to], file, target)?.text
        };
        edits.push((sp.from, sp.to, kept));
    }
    edits.sort_by_key(|e| e.0);
    Some(RewriteResult { count: edits.len(), text: splice_byte_edits(text, edits)? })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateReason {
    Renamed,
    SameName,
}

impl CandidateReason {
    pub fn label(self) -> &'static str {
        match self {
            CandidateReason::Renamed => t("最近改名到这里"),
            CandidateReason::SameName => t("同名的文件"),
        }
    }
}

const MAX_SESSION_RENAMES: usize = 300;

/// Session-local record of renames and moves (tree operations and external
/// watcher renames), matching Electron's `rename-memory.mjs` lookup semantics
/// without a timed watcher.
#[derive(Debug, Clone, Default)]
pub struct SessionRenames {
    entries: Vec<(String, String)>,
}

impl SessionRenames {
    pub fn record(&mut self, moves: &[(PathBuf, PathBuf)]) {
        for (from, to) in moves {
            if same_path(from, to) {
                continue;
            }
            let from_key = path_key(from);
            self.entries.retain(|(f, _)| path_key(Path::new(f)) != from_key);
            self.entries.push((
                from.to_string_lossy().into_owned(),
                to.to_string_lossy().into_owned(),
            ));
            if self.entries.len() > MAX_SESSION_RENAMES {
                let excess = self.entries.len() - MAX_SESSION_RENAMES;
                self.entries.drain(..excess);
            }
        }
    }

    pub fn lookup(&self, missing: &Path) -> Option<PathBuf> {
        let mut at = missing.to_string_lossy().into_owned();
        let mut seen = HashSet::new();
        loop {
            let mut next = None;
            for pair in self.entries.iter().rev() {
                let moved = crate::treeops::moved_path_of(&at, std::slice::from_ref(pair));
                if !same_path(Path::new(&moved), Path::new(&at)) {
                    next = Some(moved);
                    break;
                }
            }
            let Some(moved) = next else {
                break;
            };
            let key = path_key(Path::new(&moved));
            if !seen.insert(key) {
                break;
            }
            at = moved;
        }
        (!same_path(Path::new(&at), missing)).then(|| PathBuf::from(at))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairCandidate {
    pub path: PathBuf,
    pub rel: String,
    pub reason: CandidateReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairOptions {
    pub target: PathBuf,
    pub name: String,
    pub rel: String,
    pub missing: bool,
    pub candidates: Vec<RepairCandidate>,
    pub creatable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairAction {
    Relocate { to: PathBuf },
    Remove,
    Create,
}

pub fn repair_link_target(note: &Path, href: &str) -> Option<PathBuf> {
    let mut dir = split_str_path(&note.to_string_lossy());
    dir.parts.pop();
    resolve_destination(href.trim(), DestKind::Inline, &dir).map(PathBuf::from)
}

pub fn find_same_name_non_markdown(
    roots: &[PathBuf],
    excluded: &[String],
    lower_name: &str,
    limit: usize,
) -> Vec<PathBuf> {
    let excluded_keys = crate::excluded::excluded_keys(excluded);
    let mut out = Vec::new();
    let mut queue: VecDeque<(PathBuf, bool)> = roots
        .iter()
        .filter(|r| !crate::excluded::is_excluded_by_keys(&excluded_keys, r))
        .map(|r| (r.clone(), true))
        .collect();
    let mut visited = 0usize;
    while let Some((folder, is_root)) = queue.pop_front() {
        if out.len() >= limit || visited >= MAX_DIRS {
            break;
        }
        if crate::excluded::is_excluded_by_keys(&excluded_keys, &folder) {
            continue;
        }
        visited += 1;
        let Ok(rd) = fs::read_dir(&folder) else {
            continue;
        };
        let mut entries: Vec<(String, PathBuf)> = rd
            .flatten()
            .map(|item| (item.file_name().to_string_lossy().into_owned(), item.path()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        if !is_root && is_environment(&names) {
            continue;
        }
        for (entry_name, full) in entries {
            if skipped_name(&entry_name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                if !crate::excluded::is_excluded_by_keys(&excluded_keys, &full) {
                    queue.push_back((full, false));
                }
            } else if meta.is_file() && entry_name.to_lowercase() == lower_name {
                out.push(full);
                if out.len() >= limit {
                    break;
                }
            }
        }
    }
    out
}

pub fn append_repair_candidates(
    note: &Path,
    target: &Path,
    candidates: &mut Vec<RepairCandidate>,
    paths: impl IntoIterator<Item = PathBuf>,
    reason: CandidateReason,
) {
    for p in paths {
        if same_path(&p, target) || candidates.iter().any(|c| same_path(&c.path, &p)) {
            continue;
        }
        let rel = relative_href(note, &p).unwrap_or_else(|| p.to_string_lossy().replace('\\', "/"));
        candidates.push(RepairCandidate { path: p, rel, reason });
    }
    candidates.truncate(30);
}

pub fn repair_options<'a>(
    indexed_paths: impl IntoIterator<Item = &'a Path>,
    roots: &[PathBuf],
    note: &Path,
    href: &str,
) -> Option<RepairOptions> {
    repair_options_with_renames(indexed_paths, roots, &[], None, note, href)
}

pub fn repair_options_with_renames<'a>(
    indexed_paths: impl IntoIterator<Item = &'a Path>,
    roots: &[PathBuf],
    excluded: &[String],
    renames: Option<&SessionRenames>,
    note: &Path,
    href: &str,
) -> Option<RepairOptions> {
    repair_options_with_renames_opts(indexed_paths, roots, excluded, renames, note, href, true)
}

pub fn repair_options_with_renames_opts<'a>(
    indexed_paths: impl IntoIterator<Item = &'a Path>,
    roots: &[PathBuf],
    excluded: &[String],
    renames: Option<&SessionRenames>,
    note: &Path,
    href: &str,
    walk_non_markdown: bool,
) -> Option<RepairOptions> {
    let target = repair_link_target(note, href)?;
    let missing = !target.exists();
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel = href
        .split(['#', '?'])
        .next()
        .unwrap_or(href)
        .to_string();

    let excluded_keys = crate::excluded::excluded_keys(excluded);
    let mut candidates: Vec<RepairCandidate> = Vec::new();

    if missing {
        if let Some(renamed) = renames.and_then(|r| r.lookup(&target))
            && renamed.exists()
            && (roots.is_empty() || roots.iter().any(|r| is_within(r, &renamed)))
            && !crate::excluded::is_excluded_by_keys(&excluded_keys, &renamed)
        {
            append_repair_candidates(note, &target, &mut candidates, [renamed], CandidateReason::Renamed);
        }
        let lower_name = name.to_lowercase();
        if is_markdown_path(&name) {
            let mut matches: Vec<PathBuf> = indexed_paths
                .into_iter()
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == lower_name)
                        && !crate::excluded::is_excluded_by_keys(&excluded_keys, p)
                })
                .map(Path::to_path_buf)
                .collect();
            matches.sort();
            append_repair_candidates(
                note,
                &target,
                &mut candidates,
                matches.into_iter().take(20),
                CandidateReason::SameName,
            );
        } else if walk_non_markdown && !lower_name.is_empty() {
            append_repair_candidates(
                note,
                &target,
                &mut candidates,
                find_same_name_non_markdown(roots, excluded, &lower_name, 20),
                CandidateReason::SameName,
            );
        }
    }

    let creatable = missing
        && !name.is_empty()
        && is_markdown_path(&name)
        && within_unskipped_root(roots, &target)
        && target.parent().is_some_and(|p| p.is_dir());

    Some(RepairOptions {
        target,
        name,
        rel,
        missing,
        candidates,
        creatable,
    })
}

pub fn repair_apply_text(
    note_text: &str,
    note: &Path,
    href: &str,
    action: &RepairAction,
) -> Result<RewriteResult, String> {
    let target = repair_link_target(note, href).ok_or_else(|| t("无效链接").to_string())?;
    let rewritten = match action {
        RepairAction::Relocate { to } => {
            if !to.exists() {
                return Err(t("目标不在笔记库中，或已不存在").to_string());
            }
            rewrite_links(note_text, note, note, &[(target, to.clone())])
        }
        RepairAction::Remove => unlink_target(note_text, note, &target),
        RepairAction::Create => return Err("use repair_create_note for create".to_string()),
    };
    rewritten.ok_or_else(|| t("链接相互重叠，未修复").to_string())
}

fn repair_note_body(target: &Path) -> String {
    let stem = target
        .file_name()
        .map(|n| note_stem(&n.to_string_lossy()))
        .unwrap_or_else(|| "Untitled".to_string());
    format!("# {stem}\n")
}

pub fn repair_create_note(target: &Path) -> io::Result<String> {
    let body = repair_note_body(target);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .and_then(|mut f| {
            use io::Write;
            f.write_all(body.as_bytes())
        })?;
    Ok(body)
}

/// Creates a missing Markdown note inside `roots` and builds an `UndoBatch`
/// (`UndoKind::RepairCreate`) so undoing removes it in one step.
pub fn repair_create_note_with_undo(
    note: &Path,
    target: &Path,
    roots: &[PathBuf],
) -> Result<(String, crate::treeops::UndoBatch), String> {
    let target_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if target_name.is_empty()
        || !is_markdown_path(&target_name)
        || !within_unskipped_root(roots, target)
    {
        return Err(t("只能在笔记库中新建笔记").to_string());
    }
    let body = repair_note_body(target);
    let created_id = crate::treeops::create_file_atomic_no_replace_with_id(target, body.as_bytes())
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                t("所在的文件夹不存在").to_string()
            } else if e.kind() == io::ErrorKind::AlreadyExists {
                t("已有同名的文件或文件夹").to_string()
            } else {
                e.to_string()
            }
        })?;
    let note_name = note
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let batch = crate::treeops::UndoBatch {
        kind: crate::treeops::UndoKind::RepairCreate {
            name: note_name,
            to: target_name,
            path: target.to_path_buf(),
            after: crate::backups::sha256_hex(body.as_bytes()),
            created_id: Some(created_id),
        },
        moves: Vec::new(),
        move_ids: Vec::new(),
        writes: Vec::new(),
        draft_undos: Vec::new(),
        links: false,
        anchors: Vec::new(),
    };
    Ok((body, batch))
}

/// Maps a 1-based `(line, col)` source position to the enclosing top-level block index in `doc`.
pub fn block_for_line_col(doc: &Document, source: &str, line: usize, col: usize) -> Option<usize> {
    line_col_target(doc, source, line, col).map(|(bix, _)| bix)
}

/// Byte offset of a 1-based `(line, col)` position (col in UTF-16 units, as
/// Electron counts it) in `text`, clamped to the line as Electron's `jump` is.
fn line_col_byte(text: &str, line: usize, col: usize) -> usize {
    let mut at = 0usize;
    let mut cur = 1usize;
    for part in text.split_inclusive('\n') {
        if cur == line.max(1) {
            break;
        }
        at += part.len();
        cur += 1;
    }
    let row = text[at..].split('\n').next().unwrap_or("");
    let mut units = 0usize;
    let mut off = 0usize;
    for ch in row.chars() {
        if units + 1 >= col.max(1) {
            break;
        }
        units += ch.len_utf16();
        off += ch.len_utf8();
    }
    at + off
}

/// Where a 1-based `(line, col)` source position is in the note as it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineColPlace {
    /// The top-level block holding it.
    pub block: usize,
    /// How many links of that block start before it.
    pub links: usize,
    /// The text it stands in and the byte there; `None` where the reader shows
    /// nothing for it (the address of a link, the sign that starts a heading).
    pub at: Option<(TextPath, usize)>,
}

/// The top-level block holding a 1-based `(line, col)` source position, and
/// how many links of that block start before it, so the caret can be put on
/// the link a backlink entry points at (Electron's `#L…C…` jump).
pub fn line_col_target(doc: &Document, source: &str, line: usize, col: usize) -> Option<(usize, usize)> {
    line_col_place(doc, source, line, col).map(|place| (place.block, place.links))
}

/// The place of a 1-based `(line, col)` source position, found where the texts of
/// the note stand in its source (`srcmap`).
pub fn line_col_place(doc: &Document, source: &str, line: usize, col: usize) -> Option<LineColPlace> {
    if doc.blocks.is_empty() || line == 0 {
        return None;
    }
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let byte = source.len() - text.len() + line_col_byte(text, line, col);
    let ranges = block_source_ranges(doc, source);
    // Between two blocks it is the next one's, past the last one that one's.
    let after = ranges.partition_point(|r| r.start <= byte);
    let near = match after.checked_sub(1) {
        Some(b) if byte <= ranges[b].end => b,
        _ => after.min(ranges.len() - 1),
    };
    let (leaves, _) = map_block(doc, source, &ranges, near)?;
    // The character it is in, or else the end of the one before it: at the sign
    // that starts a link, or the end of a text.
    let at = leaves
        .iter()
        .find_map(|l| l.glyphs.iter().find(|(_, s)| s.contains(&byte)).map(|(shown, _)| (l.path.clone(), shown.start)))
        .or_else(|| {
            let ends = |l: &MappedLeaf| l.glyphs.iter().find(|(_, s)| s.end == byte).map(|(shown, _)| shown.end);
            leaves.iter().find_map(|l| Some((l.path.clone(), ends(l)?)))
        });
    let block = match &at {
        Some((path, _)) => path.block,
        None => leaves
            .iter()
            .find(|l| l.glyphs.last().is_some_and(|(_, s)| s.start >= byte))
            .map_or(near, |l| l.path.block),
    };
    let links = leaves
        .iter()
        .filter(|l| l.path.block == block)
        .map(|l| {
            let starts_before = |link: &Range<usize>| {
                let first = l.glyphs.partition_point(|(shown, _)| shown.start < link.start);
                l.glyphs.get(first).is_some_and(|(_, s)| s.start < byte)
            };
            doc.flat(&l.path).map_or(0, |flat| flat.link_ranges().iter().filter(|(r, _)| starts_before(r)).count())
        })
        .sum();
    Some(LineColPlace { block, links, at })
}

/// Returns a short display label for any top-level block (`src/backlinks.js::blockLabel`),
/// plus any explicit `<a id="...">` attached directly to or preceding it.
pub fn block_anchor_ids(doc: &Document, block_ix: usize) -> Vec<String> {
    let mut ids = Vec::new();
    let Some(entry) = doc.blocks.get(block_ix) else {
        return ids;
    };
    if let Some(target) = crate::ctxanchor::anchor_at_block(doc, &crate::edit::TextPath::top(block_ix)) {
        ids.push(target.id);
    }
    // Also collect explicit inline anchors inside paragraphs/quotes/lists
    if let Block::Paragraph(inlines) = &entry.block {
        for inline in inlines {
            if let crate::model::Inline::Raw { source } = inline {
                for (_, id) in scan_explicit_anchors(source) {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
    } else if let Block::Raw { source, kind: RawKind::Html | RawKind::Other } = &entry.block {
        for (_, id) in scan_explicit_anchors(source) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_snippet_strips_markers_and_joins_tasks() {
        assert_eq!(
            tidy_snippet("… - [x] Done item 1. [ ] Next item"),
            "…Done item · Next item"
        );
        assert_eq!(tidy_snippet("> - Bullet text"), "Bullet text");
    }

    #[test]
    fn link_picker_matches_electron_filtering_and_caps() {
        let targets = vec![
            LinkPickerNote {
                name: "self.md".into(),
                rel: "".into(),
                anchors: vec![
                    AnchorInfo { id: "intro".into(), kind: AnchorKind::Heading, level: 1, label: "Intro".into(), heading: None },
                    AnchorInfo { id: "key-pt".into(), kind: AnchorKind::Explicit, level: 3, label: "Key Point".into(), heading: None },
                ],
                unavailable: false,
            },
            LinkPickerNote {
                name: "alpha note.md".into(),
                rel: "sub/alpha note.md".into(),
                anchors: vec![
                    AnchorInfo { id: "alpha".into(), kind: AnchorKind::Heading, level: 1, label: "Alpha".into(), heading: None },
                    AnchorInfo { id: "deep-sec".into(), kind: AnchorKind::Heading, level: 2, label: "Deep Sec".into(), heading: None },
                ],
                unavailable: false,
            },
        ];

        // Empty query lists notes only
        let empty = filter_link_picker(&targets, "");
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].href, "sub/alpha%20note.md");

        // The path as a link writes it, whole or in part
        for query in ["sub/alpha%20note.md", "Alpha%20No"] {
            let encoded = filter_link_picker(&targets, query);
            assert_eq!(encoded.len(), 1, "{query}");
            assert_eq!(encoded[0].href, "sub/alpha%20note.md");
        }

        // URI scheme suppressed
        assert!(filter_link_picker(&targets, "https://foo").is_empty());

        // Anchor match across notes (H1 excluded)
        let deep = filter_link_picker(&targets, "deep");
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].href, "sub/alpha%20note.md#deep-sec");
        assert_eq!(deep[0].detail, "alpha note");

        // note#part lists that note's anchors (including H1)
        let hash = filter_link_picker(&targets, "sub/alpha%20note.md#");
        assert_eq!(hash.len(), 2);
        assert_eq!(hash[0].href, "sub/alpha%20note.md#alpha");
        assert_eq!(hash[1].href, "sub/alpha%20note.md#deep-sec");

        // #key lists self explicit anchor with diamond prefix
        let self_hash = filter_link_picker(&targets, "#key");
        assert_eq!(self_hash.len(), 1);
        assert_eq!(self_hash[0].href, "#key-pt");
        assert_eq!(self_hash[0].title, "◇ Key Point");
    }

    #[test]
    fn merge_live_self_target_replaces_stale_or_inserts_live_headings() {
        let stale_self = LinkPickerNote {
            name: "hub.md".into(),
            rel: String::new(),
            anchors: vec![AnchorInfo {
                id: "old".into(),
                kind: AnchorKind::Heading,
                level: 2,
                label: "Old".into(),
                heading: None,
            }],
            unavailable: false,
        };
        let other = LinkPickerNote {
            name: "other.md".into(),
            rel: "other.md".into(),
            anchors: Vec::new(),
            unavailable: false,
        };
        let live_self = LinkPickerNote {
            name: "hub.md".into(),
            rel: String::new(),
            anchors: vec![AnchorInfo {
                id: "fresh".into(),
                kind: AnchorKind::Heading,
                level: 2,
                label: "Fresh".into(),
                heading: None,
            }],
            unavailable: false,
        };

        let replaced = merge_live_self_target(vec![other.clone(), stale_self], live_self.clone());
        assert_eq!(replaced.len(), 2);
        assert_eq!(replaced[1].anchors[0].id, "fresh");
        let hash = filter_link_picker(&replaced, "#");
        assert_eq!(hash.len(), 1);
        assert_eq!(hash[0].href, "#fresh");

        // Standalone note opened while a library is loaded has no self entry yet.
        let inserted = merge_live_self_target(vec![other], live_self);
        assert_eq!(inserted.len(), 2);
        assert_eq!(inserted[0].rel, "");
        assert_eq!(inserted[0].anchors[0].id, "fresh");

        // Untitled note (name="", rel="") lists #anchor only and stays out of empty note query.
        let untitled = LinkPickerNote {
            name: String::new(),
            rel: String::new(),
            anchors: vec![
                AnchorInfo {
                    id: "title".into(),
                    kind: AnchorKind::Heading,
                    level: 1,
                    label: "Title".into(),
                    heading: None,
                },
                AnchorInfo {
                    id: "sec".into(),
                    kind: AnchorKind::Heading,
                    level: 2,
                    label: "Sec".into(),
                    heading: None,
                },
            ],
            unavailable: false,
        };
        assert!(filter_link_picker(std::slice::from_ref(&untitled), "").is_empty());
        let unt_hash = filter_link_picker(&[untitled], "#");
        assert_eq!(unt_hash.len(), 2);
        assert_eq!(unt_hash[0].href, "#title");
        assert_eq!(unt_hash[1].href, "#sec");
    }

    #[test]
    fn link_picker_rel_handles_same_sibling_other_root_other_drive_and_untitled() {
        let from = Path::new(r"C:\Lib1\sub\hub.md");
        // Self
        assert_eq!(link_picker_rel(from, from), Some(String::new()));
        // Same folder
        assert_eq!(link_picker_rel(from, Path::new(r"C:\Lib1\sub\peer.md")), Some("peer.md".into()));
        // Sibling folder
        assert_eq!(link_picker_rel(from, Path::new(r"C:\Lib1\other\sib.md")), Some("../other/sib.md".into()));
        // Other root on same drive
        assert_eq!(link_picker_rel(from, Path::new(r"C:\Lib2\deep\root2.md")), Some("../../Lib2/deep/root2.md".into()));
        // Other drive (and verbatim \\?\E:\... path) -> absolute file:/// URI
        assert_eq!(
            link_picker_rel(from, Path::new(r"E:\My Lib\note 1.md")),
            Some("file:///E:/My Lib/note 1.md".into())
        );
        assert_eq!(
            link_picker_rel(from, Path::new(r"\\?\E:\My Lib\note 1.md")),
            Some("file:///E:/My Lib/note 1.md".into())
        );
        // Untitled note or UNC target -> None (never pathless)
        assert_eq!(link_picker_rel(Path::new(""), Path::new(r"C:\Lib1\sub\peer.md")), None);
        assert_eq!(link_picker_rel(from, Path::new(r"\\server\share\net.md")), None);
    }

    #[test]
    fn verbatim_unc_matches_plain_unc_and_keeps_link_picker_none() {
        assert!(same_path(
            Path::new(r"\\?\UNC\srv\share\sub\a.md"),
            Path::new(r"\\srv\share\sub\a.md"),
        ));
        assert_eq!(
            relative_href(
                Path::new(r"\\?\UNC\srv\share\a.md"),
                Path::new(r"\\srv\share\sub\b.md"),
            ),
            Some("sub/b.md".into())
        );
        assert_eq!(
            link_picker_rel(
                Path::new(r"C:\Lib1\sub\a.md"),
                Path::new(r"\\?\UNC\srv\share\net.md"),
            ),
            None
        );
    }

    #[test]
    fn filter_link_picker_handles_cross_drive_file_uris_and_unavailable_targets() {
        let targets = vec![
            LinkPickerNote {
                name: "hub.md".into(),
                rel: String::new(),
                anchors: vec![AnchorInfo {
                    id: "local".into(),
                    kind: AnchorKind::Heading,
                    level: 2,
                    label: "Local".into(),
                    heading: None,
                }],
                unavailable: false,
            },
            LinkPickerNote {
                name: "cross note.md".into(),
                rel: "file:///E:/My Lib/cross note.md".into(),
                anchors: vec![AnchorInfo {
                    id: "remote-sec".into(),
                    kind: AnchorKind::Heading,
                    level: 2,
                    label: "Remote Sec".into(),
                    heading: None,
                }],
                unavailable: false,
            },
            LinkPickerNote {
                name: "unc.md".into(),
                rel: String::new(),
                anchors: vec![AnchorInfo {
                    id: "hidden".into(),
                    kind: AnchorKind::Heading,
                    level: 2,
                    label: "Hidden".into(),
                    heading: None,
                }],
                unavailable: true,
            },
        ];

        let all = filter_link_picker(&targets, "");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].href, "file:///E:/My%20Lib/cross%20note.md");
        assert!(!all[0].unavailable);
        assert_eq!(all[1].title, "unc");
        assert_eq!(all[1].href, "");
        assert_eq!(all[1].detail, "不可链接");
        assert!(all[1].unavailable);

        // Selecting the cross-drive note appends `#` and lists its headings.
        let hash = filter_link_picker(&targets, "file:///E:/My%20Lib/cross%20note.md#");
        assert_eq!(hash.len(), 1);
        assert_eq!(hash[0].href, "file:///E:/My%20Lib/cross%20note.md#remote-sec");

        // Self `#` does not confuse unavailable target (`rel == ""`) with self.
        let self_hash = filter_link_picker(&targets, "#");
        assert_eq!(self_hash.len(), 1);
        assert_eq!(self_hash[0].href, "#local");

        // Unavailable target anchors do not surface in cross-note search.
        assert!(filter_link_picker(&targets, "Hidden").is_empty());
    }

    #[test]
    fn rewrite_and_unlink_preserve_code_and_style() {
        let dir = PathBuf::from("/lib");
        let hub = dir.join("hub.md");
        let old = dir.join("old.md");
        let new = dir.join("sub").join("old.md");
        let src = "See [Old](./old.md#sec) and `<a href=\"old.md\">` `[x](old.md)`.\n";
        let rw = rewrite_links(src, &hub, &hub, &[(old.clone(), new.clone())]).unwrap();
        assert_eq!(rw.count, 1);
        assert_eq!(rw.text, "See [Old](./sub/old.md#sec) and `<a href=\"old.md\">` `[x](old.md)`.\n");

        let un = unlink_target(src, &hub, &old).unwrap();
        assert_eq!(un.count, 1);
        assert_eq!(un.text, "See Old and `<a href=\"old.md\">` `[x](old.md)`.\n");
    }

    #[test]
    fn overlapping_link_edits_refuse_the_repair() {
        let tmp = std::env::temp_dir().join(format!("marklore-backlinks-overlap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        fs::write(tmp.join("sub").join("lost.md"), "# Lost\n").unwrap();
        let hub = tmp.join("hub.md");
        // The angle destination of `[x]` holds an `<a href>` that resolves to the same note.
        let src = "[repair](lost.md) and [x](<a href=\"prefix/../lost.md#frag\">)\n";
        let relocate = RepairAction::Relocate { to: tmp.join("sub").join("lost.md") };
        assert_eq!(repair_apply_text(src, &hub, "lost.md", &relocate), Err("链接相互重叠，未修复".to_string()));
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Expected lists printed by Electron's own `src/link-picker.js` run under
    /// node on the same targets (kind|title|detail|left padding|href|label).
    #[test]
    fn link_picker_matches_electron_output() {
        let a = |id: &str, kind: AnchorKind, label: &str, level: u8| AnchorInfo {
            id: id.into(),
            kind,
            level,
            label: label.into(),
            heading: None,
        };
        let h = AnchorKind::Heading;
        let x = AnchorKind::Explicit;
        let note = |name: &str, rel: &str, anchors: Vec<AnchorInfo>| LinkPickerNote {
            name: name.into(),
            rel: rel.into(),
            anchors,
            unavailable: false,
        };
        let mut targets = vec![
            note("hub.md", "", vec![a("hub-note", h, "Hub Note", 1), a("section-one", h, "Section One", 2), a("def-erm", x, "ERM Definition", 0)]),
            note("alpha.md", "alpha.md", vec![a("alpha-note", h, "Alpha Note", 1), a("deep-sec", h, "Deep Section", 3)]),
            note("Beta Note (draft).md", "Beta Note (draft).md", vec![a("beta", h, "Beta", 1), a("sec-two", h, "Sec Two", 2), a("key", x, "", 0)]),
            note("note-01.md", "sub/note-01.md", vec![]),
        ];
        for (i, l) in ["A", "B", "C", "D", "E", "F", "G"].iter().enumerate() {
            targets.push(note(&format!("note-0{}.md", i + 2), &format!("sub/note-0{}.md", i + 2), vec![a("s", h, &format!("Section {l}"), 2)]));
        }
        targets.push(note("note-09.md", "../up/note-09.md", vec![a("s", h, "Section H", 4)]));
        targets.push(note("README.txt", "README.txt", vec![]));

        let show = |q: &str| -> Vec<String> {
            filter_link_picker(&targets, q)
                .iter()
                .map(|i| {
                    let kind = match i.kind {
                        LinkPickerKind::Note => "note",
                        LinkPickerKind::Heading => "heading",
                        LinkPickerKind::Explicit => "explicit",
                    };
                    let pad = 10 + (i.level.max(1) as usize - 1) * 10;
                    format!("{kind}|{}|{}|{pad}|{}|{}", i.title, i.detail, i.href, i.label)
                })
                .collect()
        };
        let notes = |names: &[&str]| -> Vec<String> {
            names
                .iter()
                .map(|n| match *n {
                    "alpha" => "note|alpha|alpha.md|10|alpha.md|alpha".to_string(),
                    "beta" => "note|Beta Note (draft)|Beta Note (draft).md|10|Beta%20Note%20(draft).md|Beta Note (draft)".to_string(),
                    "README" => "note|README|README.txt|10|README.txt|README".to_string(),
                    n => format!("note|{n}|sub/{n}.md|10|sub/{n}.md|{n}"),
                })
                .collect()
        };
        let sections = |from: char| -> Vec<String> {
            ('A'..='G')
                .filter(|c| *c >= from)
                .map(|c| {
                    let n = c as u8 - b'A' + 2;
                    format!("heading|Section {c}|note-0{n}|10|sub/note-0{n}.md#s|Section {c}")
                })
                .chain(["heading|Section H|note-09|10|../up/note-09.md#s|Section H".to_string()])
                .collect()
        };
        assert_eq!(show(""), notes(&["alpha", "beta", "note-01", "note-02", "note-03", "note-04", "note-05", "note-06"]));
        assert_eq!(show("note"), notes(&["beta", "note-01", "note-02", "note-03", "note-04", "note-05", "note-06", "note-07"]));
        let mut sec = vec![
            "heading|Section One|本笔记|10|#section-one|Section One".to_string(),
            "heading|Deep Section|alpha|10|alpha.md#deep-sec|Deep Section".to_string(),
            "heading|Sec Two|Beta Note (draft)|10|Beta%20Note%20(draft).md#sec-two|Sec Two".to_string(),
        ];
        sec.extend(sections('A'));
        assert_eq!(show("sec"), sec);
        sec.remove(2);
        assert_eq!(show("Section"), sec);
        assert_eq!(
            show("#"),
            vec![
                "heading|Hub Note||10|#hub-note|Hub Note",
                "heading|Section One||20|#section-one|Section One",
                "explicit|◇ ERM Definition||30|#def-erm|ERM Definition",
            ]
        );
        assert!(show("#k").is_empty());
        assert_eq!(show("#def"), vec!["explicit|◇ ERM Definition||30|#def-erm|ERM Definition"]);
        assert!(show("Beta%20Note%20%28draft%29.md#").is_empty());
        assert_eq!(show("Beta Note (draft).md#s"), vec!["heading|Sec Two||20|Beta%20Note%20(draft).md#sec-two|Sec Two"]);
        assert!(show("alpha.md#zz").is_empty());
        assert!(show("https://x").is_empty());
        assert!(show("zzz").is_empty());
        assert_eq!(show("NOTE-0"), notes(&["note-01", "note-02", "note-03", "note-04", "note-05", "note-06", "note-07", "note-08"]));
        assert_eq!(show("read"), notes(&["README"]));
    }

    #[test]
    fn line_col_target_finds_block_and_link() {
        // Columns as Electron's index gives them (1-based, UTF-16).
        let src = "\u{feff}# Alpha\n\nIntro 中文 [Hub](hub.md) and [One](hub.md#one).\n\n- item [x](y.md)\n- two [z](z.md)\n\n> q [w](w.md)\n";
        let doc = Document::open(src);
        assert_eq!(line_col_target(&doc, src, 1, 1), Some((0, 0)));
        assert_eq!(line_col_target(&doc, src, 3, 10), Some((1, 0)));
        assert_eq!(line_col_target(&doc, src, 3, 28), Some((1, 1)));
        assert_eq!(line_col_target(&doc, src, 6, 7), Some((2, 1)));
        let last = doc.blocks.len() - 1;
        assert_eq!(line_col_target(&doc, src, 8, 5), Some((last, 0)));
        // Links by reference count as the reader's texts have them, in cells too.
        let refs = "| a | b |\n|---|---|\n| [x][ref] | [x](b.md) |\n\nsee [x][ref] and [y](c.md)\n\n[ref]: a.md\n";
        let by_ref = Document::open(refs);
        assert_eq!(line_col_target(&by_ref, refs, 3, 3), Some((0, 0)));
        assert_eq!(line_col_target(&by_ref, refs, 3, 14), Some((0, 1)));
        assert_eq!(line_col_target(&by_ref, refs, 5, 18), Some((1, 1)));
        // Past the end of a line clamps to it; past the end of the note, the last block.
        assert_eq!(line_col_target(&doc, src, 3, 500).map(|t| t.0), Some(1));
        assert_eq!(line_col_target(&doc, src, 99, 1).map(|t| t.0), Some(last));
    }

    /// The first text of `block` holding `word`, and where it is there.
    fn word_in(doc: &Document, block: usize, word: &str) -> Option<(TextPath, usize)> {
        doc.texts_in(block).into_iter().find_map(|(path, flat)| flat.text.find(word).map(|at| (path, at)))
    }

    #[test]
    fn a_position_in_the_source_is_placed_in_the_text_that_shows_it() {
        let src = "# One\n\nsee **the** [here](a.md) word\n\n- a\n- b\n  - deep word\n\n| k | v |\n|---|---|\n| word | x |\n| y | **the** word |\n\n```rs\nlet a;\nlet word;\n```\n";
        let doc = Document::open(src);
        let place = |line: usize, col: usize| line_col_place(&doc, src, line, col).unwrap();
        // The word after the marks and the address, which the text has not.
        assert_eq!(place(3, 26).at, word_in(&doc, 1, "word"));
        assert_eq!((place(3, 26).block, place(3, 26).links), (1, 1));
        assert_eq!(place(7, 10).at, word_in(&doc, 2, "word"));
        // The word of its own row, though an earlier row has it too.
        let (path, at) = place(12, 15).at.unwrap();
        assert_eq!((path.block, path.cell, at), (3, Some((2, 1)), 4));
        assert_eq!(place(16, 5).at, word_in(&doc, 4, "word"));
        // The address of a link and the sign of a heading are not shown.
        assert_eq!((place(3, 21).block, place(3, 21).at), (1, None));
        assert_eq!((place(1, 1).block, place(1, 1).at), (0, None));
    }

    #[test]
    fn a_note_that_has_the_mark_itself_is_still_placed() {
        // The character itself, and an entity that stands for it.
        for own in ["\u{FDD0}", "&#xFDD0;", "\u{FDD0} &#xFDD1;"] {
            let src = format!("{own} [a](x.md) and [a](x.md)\n");
            let doc = Document::open(&src);
            let second = src.rfind('[').unwrap();
            let col = src[..second].encode_utf16().count() + 1;
            let place = line_col_place(&doc, &src, 1, col).unwrap();
            let text = doc.flat(&TextPath::top(0)).unwrap().text;
            assert_eq!((place.block, place.links), (0, 1), "{own}");
            assert_eq!(place.at, Some((TextPath::top(0), text.rfind('a').unwrap())), "{own}");
        }
    }

    /// The place of the last `word` in the first text of `src`.
    fn place_of_last(src: &str, word: &str) -> (LineColPlace, Option<(TextPath, usize)>) {
        let doc = Document::open(src);
        let before = &src[..src.rfind(word).unwrap()];
        let line_start = before.rfind('\n').map_or(0, |k| k + 1);
        let col = before[line_start..].encode_utf16().count() + 1;
        let place = line_col_place(&doc, src, before.matches('\n').count() + 1, col).unwrap();
        let (path, flat) = doc.texts_in(0).into_iter().next().unwrap();
        (place, flat.text.rfind(word).map(|at| (path, at)))
    }

    #[test]
    fn a_word_is_placed_where_the_definitions_of_the_note_make_it_a_link() {
        // The definition is at the end of the note, out of the paragraph.
        let text = "needle in words\nand then [needle] in a link";
        let src = format!("{text}\n\n[needle]: a.md\n");
        let doc = Document::open(&src);
        let shown = doc.flat(&TextPath::top(0)).unwrap().text;
        let second = (TextPath::top(0), shown.rfind("needle").unwrap());
        assert_ne!(second.1, 0);
        assert_eq!(line_col_place(&doc, &src, 2, 11).unwrap().at, Some(second));
        assert_eq!(line_col_place(&doc, &src, 1, 1).unwrap().at, Some((TextPath::top(0), 0)));
    }

    #[test]
    fn a_word_after_an_object_or_an_escape_is_placed() {
        for src in [
            "word[^1] and word\n\n[^1]: note\n",
            "word $a|b$ and \\(c\\) and word\n",
            "word \\*x\\* &amp; `code` and word\n",
            "word ![word](a.png) and word\n",
        ] {
            let (place, shown) = place_of_last(src, "word");
            assert!(shown.as_ref().is_some_and(|(_, at)| *at > 0), "{src}");
            assert_eq!(place.at, shown, "{src}");
        }
    }

    #[test]
    fn a_word_in_a_column_is_placed_in_that_column() {
        let src = "<div class=\"columns\">\n<div class=\"column\">\n\nword\n\n</div>\n<div class=\"column\">\n\na word\n\n</div>\n</div>\n";
        for src in [src.to_string(), src.replace('\n', "\r\n")] {
            let place = line_col_place(&Document::open(&src), &src, 9, 3).unwrap();
            let path = TextPath { block: 0, steps: vec![crate::edit::Step::Column(1, 0)], cell: None };
            assert_eq!(place.at, Some((path, 2)), "{src:?}");
        }
    }

    #[test]
    fn a_link_is_counted_in_a_text_of_any_characters() {
        let own: String = ('\u{FDD0}'..='\u{FDEF}').collect();
        let (place, _) = place_of_last(&format!("{own} [a](x.md) and [a](x.md)\n"), "[a]");
        assert_eq!((place.block, place.links), (0, 1));
    }

    #[test]
    fn scan_library_bfs_respects_excluded_and_automatic_skips() {
        let tmp = std::env::temp_dir().join(format!("marklore-scan-excl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        for d in [
            "notes",
            "outputs/sub",
            "outputs2",
            ".git",
            "node_modules/pkg",
            "site-packages/pkg",
            "__pycache__",
            "conda-env/conda-meta",
            "venv",
        ] {
            fs::create_dir_all(tmp.join(d)).unwrap();
        }
        fs::write(tmp.join("root.md"), "# Root\n").unwrap();
        fs::write(tmp.join("notes/keep.md"), "# Keep\n").unwrap();
        fs::write(tmp.join("outputs/skip.md"), "# Skip\n").unwrap();
        fs::write(tmp.join("outputs/sub/deep.md"), "# Deep\n").unwrap();
        fs::write(tmp.join("outputs2/sibling.md"), "# Sibling\n").unwrap();
        fs::write(tmp.join(".git/hidden.md"), "# Hidden\n").unwrap();
        fs::write(tmp.join("node_modules/pkg/dep.md"), "# Dep\n").unwrap();
        fs::write(tmp.join("site-packages/pkg/py.md"), "# Py\n").unwrap();
        fs::write(tmp.join("__pycache__/cache.md"), "# Cache\n").unwrap();
        fs::write(tmp.join("conda-env/env.md"), "# Conda\n").unwrap();
        fs::write(tmp.join("venv/pyvenv.cfg"), "home = /usr\n").unwrap();
        fs::write(tmp.join("venv/env.md"), "# Venv\n").unwrap();

        let excluded = vec![tmp.join("outputs").to_string_lossy().into_owned()];
        let mut batched = Vec::new();
        let found = scan_library_bfs_excluding(&[tmp.clone()], &excluded, |b| {
            batched.extend(b.iter().cloned());
            true
        });
        assert_eq!(found, batched);
        let mut rels: Vec<String> = found
            .iter()
            .map(|p| p.strip_prefix(&tmp).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        rels.sort();
        assert_eq!(rels, vec!["notes/keep.md", "outputs2/sibling.md", "root.md"]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn repair_ignores_literal_brackets_across_long_blank_line() {
        let tmp = std::env::temp_dir().join(format!("marklore-blank-repair-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        let relocated = tmp.join("sub").join("missing.md");
        fs::write(&relocated, "# Missing\n").unwrap();
        let hub = tmp.join("hub.md");

        let spaces = " ".repeat(60);
        let src = format!("See [Repair](missing.md).\n\n[literal\n{spaces}\ntail](missing.md)\n");
        let rm = repair_apply_text(&src, &hub, "missing.md", &RepairAction::Remove).unwrap();
        assert_eq!(rm.count, 1);
        assert_eq!(rm.text, format!("See Repair.\n\n[literal\n{spaces}\ntail](missing.md)\n"));

        let rel = repair_apply_text(
            &src,
            &hub,
            "missing.md",
            &RepairAction::Relocate { to: relocated.clone() },
        )
        .unwrap();
        assert_eq!(rel.count, 1);
        assert_eq!(rel.text, format!("See [Repair](sub/missing.md).\n\n[literal\n{spaces}\ntail](missing.md)\n"));

        let crlf_src = format!("See [Repair](missing.md).\r\n\r\n[literal\r\n{spaces}\r\ntail](missing.md)\r\n");
        let crlf_rm = repair_apply_text(&crlf_src, &hub, "missing.md", &RepairAction::Remove).unwrap();
        assert_eq!(crlf_rm.count, 1);
        assert_eq!(
            crlf_rm.text,
            format!("See Repair.\r\n\r\n[literal\r\n{spaces}\r\ntail](missing.md)\r\n")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn is_admitted_note_path_matches_library_scan_rules() {
        let root = PathBuf::from(if cfg!(windows) { r"C:\.dotroot\lib" } else { "/.dotroot/lib" });
        let roots = vec![root.clone()];
        let excluded = vec![root.join("outputs").to_string_lossy().into_owned()];

        assert!(is_admitted_note_path(&roots, &excluded, &root.join("note.md")));
        assert!(is_admitted_note_path(&roots, &excluded, &root.join("sub/deep.markdown")));
        assert!(!is_admitted_note_path(&roots, &excluded, &root.join("Memo.txt")));
        assert!(!is_admitted_note_path(&roots, &excluded, &root.join(".hidden/a.md")));
        assert!(!is_admitted_note_path(&roots, &excluded, &root.join("node_modules/pkg/a.md")));
        assert!(!is_admitted_note_path(&roots, &excluded, &root.join("outputs/skip.md")));
        assert!(!is_admitted_note_path(&roots, &excluded, Path::new(if cfg!(windows) { r"C:\other\a.md" } else { "/other/a.md" })));
    }

    #[test]
    fn repair_options_finds_same_name_non_markdown_and_disallows_create_without_roots() {
        let tmp = std::env::temp_dir().join(format!("marklore-repair-nonmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("assets/sub")).unwrap();
        fs::create_dir_all(tmp.join(".hidden")).unwrap();
        let hub = tmp.join("hub.md");
        let img = tmp.join("assets/sub/Diagram.PNG");
        let pdf = tmp.join("assets/Manual.pdf");
        let hidden_img = tmp.join(".hidden/Diagram.PNG");
        fs::write(&hub, "# Hub\n").unwrap();
        fs::write(&img, b"png").unwrap();
        fs::write(&pdf, b"pdf").unwrap();
        fs::write(&hidden_img, b"png").unwrap();

        let opts_img = repair_options(std::iter::empty(), std::slice::from_ref(&tmp), &hub, "diagram.png").unwrap();
        assert!(opts_img.missing);
        assert!(!opts_img.creatable);
        assert_eq!(opts_img.candidates.len(), 1);
        assert_eq!(opts_img.candidates[0].rel, "assets/sub/Diagram.PNG");
        assert_eq!(opts_img.candidates[0].reason, CandidateReason::SameName);

        let opts_pdf = repair_options(std::iter::empty(), std::slice::from_ref(&tmp), &hub, "manual.pdf").unwrap();
        assert_eq!(opts_pdf.candidates.len(), 1);
        assert_eq!(opts_pdf.candidates[0].rel, "assets/Manual.pdf");

        let opts_no_roots = repair_options(std::iter::empty(), &[], &hub, "missing.md").unwrap();
        assert!(!opts_no_roots.creatable);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn session_renames_puts_renamed_first_and_follows_chains_and_folders() {
        let tmp = std::env::temp_dir().join(format!("marklore-rename-mem-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("dir2/sub")).unwrap();
        let hub = tmp.join("hub.md");
        let same_name = tmp.join("other/old.md");
        fs::create_dir_all(tmp.join("other")).unwrap();
        let final_target = tmp.join("dir2/sub/renamed.md");
        fs::write(&hub, "# Hub\n").unwrap();
        fs::write(&same_name, "# Same\n").unwrap();
        fs::write(&final_target, "# Final\n").unwrap();

        let mut mem = SessionRenames::default();
        mem.record(&[(tmp.join("dir1"), tmp.join("dir2"))]);
        mem.record(&[(tmp.join("dir2/old.md"), final_target.clone())]);

        let opts = repair_options_with_renames(
            [same_name.as_path(), final_target.as_path()],
            std::slice::from_ref(&tmp),
            &[],
            Some(&mem),
            &hub,
            "dir1/old.md",
        )
        .unwrap();
        assert_eq!(opts.candidates.len(), 2);
        assert_eq!(opts.candidates[0].reason, CandidateReason::Renamed);
        assert_eq!(CandidateReason::Renamed.label(), "最近改名到这里");
        assert_eq!(opts.candidates[0].rel, "dir2/sub/renamed.md");
        assert_eq!(opts.candidates[1].reason, CandidateReason::SameName);
        assert_eq!(opts.candidates[1].rel, "other/old.md");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn repair_create_note_with_undo_creates_and_builds_repair_create_batch() {
        let tmp = std::env::temp_dir().join(format!("marklore-repair-create-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let hub = tmp.join("hub.md");
        let target = tmp.join("Fresh Note.md");
        fs::write(&hub, "# Hub\n").unwrap();

        assert!(repair_create_note_with_undo(&hub, &target, &[]).is_err());

        let (body, batch) = repair_create_note_with_undo(&hub, &target, std::slice::from_ref(&tmp)).unwrap();
        assert_eq!(body, "# Fresh Note\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Fresh Note\n");
        match &batch.kind {
            crate::treeops::UndoKind::RepairCreate { name, to, path, created_id, .. } => {
                assert_eq!(name, "hub.md");
                assert_eq!(to, "Fresh Note.md");
                assert_eq!(path, &target);
                assert!(created_id.is_some());
            }
            other => panic!("expected RepairCreate, got {other:?}"),
        }
        assert_eq!(crate::treeops::UndoBatch::parse(&batch.serialize()), Some(batch));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn repair_options_respects_excluded_for_non_markdown_and_renames() {
        let tmp = std::env::temp_dir().join(format!("marklore-repair-excl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("keep")).unwrap();
        fs::create_dir_all(tmp.join("skip/sub")).unwrap();
        let hub = tmp.join("hub.md");
        let keep_img = tmp.join("keep/diagram.png");
        let skip_img = tmp.join("skip/sub/diagram.png");
        let skip_md = tmp.join("skip/moved.md");
        fs::write(&hub, "# Hub\n").unwrap();
        fs::write(&keep_img, b"png").unwrap();
        fs::write(&skip_img, b"png").unwrap();
        fs::write(&skip_md, "# Moved\n").unwrap();

        let excluded = vec![tmp.join("skip").to_string_lossy().into_owned()];
        let mut mem = SessionRenames::default();
        mem.record(&[(tmp.join("old.md"), skip_md.clone())]);

        let img_opts = repair_options_with_renames(
            std::iter::empty(),
            std::slice::from_ref(&tmp),
            &excluded,
            Some(&mem),
            &hub,
            "missing/diagram.png",
        )
        .unwrap();
        assert_eq!(img_opts.candidates.len(), 1);
        assert_eq!(img_opts.candidates[0].rel, "keep/diagram.png");

        let md_opts = repair_options_with_renames(
            [skip_md.as_path()],
            std::slice::from_ref(&tmp),
            &excluded,
            Some(&mem),
            &hub,
            "old.md",
        )
        .unwrap();
        assert!(md_opts.candidates.is_empty());

        let no_walk = repair_options_with_renames_opts(
            std::iter::empty(),
            std::slice::from_ref(&tmp),
            &excluded,
            Some(&mem),
            &hub,
            "missing/diagram.png",
            false,
        )
        .unwrap();
        assert!(no_walk.candidates.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn repair_disallows_create_in_dotfiles_and_skipped_dirs() {
        let base = std::env::temp_dir().join(format!("marklore-repair-hidden-{}", std::process::id()));
        let lib = base.join(".dot-root/lib");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(lib.join(".git")).unwrap();
        fs::create_dir_all(lib.join(".hidden/sub")).unwrap();
        fs::create_dir_all(lib.join("node_modules")).unwrap();
        fs::create_dir_all(lib.join("sub")).unwrap();
        let hub = lib.join("hub.md");
        fs::write(&hub, "# Hub\n").unwrap();

        for href in [".dot.md", ".git/note.md", ".hidden/sub/note.md", "node_modules/note.md"] {
            let opts = repair_options(std::iter::empty(), std::slice::from_ref(&lib), &hub, href).unwrap();
            assert!(!opts.creatable, "expected creatable=false for {href}");
            let target = repair_link_target(&hub, href).unwrap();
            assert!(
                repair_create_note_with_undo(&hub, &target, std::slice::from_ref(&lib)).is_err(),
                "expected repair_create_note_with_undo to reject {href}"
            );
            assert!(!target.exists(), "should not create {href} on disk");
        }

        let ok_opts = repair_options(std::iter::empty(), std::slice::from_ref(&lib), &hub, "sub/new.md").unwrap();
        assert!(ok_opts.creatable);
        assert!(repair_create_note_with_undo(&hub, &ok_opts.target, std::slice::from_ref(&lib)).is_ok());

        let _ = fs::remove_dir_all(&base);
    }
}
