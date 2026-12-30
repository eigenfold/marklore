//! Breadcrumb trail and per-level sibling lists matching Electron's
//! `desktop/breadcrumb.mjs` and `desktop/folder-index.mjs`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

use crate::doc::Document;
use crate::index_list::{FolderNames, IndexListEntry, scan_index};
use crate::library::{self, heading};
use crate::model::{Block, RawKind};
use crate::treeops::{base_name, find_index_file, is_index_name, is_markdown_path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    Root,
    Folder,
    Note,
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingItem {
    pub kind: SegmentKind,
    pub name: String,
    pub path: Option<PathBuf>,
    pub file_name: Option<String>,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbSegment {
    pub kind: SegmentKind,
    pub name: String,
    pub path: Option<PathBuf>,
    pub file_name: Option<String>,
    pub clickable: bool,
    pub current: bool,
    pub siblings: Vec<SiblingItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbData {
    pub root_name: String,
    pub root_path: PathBuf,
    pub kind: SegmentKind,
    pub segments: Vec<BreadcrumbSegment>,
}

#[derive(Debug, Clone)]
pub struct ChildInput {
    pub name: String,
    pub path: PathBuf,
    pub directory: bool,
    pub title: Option<String>,
    pub index_name: Option<String>,
    pub index_text: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FolderInput {
    pub name: String,
    pub path: PathBuf,
    pub title: Option<String>,
    pub index_name: Option<String>,
    pub index_text: Option<String>,
    pub children: Vec<ChildInput>,
}

#[derive(Debug, Clone)]
pub struct RootInput {
    pub name: String,
    pub path: PathBuf,
    pub title: Option<String>,
    pub index_name: Option<String>,
    pub index_text: Option<String>,
}

/// The last folder a folder link points to (`a/b/`, `a/b/_目录.md` -> `b`).
fn link_folder_name(href: &str) -> Option<String> {
    crate::index_list::link_folder(href).map(|f| f.name().to_string())
}

/// Returns the leading H1 heading title of an open [`Document`] (skipping front matter),
/// matching `desktop/note-names.mjs::leadingHeading` for live breadcrumb updates on edits.
pub fn leading_h1_title(doc: &Document) -> Option<String> {
    for entry in &doc.blocks {
        match &entry.block {
            Block::Raw { kind: RawKind::FrontMatter, .. } => continue,
            Block::Heading { level: 1, content } => {
                let label = crate::model::label_text(content);
                return (!label.is_empty()).then_some(label);
            }
            _ => return None,
        }
    }
    None
}

/// A folder's display name: the `#` heading of its own index file
/// (`index_heading`, else read from `index_text`), else its name on disk.
/// The entry text on the parent's index page names that entry row only,
/// never the folder.
pub fn folder_display_name(
    folder_name: &str,
    index_text: Option<&str>,
    index_heading: Option<&str>,
) -> String {
    if let Some(heading) = index_heading {
        let trimmed = heading.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(src) = index_text {
        if let Some(found) = heading(src) {
            return found;
        }
    }
    folder_name.to_string()
}

fn sibling_from_child(child: &ChildInput, current: bool, entry_title: Option<&str>) -> SiblingItem {
    if child.directory {
        SiblingItem {
            kind: SegmentKind::Folder,
            name: folder_display_name(&child.name, child.index_text.as_deref(), child.title.as_deref()),
            path: Some(child.path.clone()),
            file_name: None,
            current,
        }
    } else {
        let label = entry_title.unwrap_or_default().trim();
        let name = child
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| (!label.is_empty()).then(|| label.to_string()))
            .unwrap_or_else(|| base_name(&child.name).to_string());
        SiblingItem {
            kind: SegmentKind::Note,
            name,
            path: Some(child.path.clone()),
            file_name: Some(child.name.clone()),
            current,
        }
    }
}

/// What the index page of `folder` lists, and the names of its children to
/// match with it.
fn index_of(folder: &FolderInput) -> (Vec<IndexListEntry>, FolderNames) {
    let entries = folder.index_text.as_deref().map_or(Vec::new(), |text| scan_index(text).entries);
    (entries, FolderNames::new(folder.children.iter().map(|c| c.name.as_str())))
}

/// The children of `folder` on one level of its index page: the entries under
/// `parent`, each child once and never the index page itself. The top level
/// also has the children no entry stands for.
fn siblings_at_level(
    folder: &FolderInput,
    entries: &[IndexListEntry],
    names: &FolderNames,
    parent: Option<usize>,
    current_name: Option<&str>,
) -> Vec<SiblingItem> {
    let find = |name: Option<&str>| name.and_then(|name| names.find(name));
    let current = find(current_name);
    let item = |i: usize, title| sibling_from_child(&folder.children[i], Some(i) == current, title);
    let mut listed: HashSet<usize> = find(folder.index_name.as_deref()).into_iter().collect();
    let mut shown = listed.clone();
    let mut out = Vec::new();
    for entry in entries {
        let Some(i) = find(entry.name.as_deref()) else { continue };
        listed.insert(i);
        if entry.parent == parent && shown.insert(i) {
            out.push(item(i, Some(entry.title.as_str())));
        }
    }
    if parent.is_none() {
        let mut rest: Vec<usize> = (0..folder.children.len()).filter(|i| !listed.contains(i)).collect();
        rest.sort_by(|&a, &b| {
            let (a, b) = (&folder.children[a], &folder.children[b]);
            b.directory.cmp(&a.directory).then_with(|| library::name_order(&a.name, &b.name))
        });
        out.extend(rest.into_iter().map(|i| item(i, None)));
    }
    out
}

#[cfg(any(windows, test))]
fn windows_path_key_with_cs(raw: &str, is_dir_cs: impl Fn(&str) -> bool) -> String {
    let stripped = crate::paths::strip_verbatim_prefix(raw);
    let mut s = stripped.replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if s.len() == 2 && s.as_bytes()[1] == b':' {
        s.push('\\');
    }

    let b = s.as_bytes();
    let (prefix_len, prefix_key, cur_init) =
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            (3usize, s[..3].to_lowercase(), s[..3].to_string())
        } else if b.len() >= 3 && b[0] == b'\\' && b[1] == b'\\' && b[2] != b'\\' {
            let mut rest = s[2..].split('\\').filter(|p| !p.is_empty());
            if let (Some(srv), Some(sh)) = (rest.next(), rest.next()) {
                let consumed = 2 + srv.len() + 1 + sh.len();
                let end = consumed.min(s.len());
                let cur = format!(r"\\{}\{}", srv, sh);
                let key = format!(r"\\{}\{}", srv.to_lowercase(), sh.to_lowercase());
                (end, key, cur)
            } else {
                return s.to_lowercase();
            }
        } else {
            return s.to_lowercase();
        };

    let tail = s[prefix_len..].trim_start_matches('\\');
    if tail.is_empty() {
        return prefix_key;
    }

    let mut key = prefix_key;
    let mut cur = cur_init;
    for comp in tail.split('\\').filter(|c| !c.is_empty()) {
        let cs = is_dir_cs(&cur);
        if !key.ends_with('\\') {
            key.push('\\');
        }
        if cs {
            key.push_str(comp);
        } else {
            key.push_str(&comp.to_lowercase());
        }
        if !cur.ends_with('\\') {
            cur.push('\\');
        }
        cur.push_str(comp);
    }
    key
}

#[cfg(windows)]
fn dir_is_case_sensitive(dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_CASE_SENSITIVE_INFORMATION: u32 = 71;
    const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 1;

    #[repr(C)]
    struct IoStatusBlock {
        status_or_ptr: usize,
        information: usize,
    }
    #[repr(C)]
    struct FileCaseSensitiveInfo {
        flags: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *mut std::ffi::c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(
            FileHandle: *mut std::ffi::c_void,
            IoStatusBlock: *mut IoStatusBlock,
            FileInformation: *mut std::ffi::c_void,
            Length: u32,
            FileInformationClass: u32,
        ) -> i32;
    }
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: `Handle` is only constructed for a non-null, non-`INVALID_HANDLE_VALUE` handle
            // returned by `CreateFileW`, and is closed exactly once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a NUL-terminated UTF-16 string outliving the call; optional pointers are null.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_ALL,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if raw.is_null() || raw == (-1isize as *mut std::ffi::c_void) {
        return false;
    }
    let _guard = Handle(raw);
    let mut iosb = IoStatusBlock {
        status_or_ptr: 0,
        information: 0,
    };
    let mut info = FileCaseSensitiveInfo { flags: 0 };
    // SAFETY: `raw` is kept open by `_guard`; `iosb` and `info` are valid stack structs matching
    // `IO_STATUS_BLOCK` and `FILE_CASE_SENSITIVE_INFORMATION`, passed with `size_of::<FileCaseSensitiveInfo>()`.
    let status = unsafe {
        NtQueryInformationFile(
            raw,
            &mut iosb,
            (&mut info as *mut FileCaseSensitiveInfo).cast(),
            std::mem::size_of::<FileCaseSensitiveInfo>() as u32,
            FILE_CASE_SENSITIVE_INFORMATION,
        )
    };
    status >= 0 && (info.flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR) != 0
}

fn normalized_path_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        windows_path_key_with_cs(&path.to_string_lossy(), |d| dir_is_case_sensitive(Path::new(d)))
    }
    #[cfg(not(windows))]
    {
        let mut s = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        s
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    normalized_path_key(a) == normalized_path_key(b)
}

#[derive(Debug, Default)]
struct BreadcrumbCacheInner {
    version: u64,
    folders: HashMap<(String, String), FolderInput>,
    root_headers: HashMap<String, RootInput>,
}

/// Thread-safe per-folder cache for breadcrumb resolution, invalidated by
/// library file-watch events.
#[derive(Debug, Default)]
pub struct BreadcrumbCache {
    inner: RwLock<BreadcrumbCacheInner>,
}

impl BreadcrumbCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn version(&self) -> u64 {
        self.inner.read().map_or(0, |g| g.version)
    }

    /// Invalidates all cached folders and root headers.
    pub fn invalidate_all(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.version = guard.version.wrapping_add(1);
            guard.folders.clear();
            guard.root_headers.clear();
        }
    }

    /// Invalidates the given folders, their immediate parents (because parent
    /// `ChildInput` lists hold child titles and index metadata), and
    /// grandparents (because an index file `sub/_目录.md` changes `sub`'s
    /// summary cached in `sub`'s parent folder).
    pub fn invalidate_folders(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.write() {
            guard.version = guard.version.wrapping_add(1);
            let mut dropped = Vec::new();
            for path in paths {
                dropped.push(normalized_path_key(path));
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    dropped.push(normalized_path_key(parent));
                    if let Some(grandparent) = parent.parent().filter(|p| !p.as_os_str().is_empty()) {
                        dropped.push(normalized_path_key(grandparent));
                    }
                }
            }
            #[cfg(windows)]
            {
                let dropped_lower: Vec<String> = dropped.iter().map(|k| k.to_lowercase()).collect();
                guard.folders.retain(|(rk, fk), _| {
                    !dropped_lower
                        .iter()
                        .any(|d| rk.to_lowercase() == *d || fk.to_lowercase() == *d)
                });
                guard
                    .root_headers
                    .retain(|k, _| !dropped_lower.iter().any(|d| k.to_lowercase() == *d));
            }
            #[cfg(not(windows))]
            {
                let dropped_set: HashSet<String> = dropped.into_iter().collect();
                guard
                    .folders
                    .retain(|(rk, fk), _| !dropped_set.contains(rk) && !dropped_set.contains(fk));
                for key in &dropped_set {
                    guard.root_headers.remove(key);
                }
            }
        }
    }

    pub fn cached_folder_count(&self) -> usize {
        self.inner.read().map_or(0, |g| g.folders.len())
    }
}

fn path_is_under(target: &Path, root: &Path) -> bool {
    library::relative_to_root(root, target).is_ok()
}

/// Builds breadcrumb segments and per-level sibling lists matching `desktop/breadcrumb.mjs::buildBreadcrumb`.
/// Reads nothing: a folder linked deeper than a direct child (`a/b/_目录.md`)
/// is named by its link, as a missing one.
pub fn build_breadcrumb(
    kind: SegmentKind,
    target_path: &Path,
    target_title: Option<&str>,
    file_name: Option<&str>,
    roots: &[RootInput],
    chain: &[FolderInput],
) -> Option<BreadcrumbData> {
    build_breadcrumb_linked(kind, target_path, target_title, file_name, roots, chain, &|_, _| None)
}

/// A folder an index page links to deeper than a direct child: its path and
/// display name, given the page's folder and the link (see
/// [`library::linked_folder`]).
type LinkedFolder<'a> = &'a dyn Fn(&Path, &str) -> Option<(PathBuf, String)>;

/// [`build_breadcrumb`] that asks `linked` for a folder linked deeper than a
/// direct child, so the path line names it by its own heading or disk name.
fn build_breadcrumb_linked(
    kind: SegmentKind,
    target_path: &Path,
    target_title: Option<&str>,
    file_name: Option<&str>,
    roots: &[RootInput],
    chain: &[FolderInput],
    linked: LinkedFolder<'_>,
) -> Option<BreadcrumbData> {
    if chain.is_empty() {
        return None;
    }
    let root = roots
        .iter()
        .filter(|r| path_is_under(target_path, &r.path))
        .max_by_key(|r| normalized_path_key(&r.path).len())?;

    let is_note = kind == SegmentKind::Note;
    let mut segments = Vec::new();
    let fallback_root_name = |name: &str, path: &Path| -> String {
        if !name.is_empty() {
            name.to_string()
        } else {
            library::path_display_name(path)
        }
    };
    let raw_root_name = if !chain[0].name.is_empty() {
        chain[0].name.clone()
    } else {
        fallback_root_name(&root.name, &root.path)
    };
    let root_name = folder_display_name(
        &raw_root_name,
        chain[0].index_text.as_deref().or(root.index_text.as_deref()),
        chain[0].title.as_deref().or(root.title.as_deref()),
    );
    let root_siblings = if roots.len() > 1 {
        roots
            .iter()
            .map(|r| {
                let same = same_path(&r.path, &chain[0].path);
                SiblingItem {
                    kind: SegmentKind::Root,
                    name: if same {
                        root_name.clone()
                    } else {
                        let r_raw = fallback_root_name(&r.name, &r.path);
                        folder_display_name(&r_raw, r.index_text.as_deref(), r.title.as_deref())
                    },
                    path: Some(r.path.clone()),
                    file_name: None,
                    current: same,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let root_current = !is_note && chain.len() == 1;
    segments.push(BreadcrumbSegment {
        kind: SegmentKind::Root,
        name: root_name.clone(),
        path: Some(chain[0].path.clone()),
        file_name: None,
        clickable: !root_current,
        current: root_current,
        siblings: root_siblings,
    });

    for i in 1..chain.len() {
        let folder = &chain[i];
        let parent = &chain[i - 1];
        let (entries, names) = index_of(parent);
        let level = names.entry_of(&entries, &folder.name).and_then(|e| entries[e].parent);
        let current = !is_note && i == chain.len() - 1;
        segments.push(BreadcrumbSegment {
            kind: SegmentKind::Folder,
            name: folder_display_name(&folder.name, folder.index_text.as_deref(), folder.title.as_deref()),
            path: Some(folder.path.clone()),
            file_name: None,
            clickable: !current,
            current,
            siblings: siblings_at_level(parent, &entries, &names, level, Some(&folder.name)),
        });
    }

    if !is_note {
        return Some(BreadcrumbData {
            root_name,
            root_path: root.path.clone(),
            kind,
            segments,
        });
    }

    let leaf_folder = chain.last().unwrap();
    let leaf_name = file_name
        .map(str::to_string)
        .or_else(|| target_path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let (entries, names) = index_of(leaf_folder);
    let child_named = |name: &str| names.find(name).map(|i| &leaf_folder.children[i]);
    let siblings = |parent, name: Option<&str>| siblings_at_level(leaf_folder, &entries, &names, parent, name);
    let note_parent = names.entry_of(&entries, &leaf_name).and_then(|e| entries[e].parent);

    let mut above: Vec<usize> = std::iter::successors(note_parent, |&e| entries[e].parent).collect();
    above.reverse();
    for entry in above.into_iter().map(|e| &entries[e]) {
        let name = entry.name.as_deref();
        let child = name.and_then(child_named);
        let label = entry.title.trim();
        let segment = if let Some(c) = child {
            let (kind, name, file_name) = if c.directory {
                let name = folder_display_name(&c.name, c.index_text.as_deref(), c.title.as_deref());
                (SegmentKind::Folder, name, None)
            } else {
                let title = c.title.as_deref().filter(|s| !s.is_empty());
                let name = title.unwrap_or(if label.is_empty() { base_name(&c.name) } else { label });
                (SegmentKind::Note, name.to_string(), Some(c.name.clone()))
            };
            BreadcrumbSegment {
                kind,
                name,
                path: Some(c.path.clone()),
                file_name,
                clickable: true,
                current: false,
                siblings: siblings(entry.parent, Some(&c.name)),
            }
        } else if let Some((dir, display)) =
            name.is_none().then(|| linked(&leaf_folder.path, &entry.href)).flatten()
        {
            // A folder deeper than a direct child (`a/b/_目录.md`): its own
            // heading, else its disk name.
            BreadcrumbSegment {
                kind: SegmentKind::Folder,
                name: display,
                path: Some(dir),
                file_name: None,
                clickable: true,
                current: false,
                siblings: siblings(entry.parent, None),
            }
        } else {
            let raw_name = name.unwrap_or("");
            let is_dir = crate::index_list::folder_entry(&entry.href, |_| false);
            // A folder not on disk has no index of its own: its name is the
            // last folder the link points to, not the entry's text.
            let link_folder = is_dir.then(|| link_folder_name(&entry.href)).flatten();
            let seg_name = if is_dir && !raw_name.is_empty() {
                raw_name.to_string()
            } else if let Some(folder) = link_folder {
                folder
            } else if !label.is_empty() {
                label.to_string()
            } else {
                raw_name.to_string()
            };
            BreadcrumbSegment {
                kind: if is_dir { SegmentKind::Folder } else { SegmentKind::Page },
                name: seg_name,
                path: None,
                file_name: name.map(str::to_string),
                clickable: false,
                current: false,
                siblings: siblings(entry.parent, name),
            }
        };
        segments.push(segment);
    }

    let note_label = target_title
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| child_named(&leaf_name).and_then(|c| c.title.clone()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| {
            let b = base_name(&leaf_name);
            if b.is_empty() { leaf_name.clone() } else { b.to_string() }
        });

    segments.push(BreadcrumbSegment {
        kind: SegmentKind::Note,
        name: note_label,
        path: Some(target_path.to_path_buf()),
        file_name: Some(leaf_name.clone()),
        clickable: false,
        current: true,
        siblings: siblings(note_parent, Some(&leaf_name)),
    });

    Some(BreadcrumbData {
        root_name,
        root_path: root.path.clone(),
        kind: SegmentKind::Note,
        segments,
    })
}

fn read_folder_index(folder: &Path) -> Option<(String, String, Option<String>)> {
    let index = find_index_file(folder)?;
    let text = library::read_text_capped(&index).ok()?;
    let title = heading(&text);
    Some((index.file_name()?.to_string_lossy().into_owned(), text, title))
}

fn read_child_summary(path: &Path, is_dir: bool) -> (Option<String>, Option<String>, Option<String>) {
    if is_dir {
        if let Some((ix_name, ix_text, ix_head)) = read_folder_index(path) {
            return (ix_head, Some(ix_name), Some(ix_text));
        }
        return (None, None, None);
    }
    let title = library::read_text_head(path, 16 * 1024)
        .ok()
        .and_then(|text| heading(&text));
    (title, None, None)
}

fn resolve_safe_folder(root: &Path, folder: &Path) -> Option<PathBuf> {
    let rel = library::relative_to_root(root, folder).ok()?;
    if rel.as_os_str().is_empty() {
        let meta = fs::symlink_metadata(root).ok()?;
        return (!library::link(&meta) && meta.is_dir()).then(|| root.to_path_buf());
    }
    let resolved = library::resolve(root, &rel).ok()?;
    resolved.is_dir().then_some(resolved)
}

fn read_folder_input(root: &Path, folder: &Path) -> Option<FolderInput> {
    let safe_folder = resolve_safe_folder(root, folder)?;
    let (index_name, index_text, title) = match read_folder_index(&safe_folder) {
        Some((n, t, h)) => (Some(n), Some(t), h),
        None => (None, None, None),
    };
    let mut children = Vec::new();
    for item in fs::read_dir(&safe_folder).ok()?.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if library::link(&meta) {
            continue;
        }
        let is_dir = meta.is_dir();
        let is_note = meta.is_file() && is_markdown_path(&path);
        if !is_dir && !is_note {
            continue;
        }
        let (c_title, c_ix_name, c_ix_text) = read_child_summary(&path, is_dir);
        children.push(ChildInput {
            name,
            path,
            directory: is_dir,
            title: c_title,
            index_name: c_ix_name,
            index_text: c_ix_text,
        });
    }
    let name = library::path_display_name(&safe_folder);
    Some(FolderInput {
        name,
        path: safe_folder,
        title,
        index_name,
        index_text,
        children,
    })
}

fn read_folder_input_cached(
    root: &Path,
    folder: &Path,
    cache: Option<&BreadcrumbCache>,
) -> Option<FolderInput> {
    let Some(cache) = cache else {
        return read_folder_input(root, folder);
    };
    let key = (normalized_path_key(root), normalized_path_key(folder));
    let version = if let Ok(guard) = cache.inner.read() {
        if let Some(hit) = guard.folders.get(&key) {
            return Some(hit.clone());
        }
        guard.version
    } else {
        return read_folder_input(root, folder);
    };
    let loaded = read_folder_input(root, folder)?;
    if let Ok(mut guard) = cache.inner.write()
        && guard.version == version
    {
        guard.folders.insert(key, loaded.clone());
    }
    Some(loaded)
}

fn read_root_input_cached(root: &Path, cache: Option<&BreadcrumbCache>) -> RootInput {
    let key = normalized_path_key(root);
    let version = if let Some(cache) = cache
        && let Ok(guard) = cache.inner.read()
    {
        if let Some(hit) = guard.root_headers.get(&key) {
            return hit.clone();
        }
        Some(guard.version)
    } else {
        None
    };

    let (index_name, index_text, title) = match read_folder_index(root) {
        Some((n, t, h)) => (Some(n), Some(t), h),
        None => (None, None, None),
    };
    let name = library::path_display_name(root);
    let loaded = RootInput {
        name,
        path: root.to_path_buf(),
        title,
        index_name,
        index_text,
    };
    if let (Some(cache), Some(v0)) = (cache, version)
        && let Ok(mut guard) = cache.inner.write()
        && guard.version == v0
    {
        guard.root_headers.insert(key, loaded.clone());
    }
    loaded
}

fn resolve_chain_for_folder(
    root: &Path,
    leaf_dir: &Path,
    all_roots: &[PathBuf],
    cache: Option<&BreadcrumbCache>,
) -> Option<(Vec<FolderInput>, Vec<RootInput>)> {
    let rel = library::relative_to_root(root, leaf_dir).ok()?;
    let mut folders = vec![root.to_path_buf()];
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            folders.push(cur.clone());
        }
    }

    let mut chain = Vec::with_capacity(folders.len());
    for dir in &folders {
        chain.push(read_folder_input_cached(root, dir, cache)?);
    }
    let root_folder = &chain[0];
    let primary_root = RootInput {
        name: root_folder.name.clone(),
        path: root_folder.path.clone(),
        title: root_folder.title.clone(),
        index_name: root_folder.index_name.clone(),
        index_text: root_folder.index_text.clone(),
    };
    let mut roots = Vec::with_capacity(all_roots.len().max(1));
    let mut saw_primary = false;
    for r in all_roots {
        if same_path(r, &root_folder.path) {
            if !saw_primary {
                roots.push(primary_root.clone());
                saw_primary = true;
            }
        } else {
            roots.push(read_root_input_cached(r, cache));
        }
    }
    if !saw_primary {
        roots.insert(0, primary_root);
    }
    Some((chain, roots))
}

fn matching_root_for_path<'a>(roots: &'a [PathBuf], target_path: &Path) -> Option<(&'a PathBuf, PathBuf)> {
    roots
        .iter()
        .filter_map(|r| {
            library::relative_to_root(r, target_path)
                .ok()
                .map(|rel| (r, rel))
        })
        .max_by_key(|(r, _)| normalized_path_key(r).len())
}

/// Builds a zero-I/O plain-path breadcrumb placeholder until background resolution lands.
pub fn plain_breadcrumb_for_note(
    roots: &[PathBuf],
    target_path: &Path,
    draft_title: Option<&str>,
) -> Option<BreadcrumbData> {
    let (root, rel) = matching_root_for_path(roots, target_path)?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let root_name = library::path_display_name(root);
    let leaf_name = parts.last()?.as_str();
    let is_index = is_index_name(leaf_name);
    let draft = draft_title.map(str::trim).filter(|s| !s.is_empty());

    let mut segments = Vec::with_capacity(parts.len() + 1);
    let mut cur_path = root.clone();
    if is_index {
        let folder_parts = &parts[..parts.len() - 1];
        let root_current = folder_parts.is_empty();
        segments.push(BreadcrumbSegment {
            kind: SegmentKind::Root,
            name: if root_current {
                draft.unwrap_or(&root_name).to_string()
            } else {
                root_name.clone()
            },
            path: Some(root.clone()),
            file_name: None,
            clickable: !root_current,
            current: root_current,
            siblings: Vec::new(),
        });
        for (ix, part) in folder_parts.iter().enumerate() {
            cur_path.push(part);
            let current = ix + 1 == folder_parts.len();
            segments.push(BreadcrumbSegment {
                kind: SegmentKind::Folder,
                name: if current {
                    draft.unwrap_or(part).to_string()
                } else {
                    part.clone()
                },
                path: Some(cur_path.clone()),
                file_name: None,
                clickable: !current,
                current,
                siblings: Vec::new(),
            });
        }
        return Some(BreadcrumbData {
            root_name,
            root_path: root.clone(),
            kind: SegmentKind::Folder,
            segments,
        });
    }

    segments.push(BreadcrumbSegment {
        kind: SegmentKind::Root,
        name: root_name.clone(),
        path: Some(root.clone()),
        file_name: None,
        clickable: true,
        current: false,
        siblings: Vec::new(),
    });
    for part in &parts[..parts.len() - 1] {
        cur_path.push(part);
        segments.push(BreadcrumbSegment {
            kind: SegmentKind::Folder,
            name: part.clone(),
            path: Some(cur_path.clone()),
            file_name: None,
            clickable: true,
            current: false,
            siblings: Vec::new(),
        });
    }
    let note_label = draft
        .map(str::to_string)
        .unwrap_or_else(|| {
            let b = base_name(leaf_name);
            if b.is_empty() { leaf_name.to_string() } else { b.to_string() }
        });
    segments.push(BreadcrumbSegment {
        kind: SegmentKind::Note,
        name: note_label,
        path: Some(target_path.to_path_buf()),
        file_name: Some(leaf_name.to_string()),
        clickable: false,
        current: true,
        siblings: Vec::new(),
    });
    Some(BreadcrumbData {
        root_name,
        root_path: root.clone(),
        kind: SegmentKind::Note,
        segments,
    })
}

/// Builds a zero-I/O plain-path breadcrumb placeholder for a folder until background resolution lands.
pub fn plain_breadcrumb_for_folder(roots: &[PathBuf], folder_path: &Path) -> Option<BreadcrumbData> {
    let (root, rel) = matching_root_for_path(roots, folder_path)?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let root_name = library::path_display_name(root);
    let root_current = parts.is_empty();
    let mut segments = Vec::with_capacity(parts.len() + 1);
    segments.push(BreadcrumbSegment {
        kind: SegmentKind::Root,
        name: root_name.clone(),
        path: Some(root.clone()),
        file_name: None,
        clickable: !root_current,
        current: root_current,
        siblings: Vec::new(),
    });
    let mut cur_path = root.clone();
    for (ix, part) in parts.iter().enumerate() {
        cur_path.push(part);
        let current = ix + 1 == parts.len();
        segments.push(BreadcrumbSegment {
            kind: SegmentKind::Folder,
            name: part.clone(),
            path: Some(cur_path.clone()),
            file_name: None,
            clickable: !current,
            current,
            siblings: Vec::new(),
        });
    }
    Some(BreadcrumbData {
        root_name,
        root_path: root.clone(),
        kind: SegmentKind::Folder,
        segments,
    })
}

/// Resolves the library breadcrumb trail for `target_path` across all open `roots`
/// using an optional per-folder cache.
pub fn resolve_breadcrumb_with_roots(
    roots: &[PathBuf],
    target_path: &Path,
    draft_title: Option<&str>,
    cache: Option<&BreadcrumbCache>,
) -> Option<BreadcrumbData> {
    let (root, rel) = matching_root_for_path(roots, target_path)?;
    let safe_target = library::resolve(root, &rel).ok()?;
    let leaf_dir = safe_target.parent()?;
    let (mut chain, mut root_inputs) = resolve_chain_for_folder(root, leaf_dir, roots, cache)?;

    let is_index = safe_target
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(is_index_name);
    if is_index {
        if let Some(title) = draft_title.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(leaf) = chain.last_mut() {
                leaf.title = Some(title.to_string());
            }
            if chain.len() == 1
                && let Some(r_in) = root_inputs.iter_mut().find(|r| same_path(&r.path, &chain[0].path))
            {
                r_in.title = Some(title.to_string());
            }
        }
        return build_breadcrumb_linked(
            SegmentKind::Folder,
            leaf_dir,
            None,
            None,
            &root_inputs,
            &chain,
            &library::linked_folder,
        );
    }

    build_breadcrumb_linked(
        SegmentKind::Note,
        &safe_target,
        draft_title,
        None,
        &root_inputs,
        &chain,
        &library::linked_folder,
    )
}

/// Resolves the library breadcrumb trail for a folder across all open `roots`
/// using an optional per-folder cache.
pub fn resolve_folder_breadcrumb_with_roots(
    roots: &[PathBuf],
    folder_path: &Path,
    cache: Option<&BreadcrumbCache>,
) -> Option<BreadcrumbData> {
    let (root, _) = matching_root_for_path(roots, folder_path)?;
    let safe_folder = resolve_safe_folder(root, folder_path)?;
    let (chain, root_inputs) = resolve_chain_for_folder(root, &safe_folder, roots, cache)?;
    build_breadcrumb_linked(
        SegmentKind::Folder,
        &safe_folder,
        None,
        None,
        &root_inputs,
        &chain,
        &library::linked_folder,
    )
}

/// Resolves the library breadcrumb trail for `target_path` inside `root` from disk.
/// Returns `None` when `target_path` is outside `root` or fails safety checks.
pub fn resolve_breadcrumb(
    root: &Path,
    target_path: &Path,
    draft_title: Option<&str>,
) -> Option<BreadcrumbData> {
    resolve_breadcrumb_with_roots(&[root.to_path_buf()], target_path, draft_title, None)
}

/// Resolves the library breadcrumb trail for a folder (or root) inside `root` from disk.
/// Returns `None` when `folder_path` is outside `root` or fails safety checks.
pub fn resolve_folder_breadcrumb(root: &Path, folder_path: &Path) -> Option<BreadcrumbData> {
    resolve_folder_breadcrumb_with_roots(&[root.to_path_buf()], folder_path, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_outside_root_returns_none() {
        let roots = [RootInput {
            name: "Notes".into(),
            path: PathBuf::from("/lib"),
            title: None,
            index_name: None,
            index_text: None,
        }];
        let chain = [FolderInput {
            name: "Notes".into(),
            path: PathBuf::from("/lib"),
            title: None,
            index_name: None,
            index_text: None,
            children: vec![],
        }];
        assert!(
            build_breadcrumb(
                SegmentKind::Note,
                Path::new("/other/a.md"),
                None,
                None,
                &roots,
                &chain
            )
            .is_none()
        );
    }

    #[test]
    fn resolves_nested_index_ancestors_and_siblings() {
        let root_path = PathBuf::from("/lib");
        let sub_path = PathBuf::from("/lib/chapter");
        let note_path = PathBuf::from("/lib/chapter/leaf.md");
        let parent_path = PathBuf::from("/lib/chapter/intro.md");
        let extra_path = PathBuf::from("/lib/chapter/extra.md");

        let roots = [RootInput {
            name: "lib".into(),
            path: root_path.clone(),
            title: Some("My Library".into()),
            index_name: Some("_目录.md".into()),
            index_text: Some("# My Library\n- [Chapter One](chapter/)\n".into()),
        }];
        let chain = [
            FolderInput {
                name: "lib".into(),
                path: root_path.clone(),
                title: Some("My Library".into()),
                index_name: Some("_目录.md".into()),
                index_text: Some("# My Library\n- [Chapter One](chapter/)\n".into()),
                children: vec![ChildInput {
                    name: "chapter".into(),
                    path: sub_path.clone(),
                    directory: true,
                    title: None,
                    index_name: Some("_目录.md".into()),
                    index_text: None,
                }],
            },
            FolderInput {
                name: "chapter".into(),
                path: sub_path.clone(),
                title: None,
                index_name: Some("_目录.md".into()),
                index_text: Some("- [Intro](intro.md)\n  - [Leaf Note](leaf.md)\n".into()),
                children: vec![
                    ChildInput {
                        name: "intro.md".into(),
                        path: parent_path.clone(),
                        directory: false,
                        title: Some("Introduction".into()),
                        index_name: None,
                        index_text: None,
                    },
                    ChildInput {
                        name: "leaf.md".into(),
                        path: note_path.clone(),
                        directory: false,
                        title: Some("Leaf Title".into()),
                        index_name: None,
                        index_text: None,
                    },
                    ChildInput {
                        name: "extra.md".into(),
                        path: extra_path,
                        directory: false,
                        title: Some("Extra".into()),
                        index_name: None,
                        index_text: None,
                    },
                ],
            },
        ];

        let data = build_breadcrumb(
            SegmentKind::Note,
            &note_path,
            Some("Draft Leaf"),
            None,
            &roots,
            &chain,
        )
        .unwrap();

        let names: Vec<(&str, SegmentKind, bool, bool)> = data
            .segments
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.clickable, s.current))
            .collect();
        assert_eq!(
            names,
            vec![
                ("My Library", SegmentKind::Root, true, false),
                ("chapter", SegmentKind::Folder, true, false),
                ("Introduction", SegmentKind::Note, true, false),
                ("Draft Leaf", SegmentKind::Note, false, true),
            ]
        );
        // Top-level siblings under chapter: Intro (listed) then Extra (unlisted).
        assert_eq!(
            data.segments[2]
                .siblings
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Introduction", "Extra"]
        );
        // Siblings at leaf's nested level: only Leaf Note.
        assert_eq!(data.segments[3].siblings.len(), 1);
        assert!(data.segments[3].siblings[0].current);
    }

    #[test]
    fn resolve_breadcrumb_reads_temp_library_hierarchy() {
        let base = std::env::temp_dir().join(format!("marklore-bc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("docs");
        fs::create_dir_all(&sub).unwrap();
        fs::write(base.join("_目录.md"), "# Workspace\n- [Docs Folder](docs/)\n").unwrap();
        fs::write(sub.join("a10.md"), "# Ten\n").unwrap();
        fs::write(sub.join("a2.md"), "# Two\n").unwrap();

        let bc = resolve_breadcrumb(&base, &sub.join("a2.md"), Some("Two")).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["Workspace", "docs", "Two"]
        );
        assert_eq!(
            bc.segments[2]
                .siblings
                .iter()
                .map(|s| (s.name.as_str(), s.current))
                .collect::<Vec<_>>(),
            vec![("Two", true), ("Ten", false)]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_folder_breadcrumb_handles_root_subfolder_and_outside() {
        let base = std::env::temp_dir().join(format!("marklore-bc-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("Plain");
        let sib = base.join("Other");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&sib).unwrap();
        fs::write(sub.join("a.md"), "# A\n").unwrap();

        let root_bc = resolve_folder_breadcrumb(&base, &base).unwrap();
        assert_eq!(root_bc.segments.len(), 1);
        assert_eq!(root_bc.segments[0].kind, SegmentKind::Root);
        assert!(root_bc.segments[0].current);
        assert!(!root_bc.segments[0].clickable);

        let sub_bc = resolve_folder_breadcrumb(&base, &sub).unwrap();
        assert_eq!(
            sub_bc.segments.iter().map(|s| (s.name.as_str(), s.kind, s.clickable, s.current)).collect::<Vec<_>>(),
            vec![
                (base.file_name().unwrap().to_str().unwrap(), SegmentKind::Root, true, false),
                ("Plain", SegmentKind::Folder, false, true),
            ]
        );
        assert_eq!(sub_bc.segments[1].siblings.len(), 2);

        assert!(resolve_folder_breadcrumb(&base, Path::new("/outside/folder")).is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn base_name_handles_multibyte_chinese_filenames() {
        assert_eq!(base_name("_目录.md"), "_目录");
        assert_eq!(base_name("笔记01.md"), "笔记01");
        assert_eq!(base_name("中文.txt"), "中文");
        assert_eq!(base_name(".md"), ".md");
    }

    #[test]
    fn folder_display_name_is_own_heading_else_disk_name() {
        assert_eq!(folder_display_name("sub", Some("# Own Heading\n- [A](a.md)\n"), None), "Own Heading");
        assert_eq!(folder_display_name("sub", Some("# From Text\n"), Some(" Cached ")), "Cached");
        assert_eq!(folder_display_name("sub", Some("- [A](a.md)\n"), None), "sub");
        assert_eq!(folder_display_name("sub", Some("#\n- [A](a.md)\n"), Some("  ")), "sub");
        assert_eq!(folder_display_name("sub", None, None), "sub");
    }

    #[test]
    fn folder_names_come_from_own_heading_not_parent_entry_text() {
        let base = std::env::temp_dir().join(format!("marklore-bc-own-name-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (sub, bare, blank) = (base.join("sub"), base.join("bare"), base.join("blank"));
        for d in [&sub, &bare, &blank] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            base.join("_目录.md"),
            "# Root\n\n- [Entry Text](sub/)\n- [Bare Entry](bare/)\n- [Blank Entry](blank/)\n",
        )
        .unwrap();
        fs::write(sub.join("_目录.md"), "# Own Heading\n\n- [A](a.md)\n").unwrap();
        fs::write(sub.join("a.md"), "# A\n").unwrap();
        fs::write(bare.join("b.md"), "# B\n").unwrap();
        fs::write(blank.join("_目录.md"), "#\n\n- [C](c.md)\n").unwrap();
        fs::write(blank.join("c.md"), "# C\n").unwrap();

        // The heading wins over the parent's entry text, in the path and its menus.
        let bc = resolve_breadcrumb(&base, &sub.join("a.md"), Some("A")).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["Root", "Own Heading", "A"]
        );
        assert_eq!(
            bc.segments[1].siblings.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["Own Heading", "bare", "blank"]
        );
        let sub_index = resolve_breadcrumb(&base, &sub.join("_目录.md"), None).unwrap();
        assert_eq!(sub_index.segments.last().unwrap().name, "Own Heading");
        // No index, or an index with an empty heading: the disk name.
        let bare_bc = resolve_folder_breadcrumb(&base, &bare).unwrap();
        assert_eq!(bare_bc.segments.last().unwrap().name, "bare");
        let blank_bc = resolve_folder_breadcrumb(&base, &blank).unwrap();
        assert_eq!(blank_bc.segments.last().unwrap().name, "blank");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_nested_folder_is_named_by_its_link_not_the_entry_text() {
        assert_eq!(link_folder_name("missing/deeper/").as_deref(), Some("deeper"));
        assert_eq!(link_folder_name("<a/My%20Part/_目录.md>").as_deref(), Some("My Part"));
        assert_eq!(link_folder_name("https://example.com/"), None);
        assert_eq!(link_folder_name("../"), None);

        let base = std::env::temp_dir().join(format!("marklore-bc-missing-nested-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("_目录.md"), "# Root\n\n- [Entry Text](missing/deeper/)\n  - [Note](note.md)\n").unwrap();
        fs::write(base.join("note.md"), "# Note\n").unwrap();
        let bc = resolve_breadcrumb(&base, &base.join("note.md"), Some("Note")).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| (s.kind, s.name.as_str())).collect::<Vec<_>>(),
            vec![(SegmentKind::Root, "Root"), (SegmentKind::Folder, "deeper"), (SegmentKind::Note, "Note")]
        );

        // A missing folder's index link, deeper than a direct child.
        fs::write(base.join("_目录.md"), "# Root\n\n- [Alias](missing/deeper/_目录.md)\n  - [Note](note.md)\n").unwrap();
        let bc = resolve_breadcrumb(&base, &base.join("note.md"), Some("Note")).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| (s.kind, s.name.as_str())).collect::<Vec<_>>(),
            vec![(SegmentKind::Root, "Root"), (SegmentKind::Folder, "deeper"), (SegmentKind::Note, "Note")]
        );

        // An existing deeper folder goes by its own heading, else its disk name.
        let deep = base.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("_目录.md"), "# Own Heading\n").unwrap();
        fs::write(base.join("_目录.md"), "# Root\n\n- [Alias](a/b/_目录.md)\n  - [Note](note.md)\n").unwrap();
        let bc = resolve_breadcrumb(&base, &base.join("note.md"), Some("Note")).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| (s.kind, s.name.as_str(), s.clickable)).collect::<Vec<_>>(),
            vec![
                (SegmentKind::Root, "Root", true),
                (SegmentKind::Folder, "Own Heading", true),
                (SegmentKind::Note, "Note", false)
            ]
        );
        assert_eq!(bc.segments[1].path.as_deref(), Some(deep.as_path()));
        fs::write(deep.join("_目录.md"), "- [P](p.md)\n").unwrap();
        let bc = resolve_breadcrumb(&base, &base.join("note.md"), Some("Note")).unwrap();
        assert_eq!(bc.segments[1].name, "b");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_breadcrumb_treats_root_and_subfolder_index_pages_as_folders() {
        let base = std::env::temp_dir().join(format!("marklore-bc-index-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("01-group");
        fs::create_dir_all(&sub).unwrap();
        fs::write(base.join("_目录.md"), "# Guide Root\n\n- [Section One](01-group/)\n").unwrap();
        fs::write(sub.join("_目录.md"), "# Group Index\n\n- [Welcome](welcome.md)\n").unwrap();
        fs::write(sub.join("welcome.md"), "# Welcome\n").unwrap();

        let root_bc = resolve_breadcrumb(&base, &base.join("_目录.md"), None).unwrap();
        assert_eq!(root_bc.kind, SegmentKind::Folder);
        assert_eq!(
            root_bc.segments.iter().map(|s| (s.kind, s.clickable, s.current, s.name.as_str())).collect::<Vec<_>>(),
            vec![(SegmentKind::Root, false, true, "Guide Root")]
        );

        let draft_root_bc = resolve_breadcrumb(&base, &base.join("_目录.md"), Some("Edited Root Title")).unwrap();
        assert_eq!(
            draft_root_bc.segments.iter().map(|s| (s.kind, s.name.as_str())).collect::<Vec<_>>(),
            vec![(SegmentKind::Root, "Edited Root Title")]
        );

        let sub_bc = resolve_breadcrumb(&base, &sub.join("_目录.md"), None).unwrap();
        assert_eq!(sub_bc.kind, SegmentKind::Folder);
        assert_eq!(
            sub_bc.segments.iter().map(|s| (s.kind, s.clickable, s.current, s.name.as_str())).collect::<Vec<_>>(),
            vec![
                (SegmentKind::Root, true, false, "Guide Root"),
                (SegmentKind::Folder, false, true, "Group Index"),
            ]
        );

        fs::write(base.join("SUMMARY.md"), "# English Root\n").unwrap();
        let en_bc = resolve_breadcrumb(&base, &base.join("SUMMARY.md"), None).unwrap();
        assert_eq!(en_bc.segments.len(), 1);
        assert_eq!(en_bc.segments[0].kind, SegmentKind::Root);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_across_two_roots_and_handles_verbatim_and_case_mismatch() {
        let base = std::env::temp_dir().join(format!("marklore-bc-multi-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root_a = base.join("RootA");
        let root_b = base.join("RootB");
        let sub = root_a.join("Sub");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&root_b).unwrap();
        fs::write(root_a.join("_目录.md"), "# Library Alpha\n").unwrap();
        fs::write(root_b.join("_目录.md"), "# Library Beta\n").unwrap();
        let note = sub.join("note.md");
        fs::write(&note, "# Target Note\n").unwrap();

        let roots = vec![root_a.clone(), root_b.clone()];
        let cache = BreadcrumbCache::new();
        let bc = resolve_breadcrumb_with_roots(&roots, &note, None, Some(&cache)).unwrap();
        assert_eq!(
            bc.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["Library Alpha", "Sub", "Target Note"]
        );
        let root_sibs: Vec<(&str, bool)> = bc.segments[0]
            .siblings
            .iter()
            .map(|s| (s.name.as_str(), s.current))
            .collect();
        assert_eq!(root_sibs, vec![("Library Alpha", true), ("Library Beta", false)]);

        #[cfg(windows)]
        {
            // Verbatim prefix mismatch on root vs note path still resolves.
            let verbatim_note = PathBuf::from(format!("//?/{}", note.to_string_lossy()));
            let bc_verb = resolve_breadcrumb_with_roots(&roots, &verbatim_note, None, Some(&cache)).unwrap();
            assert_eq!(bc_verb.segments.len(), 3);
            assert_eq!(bc_verb.segments[0].siblings.len(), 2);

            let upper_root_a = PathBuf::from(root_a.to_string_lossy().to_uppercase());
            let lower_note = PathBuf::from(format!(r"\\?\{}", note.to_string_lossy().to_lowercase()));
            let bc_win = resolve_breadcrumb_with_roots(
                &[upper_root_a, root_b.clone()],
                &lower_note,
                None,
                Some(&cache),
            )
            .unwrap();
            assert_eq!(bc_win.segments.len(), 3);
            assert_eq!(bc_win.segments[0].siblings.len(), 2);
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cache_serves_repeated_reads_and_invalidates_by_folder() {
        let base = std::env::temp_dir().join(format!("marklore-bc-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let big = base.join("big");
        fs::create_dir_all(&big).unwrap();
        for i in 0..1000 {
            fs::write(big.join(format!("n{i:04}.md")), format!("# Note {i:04}\n")).unwrap();
        }
        let cache = BreadcrumbCache::new();
        let roots = vec![base.clone()];
        let first = resolve_breadcrumb_with_roots(&roots, &big.join("n0000.md"), None, Some(&cache)).unwrap();
        assert_eq!(first.segments.last().unwrap().siblings.len(), 1000);
        assert!(cache.cached_folder_count() >= 2);

        // New file on disk is unseen until folder invalidation.
        fs::write(big.join("n1000.md"), "# Note 1000\n").unwrap();
        let cached = resolve_breadcrumb_with_roots(&roots, &big.join("n0001.md"), None, Some(&cache)).unwrap();
        assert_eq!(cached.segments.last().unwrap().siblings.len(), 1000);

        cache.invalidate_folders(&[big.clone()]);
        let refreshed = resolve_breadcrumb_with_roots(&roots, &big.join("n0001.md"), None, Some(&cache)).unwrap();
        assert_eq!(refreshed.segments.last().unwrap().siblings.len(), 1001);

        cache.invalidate_all();
        assert_eq!(cache.cached_folder_count(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn plain_breadcrumb_builds_placeholder_without_disk_io() {
        let roots = vec![PathBuf::from("/nonexistent/lib")];
        let note_bc = plain_breadcrumb_for_note(
            &roots,
            Path::new("/nonexistent/lib/ch1/hello.md"),
            Some("Draft Hello"),
        )
        .unwrap();
        assert_eq!(
            note_bc.segments.iter().map(|s| (s.kind, s.name.as_str(), s.clickable)).collect::<Vec<_>>(),
            vec![
                (SegmentKind::Root, "lib", true),
                (SegmentKind::Folder, "ch1", true),
                (SegmentKind::Note, "Draft Hello", false),
            ]
        );
        let ix_bc = plain_breadcrumb_for_note(
            &roots,
            Path::new("/nonexistent/lib/ch1/_目录.md"),
            None,
        )
        .unwrap();
        assert_eq!(
            ix_bc.segments.iter().map(|s| (s.kind, s.name.as_str(), s.current)).collect::<Vec<_>>(),
            vec![
                (SegmentKind::Root, "lib", false),
                (SegmentKind::Folder, "ch1", true),
            ]
        );
        assert!(plain_breadcrumb_for_note(&roots, Path::new("/other/a.md"), None).is_none());
        let folder_bc = plain_breadcrumb_for_folder(&roots, Path::new("/nonexistent/lib/ch1")).unwrap();
        assert_eq!(folder_bc.segments.len(), 2);
        assert!(folder_bc.segments[1].current);
    }

    #[test]
    fn unc_root_displays_share_name_and_resolves_breadcrumbs() {
        for root_str in [
            r"\\server\share",
            r"\\?\UNC\server\share",
            r"\\?\unc\server\share",
            "//?/UNC/server/share",
            "//?/unc/server/share",
        ] {
            let root = PathBuf::from(root_str);
            let note = PathBuf::from(format!(r"{}\docs\intro.md", root_str.replace('/', r"\")));
            let bc = plain_breadcrumb_for_note(std::slice::from_ref(&root), &note, None).unwrap();
            assert_eq!(bc.root_name, "share", "root={root_str}");
            assert_eq!(bc.segments[0].name, "share", "root={root_str}");
            assert_eq!(bc.segments[1].name, "docs", "root={root_str}");
            assert_eq!(bc.segments[2].name, "intro", "root={root_str}");

            let folder = PathBuf::from(format!("{root_str}/docs"));
            let f_bc = plain_breadcrumb_for_folder(std::slice::from_ref(&root), &folder).unwrap();
            assert_eq!(f_bc.segments[0].name, "share", "root={root_str}");
            assert_eq!(f_bc.segments[1].name, "docs", "root={root_str}");
        }

        let unc_root = PathBuf::from(r"\\?\UNC\server\share");
        let unc_note = PathBuf::from("//server/share/sub/a.md");
        let roots = [RootInput {
            name: String::new(),
            path: unc_root.clone(),
            title: None,
            index_name: None,
            index_text: None,
        }];
        let chain = [
            FolderInput {
                name: String::new(),
                path: unc_root.clone(),
                title: None,
                index_name: None,
                index_text: None,
                children: vec![],
            },
            FolderInput {
                name: "sub".into(),
                path: PathBuf::from(r"\\server\share\sub"),
                title: None,
                index_name: None,
                index_text: None,
                children: vec![],
            },
        ];
        let built = build_breadcrumb(
            SegmentKind::Note,
            &unc_note,
            Some("Alpha"),
            Some("a.md"),
            &roots,
            &chain,
        )
        .unwrap();
        assert_eq!(built.root_name, "share");
        assert_eq!(
            built.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["share", "sub", "Alpha"]
        );
    }

    #[test]
    fn case_sensitive_notes_and_folders_list_both_and_mark_only_open_current() {
        let root_path = PathBuf::from("/lib");
        let docs_upper = root_path.join("Docs");
        let docs_lower = root_path.join("docs");
        let note_upper = docs_upper.join("Note.md");
        let note_lower = docs_upper.join("note.md");

        let roots = [RootInput {
            name: "lib".into(),
            path: root_path.clone(),
            title: None,
            index_name: None,
            index_text: None,
        }];
        let chain = [
            FolderInput {
                name: "lib".into(),
                path: root_path.clone(),
                title: None,
                index_name: None,
                index_text: None,
                children: vec![
                    ChildInput {
                        name: "Docs".into(),
                        path: docs_upper.clone(),
                        directory: true,
                        title: None,
                        index_name: None,
                        index_text: None,
                    },
                    ChildInput {
                        name: "docs".into(),
                        path: docs_lower.clone(),
                        directory: true,
                        title: None,
                        index_name: None,
                        index_text: None,
                    },
                ],
            },
            FolderInput {
                name: "Docs".into(),
                path: docs_upper.clone(),
                title: None,
                index_name: Some("_目录.md".into()),
                index_text: Some("- [Upper Note](Note.md)\n".into()),
                children: vec![
                    ChildInput {
                        name: "Note.md".into(),
                        path: note_upper.clone(),
                        directory: false,
                        title: Some("Upper Note".into()),
                        index_name: None,
                        index_text: None,
                    },
                    ChildInput {
                        name: "note.md".into(),
                        path: note_lower.clone(),
                        directory: false,
                        title: Some("Lower Note".into()),
                        index_name: None,
                        index_text: None,
                    },
                ],
            },
        ];

        let bc_upper = build_breadcrumb(
            SegmentKind::Note,
            &note_upper,
            Some("Upper Note"),
            Some("Note.md"),
            &roots,
            &chain,
        )
        .unwrap();
        let dir_sibs: Vec<(&str, Option<&Path>, bool)> = bc_upper.segments[1]
            .siblings
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_deref(), s.current))
            .collect();
        let mut both = vec![
            ("Docs", Some(docs_upper.as_path()), true),
            ("docs", Some(docs_lower.as_path()), false),
        ];
        both.sort_by(|a, b| library::name_order(a.0, b.0));
        assert_eq!(dir_sibs, both);
        let note_sibs: Vec<(&str, Option<&Path>, bool)> = bc_upper.segments[2]
            .siblings
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_deref(), s.current))
            .collect();
        assert_eq!(
            note_sibs,
            vec![
                ("Upper Note", Some(note_upper.as_path()), true),
                ("Lower Note", Some(note_lower.as_path()), false),
            ]
        );

        let bc_lower = build_breadcrumb(
            SegmentKind::Note,
            &note_lower,
            Some("Lower Note"),
            Some("note.md"),
            &roots,
            &chain,
        )
        .unwrap();
        let note_sibs_lower: Vec<(&str, Option<&Path>, bool)> = bc_lower.segments[2]
            .siblings
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_deref(), s.current))
            .collect();
        assert_eq!(
            note_sibs_lower,
            vec![
                ("Upper Note", Some(note_upper.as_path()), false),
                ("Lower Note", Some(note_lower.as_path()), true),
            ]
        );
    }

    #[test]
    fn windows_path_key_preserves_case_only_inside_case_sensitive_dirs() {
        let is_cs = |dir: &str| {
            dir.eq_ignore_ascii_case(r"D:\Lib\cs")
                || dir.eq_ignore_ascii_case(r"D:\Lib\cs\Docs")
                || dir.eq_ignore_ascii_case(r"D:\Lib\cs\docs")
        };
        assert_eq!(
            windows_path_key_with_cs(r"\\?\D:\LIB\CS\Docs\Note.md", is_cs),
            r"d:\lib\cs\Docs\Note.md"
        );
        assert_eq!(
            windows_path_key_with_cs(r"d:/lib/cs/docs/note.md", is_cs),
            r"d:\lib\cs\docs\note.md"
        );
        assert_ne!(
            windows_path_key_with_cs(r"D:\Lib\cs\Docs", is_cs),
            windows_path_key_with_cs(r"D:\Lib\cs\docs", is_cs)
        );
        assert_eq!(
            windows_path_key_with_cs(r"D:\Lib\ci\Docs\Note.md", is_cs),
            windows_path_key_with_cs(r"d:\lib\ci\docs\note.md", is_cs)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn case_sensitive_filesystem_resolves_colliding_files_and_folders_without_aliasing() {
        let base = std::env::temp_dir().join(format!("marklore-bc-cs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let d_upper = base.join("Docs");
        let d_lower = base.join("docs");
        fs::create_dir_all(&d_upper).unwrap();
        if d_lower.exists() {
            // A case-insensitive volume (macOS by default): nothing collides.
            let _ = fs::remove_dir_all(&base);
            return;
        }
        fs::create_dir_all(&d_lower).unwrap();
        fs::write(d_upper.join("Note.md"), "# Upper\n").unwrap();
        fs::write(d_upper.join("note.md"), "# Lower\n").unwrap();
        fs::write(d_lower.join("Other.md"), "# Other\n").unwrap();

        let cache = BreadcrumbCache::new();
        let roots = vec![base.clone()];
        let bc_u = resolve_breadcrumb_with_roots(&roots, &d_upper.join("Note.md"), None, Some(&cache)).unwrap();
        let bc_l = resolve_breadcrumb_with_roots(&roots, &d_upper.join("note.md"), None, Some(&cache)).unwrap();
        assert_eq!(
            bc_u.segments[2].siblings.iter().map(|s| (s.name.as_str(), s.current)).collect::<Vec<_>>(),
            vec![("Upper", true), ("Lower", false)]
        );
        assert_eq!(
            bc_l.segments[2].siblings.iter().map(|s| (s.name.as_str(), s.current)).collect::<Vec<_>>(),
            vec![("Upper", false), ("Lower", true)]
        );
        let f_u = resolve_folder_breadcrumb_with_roots(&roots, &d_upper, Some(&cache)).unwrap();
        let f_l = resolve_folder_breadcrumb_with_roots(&roots, &d_lower, Some(&cache)).unwrap();
        assert_eq!(
            f_u.segments[1].siblings.iter().map(|s| (s.name.as_str(), s.current)).collect::<Vec<_>>(),
            vec![("Docs", true), ("docs", false)]
        );
        assert_eq!(
            f_l.segments[1].siblings.iter().map(|s| (s.name.as_str(), s.current)).collect::<Vec<_>>(),
            vec![("Docs", false), ("docs", true)]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cache_keys_by_root_and_invalidates_grandparent_of_index_file() {
        let base = std::env::temp_dir().join(format!("marklore-bc-b1-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let group = base.join("group");
        let sub = group.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let sub_idx = sub.join("_目录.md");
        fs::write(&sub_idx, "# Old Sub Title\n").unwrap();
        let note = group.join("a.md");
        fs::write(&note, "# Note A\n").unwrap();

        let cache = BreadcrumbCache::new();
        let roots = vec![base.clone()];
        let bc1 = resolve_breadcrumb_with_roots(&roots, &note, None, Some(&cache)).unwrap();
        assert_eq!(
            bc1.segments[2].siblings.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["Old Sub Title", "Note A"]
        );

        // Keying includes root: resolving under a nested root stores a distinct entry.
        let count_before = cache.cached_folder_count();
        let _nested = resolve_breadcrumb_with_roots(&[group.clone()], &note, None, Some(&cache)).unwrap();
        assert!(cache.cached_folder_count() > count_before);

        // Editing sub/_目录.md and invalidating by its file path must drop `group` (grandparent).
        fs::write(&sub_idx, "# New Sub Title\n").unwrap();
        cache.invalidate_folders(&[sub_idx]);
        let bc2 = resolve_breadcrumb_with_roots(&roots, &note, None, Some(&cache)).unwrap();
        assert_eq!(
            bc2.segments[2].siblings.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["New Sub Title", "Note A"]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_folder_index_keeps_entries_with_comment_open_in_label() {
        let text = [
            "# Notes `<!--`",
            "",
            "- [Escaped <\\!--](escaped/_目录.md)",
            "- [Literal <!--](literal/_目录.md)",
            "<!-- - [Commented](Out.md) -->",
            "- [After](After.md)",
            "",
        ]
        .join("\n");
        let entries = scan_index(&text).entries;
        let got: Vec<(&str, &str)> = entries
            .iter()
            .map(|e| (e.label.as_str(), e.href.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (r"Escaped <\!--", "escaped/_目录.md"),
                ("Literal <!--", "literal/_目录.md"),
                ("After", "After.md"),
            ]
        );
    }

    #[test]
    fn folder_index_leaves_front_matter_out_and_rules_in() {
        for (note, _, inner) in crate::properties::front_samples() {
            assert_eq!(scan_index(&note).entries.iter().any(|e| e.label == "In"), inner, "{note:?}");
        }
    }
}
