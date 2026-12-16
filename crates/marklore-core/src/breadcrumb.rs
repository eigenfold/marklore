//! Breadcrumb trail and per-level sibling lists matching Electron's
//! `desktop/breadcrumb.mjs` and `desktop/folder-index.mjs`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

use crate::doc::Document;
use crate::library;
use crate::model::{Block, RawKind};

const INDEX_NAMES: [&str; 2] = ["_目录.md", "SUMMARY.md"];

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

#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub text: String,
    pub href: String,
    pub parent: isize,
    content: usize,
}

fn is_index_name(name: &str) -> bool {
    INDEX_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn base_name(name: &str) -> &str {
    for ext in [".markdown", ".mdown", ".mkd", ".md", ".txt"] {
        if let Some(end) = name.len().checked_sub(ext.len()) {
            if end > 0 && name.get(end..).is_some_and(|tail| tail.eq_ignore_ascii_case(ext)) {
                return &name[..end];
            }
        }
    }
    name
}

fn unescape_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn columns(indent: &str) -> usize {
    let mut width = 0usize;
    for c in indent.chars() {
        width = if c == '\t' {
            width + 4 - (width % 4)
        } else {
            width + 1
        };
    }
    width
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn has_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
}

/// Port of `desktop/folder-index.mjs::childName`.
pub fn child_name(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let mut target = if let Some(rest) = trimmed.strip_prefix('<') {
        rest.split('>').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    if let Some((before, _)) = target.split_once(['#', '?']) {
        target = before;
    }
    if target.is_empty() || has_scheme(target) || target.starts_with(['\\', '/']) {
        return None;
    }
    let decoded = percent_decode(target);
    let parts: Vec<&str> = decoded
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.contains(&"..") {
        return None;
    }
    match parts.as_slice() {
        [single] => Some((*single).to_string()),
        [dir, file] if is_index_name(file) => Some((*dir).to_string()),
        _ => None,
    }
}

/// The last folder a folder link points to (`a/b/`, `a/b/_目录.md` -> `b`).
fn link_folder_name(href: &str) -> Option<String> {
    crate::index_list::link_folder(href).map(|f| f.name().to_string())
}

fn folder_entry(href: &str, is_folder: &dyn Fn(&str) -> bool) -> bool {
    let trimmed = href.trim();
    let stripped = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed);
    let target = stripped.split(|c: char| c.is_whitespace() || c == '#' || c == '?').next().unwrap_or("");
    if target.ends_with(['/', '\\']) {
        return true;
    }
    let parts: Vec<&str> = target.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    // `sub/_目录.md`, `a/b/_目录.md`: a folder's index, at any depth.
    if let [_, .., last] = parts.as_slice()
        && is_index_name(&percent_decode(last))
    {
        return true;
    }
    child_name(href).is_some_and(|n| is_folder(&n))
}

fn parse_link_item(line: &str) -> Option<(&str, &str, &str, &str, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    let lead = &line[..i];
    let marker_start = i;
    if i < bytes.len() && matches!(bytes[i], b'-' | b'*' | b'+') {
        i += 1;
    } else {
        let d0 = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() && i - d0 < 9 {
            i += 1;
        }
        if i == d0 || i >= bytes.len() || !matches!(bytes[i], b'.' | b')') {
            return None;
        }
        i += 1;
    }
    let marker = &line[marker_start..i];
    let sp0 = i;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i == sp0 {
        return None;
    }
    let space = &line[sp0..i];
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    let text_start = i;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
        } else if bytes[i] == b']' {
            break;
        } else {
            i += 1;
        }
    }
    if bytes.get(i) != Some(&b']') {
        return None;
    }
    let text = &line[text_start..i];
    i += 1;
    if bytes.get(i) != Some(&b'(') {
        return None;
    }
    i += 1;
    let href_start = i;
    let mut depth = 0usize;
    let mut in_angles = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_angles {
            if b == b'>' {
                in_angles = false;
            }
            i += 1;
        } else if i == href_start && b == b'<' {
            in_angles = true;
            i += 1;
        } else if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
        } else if b == b'(' {
            depth += 1;
            i += 1;
        } else if b == b')' {
            if depth == 0 {
                return Some((lead, marker, space, text, &line[href_start..i]));
            }
            depth -= 1;
            i += 1;
        } else {
            i += 1;
        }
    }
    None
}

fn is_fence_open(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.strip_prefix("   ").or_else(|| line.strip_prefix("  ")).or_else(|| line.strip_prefix(' ')).unwrap_or(line);
    let b = *trimmed.as_bytes().first()?;
    if b != b'`' && b != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&c| c == b).count();
    (count >= 3).then_some((b, count))
}

fn is_fence_close(line: &str, ch: u8, min_len: usize) -> bool {
    let trimmed = line.strip_prefix("   ").or_else(|| line.strip_prefix("  ")).or_else(|| line.strip_prefix(' ')).unwrap_or(line);
    let count = trimmed.bytes().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

/// Parses folder index entries matching `desktop/folder-index.mjs::parseIndex`.
pub fn parse_folder_index(text: &str) -> Vec<IndexEntry> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    let mut skip = vec![false; lines.len()];
    let mut i = 0;
    if lines.len() > 1 && lines[0].trim_end_matches([' ', '\t']) == "---" {
        let mut end = 1;
        while end < lines.len() {
            let t = lines[end].trim_end_matches([' ', '\t']);
            if t == "---" || t == "..." {
                break;
            }
            end += 1;
        }
        if end < lines.len() {
            for s in &mut skip[..=end] {
                *s = true;
            }
            i = end + 1;
        }
    }
    let mut fence: Option<(u8, usize)> = None;
    let mut comment = false;
    while i < lines.len() {
        let line = lines[i];
        if let Some((ch, len)) = fence {
            skip[i] = true;
            if is_fence_close(line, ch, len) {
                fence = None;
            }
        } else if comment {
            skip[i] = true;
            if line.contains("-->") {
                comment = false;
            }
        } else if let Some(open) = is_fence_open(line) {
            fence = Some(open);
            skip[i] = true;
        } else if let Some(at) = line.find("<!--") {
            skip[i] = true;
            if !line[at + 4..].contains("-->") {
                comment = true;
            }
        }
        i += 1;
    }

    let mut entries: Vec<IndexEntry> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let parsed = if skip[at] { None } else { parse_link_item(line) };
        let Some((lead, marker, space, text, href)) = parsed else {
            if skip[at] || !line.trim().is_empty() {
                stack.clear();
            }
            continue;
        };
        let indent = columns(lead);
        let content = indent + marker.len() + columns(space);
        while let Some(&top) = stack.last() {
            if indent < entries[top].content {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().map_or(-1, |&ix| ix as isize);
        entries.push(IndexEntry {
            text: text.to_string(),
            href: href.to_string(),
            parent,
            content,
        });
        stack.push(entries.len() - 1);
    }
    entries
}

fn leading_h1_from_source(src: &str) -> Option<String> {
    crate::treeops::leading_heading(src).map(|h| h.title)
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
        if let Some(found) = leading_h1_from_source(src) {
            return found;
        }
    }
    folder_name.to_string()
}

fn compare_names(a: &str, b: &str) -> Ordering {
    let (la, lb) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (la.as_str(), lb.as_str());
    while !x.is_empty() && !y.is_empty() {
        if x.as_bytes()[0].is_ascii_digit() && y.as_bytes()[0].is_ascii_digit() {
            let split = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let (ax, rx) = x.split_at(split(x));
            let (by, ry) = y.split_at(split(y));
            let (ax, by) = (ax.trim_start_matches('0'), by.trim_start_matches('0'));
            let ord = ax.len().cmp(&by.len()).then_with(|| ax.cmp(by));
            if !ord.is_eq() {
                return ord;
            }
            (x, y) = (rx, ry);
        } else {
            let (ac, bc) = (x.chars().next().unwrap(), y.chars().next().unwrap());
            if ac != bc {
                return ac.cmp(&bc);
            }
            (x, y) = (&x[ac.len_utf8()..], &y[bc.len_utf8()..]);
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}

fn compare_tree_items(a: &ChildInput, b: &ChildInput) -> Ordering {
    b.directory.cmp(&a.directory).then_with(|| compare_names(&a.name, &b.name))
}

fn sibling_from_child(child: &ChildInput, current: bool, entry_text: Option<&str>) -> SiblingItem {
    if child.directory {
        SiblingItem {
            kind: SegmentKind::Folder,
            name: folder_display_name(&child.name, child.index_text.as_deref(), child.title.as_deref()),
            path: Some(child.path.clone()),
            file_name: None,
            current,
        }
    } else {
        let label = entry_text.map(|t| unescape_title(t).trim().to_string()).unwrap_or_default();
        let name = child
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| (!label.is_empty()).then_some(label))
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

struct ChildLookup<'a> {
    exact: HashMap<&'a str, &'a ChildInput>,
    lower_unique: HashMap<String, &'a ChildInput>,
    collisions: HashSet<String>,
}

impl<'a> ChildLookup<'a> {
    fn new(children: &'a [ChildInput]) -> Self {
        let mut exact = HashMap::with_capacity(children.len());
        let mut lower_unique = HashMap::with_capacity(children.len());
        let mut collisions = HashSet::new();
        for child in children {
            exact.insert(child.name.as_str(), child);
            let lower = child.name.to_lowercase();
            if collisions.contains(&lower) {
                continue;
            }
            if lower_unique.insert(lower.clone(), child).is_some() {
                lower_unique.remove(&lower);
                collisions.insert(lower);
            }
        }
        Self {
            exact,
            lower_unique,
            collisions,
        }
    }

    fn has_collision_for(&self, name: &str) -> bool {
        self.collisions.contains(&name.to_lowercase())
    }

    fn get(&self, name: &str) -> Option<&'a ChildInput> {
        if let Some(&child) = self.exact.get(name) {
            return Some(child);
        }
        let lower = name.to_lowercase();
        if self.collisions.contains(&lower) {
            return None;
        }
        self.lower_unique.get(&lower).copied()
    }
}

fn siblings_at_level(
    folder: &FolderInput,
    parsed: Option<&[IndexEntry]>,
    child_by_name: &ChildLookup<'_>,
    parent_idx: isize,
    current_name: Option<&str>,
) -> Vec<SiblingItem> {
    let index_name = folder.index_name.as_deref();
    let index_lower = index_name.map(str::to_lowercase);
    let is_index_child = |name: &str| -> bool {
        index_name.is_some_and(|ix| {
            if ix == name {
                true
            } else if child_by_name.has_collision_for(ix) {
                false
            } else {
                index_lower.as_deref() == Some(name.to_lowercase().as_str())
            }
        })
    };
    let current_lower = current_name.map(str::to_lowercase);
    let has_exact_current = current_name.is_some_and(|cur| {
        child_by_name.exact.contains_key(cur) || child_by_name.has_collision_for(cur)
    });
    let is_current_child = |name: &str| -> bool {
        let Some(cur) = current_name else {
            return false;
        };
        if name == cur {
            return true;
        }
        if has_exact_current || child_by_name.has_collision_for(name) {
            return false;
        }
        current_lower.as_deref() == Some(name.to_lowercase().as_str())
    };
    let children: Vec<&ChildInput> = folder
        .children
        .iter()
        .filter(|c| !is_index_child(&c.name))
        .collect();
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    if let Some(entries) = parsed {
        let mut listed: HashSet<&str> = HashSet::new();
        for entry in entries {
            let Some(name) = child_name(&entry.href) else { continue };
            if is_index_child(&name) {
                continue;
            }
            if let Some(child) = child_by_name.get(&name) {
                listed.insert(child.name.as_str());
                if entry.parent != parent_idx {
                    continue;
                }
                if !seen.insert(child.name.as_str()) {
                    continue;
                }
                let current = is_current_child(&child.name);
                out.push(sibling_from_child(child, current, Some(&entry.text)));
            }
        }
        if parent_idx < 0 {
            let mut rest: Vec<&ChildInput> = children
                .into_iter()
                .filter(|c| !listed.contains(c.name.as_str()))
                .collect();
            rest.sort_by(|a, b| compare_tree_items(a, b));
            for child in rest {
                let current = is_current_child(&child.name);
                out.push(sibling_from_child(child, current, None));
            }
        }
        return out;
    }

    let mut sorted = children;
    sorted.sort_by(|a, b| compare_tree_items(a, b));
    for child in sorted {
        let current = is_current_child(&child.name);
        out.push(sibling_from_child(child, current, None));
    }
    out
}

fn entry_of(entries: &[IndexEntry], name: &str, exact_only: bool) -> Option<usize> {
    if let Some(pos) = entries
        .iter()
        .position(|e| child_name(&e.href).as_deref() == Some(name))
    {
        return Some(pos);
    }
    if exact_only {
        return None;
    }
    let lower = name.to_lowercase();
    entries
        .iter()
        .position(|e| child_name(&e.href).is_some_and(|n| n.to_lowercase() == lower))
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
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);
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
        let p_parsed = parent.index_text.as_deref().map(parse_folder_index);
        let p_children = ChildLookup::new(&parent.children);
        let entry_idx = p_parsed
            .as_deref()
            .and_then(|es| entry_of(es, &folder.name, p_children.has_collision_for(&folder.name)));
        let parent_idx = entry_idx
            .and_then(|ix| p_parsed.as_ref().map(|es| es[ix].parent))
            .unwrap_or(-1);
        let current = !is_note && i == chain.len() - 1;
        segments.push(BreadcrumbSegment {
            kind: SegmentKind::Folder,
            name: folder_display_name(&folder.name, folder.index_text.as_deref(), folder.title.as_deref()),
            path: Some(folder.path.clone()),
            file_name: None,
            clickable: !current,
            current,
            siblings: siblings_at_level(
                parent,
                p_parsed.as_deref(),
                &p_children,
                parent_idx,
                Some(&folder.name),
            ),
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
    let parsed = leaf_folder.index_text.as_deref().map(parse_folder_index);
    let child_by_name = ChildLookup::new(&leaf_folder.children);
    let self_child = child_by_name.get(&leaf_name);
    let note_idx = parsed
        .as_deref()
        .and_then(|es| entry_of(es, &leaf_name, child_by_name.has_collision_for(&leaf_name)));

    if let (Some(entries), Some(n_ix)) = (parsed.as_deref(), note_idx) {
        let mut ancestor_idxs = Vec::new();
        let mut seen = HashSet::from([n_ix]);
        let mut up = entries[n_ix].parent;
        while up >= 0 {
            let u = up as usize;
            if !seen.insert(u) {
                break;
            }
            ancestor_idxs.push(u);
            up = entries[u].parent;
        }
        ancestor_idxs.reverse();
        for anc_ix in ancestor_idxs {
            let entry = &entries[anc_ix];
            let name = child_name(&entry.href);
            let child = name.as_deref().and_then(|n| child_by_name.get(n));
            let is_dir = folder_entry(&entry.href, &|n| {
                child_by_name.get(n).is_some_and(|c| c.directory)
            });
            let label = unescape_title(&entry.text).trim().to_string();
            if let Some(c) = child {
                if c.directory {
                    segments.push(BreadcrumbSegment {
                        kind: SegmentKind::Folder,
                        name: folder_display_name(&c.name, c.index_text.as_deref(), c.title.as_deref()),
                        path: Some(c.path.clone()),
                        file_name: None,
                        clickable: true,
                        current: false,
                        siblings: siblings_at_level(
                            leaf_folder,
                            Some(entries),
                            &child_by_name,
                            entry.parent,
                            Some(&c.name),
                        ),
                    });
                } else {
                    let seg_name = c
                        .title
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            if !label.is_empty() {
                                label
                            } else {
                                base_name(&c.name).to_string()
                            }
                        });
                    segments.push(BreadcrumbSegment {
                        kind: SegmentKind::Note,
                        name: seg_name,
                        path: Some(c.path.clone()),
                        file_name: Some(c.name.clone()),
                        clickable: true,
                        current: false,
                        siblings: siblings_at_level(
                            leaf_folder,
                            Some(entries),
                            &child_by_name,
                            entry.parent,
                            Some(&c.name),
                        ),
                    });
                }
            } else if let Some((dir, display)) = name
                .is_none()
                .then(|| linked(&leaf_folder.path, &entry.href))
                .flatten()
            {
                // A folder deeper than a direct child (`a/b/_目录.md`): its own
                // heading, else its disk name.
                segments.push(BreadcrumbSegment {
                    kind: SegmentKind::Folder,
                    name: display,
                    path: Some(dir),
                    file_name: None,
                    clickable: true,
                    current: false,
                    siblings: siblings_at_level(leaf_folder, Some(entries), &child_by_name, entry.parent, None),
                });
            } else {
                let raw_name = name.as_deref().unwrap_or("");
                // A folder not on disk has no index of its own: its name is the
                // last folder the link points to, not the entry's text.
                let link_folder = is_dir.then(|| link_folder_name(&entry.href)).flatten();
                let seg_name = if is_dir && !raw_name.is_empty() {
                    raw_name.to_string()
                } else if let Some(folder) = link_folder {
                    folder
                } else if !label.is_empty() {
                    label
                } else {
                    raw_name.to_string()
                };
                segments.push(BreadcrumbSegment {
                    kind: if is_dir { SegmentKind::Folder } else { SegmentKind::Page },
                    name: seg_name,
                    path: None,
                    file_name: name.clone(),
                    clickable: false,
                    current: false,
                    siblings: siblings_at_level(
                        leaf_folder,
                        Some(entries),
                        &child_by_name,
                        entry.parent,
                        name.as_deref(),
                    ),
                });
            }
        }
    }

    let note_parent_idx = note_idx
        .and_then(|ix| parsed.as_ref().map(|es| es[ix].parent))
        .unwrap_or(-1);
    let note_label = target_title
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| self_child.and_then(|c| c.title.clone()).filter(|s| !s.is_empty()))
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
        siblings: siblings_at_level(
            leaf_folder,
            parsed.as_deref(),
            &child_by_name,
            note_parent_idx,
            Some(&leaf_name),
        ),
    });

    Some(BreadcrumbData {
        root_name,
        root_path: root.path.clone(),
        kind: SegmentKind::Note,
        segments,
    })
}

fn read_folder_index(folder: &Path) -> Option<(String, String, Option<String>)> {
    let entries = fs::read_dir(folder).ok()?;
    let mut names = Vec::new();
    for item in entries.flatten() {
        if item.file_type().is_ok_and(|ft| ft.is_file()) {
            names.push(item.file_name().to_string_lossy().into_owned());
        }
    }
    for wanted in INDEX_NAMES {
        if let Some(hit) = names
            .iter()
            .find(|n| n.as_str() == wanted)
            .or_else(|| names.iter().find(|n| n.eq_ignore_ascii_case(wanted)))
        {
            let text = fs::read_to_string(folder.join(hit)).ok()?;
            let heading = leading_h1_from_source(&text);
            return Some((hit.clone(), text, heading));
        }
    }
    None
}

fn read_child_summary(path: &Path, is_dir: bool) -> (Option<String>, Option<String>, Option<String>) {
    if is_dir {
        if let Some((ix_name, ix_text, ix_head)) = read_folder_index(path) {
            return (ix_head, Some(ix_name), Some(ix_text));
        }
        return (None, None, None);
    }
    let mut buf = Vec::new();
    let title = File::open(path)
        .and_then(|f| f.take(16 * 1024).read_to_end(&mut buf))
        .ok()
        .and_then(|_| leading_h1_from_source(&String::from_utf8_lossy(&buf)));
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
        let is_note = meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown" | "mkd" | "txt"));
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

        // Verbatim prefix mismatch on root vs note path still resolves.
        let verbatim_note = PathBuf::from(format!("//?/{}", note.to_string_lossy()));
        let bc_verb = resolve_breadcrumb_with_roots(&roots, &verbatim_note, None, Some(&cache)).unwrap();
        assert_eq!(bc_verb.segments.len(), 3);
        assert_eq!(bc_verb.segments[0].siblings.len(), 2);

        #[cfg(windows)]
        {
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
        assert_eq!(
            dir_sibs,
            vec![
                ("Docs", Some(docs_upper.as_path()), true),
                ("docs", Some(docs_lower.as_path()), false),
            ]
        );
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
}
