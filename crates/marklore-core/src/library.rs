//! Directory-at-a-time library listing. Only expanded directories need I/O.
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use crate::i18n::{t, tf};
use crate::index_list::{FolderMatch, FolderNames, IndexListEntry, IndexScan, scan_index};
use crate::treeops::{
    FileCheck, FileIdentity, IdentityPolicy, check_file_unchanged_with, find_index_name, is_index_name,
    is_markdown_path,
};

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub label: String,
    pub directory: bool,
    pub depth: usize,
    pub excerpt: Option<String>,
    pub page_count: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableEntry {
    pub name: String,
    pub path: PathBuf,
    pub error: String,
}

#[derive(Clone, Debug)]
pub struct FolderListing {
    pub index: Option<std::sync::Arc<IndexScan>>,
    pub index_name: Option<String>,
    pub entries: Vec<Entry>,
    pub extra_notes: Vec<Entry>,
    /// Each child folder's index badge for its closed row (as
    /// [`probe_folder_index`]), from the listing's one read of that index.
    pub child_indexes: HashMap<PathBuf, (String, usize)>,
    /// The entries each of those badges checked ([`index_links`]).
    pub child_index_links: HashMap<PathBuf, Vec<IndexLink>>,
    /// The child folders this folder's own index lists: their rows show a
    /// page count.
    pub listed_folders: HashSet<PathBuf>,
    /// Entries whose metadata could not be read while listing the folder.
    pub unreadable: Vec<UnreadableEntry>,
}

/// An entry of a folder's index as its badge of missing entries checks it:
/// where it points, that path's key ([`crate::backlinks::path_key`]) and
/// whether something was there. A badge changes only when one of these
/// paths comes or goes (#T335).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexLink {
    pub target: PathBuf,
    pub key: String,
    /// None means more than one spelling. Keep watching the written path.
    pub present: Option<bool>,
}

/// Whether an index entry's target is there, as the badge counts it.
pub fn index_link_present(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok()
}

/// The entries of `folder`'s index `index_path` that its badge checks, as
/// [`crate::treeops::missing_index_entries`] does: the badge is the number
/// not present.
pub fn index_links(folder: &Path, index_path: &Path, text: &str) -> Vec<IndexLink> {
    index_links_in(&mut crate::treeops::Listings::default(), folder, index_path, &scan_index(text))
}

pub fn index_links_in(
    folders: &mut crate::treeops::Listings,
    folder: &Path,
    index_path: &Path,
    scan: &IndexScan,
) -> Vec<IndexLink> {
    crate::treeops::checked_targets_in(folders, folder, index_path, scan)
        .into_iter()
        .map(|(_, outcome, target)| {
            let present = badge_presence(outcome);
            let key = crate::backlinks::path_key(&target);
            IndexLink { present, target, key }
        })
        .collect()
}

fn badge_presence(found: FolderMatch<PathBuf>) -> Option<bool> {
    match found {
        FolderMatch::One(real) => Some(index_link_present(&real)),
        FolderMatch::Ambiguous | FolderMatch::Unreadable => None,
        FolderMatch::None => Some(false),
    }
}

pub fn badge_presence_in(folders: &mut crate::treeops::Listings, path: &Path) -> Option<bool> {
    badge_presence_with(folders, path, false)
}

pub fn badge_presence_with(
    folders: &mut crate::treeops::Listings,
    path: &Path,
    allow_fast: bool,
) -> Option<bool> {
    badge_presence(resolve_path_on_disk_with(folders, None, path, allow_fast))
}

pub fn missing_links(links: &[IndexLink]) -> usize {
    links.iter().filter(|l| l.present == Some(false)).count()
}

const META_READ_BYTES: u64 = 4 * 1024;
const META_READ_MAX_BYTES: u64 = 64 * 1024;

pub fn hidden(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

fn note(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

pub fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows junctions and other reparse points can leave the library.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

/// Exact-case normalized key for a path: slashes normalized and verbatim
/// prefix stripped, lowercasing ONLY a Windows drive or UNC prefix while
/// preserving every directory and file name's letter case.
pub fn exact_path_key(path: &Path) -> String {
    let mut sp = crate::backlinks::split_str_path(&path.to_string_lossy());
    if !sp.root.is_empty() {
        sp.root = sp.root.to_lowercase();
    }
    crate::backlinks::join_split(&sp)
}

/// Confirms `dir/name` exists with exact letter case and no same-case twin
/// without enumerating `dir` when the OS can verify that cheaply.
fn exact_child_without_listing(dir: &Path, name: &std::ffi::OsStr) -> Option<(PathBuf, fs::Metadata)> {
    let candidate = dir.join(name);
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if link(&meta) {
        return None;
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let canon = fs::canonicalize(&candidate).ok()?;
        (canon.file_name() == Some(name)).then_some((candidate, meta))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let name_str = name.to_str()?;
        if !name_str.is_ascii() {
            return None;
        }
        let Some(pos) = name_str.bytes().position(|b| b.is_ascii_alphabetic()) else {
            return Some((candidate, meta));
        };
        let mut alt = name_str.as_bytes().to_vec();
        alt[pos] = if alt[pos].is_ascii_uppercase() {
            alt[pos].to_ascii_lowercase()
        } else {
            alt[pos].to_ascii_uppercase()
        };
        let alt_name = std::str::from_utf8(&alt).ok()?;
        match fs::symlink_metadata(dir.join(alt_name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some((candidate, meta)),
            Ok(alt_meta) => {
                use std::os::unix::fs::MetadataExt;
                ((alt_meta.dev(), alt_meta.ino()) != (meta.dev(), meta.ino()))
                    .then_some((candidate, meta))
            }
            Err(_) => None,
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (candidate, meta);
        None
    }
}

fn resolve_step_in(
    folders: &mut crate::treeops::Listings,
    dir: &Path,
    name: &std::ffi::OsStr,
    allow_fast: bool,
) -> FolderMatch<(PathBuf, fs::Metadata)> {
    if allow_fast
        && !folders.has_listed(dir)
        && let Some(hit) = exact_child_without_listing(dir, name)
    {
        return FolderMatch::One(hit);
    }
    let next = match folders.resolve(&dir.join(name)) {
        FolderMatch::One(found) => found,
        FolderMatch::None => return FolderMatch::None,
        FolderMatch::Ambiguous => return FolderMatch::Ambiguous,
        FolderMatch::Unreadable => return FolderMatch::Unreadable,
    };
    let Ok(meta) = fs::symlink_metadata(&next) else {
        return FolderMatch::None;
    };
    if link(&meta) {
        return FolderMatch::None;
    }
    FolderMatch::One((next, meta))
}

/// Resolves `spelled` against the entries actually present on disk, returning
/// `FolderMatch::One(path)` (spelled as on disk), `FolderMatch::None`,
/// `FolderMatch::Ambiguous`, or `FolderMatch::Unreadable`. When `library_root`
/// is `Some(root)`, checks containment, hidden names, and rejects links along
/// the relative path.
pub fn resolve_path_on_disk(library_root: Option<&Path>, spelled: &Path) -> FolderMatch<PathBuf> {
    resolve_path_on_disk_with(&mut crate::treeops::Listings::default(), library_root, spelled, false)
}

pub fn resolve_path_on_disk_in(
    folders: &mut crate::treeops::Listings,
    library_root: Option<&Path>,
    spelled: &Path,
) -> FolderMatch<PathBuf> {
    resolve_path_on_disk_with(folders, library_root, spelled, false)
}

pub fn resolve_path_on_disk_with(
    folders: &mut crate::treeops::Listings,
    library_root: Option<&Path>,
    spelled: &Path,
    allow_fast: bool,
) -> FolderMatch<PathBuf> {
    if let Some(root) = library_root {
        let root_meta = match fs::symlink_metadata(root) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return FolderMatch::None,
            Err(_) => return FolderMatch::Unreadable,
        };
        if link(&root_meta) {
            return FolderMatch::None;
        }
        let Ok(rel) = relative_to_root(root, spelled) else {
            return FolderMatch::None;
        };
        if rel.as_os_str().is_empty() {
            return if root_meta.is_dir() {
                FolderMatch::One(root.to_path_buf())
            } else {
                FolderMatch::None
            };
        }
        let mut cur = root.to_path_buf();
        for part in rel.components() {
            let Component::Normal(name) = part else {
                return FolderMatch::None;
            };
            if hidden(&name.to_string_lossy()) {
                return FolderMatch::None;
            }
            let (next, _meta) = match resolve_step_in(folders, &cur, name, allow_fast) {
                FolderMatch::One(found) => found,
                FolderMatch::None => return FolderMatch::None,
                FolderMatch::Ambiguous => return FolderMatch::Ambiguous,
                FolderMatch::Unreadable => return FolderMatch::Unreadable,
            };
            if next.file_name().is_some_and(|n| hidden(&n.to_string_lossy())) {
                return FolderMatch::None;
            }
            cur = next;
        }
        return FolderMatch::One(cur);
    }

    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = spelled;
    let mut first = true;
    let base = loop {
        if !first && fs::symlink_metadata(cur).is_ok() {
            break cur.to_path_buf();
        }
        first = false;
        let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) else {
            if let Ok(meta) = fs::symlink_metadata(cur) {
                if !link(&meta) {
                    return FolderMatch::One(cur.to_path_buf());
                }
            }
            return FolderMatch::None;
        };
        rest.push(name.to_os_string());
        cur = parent;
    };
    let mut resolved = base;
    for name in rest.into_iter().rev() {
        let (next, _meta) = match resolve_step_in(folders, &resolved, &name, allow_fast) {
            FolderMatch::One(found) => found,
            FolderMatch::None => return FolderMatch::None,
            FolderMatch::Ambiguous => return FolderMatch::Ambiguous,
            FolderMatch::Unreadable => return FolderMatch::Unreadable,
        };
        resolved = next;
    }
    FolderMatch::One(resolved)
}

/// Resolve an existing child without following links (also used by script opens).
pub fn resolve(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    if link(&fs::symlink_metadata(root)?) {
        return Err(io::Error::other("library root has been replaced by a link"));
    }
    let mut path = root.to_owned();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("expected a relative library path"));
        };
        if hidden(&name.to_string_lossy()) {
            return Err(io::Error::other("hidden library path"));
        }
        path.push(name);
        if link(&fs::symlink_metadata(&path)?) {
            return Err(io::Error::other("linked path outside library scope"));
        }
    }
    Ok(path)
}

/// Notes over 128 MB are refused (Electron stops at 32 MB,
/// `desktop/files.mjs:52`; the gate keeps the text native and can hold more).
pub const MAX_NOTE_BYTES: u64 = 128 * 1024 * 1024;
pub const ERR_FILE_TOO_LARGE: &str = "文件过大（上限 128 MB）"; // i18n-key
pub const ERR_NOT_UTF8: &str = "文件不是 UTF-8 文本"; // i18n-key

fn checked_note<T: AsRef<str>, E>(decoded: Result<T, E>) -> io::Result<T> {
    decoded.ok().filter(|s| !s.as_ref().as_bytes().contains(&0))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, t(ERR_NOT_UTF8)))
}

/// Checks that `bytes` is valid UTF-8 with no NUL byte (leading BOM kept).
pub fn decode_note_str(bytes: &[u8]) -> io::Result<&str> {
    checked_note(std::str::from_utf8(bytes))
}

/// Owned counterpart of [`decode_note_str`].
pub fn decode_note_bytes(bytes: Vec<u8>) -> io::Result<String> {
    checked_note(String::from_utf8(bytes))
}

/// Keep lookahead in the buffer for the next, larger prefix. A partial
/// character may be omitted only after seeing its complete valid encoding.
fn read_prefix(file: &mut File, buf: &mut Vec<u8>, limit: u64) -> io::Result<(String, bool)> {
    Read::by_ref(file).take(limit.saturating_add(1) - buf.len() as u64).read_to_end(buf)?;
    if buf.len() as u64 <= limit {
        return decode_note_bytes(std::mem::take(buf)).map(|s| (s, false));
    }
    let end = limit as usize;
    let mut visible = end;
    if let Err(e) = std::str::from_utf8(&buf[..end])
        && e.error_len().is_none()
    {
        visible = e.valid_up_to();
        while std::str::from_utf8(&buf[visible..]).is_err_and(|e| e.error_len().is_none()) {
            if Read::by_ref(file).take(1).read_to_end(buf)? == 0 {
                break;
            }
        }
        decode_note_str(&buf[visible..])?;
    }
    Ok((decode_note_str(&buf[..visible])?.to_owned(), true))
}

pub fn read_open_text_capped(file: File, meta: &fs::Metadata, max_bytes: u64) -> io::Result<String> {
    if !meta.is_file() || meta.len() > max_bytes {
        return Err(io::Error::new(io::ErrorKind::InvalidData, t(ERR_FILE_TOO_LARGE)));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(io::ErrorKind::InvalidData, t("文件过大")));
    }
    decode_note_bytes(bytes)
}

pub fn read_text_capped(path: &Path) -> io::Result<String> {
    read_text_capped_limit(path, MAX_NOTE_BYTES)
}

pub fn read_text_capped_limit(path: &Path, max_bytes: u64) -> io::Result<String> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    read_open_text_capped(file, &meta, max_bytes)
}

/// Reads up to `max_bytes` from the start of `path` as valid UTF-8 with no NUL
/// byte, trimming a partial trailing multi-byte sequence only when truncated.
pub fn read_text_head(path: &Path, max_bytes: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    read_prefix(&mut file, &mut Vec::new(), max_bytes).map(|(text, _)| text)
}

pub fn read_note(root: &Path, path: &Path) -> io::Result<String> {
    let relative = relative_to_root(root, path).map_err(io::Error::other)?;
    let path = resolve(root, &relative)?;
    if !is_markdown_path(&path) || !path.is_file() {
        return Err(io::Error::other("expected a Markdown note"));
    }
    read_text_capped(&path)
}

/// A note saved as Electron's `FileStore.save` saves it: the bytes on disk
/// must still be `baseline` (what the editor read or last wrote); they are
/// copied to `backups` first (`crate::backups`: no copy, no save), then the
/// complete replacement is written beside the note and renamed over it after
/// a last check. `root` is the library the note was opened from (the path
/// is checked again for links); None for a note opened on its own. Returns
/// the backup's path, or None when the note already holds `text` (nothing
/// written, nothing backed up). Any error leaves the note as it was, and the
/// edits stay in the editor.
pub fn save_note(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
) -> Result<Option<PathBuf>, String> {
    save_note_with_identity(root, path, baseline, text, backups)
        .map(|opt| opt.map(|(backup, _)| backup))
}

/// Typed error returned by [`save_note_with_identity_typed`] so callers can
/// detect an external modification without matching localized error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveNoteError {
    ExternalChange(String),
    Other(String),
}

impl SaveNoteError {
    pub fn is_external_change(&self) -> bool {
        matches!(self, Self::ExternalChange(_))
    }

    pub fn into_message(self) -> String {
        match self {
            Self::ExternalChange(msg) | Self::Other(msg) => msg,
        }
    }
}

/// Same as `save_note`, also returning the handle-derived `FileIdentity` of the
/// file written by Marklore so move-undo and heading-rename can verify identities.
pub fn save_note_with_identity(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
) -> Result<Option<(PathBuf, Option<crate::treeops::FileIdentity>)>, String> {
    save_note_with_identity_typed(root, path, baseline, text, backups)
        .map_err(SaveNoteError::into_message)
}

/// Same as [`save_note_with_identity`], preserving whether the save failed
/// because another program changed the file on disk.
pub fn save_note_with_identity_typed(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
) -> Result<Option<(PathBuf, Option<crate::treeops::FileIdentity>)>, SaveNoteError> {
    let _lock = crate::treeops::lock_tree_writes();
    save_note_with_identity_typed_locked(root, path, baseline, text, backups)
}

fn unc_parts(s: &str) -> Option<(&str, &str, Vec<&str>)> {
    let b = s.as_bytes();
    if b.len() < 3
        || !matches!(b[0], b'\\' | b'/')
        || !matches!(b[1], b'\\' | b'/')
        || matches!(b[2], b'\\' | b'/')
    {
        return None;
    }
    let mut parts = s[2..].split(['\\', '/']).filter(|p| !p.is_empty());
    let server = parts.next()?;
    let share = parts.next()?;
    if matches!(server, "." | "..") || matches!(share, "." | "..") {
        return None;
    }
    let rest: Vec<&str> = parts.filter(|&p| p != ".").collect();
    if rest.contains(&"..") {
        return None;
    }
    Some((server, share, rest))
}

/// Returns a display name for a folder or library root, extracting the share
/// name for UNC share roots (`\\server\share` or verbatim UNC paths).
pub fn path_display_name(path: &Path) -> String {
    let plain = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    if let Some((_, share, rest)) = unc_parts(&plain) {
        return rest.last().copied().unwrap_or(share).to_string();
    }
    let plain_path = Path::new(&plain);
    plain_path
        .file_name()
        .unwrap_or(plain_path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// `path` relative to the library `root`, refused when it is outside it or
/// steps up with `..`. A path spelled differently from the root, which was
/// opened canonical, is compared again as the file system spells both: on
/// Windows an 8.3 short name such as `PROGRA~1` for `Program Files`, elsewhere
/// a symbolic link such as macOS's `/var` for `/private/var`.
pub fn relative_to_root(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let rel = relative_as_spelled(root, path).or_else(|err| {
        match (crate::paths::resolve_spelling(root), crate::paths::resolve_spelling(path)) {
            (Some(root), Some(path)) => relative_as_spelled(&root, &path),
            _ => Err(err),
        }
    })?;
    if rel.components().any(|part| part == Component::ParentDir) {
        return Err("path leaves the library".to_string());
    }
    Ok(rel)
}

fn relative_as_spelled(root: &Path, path: &Path) -> Result<PathBuf, String> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Ok(rel.to_path_buf());
    }
    let root_str = crate::paths::strip_verbatim_prefix(&root.to_string_lossy());
    let path_str = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    let root_plain = PathBuf::from(&root_str);
    let path_plain = PathBuf::from(&path_str);
    if let Ok(rel) = path_plain.strip_prefix(&root_plain) {
        return Ok(rel.to_path_buf());
    }
    if let (Some((rs, rsh, rrest)), Some((ps, psh, prest))) = (unc_parts(&root_str), unc_parts(&path_str)) {
        if rs.eq_ignore_ascii_case(ps)
            && rsh.eq_ignore_ascii_case(psh)
            && prest.len() >= rrest.len()
        {
            let exact = prest[..rrest.len()] == rrest[..];
            #[cfg(windows)]
            let matched = exact
                || prest[..rrest.len()]
                    .iter()
                    .zip(rrest.iter())
                    .all(|(a, b)| a.to_lowercase() == b.to_lowercase());
            #[cfg(not(windows))]
            let matched = exact;
            if matched {
                let mut rel = PathBuf::new();
                for part in &prest[rrest.len()..] {
                    rel.push(part);
                }
                return Ok(rel);
            }
        }
        return Err("prefix not found".to_string());
    }
    #[cfg(windows)]
    {
        let mut base = root_plain.components();
        let mut tail = path_plain.components();
        if base.all(|part| {
            tail.next().is_some_and(|other| {
                part.as_os_str().to_string_lossy().to_lowercase()
                    == other.as_os_str().to_string_lossy().to_lowercase()
            })
        }) {
            return Ok(tail.as_path().to_path_buf());
        }
    }
    Err("prefix not found".to_string())
}

/// Creates `path` if missing (`create_new`) and saves `text` to it under the
/// serialized tree-write lock, returning `(backup_opt, handle_identity)`.
/// When `overwrite_id` is `None`, refuses if `path` already exists. When `Some`,
/// overwrites only if `path` still refers to that file identity.
pub fn save_new_or_existing_note_with_identity(
    root: Option<&Path>,
    path: &Path,
    text: &str,
    backups: &Path,
    overwrite_id: Option<&crate::treeops::FileIdentity>,
) -> Result<(Option<PathBuf>, Option<crate::treeops::FileIdentity>), String> {
    decode_note_str(text.as_bytes()).map_err(|e| e.to_string())?;
    let _lock = crate::treeops::lock_tree_writes();
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    if let Some(root) = root {
        let relative = relative_to_root(root, path)?;
        if hidden(&name) {
            return Err("hidden library path".to_string());
        }
        match relative.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                resolve(root, parent).map_err(|e| e.to_string())?;
            }
            _ => {
                if link(&fs::symlink_metadata(root).map_err(|e| e.to_string())?) {
                    return Err("library root has been replaced by a link".to_string());
                }
            }
        }
    }
    if let Some(expected_id) = overwrite_id {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return overwrite_existing_note_locked(
                    path,
                    &name,
                    text,
                    backups,
                    expected_id,
                );
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(tf!("“{name}”无法保存：{e}", name => name, e => e)),
        }
    }
    match crate::treeops::create_file_atomic_no_replace_with_id_locked(path, text.as_bytes()) {
        Ok(id) => Ok((None, Some(id))),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            Err(tf!("“{name}”已存在，未保存", name => name))
        }
        Err(e) => Err(tf!("“{name}”无法创建：{e}", name => name, e => e)),
    }
}

pub(crate) const LOCK_RETRY_TRIES: usize = 5;
pub(crate) const LOCK_RETRY_BASE_MS: u64 = 50;

pub(crate) fn is_transient_lock_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
        return true;
    }
    #[cfg(not(windows))]
    if err.raw_os_error() == Some(16) {
        return true;
    }
    false
}

pub(crate) fn retry_on_lock<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_on_lock_with(
        LOCK_RETRY_TRIES,
        std::time::Duration::from_millis(LOCK_RETRY_BASE_MS),
        std::thread::sleep,
        op,
    )
}

pub(crate) fn retry_on_lock_with<T>(
    tries: usize,
    base_wait: std::time::Duration,
    mut sleep: impl FnMut(std::time::Duration),
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let tries = tries.max(1);
    for attempt in 0..tries {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if attempt + 1 < tries && is_transient_lock_error(&e) => {
                let shift = (attempt as u32).min(10);
                let wait = base_wait.saturating_mul(1u32 << shift);
                if !wait.is_zero() {
                    sleep(wait);
                }
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn open_existing_overwrite_target_raw(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
        ))]
        const O_NOFOLLOW: i32 = 0o400000;
        #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
        const O_NOFOLLOW: i32 = 0o100000;
        #[cfg(target_os = "macos")]
        const O_NOFOLLOW: i32 = 0x0100;
        #[cfg(not(any(
            all(
                target_os = "linux",
                any(
                    target_arch = "x86_64",
                    target_arch = "x86",
                    target_arch = "riscv64",
                    target_arch = "aarch64",
                    target_arch = "arm"
                )
            ),
            target_os = "macos"
        )))]
        {
            let _ = path;
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                t("当前平台不支持安全覆盖，未保存"),
            ));
        }
        #[cfg(any(
            all(
                target_os = "linux",
                any(
                    target_arch = "x86_64",
                    target_arch = "x86",
                    target_arch = "riscv64",
                    target_arch = "aarch64",
                    target_arch = "arm"
                )
            ),
            target_os = "macos"
        ))]
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOFOLLOW)
            .open(path)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            t("当前平台不支持安全覆盖，未保存"),
        ))
    }
}

fn overwrite_existing_note_locked(
    path: &Path,
    name: &str,
    text: &str,
    backups: &Path,
    expected_id: &crate::treeops::FileIdentity,
) -> Result<(Option<PathBuf>, Option<crate::treeops::FileIdentity>), String> {
    overwrite_existing_note_with_hook(path, name, text, backups, expected_id, || {})
}

fn overwrite_existing_note_with_hook(
    path: &Path,
    name: &str,
    text: &str,
    backups: &Path,
    expected_id: &crate::treeops::FileIdentity,
    before_publish: impl FnMut(),
) -> Result<(Option<PathBuf>, Option<crate::treeops::FileIdentity>), String> {
    overwrite_existing_note_with_ops(
        path,
        name,
        text,
        backups,
        expected_id,
        open_existing_overwrite_target_raw,
        std::thread::sleep,
        before_publish,
    )
}

fn overwrite_existing_note_with_ops(
    path: &Path,
    name: &str,
    text: &str,
    backups: &Path,
    expected_id: &crate::treeops::FileIdentity,
    mut open_op: impl FnMut(&Path) -> io::Result<File>,
    sleep: impl FnMut(std::time::Duration),
    mut before_publish: impl FnMut(),
) -> Result<(Option<PathBuf>, Option<crate::treeops::FileIdentity>), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if link(&meta) || !meta.is_file() || meta.permissions().readonly() {
        return Err(tf!("“{name}”是链接或只读文件，未保存", name => name));
    }
    let mut dst_file = retry_on_lock_with(
        LOCK_RETRY_TRIES,
        std::time::Duration::from_millis(LOCK_RETRY_BASE_MS),
        sleep,
        || open_op(path),
    )
    .map_err(|e| tf!("“{name}”无法保存：{e}", name => name, e => e))?;
    let handle_meta = dst_file.metadata().map_err(|e| e.to_string())?;
    if !handle_meta.is_file() {
        return Err(tf!("“{name}”是链接或只读文件，未保存", name => name));
    }
    if crate::treeops::file_identity_from_file(&dst_file).as_ref() != Some(expected_id) {
        return Err(tf!("“{name}”刚被其他程序修改，未保存", name => name));
    }
    let mut current = Vec::with_capacity(handle_meta.len() as usize);
    dst_file.read_to_end(&mut current).map_err(|e| e.to_string())?;
    let _baseline = decode_note_str(&current)
        .map_err(|_| tf!("“{name}”不是文本文件，未保存", name => name))?;
    if current == text.as_bytes() {
        return Ok((None, None));
    }
    let named = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let backup = crate::backups::backup(backups, &named, &current)
        .map_err(|e| tf!("无法备份“{name}”，未保存：{e}", name => name, e => e))?;
    before_publish();
    dst_file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    dst_file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    dst_file.set_len(text.len() as u64).map_err(|e| e.to_string())?;
    dst_file.sync_all().map_err(|e| e.to_string())?;
    let new_id = crate::treeops::file_identity_from_file(&dst_file);
    drop(dst_file);
    if new_id.is_none() || crate::treeops::path_identity(path) != new_id {
        return Err(tf!("“{name}”刚被其他程序修改，未保存", name => name));
    }
    Ok((Some(backup), new_id))
}

pub(crate) fn identity_is_unsupported(error: &io::Error) -> bool {
    // Windows providers can report INVALID_FUNCTION, NOT_SUPPORTED, or CALL_NOT_IMPLEMENTED.
    error.kind() == io::ErrorKind::Unsupported
        || (cfg!(windows) && matches!(error.raw_os_error(), Some(1 | 50 | 120)))
}

fn lookup_save_identity(
    check_identity: &mut bool,
    lookup: impl FnOnce() -> io::Result<Option<FileIdentity>>,
) -> io::Result<Option<FileIdentity>> {
    if !*check_identity {
        return Ok(None);
    }
    match lookup() {
        Err(e) if identity_is_unsupported(&e) => {
            *check_identity = false;
            Ok(None)
        }
        result => result,
    }
}

/// The bytes `path` holds, their file identity, and the open file they came from.
fn read_with_identity(
    path: &Path,
    check_identity: &mut bool,
) -> io::Result<(Vec<u8>, Option<FileIdentity>, File)> {
    let mut file = File::open(path)?;
    let id = lookup_save_identity(check_identity, || FileIdentity::try_from_file(&file))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((bytes, id, file))
}

fn save_note_with_identity_typed_locked(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
) -> Result<Option<(PathBuf, Option<crate::treeops::FileIdentity>)>, SaveNoteError> {
    save_note_with_identity_typed_locked_with(
        root,
        path,
        baseline,
        text,
        backups,
        |from, to| fs::rename(from, to),
        std::thread::sleep,
        FileIdentity::try_from_path,
    )
}

#[cfg(test)]
fn save_note_with_identity_locked_with(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
    rename_op: impl FnMut(&Path, &Path) -> io::Result<()>,
    sleep: impl FnMut(std::time::Duration),
) -> Result<Option<(PathBuf, Option<crate::treeops::FileIdentity>)>, String> {
    save_note_with_identity_typed_locked_with(
        root, path, baseline, text, backups, rename_op, sleep, FileIdentity::try_from_path,
    )
    .map_err(SaveNoteError::into_message)
}

fn save_note_with_identity_typed_locked_with(
    root: Option<&Path>,
    path: &Path,
    baseline: &str,
    text: &str,
    backups: &Path,
    rename_op: impl FnMut(&Path, &Path) -> io::Result<()>,
    sleep: impl FnMut(std::time::Duration),
    mut path_identity_op: impl FnMut(&Path) -> io::Result<Option<FileIdentity>>,
) -> Result<Option<(PathBuf, Option<crate::treeops::FileIdentity>)>, SaveNoteError> {
    decode_note_str(text.as_bytes()).map_err(|e| SaveNoteError::Other(e.to_string()))?;
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    if let Some(root) = root {
        let relative = relative_to_root(root, path).map_err(SaveNoteError::Other)?;
        resolve(root, &relative).map_err(|e| SaveNoteError::Other(e.to_string()))?;
    }
    let meta = fs::symlink_metadata(path).map_err(|e| SaveNoteError::Other(e.to_string()))?;
    if link(&meta) || !meta.is_file() || meta.permissions().readonly() {
        return Err(SaveNoteError::Other(tf!("“{name}”是链接或只读文件，未保存", name => name)));
    }
    let changed = || tf!("“{name}”刚被其他程序修改，未保存", name => name);
    let mut check_identity = true;
    let (current, read_id, checked_file) = retry_on_lock(|| read_with_identity(path, &mut check_identity))
        .map_err(|e| SaveNoteError::Other(e.to_string()))?;
    // On Unix, keep the inode allocated through publication. On Windows
    // an open destination can block an otherwise valid rename.
    #[cfg(unix)]
    let _checked_file = checked_file;
    #[cfg(not(unix))]
    drop(checked_file);
    if current != baseline.as_bytes() {
        return Err(SaveNoteError::ExternalChange(changed()));
    }
    // Checked before the rename and before every retry of it: a note
    // replaced (same bytes, another file) or changed while a locked rename
    // waits is not saved over. A sync client can change either timestamp
    // alone. Check the bytes and file identity from the same handle, then
    // check the name. An ID reused with the same size and bytes during
    // backoff can pass on a filesystem that reuses IDs after close.
    let unchanged = || -> io::Result<bool> {
        match check_file_unchanged_with(
            path,
            baseline.as_bytes(),
            None,
            IdentityPolicy::SaveObject {
                expected: read_id.as_ref(),
                check_identity: &mut check_identity,
            },
            |p| File::open(p),
            FileIdentity::try_from_file,
            |p| path_identity_op(p),
        ) {
            FileCheck::Unchanged(_) => Ok(true),
            FileCheck::BytesChanged | FileCheck::Replaced => Ok(false),
            FileCheck::NotFound(e) | FileCheck::Io(e) => Err(e),
        }
    };
    if current == text.as_bytes() {
        return Ok(None);
    }
    // Named by the absolute path, as Electron's are (a note given on the
    // command line may be relative).
    let named = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let backup = crate::backups::backup(backups, &named, &current)
        .map_err(|e| SaveNoteError::Other(tf!("无法备份“{name}”，未保存：{e}", name => name, e => e)))?;
    FileIdentity::replace_note_checked(
        path, text.as_bytes(), meta.permissions(), unchanged, changed, rename_op, sleep,
    )
    .map(|id| Some((backup, id)))
}

/// Windows' Chinese collation and numeric digit ordering, as in Electron's
/// localeCompare("zh-CN", {numeric: true}). The portable fallback also
/// handles numbers longer than a machine integer.
pub fn name_order(a: &str, b: &str) -> Ordering {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CompareStringEx(locale: *const u16, flags: u32, a: *const u16, na: i32,
                b: *const u16, nb: i32, version: *const (), reserved: *const (), param: isize) -> i32;
        }
        const ZH_CN: [u16; 6] = [122, 104, 45, 67, 78, 0];
        let (x, y): (Vec<_>, Vec<_>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
        if let (Ok(nx), Ok(ny)) = (i32::try_from(x.len()), i32::try_from(y.len())) {
            // SAFETY: `ZH_CN` is NUL-terminated; `x` and `y` live for the call and `nx`/`ny` are
            // non-negative exact `u16` element counts (so Win32 never scans past them for NUL).
            let result = unsafe {
                CompareStringEx(ZH_CN.as_ptr(), 8, x.as_ptr(), nx, y.as_ptr(), ny,
                    std::ptr::null(), std::ptr::null(), 0)
            };
            if result != 0 {
                return result.cmp(&2);
            }
        }
    }
    let (lower_a, lower_b) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (lower_a.as_str(), lower_b.as_str());
    while !x.is_empty() && !y.is_empty() {
        if x.as_bytes()[0].is_ascii_digit() && y.as_bytes()[0].is_ascii_digit() {
            let split = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let (ax, rx) = x.split_at(split(x));
            let (by, ry) = y.split_at(split(y));
            let (ax, by) = (ax.trim_start_matches('0'), by.trim_start_matches('0'));
            let ord = ax.len().cmp(&by.len()).then_with(|| ax.cmp(by));
            if !ord.is_eq() { return ord; }
            (x, y) = (rx, ry);
        } else {
            let (ac, bc) = (x.chars().next().unwrap(), y.chars().next().unwrap());
            if ac != bc { return ac.cmp(&bc); }
            (x, y) = (&x[ac.len_utf8()..], &y[bc.len_utf8()..]);
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}

pub(crate) fn heading(src: &str) -> Option<String> {
    crate::treeops::leading_heading(src).map(|h| h.title)
}

/// Puts `entries` in the order of the folder's index page, given by its name
/// and what it lists: each child once, as deep as the entries above it that
/// have a row of their own; what it leaves out follows.
pub fn order_entries(entries: &mut Vec<Entry>, index: Option<(&str, &[IndexListEntry])>) {
    entries.sort_by(|a, b| b.directory.cmp(&a.directory).then_with(|| name_order(&a.name, &b.name)));
    let Some((name, listed)) = index else { return };
    let names = FolderNames::new(entries.iter().map(|e| e.name.as_str()));
    let mut rows: Vec<_> = entries.drain(..).map(Some).collect();
    let mut take = |name: &str| names.find(name).and_then(|i| rows[i].take());
    if let Some(mut index) = take(name) {
        index.label = index.name.clone();
        entries.push(index);
    }
    let mut below = vec![0; listed.len()];
    for (i, entry) in listed.iter().enumerate() {
        let depth = entry.parent.map_or(0, |parent| below[parent]);
        let row = entry.name.as_deref().and_then(&mut take);
        below[i] = depth + usize::from(row.is_some());
        entries.extend(row.map(|row| Entry { depth, ..row }));
    }
    entries.extend(rows.into_iter().flatten());
}

/// The names of the `rows` of a folder that its index page lists.
pub fn listed_names<'a>(listed: &[IndexListEntry], rows: impl IntoIterator<Item = &'a Entry>) -> HashSet<String> {
    let rows: Vec<&str> = rows.into_iter().map(|row| row.name.as_str()).collect();
    let names = FolderNames::new(rows.iter().copied());
    listed.iter()
        .filter_map(|entry| names.find(entry.name.as_deref()?))
        .map(|row| rows[row].to_string())
        .collect()
}

/// Whether the index that lists `names` leaves out `entry`, whose row then waits under "not in the contents".
pub fn left_out(names: &HashSet<String>, entry: &Entry) -> bool {
    !crate::treeops::is_index_name(&entry.name) && !names.contains(&entry.name)
}

/// Lightweight page count for a closed subfolder without reading child notes:
/// reads the subfolder's index file if present, otherwise counts note/folder items.
pub fn folder_page_count(folder: &Path) -> Option<usize> {
    folder_meta(folder, true).0
}

fn needs_more_for_heading(text: &str) -> bool {
    if crate::properties::has_unclosed_front(text) {
        return true;
    }
    // The last line may be cut off, and a heading may need the line below it.
    let lines = crate::properties::split_lines(crate::properties::behind_front(text));
    let complete = lines.len() - 1;
    let first = lines[..complete].iter().position(|line| !line.trim().is_empty()).unwrap_or(complete);
    first + 1 >= complete
}

fn read_meta_prefix(file: &mut File) -> io::Result<(String, bool)> {
    let mut buf = Vec::new();
    let mut limit = META_READ_BYTES;
    loop {
        let (text, truncated) = read_prefix(file, &mut buf, limit)?;
        if !truncated || limit == META_READ_MAX_BYTES || !needs_more_for_heading(&text) {
            return Ok((text, truncated));
        }
        limit = (limit * 2).min(META_READ_MAX_BYTES);
    }
}

/// Leading `#` heading of a file, reading in bounded steps from `META_READ_BYTES`
/// up to `META_READ_MAX_BYTES`. Returns `None` for non-files, links, unreadable
/// files, or files without a leading heading in that prefix.
pub fn file_leading_heading(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if link(&meta) || !meta.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    heading(&read_meta_prefix(&mut file).ok()?.0)
}

/// [`file_leading_heading`] of a file in the library `root` (`None`: of no
/// library), found as opening it would: a folder above it that has become a
/// link is not followed.
pub fn leading_heading_in(root: Option<&Path>, path: &Path) -> Option<String> {
    let Some(root) = root else { return file_leading_heading(path) };
    let relative = relative_to_root(root, path).ok()?;
    file_leading_heading(&resolve(root, &relative).ok()?)
}

/// A folder's display name: the leading `#` heading of its own index file,
/// if it has one (else it shows its name on disk). Reads only the start of
/// the index file.
pub fn folder_heading(folder: &Path) -> Option<String> {
    folder_meta(folder, false).1
}

/// A folder's display name: its own index heading, else its name on disk
/// (as a folder's `label` in a listing). Reads only the start of the index.
pub fn folder_label(folder: &Path) -> String {
    folder_heading(folder).unwrap_or_else(|| path_display_name(folder))
}

/// Display name for an index page (`_目录.md`, `SUMMARY.md`): its leading
/// heading if non-empty, else its parent folder's display name. Returns `None`
/// for non-index files or when neither a heading nor a parent folder name exists.
pub fn index_page_name(path: &Path, heading: Option<&str>) -> Option<String> {
    if !path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(crate::treeops::is_index_name)
    {
        return None;
    }
    if let Some(h) = heading.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_string());
    }
    path.parent()
        .map(path_display_name)
        .filter(|s| !s.trim().is_empty())
}

/// Display name for an index page on disk, reading its leading heading in
/// bounded steps via [`file_leading_heading`]. Returns `None` for non-index
/// files or when neither a heading nor a parent folder name exists.
pub fn index_page_label(path: &Path) -> Option<String> {
    if !path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(crate::treeops::is_index_name)
    {
        return None;
    }
    let h = file_leading_heading(path);
    index_page_name(path, h.as_deref())
}

/// The folder on disk behind [`linked_folder`], with the link's own name for it.
fn linked_folder_dir_in(
    folders: &mut crate::treeops::Listings,
    base: &Path,
    href: &str,
) -> FolderMatch<(PathBuf, String)> {
    let Some(target) = crate::index_list::link_folder(href) else {
        return FolderMatch::None;
    };
    let dir = match resolve_path_on_disk_in(folders, Some(base), &base.join(target.rel_path())) {
        FolderMatch::One(dir) => dir,
        FolderMatch::None => return FolderMatch::None,
        FolderMatch::Ambiguous => return FolderMatch::Ambiguous,
        FolderMatch::Unreadable => return FolderMatch::Unreadable,
    };
    let Ok(meta) = fs::symlink_metadata(&dir) else {
        return FolderMatch::None;
    };
    if link(&meta) || !meta.is_dir() {
        return FolderMatch::None;
    }
    if let Some(idx_name) = crate::index_list::explicit_folder_index_name(href) {
        match resolve_path_on_disk_in(folders, Some(base), &dir.join(&idx_name)) {
            FolderMatch::Ambiguous => return FolderMatch::Ambiguous,
            FolderMatch::Unreadable => return FolderMatch::Unreadable,
            FolderMatch::One(_) | FolderMatch::None => {}
        }
    }
    let fallback = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| target.name().to_string());
    FolderMatch::One((dir, fallback))
}

/// The folder a local link on an index page in `base` points to, at any
/// depth ([`crate::index_list::link_folder`]), when it is a folder on disk
/// inside `base`: its path and display name ([`folder_label`]).
pub fn linked_folder(base: &Path, href: &str) -> Option<(PathBuf, String)> {
    let (dir, fallback) = linked_folder_dir_in(&mut crate::treeops::Listings::default(), base, href).one()?;
    let name = folder_heading(&dir).unwrap_or(fallback);
    Some((dir, name))
}

/// Like [`linked_folder`], also returning the folder's page count from the
/// same read of its index file.
pub fn linked_folder_with_count(base: &Path, href: &str) -> Option<(PathBuf, String, Option<usize>)> {
    linked_folder_with_count_in(&mut crate::treeops::Listings::default(), base, href).one()
}

/// Like [`linked_folder_with_count`], reusing `folders` and preserving
/// `FolderMatch::Ambiguous`.
pub fn linked_folder_with_count_in(
    folders: &mut crate::treeops::Listings,
    base: &Path,
    href: &str,
) -> FolderMatch<(PathBuf, String, Option<usize>)> {
    linked_folder_dir_in(folders, base, href).map(|(dir, fallback)| {
        let (page_count, heading) = folder_meta_in(folders, &dir, true);
        (dir, heading.unwrap_or(fallback), page_count)
    })
}

/// A child folder's index file larger than this is not read whole while its
/// parent is listed: the listing reads its heading only and leaves its page
/// count to when the folder itself is opened.
pub const LARGE_INDEX_BYTES: u64 = 64 * 1024;

/// A folder's index file name and how many of its entries are missing, as
/// the tree shows on the folder's row while it is closed. A large index
/// ([`LARGE_INDEX_BYTES`]) is not scanned here: its missing entries are
/// counted when the folder itself is listed, on opening it.
pub fn probe_folder_index(folder: &Path) -> Option<(String, usize)> {
    probe_folder_index_links(folder).map(|(badge, _)| badge)
}

/// [`probe_folder_index`] with the entries its badge checked ([`index_links`]).
pub fn probe_folder_index_links(folder: &Path) -> Option<((String, usize), Vec<IndexLink>)> {
    probe_folder_with_heading(folder).map(|(badge, _, links)| (badge, links))
}

/// The same reading supplies a folded folder's badge and its display name.
pub fn probe_folder_with_heading(folder: &Path) -> Option<((String, usize), Option<String>, Vec<IndexLink>)> {
    let ((_, heading, index), links) =
        child_folder_meta(&mut crate::treeops::Listings::default(), folder, false);
    Some((index?, heading, links))
}

/// A child folder's row as its parent's listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderRowMeta {
    /// Its page count, when the parent's index lists it (`listed`).
    pub page_count: Option<usize>,
    /// Its own index heading, else its name on disk.
    pub label: String,
    /// Its index file name and missing entries ([`probe_folder_index`]).
    pub index: Option<(String, usize)>,
}

/// A child folder's row as its parent's listing shows it, from one read of
/// its index file: its page count (when the parent's index lists it:
/// `listed`), its label and its index badge.
pub fn folder_row_meta(folder: &Path, listed: bool) -> FolderRowMeta {
    let ((page_count, heading, index), _) = child_folder_meta(&mut crate::treeops::Listings::default(), folder, listed);
    FolderRowMeta { page_count, label: heading.unwrap_or_else(|| path_display_name(folder)), index }
}

pub(crate) fn index_start_heading(text: &str) -> Option<String> {
    if text.len() <= META_READ_MAX_BYTES as usize {
        return heading(text);
    }
    heading(&text[..text.floor_char_boundary(META_READ_MAX_BYTES as usize)])
}

/// A child folder's page count, heading and badge, and the entries the badge checked.
type ChildMeta = ((Option<usize>, Option<String>, Option<(String, usize)>), Vec<IndexLink>);

/// One read of a child folder's index for its row (#T319): the page count
/// (with `count`) and the heading, and the badge [`probe_folder_index`] gives
/// with its entries. An index over [`LARGE_INDEX_BYTES`] gives its heading only.
fn child_folder_meta(folders: &mut crate::treeops::Listings, folder: &Path, count: bool) -> ChildMeta {
    let mut links = Vec::new();
    let meta = child_folder_row(folders, folder, count, &mut links);
    (meta, links)
}

fn child_folder_row(
    folders: &mut crate::treeops::Listings,
    folder: &Path,
    count: bool,
    links: &mut Vec<IndexLink>,
) -> (Option<usize>, Option<String>, Option<(String, usize)>) {
    let Ok(folder_meta) = fs::symlink_metadata(folder) else {
        return (None, None, None);
    };
    if link(&folder_meta) || !folder_meta.is_dir() {
        return (None, None, None);
    }
    // `find_index_file` gives only a real file, never a link.
    let Some(index_path) = crate::treeops::find_index_in(folders, folder) else {
        return (count.then(|| folder_item_count(folders, folder)).flatten(), None, None);
    };
    let Some(name) = index_path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
        return (None, None, None);
    };
    let small = fs::metadata(&index_path).is_ok_and(|m| m.len() <= LARGE_INDEX_BYTES);
    if !small {
        return (None, folders.index_heading(&index_path), Some((name, 0)));
    }
    // An unlisted folder's heading comes from the start of its index at any
    // size, as [`folder_heading`] reads it, so growing past the large size
    // keeps it (#T331); a listed one's from the whole small index.
    if let Some(page) = folders.index_page(&index_path, None) {
        let pages = count.then_some(page.entries.len());
        *links = index_links_in(folders, folder, &index_path, &page);
        let title = if count { heading(&page.source) } else { index_start_heading(&page.source) };
        (pages, title, Some((name, missing_links(links))))
    } else {
        let pages = count.then(|| folder_item_count(folders, folder)).flatten();
        (pages, None, Some((name, 0)))
    }
}

/// A folder's page count (with `count`, as [`folder_page_count`]) and its
/// display heading (as [`folder_heading`]), from one read of its index file.
pub fn folder_meta(folder: &Path, count: bool) -> (Option<usize>, Option<String>) {
    folder_meta_in(&mut crate::treeops::Listings::default(), folder, count)
}

/// Like [`folder_meta`], reusing `folders` for locating the folder's index file.
pub fn folder_meta_in(
    folders: &mut crate::treeops::Listings,
    folder: &Path,
    count: bool,
) -> (Option<usize>, Option<String>) {
    let Ok(folder_meta) = fs::symlink_metadata(folder) else {
        return (None, None);
    };
    if link(&folder_meta) || !folder_meta.is_dir() {
        return (None, None);
    }
    // `find_index_in` gives only a real file, never a link.
    if let Some(index_path) = crate::treeops::find_index_in(folders, folder) {
        if count {
            if let Some(scan) = folders.index_page(&index_path, None) {
                return (Some(scan.entries.len()), heading(&scan.source));
            }
        } else {
            return (None, folders.index_heading(&index_path));
        }
    }
    if !count {
        return (None, None);
    }
    (folder_item_count(folders, folder), None)
}

fn folder_item_count(folders: &mut crate::treeops::Listings, folder: &Path) -> Option<usize> {
    let mut count = 0usize;
    for item in folders.read_names(folder).ok()? {
        let name = item.to_string_lossy().into_owned();
        if hidden(&name) || is_index_name(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(folder.join(item)) else {
            continue;
        };
        if link(&meta) {
            continue;
        }
        if meta.is_dir() || (meta.is_file() && is_markdown_path(&name)) {
            count += 1;
        }
    }
    Some(count)
}

pub fn list(root: &Path, folder: &Path) -> io::Result<Vec<Entry>> {
    list_with_diffs(root, folder, false)
}

pub fn list_with_diffs(root: &Path, folder: &Path, other_formats: bool) -> io::Result<Vec<Entry>> {
    list_with_diffs_and_extras(root, folder, other_formats).map(|listing| listing.entries)
}

pub fn list_with_diffs_and_extras(
    root: &Path,
    folder: &Path,
    other_formats: bool,
) -> io::Result<FolderListing> {
    list_in(&mut crate::treeops::Listings::default(), root, folder, other_formats)
}

pub fn list_in(
    folders: &mut crate::treeops::Listings, root: &Path, folder: &Path, other_formats: bool,
) -> io::Result<FolderListing> {
    list_with_diffs_and_extras_with_meta(folders, root, folder, other_formats, |path| fs::symlink_metadata(path))
}

fn list_with_diffs_and_extras_with_meta(
    folders: &mut crate::treeops::Listings,
    root: &Path,
    folder: &Path,
    other_formats: bool,
    mut stat: impl FnMut(&Path) -> io::Result<fs::Metadata>,
) -> io::Result<FolderListing> {
    let relative = folder.strip_prefix(root).map_err(io::Error::other)?;
    let folder = resolve(root, relative)?;
    struct PendingItem {
        name: String,
        path: PathBuf,
        is_dir: bool,
        diff: bool,
        is_extra_note: bool,
    }
    let mut pending = Vec::new();
    let mut unreadable = Vec::new();
    for item in folders.read_names(&folder)? {
        let name = item.to_string_lossy().into_owned();
        let path = folder.join(item);
        if hidden(&name) { continue; }
        let meta = match stat(&path) {
            Ok(meta) => meta,
            // Deleted since the folder was read.
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                unreadable.push(UnreadableEntry { name, path, error: err.to_string() });
                continue;
            }
        };
        let is_dir = meta.is_dir();
        let is_file = meta.is_file();
        let is_md = is_file && note(&path);
        let diff = is_file && other_formats && crate::diffview::is_diff_name(&name);
        let is_extra_note = is_file && !is_md && !diff && is_markdown_path(&name);
        if link(&meta) || !(is_dir || is_md || diff || is_extra_note) {
            continue;
        }
        pending.push(PendingItem {
            name,
            path,
            is_dir,
            diff,
            is_extra_note,
        });
    }

    let files: Vec<&str> = pending.iter().filter(|p| !p.is_dir).map(|p| p.name.as_str()).collect();
    let index_name = find_index_name(&files).map(str::to_owned);
    let index = index_name.as_ref().and_then(|name| folders.index_page(&folder.join(name), None));
    let index_entries = index.as_ref().map_or(&[][..], |page| page.entries.as_slice());
    let names = FolderNames::new(pending.iter().map(|p| p.name.as_str()));
    let mut listed = vec![false; pending.len()];
    let mut with_excerpt = vec![false; pending.len()];
    for entry in index_entries {
        let Some(i) = entry.name.as_deref().and_then(|name| names.find(name)) else { continue };
        listed[i] = true;
        let folder = crate::index_list::folder_entry(&entry.href, |_| pending[i].is_dir);
        with_excerpt[i] |= !folder && entry.rest.trim().is_empty();
    }

    let mut entries = Vec::new();
    let mut extra_notes = Vec::new();
    let mut child_indexes = HashMap::new();
    let mut child_index_links = HashMap::new();
    let mut listed_folders = HashSet::new();
    for (item, (listed, with_excerpt)) in pending.into_iter().zip(listed.into_iter().zip(with_excerpt)) {
        let mut label = None;
        let mut excerpt = None;
        let mut page_count = None;
        if item.is_dir {
            // A folder's label is its own index's heading; `name` stays the disk name.
            // One read of its index, whole only when small (#T301), serves its
            // count, its label and the tree's badge for it (#T319).
            let (index, links);
            ((page_count, label, index), links) = child_folder_meta(folders, &item.path, listed);
            if let Some(index) = index {
                child_indexes.insert(item.path.clone(), index);
            }
            if !links.is_empty() {
                child_index_links.insert(item.path.clone(), links);
            }
            if listed {
                listed_folders.insert(item.path.clone());
            }
        } else if index_name.as_ref() == Some(&item.name) {
            label = index.as_ref().and_then(|page| heading(&page.source));
        } else if !item.diff {
            if let Ok((text, _)) = File::open(&item.path).and_then(|mut f| read_meta_prefix(&mut f))
            {
                label = heading(&text);
                if !is_index_name(&item.name) && with_excerpt {
                    let front = label.is_none().then(|| crate::treeops::front_title(&text)).flatten();
                    let ex_title = label
                        .as_deref()
                        .or(front.as_ref().map(|f| f.value.as_str()))
                        .unwrap_or(&item.name);
                    excerpt = Some(crate::index_list::note_excerpt(&text, ex_title));
                }
            }
        }
        let entry = Entry {
            label: label.unwrap_or_else(|| item.name.clone()),
            name: item.name,
            path: item.path,
            directory: item.is_dir,
            depth: 0,
            excerpt,
            page_count,
        };
        if item.is_extra_note {
            extra_notes.push(entry);
        } else {
            entries.push(entry);
        }
    }
    order_entries(&mut entries, index_name.as_deref().zip(index.as_ref()).map(|(name, _)| (name, index_entries)));
    extra_notes.sort_by(|a, b| name_order(&a.name, &b.name));
    Ok(FolderListing { index, index_name, entries, extra_notes, child_indexes, child_index_links, listed_folders, unreadable })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, directory: bool) -> Entry {
        Entry {
            path: name.into(),
            name: name.into(),
            label: name.into(),
            directory,
            depth: 0,
            excerpt: None,
            page_count: None,
        }
    }

    #[test]
    fn plain_folder_order_is_folders_first_and_numeric() {
        let mut rows = vec![entry("a10.md", false), entry("b", true), entry("a2.md", false)];
        order_entries(&mut rows, None);
        assert_eq!(rows.iter().map(|e| &*e.name).collect::<Vec<_>>(), ["b", "a2.md", "a10.md"]);
        assert!(hidden(".private") && hidden("node_modules") && note(Path::new("A.MD")));
        assert!(resolve(Path::new("."), Path::new("../outside")).is_err());
    }

    #[test]
    fn index_orders_each_child_once_and_preserves_nesting() {
        let mut rows = vec![entry("other", true), entry("SUMMARY.md", false), entry("A 1.md", false), entry("B.md", false)];
        let index = scan_index("- [B](b.md)\n  - [A](A%201.md)\n- [duplicate](B.md)\n- [external](../other)\n");
        order_entries(&mut rows, Some(("SUMMARY.md", &index.entries[..])));
        assert_eq!(rows.iter().map(|e| (&*e.name,e.depth)).collect::<Vec<_>>(),
            [("SUMMARY.md",0),("B.md",0),("A 1.md",1),("other",0)]);
    }

    #[test]
    fn title_is_the_leading_h1_after_front_matter() {
        assert_eq!(heading("\u{feff}---\ntitle: old\n---\n\n# A **bold** \x60name\x60\n").as_deref(), Some("A bold name"));
        assert_eq!(heading("Heading\n===\n").as_deref(), Some("Heading"));
        assert_eq!(heading("intro\n\n# Later\n"), None);
    }

    #[test]
    fn list_with_diffs_and_extras_captures_non_md_note_extensions() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-extras-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("_目录.md"), "- [Notes](Notes.markdown)\n- [Memo](Memo.txt)\n").unwrap();
        fs::write(dir.join("Notes.markdown"), "# Markdown Notes\n\nFirst sentence here.\n").unwrap();
        fs::write(dir.join("Memo.txt"), "Plain memo body.\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        assert_eq!(listing.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["_目录.md"]);
        assert_eq!(
            listing.extra_notes.iter().map(|e| (e.name.as_str(), e.label.as_str())).collect::<Vec<_>>(),
            vec![("Memo.txt", "Memo.txt"), ("Notes.markdown", "Markdown Notes")]
        );
        assert_eq!(listing.extra_notes[1].excerpt.as_deref(), Some("First sentence here."));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexed_folder_limits_excerpts_to_unannotated_listed_targets_and_4kb() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-excerpt-scope-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("_目录.md"),
            "- [Listed](Listed.md)\n- [Annotated](Annotated.md) (inline)\n- [Extra](Extra.markdown)\n- [Late](Late.md)\n",
        )
        .unwrap();
        fs::write(dir.join("Listed.md"), "# Listed\n\nVisible excerpt.\n").unwrap();
        fs::write(dir.join("Annotated.md"), "# Annotated\n\nShould not compute.\n").unwrap();
        fs::write(dir.join("Extra.markdown"), "# Extra\n\nExtra excerpt.\n").unwrap();
        fs::write(
            dir.join("Late.md"),
            format!("# Late\n\n{}\nBeyond 4KB.\n", " ".repeat(5000)),
        )
        .unwrap();
        fs::write(dir.join("Unlisted.md"), "# Unlisted\n\nIgnored excerpt.\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        let by_name: HashMap<&str, &Entry> = listing
            .entries
            .iter()
            .chain(listing.extra_notes.iter())
            .map(|e| (e.name.as_str(), e))
            .collect();
        assert_eq!(by_name["Listed.md"].excerpt.as_deref(), Some("Visible excerpt."));
        assert_eq!(by_name["Annotated.md"].excerpt, None);
        assert_eq!(by_name["Extra.markdown"].excerpt.as_deref(), Some("Extra excerpt."));
        assert_eq!(by_name["Late.md"].excerpt.as_deref(), Some(""));
        assert_eq!(by_name["Unlisted.md"].excerpt, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_page_count_seeds_listed_directories_without_opening_child_notes() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-pagecount-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("IndexedSub")).unwrap();
        fs::create_dir_all(dir.join("PlainSub").join("Nested")).unwrap();
        fs::create_dir_all(dir.join("UnlistedSub")).unwrap();
        fs::write(
            dir.join("_目录.md"),
            "- [IndexedSub](IndexedSub/)\n- [PlainSub](PlainSub/)\n",
        )
        .unwrap();
        fs::write(
            dir.join("IndexedSub").join("_目录.md"),
            "- [S1](S1.md)\n- [S2](S2.md)\n- [S3](S3.md)\n",
        )
        .unwrap();
        fs::write(dir.join("PlainSub").join("A.md"), "# A\n").unwrap();
        fs::write(dir.join("PlainSub").join("B.markdown"), "# B\n").unwrap();
        fs::write(dir.join("PlainSub").join("pic.png"), "png").unwrap();
        fs::write(dir.join("UnlistedSub").join("U.md"), "# U\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        let by_name: HashMap<&str, &Entry> =
            listing.entries.iter().map(|e| (e.name.as_str(), e)).collect();
        assert_eq!(by_name["IndexedSub"].page_count, Some(3));
        assert_eq!(by_name["PlainSub"].page_count, Some(3)); // A.md + B.markdown + Nested
        assert_eq!(by_name["UnlistedSub"].page_count, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_label_is_its_own_index_heading_not_the_parent_entry() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-foldername-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["b-titled", "a-plain", "c-blank", "d-unlisted"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        fs::write(
            dir.join("_目录.md"),
            "# Root\n\n- [Entry Text](b-titled/)\n- [Plain Entry](a-plain/)\n- [Blank Entry](c-blank/)\n",
        )
        .unwrap();
        fs::write(dir.join("b-titled").join("_目录.md"), "# Own Heading\n\n- [S](s.md)\n").unwrap();
        fs::write(dir.join("c-blank").join("README.md"), "#\n\n- [S](s.md)\n").unwrap();
        fs::write(dir.join("d-unlisted").join("SUMMARY.md"), "# Unlisted Heading\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        let dirs: Vec<(&str, &str)> = listing
            .entries
            .iter()
            .filter(|e| e.directory)
            .map(|e| (e.name.as_str(), e.label.as_str()))
            .collect();
        // Index order, then disk-name order; the label is the own heading or the disk name.
        assert_eq!(
            dirs,
            vec![
                ("b-titled", "Own Heading"),
                ("a-plain", "a-plain"),
                ("c-blank", "c-blank"),
                ("d-unlisted", "Unlisted Heading"),
            ]
        );
        assert_eq!(folder_heading(&dir.join("b-titled")).as_deref(), Some("Own Heading"));
        assert_eq!(folder_heading(&dir.join("a-plain")), None);
        assert_eq!(folder_page_count(&dir.join("b-titled")), Some(1));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_reads_a_large_child_index_for_its_heading_only() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-large-index-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("big")).unwrap();
        fs::create_dir_all(dir.join("small")).unwrap();
        fs::write(dir.join("_目录.md"), "- [Big](big/)\n- [Small](small/)\n").unwrap();
        let mut big = String::from("# Big Heading\n\n");
        let mut pages = 0;
        while (big.len() as u64) <= LARGE_INDEX_BYTES {
            big.push_str(&format!("- [Page {pages}](p{pages}.md)\n"));
            pages += 1;
        }
        fs::write(dir.join("big").join("_目录.md"), big).unwrap();
        fs::write(dir.join("small").join("SUMMARY.md"), "# Small\n\n- [A](a.md)\n- [B](b.md)\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        let meta: Vec<(&str, &str, Option<usize>)> = listing
            .entries
            .iter()
            .filter(|e| e.directory)
            .map(|e| (e.name.as_str(), e.label.as_str(), e.page_count))
            .collect();
        assert_eq!(meta, vec![("big", "Big Heading", None), ("small", "Small", Some(2))]);
        // The same read gives each badge as the tree's probe does (#T319): a
        // large index is not checked for missing entries.
        for sub in ["big", "small"] {
            let path = dir.join(sub);
            assert_eq!(listing.child_indexes.get(&path), probe_folder_index(&path).as_ref(), "{sub}");
        }
        assert_eq!(listing.child_indexes[&dir.join("small")], ("SUMMARY.md".to_string(), 2));
        assert_eq!(listing.listed_folders, HashSet::from([dir.join("big"), dir.join("small")]));
        // A row as the listing shows it; an index page asks for the exact count.
        let row = |sub: &str, listed| {
            let m = folder_row_meta(&dir.join(sub), listed);
            (m.page_count, m.label, m.index)
        };
        assert_eq!(row("big", true), (None, "Big Heading".to_string(), Some(("_目录.md".to_string(), 0))));
        assert_eq!(row("small", false), (None, "Small".to_string(), Some(("SUMMARY.md".to_string(), 2))));
        assert_eq!(row("small", true).0, Some(2));
        assert_eq!(folder_page_count(&dir.join("big")), Some(pages));
        assert_eq!(crate::treeops::find_index_file(&dir.join("small")), Some(dir.join("small").join("SUMMARY.md")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_links_are_the_entries_the_badge_checks() {
        // Each checked entry with where it points, whether that is there,
        // and the badge counting those that are not (#T335).
        let dir = std::env::temp_dir().join(format!("marklore-lib-index-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        fs::create_dir_all(sub.join("deep")).unwrap();
        fs::write(sub.join("a.md"), "# A\n").unwrap();
        let dir_name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let text = format!(
            "# Index\n\n- [A](sub/a.md)\n- [Gone](gone.md)\n- [Deep](sub/deep/)\n- [Up](../{dir_name}/sub/SUMMARY.md)\n- [Web](https://example.com)\n"
        );
        let index = dir.join("SUMMARY.md");
        fs::write(&index, &text).unwrap();
        let links = index_links(&dir, &index, &text);
        let missing = crate::treeops::missing_index_entries(&dir, &index, &text);
        assert_eq!(missing_links(&links), missing.len());
        let mut gone: Vec<PathBuf> = links.iter().filter(|l| l.present == Some(false)).map(|l| l.target.clone()).collect();
        let mut want: Vec<PathBuf> = missing.into_iter().map(|m| m.target).collect();
        gone.sort();
        want.sort();
        assert_eq!(gone, want);
        // A link to a folder further down is not an entry the badge checks.
        assert_eq!(links.len(), 3);
        assert!(links.iter().any(|l| crate::backlinks::same_path(&l.target, &sub.join("a.md")) && l.present == Some(true)));
        assert!(!links.iter().any(|l| crate::backlinks::same_path(&l.target, &sub.join("deep"))));
        assert!(links.iter().all(|l| l.key == crate::backlinks::path_key(&l.target)));
        assert!(links.iter().any(|l| crate::backlinks::same_path(&l.target, &sub.join("SUMMARY.md")) && l.present == Some(false)));
        // A listing and a probe give a child's entries with its badge.
        fs::write(sub.join("SUMMARY.md"), "- [A](a.md)\n- [B](b.md)\n").unwrap();
        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        let (badge, probed) = probe_folder_index_links(&sub).unwrap();
        assert_eq!(listing.child_indexes[&sub], badge);
        assert_eq!(listing.child_index_links[&sub], probed);
        assert_eq!(probed.iter().map(|l| (l.target.clone(), l.present)).collect::<Vec<_>>(),
            vec![(sub.join("a.md"), Some(true)), (sub.join("b.md"), Some(false))]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unlisted_folder_keeps_its_heading_window_as_its_index_grows() {
        // A heading after long front matter: an unlisted folder's row reads
        // the same start of its index at any size (#T331).
        let dir = std::env::temp_dir().join(format!("marklore-lib-heading-window-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        for (front, title) in [
            (100, "Sub Heading"),
            (5 * 1024, "Sub Heading"),
            (META_READ_MAX_BYTES as usize + 1024, "sub"),
        ] {
            let mut text = String::from("---\n");
            while text.len() < front {
                text.push_str("note: a line of front matter\n");
            }
            text.push_str("---\n\n# Sub Heading\n\n- [A](a.md)\n");
            fs::write(sub.join("SUMMARY.md"), &text).unwrap();
            let small = folder_row_meta(&sub, false).label;
            assert_eq!(small, folder_label(&sub), "{front}");
            let target_len = (text.len() as u64 + 4096).max(LARGE_INDEX_BYTES + 1);
            while (text.len() as u64) <= target_len {
                text.push_str("Body text that is not a list entry.\n");
            }
            fs::write(sub.join("SUMMARY.md"), &text).unwrap();
            assert_eq!(folder_row_meta(&sub, false).label, small, "{front}");
            assert_eq!(small, title, "{front}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_folder_names_a_folder_at_any_depth_by_its_own_heading() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-linked-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (b, c) = (dir.join("a").join("b"), dir.join("a").join("c"));
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&c).unwrap();
        fs::write(b.join("_目录.md"), "# Own Heading\n\n- [P](p.md)\n").unwrap();
        fs::write(dir.join("a").join("b.md"), "# B\n").unwrap();

        let titled = Some((b.clone(), "Own Heading".to_string()));
        assert_eq!(linked_folder(&dir, "a/b/_目录.md"), titled);
        assert_eq!(linked_folder(&dir, "<a/b/>"), titled);
        assert_eq!(linked_folder(&dir, "a/c"), Some((c.clone(), "c".to_string())));
        assert_eq!(
            linked_folder_with_count(&dir, "a/b/_目录.md"),
            Some((b.clone(), "Own Heading".to_string(), Some(1)))
        );
        assert_eq!(
            linked_folder_with_count(&dir, "a/c"),
            Some((c.clone(), "c".to_string(), Some(0)))
        );
        assert_eq!(folder_label(&c), "c");
        for none in ["a/missing/_目录.md", "a/b.md", "../a/b/", "https://example.com/a/b/"] {
            assert_eq!(linked_folder(&dir, none), None, "{none}");
            assert_eq!(linked_folder_with_count(&dir, none), None, "{none}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn directories_with_note_suffixes_stay_directories_not_extra_notes() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-dirtxt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Archive.txt")).unwrap();
        fs::create_dir_all(dir.join("Notes.markdown")).unwrap();
        fs::write(dir.join("Archive.txt").join("Inside.md"), "# Inside\n").unwrap();
        fs::write(dir.join("Memo.txt"), "# Memo\n").unwrap();

        let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "Archive.txt" && e.directory));
        assert!(listing
            .entries
            .iter()
            .any(|e| e.name == "Notes.markdown" && e.directory));
        assert!(!listing
            .extra_notes
            .iter()
            .any(|e| e.name == "Archive.txt" || e.name == "Notes.markdown"));
        assert!(listing
            .extra_notes
            .iter()
            .any(|e| e.name == "Memo.txt" && !e.directory));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_new_or_existing_refuses_appeared_file_when_overwrite_not_allowed() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-no-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("New.md");

        let (bk, id) =
            save_new_or_existing_note_with_identity(Some(&root), &target, "# Fresh\n", &backups, None)
                .unwrap();
        assert!(bk.is_none());
        assert!(id.is_some());
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Fresh\n");

        let err = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Overwrite Attempt\n",
            &backups,
            None,
        )
        .unwrap_err();
        assert!(err.contains("已存在"), "unexpected err: {err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Fresh\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_new_or_existing_overwrites_with_backup_when_allowed() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-overwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Existing.md");
        fs::write(&target, "# Before\n").unwrap();
        let expected_id = crate::treeops::path_identity(&target).unwrap();

        let (bk, id) = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# After\n",
            &backups,
            Some(&expected_id),
        )
        .unwrap();
        assert!(bk.as_ref().is_some_and(|p| p.is_file()));
        assert!(id.is_some());
        assert_eq!(fs::read_to_string(&target).unwrap(), "# After\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_new_note_publishes_atomically_without_leaving_temp_files() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-atomic-new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Atomic.md");

        let (bk, id) = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Atomic\n\nBody\n",
            &backups,
            None,
        )
        .unwrap();
        assert!(bk.is_none());
        assert!(id.is_some());
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Atomic\n\nBody\n");
        let entries: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(entries, vec!["Atomic.md".to_string()]);

        let err = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Second\n",
            &backups,
            None,
        )
        .unwrap_err();
        assert!(err.contains("已存在"), "unexpected err: {err}");
        let entries_after: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(entries_after, vec!["Atomic.md".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirmed_overwrite_replaces_directly_without_extra_staging_or_rewrite_when_identical() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-direct-overwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Target.md");
        fs::write(&target, "# Old\n").unwrap();
        let expected_id = crate::treeops::path_identity(&target).unwrap();

        let (bk_same, id_same) = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Old\n",
            &backups,
            Some(&expected_id),
        )
        .unwrap();
        assert!(bk_same.is_none());
        assert!(id_same.is_none());
        assert!(!backups.exists());

        let (bk, id) = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# New\n",
            &backups,
            Some(&expected_id),
        )
        .unwrap();
        assert!(bk.as_ref().is_some_and(|p| p.is_file()));
        assert!(id.is_some());
        assert_eq!(fs::read_to_string(&target).unwrap(), "# New\n");
        let entries: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(entries, vec!["Target.md".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn confirmed_overwrite_refuses_readonly_file_before_staging() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-readonly-overwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Readonly.md");
        fs::write(&target, "# Locked\n").unwrap();
        let expected_id = crate::treeops::path_identity(&target).unwrap();
        let mut perms = fs::metadata(&target).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&target, perms.clone()).unwrap();

        let err = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Updated\n",
            &backups,
            Some(&expected_id),
        )
        .unwrap_err();
        assert!(err.contains("只读"), "unexpected err: {err}");
        assert!(!backups.exists());
        let entries: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        assert_eq!(entries, vec!["Readonly.md".to_string()]);

        perms.set_readonly(false);
        let _ = fs::set_permissions(&target, perms);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_new_or_existing_refuses_file_when_picker_did_not_approve() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-unapproved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Appeared.md");
        fs::write(&target, "# Existing\n").unwrap();

        let err = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Draft\n",
            &backups,
            None,
        )
        .unwrap_err();
        assert!(err.contains("已存在"), "unexpected err: {err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Existing\n");
        assert!(!backups.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_new_or_existing_refuses_replaced_file_even_when_overwrite_was_approved() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-replaced-overwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Target.md");
        fs::write(&target, "# Original\n").unwrap();
        let approved_id = crate::treeops::path_identity(&target).unwrap();

        // File is replaced on disk after picker confirmed overwrite.
        fs::remove_file(&target).unwrap();
        fs::write(&target, "# Replacement\n").unwrap();

        let err = save_new_or_existing_note_with_identity(
            Some(&root),
            &target,
            "# Draft\n",
            &backups,
            Some(&approved_id),
        )
        .unwrap_err();
        assert!(err.contains("其他程序修改"), "unexpected err: {err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "# Replacement\n");
        assert!(!backups.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_as_overwrite_does_not_clobber_late_replacement() {
        let dir = std::env::temp_dir().join(format!("marklore-tw2-late-overwrite-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("Target.md");
        fs::write(&target, "# Original\n").unwrap();
        let approved_id = crate::treeops::path_identity(&target).unwrap();

        let mut replaced = false;
        let res = overwrite_existing_note_with_hook(
            &target,
            "Target.md",
            "# Draft\n",
            &backups,
            &approved_id,
            || {
                if fs::remove_file(&target).is_ok() {
                    fs::write(&target, "# Unapproved Replacement\n").unwrap();
                    replaced = true;
                }
            },
        );
        if replaced {
            let err = res.unwrap_err();
            assert!(err.contains("其他程序修改"), "unexpected err: {err}");
            assert_eq!(fs::read_to_string(&target).unwrap(), "# Unapproved Replacement\n");
        } else {
            // On Windows, FILE_SHARE_READ prevents unlinking or replacing the bound handle.
            res.unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), "# Draft\n");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_text_capped_accepts_up_to_limit_and_refuses_over_32_mb() {
        let dir = std::env::temp_dir().join(format!("marklore-cap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let small = dir.join("ok.md");
        fs::write(&small, "hello").unwrap();
        assert_eq!(read_text_capped_limit(&small, 5).unwrap(), "hello");
        let err = read_text_capped_limit(&small, 4).unwrap_err();
        assert!(err.to_string().contains("文件过大"), "unexpected err: {err}");

        let big = dir.join("big.md");
        {
            let f = File::create(&big).unwrap();
            f.set_len(MAX_NOTE_BYTES + 1).unwrap();
        }
        let big_err = read_text_capped(&big).unwrap_err();
        assert!(big_err.to_string().contains("文件过大"), "unexpected err: {big_err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_handles_verbatim_root_and_plain_path() {
        assert_eq!(
            relative_to_root(Path::new("//?/C:/Lib"), Path::new("C:/Lib/Sub/a.md")).unwrap(),
            PathBuf::from("Sub/a.md")
        );
        assert_eq!(
            relative_to_root(Path::new("C:/Lib"), Path::new("//?/C:/Lib/a.md")).unwrap(),
            PathBuf::from("a.md")
        );
        #[cfg(windows)]
        {
            assert_eq!(
                relative_to_root(Path::new(r"\\?\D:\Lib"), Path::new(r"D:\Lib\Sub\a.md")).unwrap(),
                PathBuf::from(r"Sub\a.md")
            );
            assert_eq!(
                relative_to_root(Path::new(r"D:\LIB"), Path::new(r"d:\lib\a.md")).unwrap(),
                PathBuf::from("a.md")
            );
        }

        let dir = std::env::temp_dir().join(format!("marklore-lib-relroot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("Lib");
        let sub = root.join("Sub");
        let backups = dir.join("backups");
        fs::create_dir_all(&sub).unwrap();
        let note = sub.join("a.md");
        fs::write(&note, "v1\n").unwrap();
        let canon_root = root.canonicalize().unwrap();
        let res = save_note_with_identity(Some(&canon_root), &note, "v1\n", "v2\n", &backups).unwrap();
        assert!(res.is_some());
        assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn save_standalone_note_at_a_long_unprefixed_windows_path() {
        use std::os::windows::ffi::OsStrExt;

        let dir = std::env::temp_dir().join(format!("marklore-lib-long-path-{}", std::process::id()));
        let dir = PathBuf::from(crate::paths::strip_verbatim_prefix(&dir.to_string_lossy()));
        let _ = fs::remove_dir_all(&dir);
        let part = "n".repeat(100);
        let folder = dir.join(&part).join(&part).join(&part);
        fs::create_dir_all(&folder).unwrap();
        let note = folder.join("Long.md");
        assert!(note.is_absolute());
        assert!(!note.to_string_lossy().starts_with(r"\\?\"));
        assert!(note.as_os_str().encode_wide().count() > 260);
        fs::write(&note, "original\n").unwrap();

        let baseline = read_text_capped(&note).unwrap();
        let saved = save_note_with_identity(None, &note, &baseline, "edited\n", &dir.join("backups"));
        assert!(saved.unwrap().is_some());
        assert_eq!(fs::read_to_string(&note).unwrap(), "edited\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_retries_transient_lock_and_never_leaves_partial_write() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("marklore-lib-lock-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let note_path = root.join("Note.md");
        fs::write(&note_path, "v1\n").unwrap();

        // Transient lock on rename (2 failures then succeeds).
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let res = save_note_with_identity_locked_with(
            Some(&root),
            &note_path,
            "v1\n",
            "v2\n",
            &backups,
            |from, to| {
                calls += 1;
                if calls <= 2 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
                } else {
                    fs::rename(from, to)
                }
            },
            |d| sleeps.push(d),
        )
        .unwrap();
        assert!(res.is_some());
        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![Duration::from_millis(50), Duration::from_millis(100)]);
        assert_eq!(fs::read_to_string(&note_path).unwrap(), "v2\n");
        let left: Vec<_> = fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);

        // Persistent lock stops after LOCK_RETRY_TRIES and leaves v2 intact without .tmp.
        calls = 0;
        sleeps.clear();
        let err = save_note_with_identity_locked_with(
            Some(&root),
            &note_path,
            "v2\n",
            "v3\n",
            &backups,
            |_, _| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "still locked"))
            },
            |d| sleeps.push(d),
        )
        .unwrap_err();
        assert!(err.contains("still locked"), "unexpected err: {err}");
        assert_eq!(calls, LOCK_RETRY_TRIES);
        assert_eq!(
            sleeps,
            vec![
                Duration::from_millis(50),
                Duration::from_millis(100),
                Duration::from_millis(200),
                Duration::from_millis(400),
            ]
        );
        assert_eq!(fs::read_to_string(&note_path).unwrap(), "v2\n");
        let left: Vec<_> = fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);

        // Non-lock error fails immediately on first attempt without sleeping.
        calls = 0;
        sleeps.clear();
        let err = save_note_with_identity_locked_with(
            Some(&root),
            &note_path,
            "v2\n",
            "v3\n",
            &backups,
            |_, _| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
            },
            |d| sleeps.push(d),
        )
        .unwrap_err();
        assert!(err.contains("gone"), "unexpected err: {err}");
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
        assert_eq!(fs::read_to_string(&note_path).unwrap(), "v2\n");

        let _ = fs::remove_dir_all(&dir);
    }

    /// A save whose rename is refused by a lock retries only while the note
    /// is still the one read: replaced meanwhile (same bytes, another file)
    /// or edited in place, it is left as the other program wrote it.
    #[test]
    fn save_note_rechecks_the_note_before_each_retry() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-retry-recheck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        let backups = dir.join("backups");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        let swap_in_new_file = |text: &str| {
            let other = root.join("other.tmp");
            fs::write(&other, text).unwrap();
            fs::rename(&other, &note).unwrap();
        };
        let edit_in_place = |text: &str| fs::write(&note, text).unwrap();
        let cases: [(&dyn Fn(&str), &str, bool); 3] = [
            (&swap_in_new_file, "v1\n", false),
            (&edit_in_place, "v1 edited\n", false),
            (&edit_in_place, "v1 edited\n", true),
        ];
        for (change, replacement, unsupported) in cases {
            fs::write(&note, "v1\n").unwrap();
            let mut calls = 0usize;
            let res = save_note_with_identity_typed_locked_with(
                Some(&root),
                &note,
                "v1\n",
                "v2\n",
                &backups,
                |from, to| {
                    calls += 1;
                    if calls == 1 {
                        Err(io::Error::new(io::ErrorKind::PermissionDenied, "sharing violation"))
                    } else {
                        fs::rename(from, to)
                    }
                },
                |_| change(replacement),
                |path| {
                    if unsupported {
                        Err(io::ErrorKind::Unsupported.into())
                    } else {
                        FileIdentity::try_from_path(path)
                    }
                },
            );
            assert!(matches!(res, Err(SaveNoteError::ExternalChange(_))), "unexpected: {res:?}");
            assert_eq!(calls, 1);
            assert_eq!(fs::read_to_string(&note).unwrap(), replacement);
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_falls_back_to_baseline_when_identity_is_unsupported() {
        let dir = std::env::temp_dir().join(format!("marklore-lib-unsupported-identity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        fs::write(&note, "v1\n").unwrap();
        let mut lookups = 0;
        let (backup, _) = save_note_with_identity_typed_locked_with(
            Some(&root),
            &note,
            "v1\n",
            "v2\n",
            &dir.join("backups"),
            |from, to| fs::rename(from, to),
            |_| panic!("an unsupported lookup should not cause a retry"),
            |_| {
                lookups += 1;
                Err(io::ErrorKind::Unsupported.into())
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(lookups, 1);
        assert_eq!(fs::read_to_string(backup).unwrap(), "v1\n");
        assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_retries_path_identity_errors_after_a_successful_read() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("marklore-lib-retry-identity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        for failures in [1, LOCK_RETRY_TRIES] {
            fs::write(&note, "v1\n").unwrap();
            let mut lookups = 0;
            let mut renames = 0;
            let mut waits = Vec::new();
            let result = save_note_with_identity_typed_locked_with(
                Some(&root),
                &note,
                "v1\n",
                "v2\n",
                &dir.join("backups"),
                |from, to| {
                    renames += 1;
                    fs::rename(from, to)
                },
                |wait| waits.push(wait),
                |path| {
                    lookups += 1;
                    if lookups <= failures {
                        Err(io::Error::new(io::ErrorKind::TimedOut, "pathname lookup timed out"))
                    } else {
                        FileIdentity::try_from_path(path)
                    }
                },
            );
            if failures == 1 {
                assert!(result.unwrap().is_some());
                assert_eq!(lookups, 2);
                assert_eq!(renames, 1);
                assert_eq!(waits, [Duration::from_millis(50)]);
                assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");
            } else {
                assert!(matches!(result, Err(SaveNoteError::Other(ref msg)) if msg == "pathname lookup timed out"));
                assert_eq!(lookups, LOCK_RETRY_TRIES);
                assert_eq!(renames, 0);
                assert_eq!(waits.len(), LOCK_RETRY_TRIES - 1);
                assert_eq!(fs::read_to_string(&note).unwrap(), "v1\n");
            }
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_note_starts_a_fresh_rename_budget_after_the_final_check() {
        use std::cell::Cell;

        let dir = std::env::temp_dir().join(format!("marklore-lib-fresh-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        fs::write(&note, "v1\n").unwrap();

        // The final check is blocked until 600 ms and the rename until 950 ms.
        let elapsed_ms = Cell::new(0);
        let mut checks = Vec::new();
        let mut renames = Vec::new();
        let result = save_note_with_identity_typed_locked_with(
            Some(&root),
            &note,
            "v1\n",
            "v2\n",
            &dir.join("backups"),
            |from, to| {
                renames.push(elapsed_ms.get());
                if elapsed_ms.get() < 950 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    fs::rename(from, to)
                }
            },
            |wait| elapsed_ms.set(elapsed_ms.get() + wait.as_millis()),
            |path| {
                checks.push(elapsed_ms.get());
                if elapsed_ms.get() < 600 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    FileIdentity::try_from_path(path)
                }
            },
        );
        assert!(result.unwrap().is_some());
        assert_eq!(checks, [0, 50, 150, 350, 750, 800, 900, 1100]);
        assert_eq!(renames, [750, 800, 900, 1100]);
        assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn save_note_accepts_creation_time_only_change_during_rename_backoff() {
        use std::fs::FileTimes;
        use std::os::windows::fs::FileTimesExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("marklore-lib-retry-born-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        fs::write(&note, "v1\n").unwrap();
        let original = FileIdentity::try_from_path(&note).unwrap().unwrap();
        let earlier = original.born.unwrap() - Duration::from_secs(120);
        let mut renames = 0;
        let result = save_note_with_identity_typed_locked_with(
            Some(&root),
            &note,
            "v1\n",
            "v2\n",
            &dir.join("backups"),
            |from, to| {
                renames += 1;
                if renames == 1 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    fs::rename(from, to)
                }
            },
            |_| {
                // Simulate a sync client restoring only the creation time.
                OpenOptions::new()
                    .write(true)
                    .open(&note)
                    .unwrap()
                    .set_times(FileTimes::new().set_created(earlier))
                    .unwrap();
                let current = FileIdentity::try_from_path(&note).unwrap().unwrap();
                assert_eq!(current.volume_or_dev, original.volume_or_dev);
                assert_eq!(current.file_id, original.file_id);
                assert_eq!(current.size, original.size);
                assert_eq!(current.modified, original.modified);
                assert_ne!(current.born, original.born);
                assert_eq!(fs::read_to_string(&note).unwrap(), "v1\n");
            },
            FileIdentity::try_from_path,
        );
        let (backup, _) = result.unwrap().unwrap();
        assert_eq!(renames, 2);
        assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");
        assert_eq!(fs::read_to_string(backup).unwrap(), "v1\n");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn save_note_accepts_mtime_only_change_during_rename_backoff() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("marklore-lib-retry-mtime-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(&root).unwrap();
        let note = root.join("Note.md");
        fs::write(&note, "v1\n").unwrap();
        let original_mtime = fs::metadata(&note).unwrap().modified().unwrap();
        let mut calls = 0;
        let (backup, _) = save_note_with_identity_typed_locked_with(
            Some(&root),
            &note,
            "v1\n",
            "v2\n",
            &dir.join("backups"),
            |from, to| {
                calls += 1;
                if calls == 1 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    fs::rename(from, to)
                }
            },
            |_| {
                OpenOptions::new()
                    .write(true)
                    .open(&note)
                    .unwrap()
                    .set_modified(original_mtime + Duration::from_secs(120))
                    .unwrap();
                assert_ne!(fs::metadata(&note).unwrap().modified().unwrap(), original_mtime);
            },
            FileIdentity::try_from_path,
        )
        .unwrap()
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(fs::read_to_string(&note).unwrap(), "v2\n");
        assert_eq!(fs::read_to_string(backup).unwrap(), "v1\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_existing_note_retries_transient_lock_on_open_without_partial_write() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("marklore-lib-ow-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let backups = dir.join("backups");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("Target.md");
        fs::write(&target, "before\n").unwrap();
        let id = crate::treeops::path_identity(&target).unwrap();

        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let (bk, _) = overwrite_existing_note_with_ops(
            &target,
            "Target.md",
            "after\n",
            &backups,
            &id,
            |p| {
                calls += 1;
                if calls <= 2 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "sharing"))
                } else {
                    open_existing_overwrite_target_raw(p)
                }
            },
            |d| sleeps.push(d),
            || {},
        )
        .unwrap();
        assert!(bk.is_some());
        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![Duration::from_millis(50), Duration::from_millis(100)]);
        assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");

        calls = 0;
        sleeps.clear();
        let _ = fs::remove_dir_all(&backups);
        let err = overwrite_existing_note_with_ops(
            &target,
            "Target.md",
            "never\n",
            &backups,
            &id,
            |_| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
            },
            |d| sleeps.push(d),
            || {},
        )
        .unwrap_err();
        assert!(err.contains("locked"), "unexpected err: {err}");
        assert_eq!(calls, LOCK_RETRY_TRIES);
        assert_eq!(sleeps.len(), LOCK_RETRY_TRIES - 1);
        assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");
        assert!(!backups.exists());

        calls = 0;
        sleeps.clear();
        let err = overwrite_existing_note_with_ops(
            &target,
            "Target.md",
            "never\n",
            &backups,
            &id,
            |_| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::InvalidInput, "bad"))
            },
            |d| sleeps.push(d),
            || {},
        )
        .unwrap_err();
        assert!(err.contains("bad"), "unexpected err: {err}");
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
        assert_eq!(fs::read_to_string(&target).unwrap(), "after\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_path_classification_and_read_note_accept_all_note_extensions() {
        for name in [
            "a.md",
            "A.MD",
            "memo.txt",
            "MEMO.TXT",
            "notes.markdown",
            "Notes.MarkDown",
            "alt.mdown",
            "short.mkd",
        ] {
            assert!(is_markdown_path(name), "expected note: {name}");
        }
        for name in ["pic.png", "main.rs", "data.json", "fix.diff", "fix.patch", "README", "a.md.bak"] {
            assert!(!is_markdown_path(name), "expected non-note: {name}");
        }

        let dir = std::env::temp_dir().join(format!("marklore-lib-nonmd-read-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("kb");
        fs::create_dir_all(root.join("sub")).unwrap();
        let canon_root = root.canonicalize().unwrap();

        for (rel, body) in [
            ("note.md", "# Md\n"),
            ("memo.txt", "Plain text\n"),
            ("notes.markdown", "# Markdown\n"),
            ("sub/alt.mdown", "# Mdown\n"),
            ("sub/short.mkd", "# Mkd\n"),
        ] {
            let p = root.join(rel);
            fs::write(&p, body).unwrap();
            assert_eq!(read_note(&canon_root, &p).unwrap(), body, "failed for {rel}");
        }

        for (rel, body) in [("other.rs", "fn main() {}\n"), ("patch.diff", "--- a\n"), (".hidden.txt", "x\n")] {
            let p = root.join(rel);
            fs::write(&p, body).unwrap();
            assert!(read_note(&canon_root, &p).is_err(), "should reject {rel}");
        }
        let outside = dir.join("outside.txt");
        fs::write(&outside, "outside\n").unwrap();
        assert!(read_note(&canon_root, &outside).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unc_paths_display_share_name_and_resolve_relative_to_root() {
        assert_eq!(path_display_name(Path::new(r"\\server\share")), "share");
        assert_eq!(path_display_name(Path::new(r"\\?\UNC\server\share")), "share");
        assert_eq!(path_display_name(Path::new("//?/unc/server/share")), "share");
        assert_eq!(path_display_name(Path::new(r"\\?\unc\server\share\docs")), "docs");

        let rel = relative_to_root(
            Path::new(r"\\server\share"),
            Path::new(r"\\?\unc\SERVER\Share\docs\note.md"),
        )
        .unwrap();
        assert_eq!(rel, PathBuf::from("docs").join("note.md"));

        let rel_fwd = relative_to_root(
            Path::new("//?/UNC/server/share"),
            Path::new(r"\\server\share\note.md"),
        )
        .unwrap();
        assert_eq!(rel_fwd, PathBuf::from("note.md"));

        let rel_sub = relative_to_root(
            Path::new(r"\\?\UNC\server\share\docs"),
            Path::new("//server/share/docs/sub/a.md"),
        )
        .unwrap();
        assert_eq!(rel_sub, PathBuf::from("sub").join("a.md"));

        assert!(
            relative_to_root(
                Path::new(r"\\server\share"),
                Path::new(r"\\server\other\note.md"),
            )
            .is_err()
        );
        assert!(
            relative_to_root(
                Path::new(r"\\server\share"),
                Path::new(r"\\server\share\..\secret.md"),
            )
            .is_err()
        );
    }

    /// Listing cost of a large library (#T301), run by hand:
    /// `cargo test --release -p marklore-core -- --ignored --nocapture listing_cost`.
    /// Times one listing of a folder with 2000 indexed subfolders as the tree
    /// does it (one read of each child index gives its row and its badge of
    /// missing entries, #T319); one child-index edit relisting its parent
    /// costs the same. Prints timings and asserts nothing about them.
    #[test]
    #[ignore]
    fn listing_cost() {
        use std::time::Instant;
        const FOLDERS: usize = 2000;
        // Folders whose index lists 3000 pages (8 of them on disk).
        let large: usize = std::env::var("MARKLORE_LISTING_LARGE").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        let dir = std::env::temp_dir().join(format!("marklore-lib-listing-cost-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut root_index = String::from("# Library\n\n");
        for f in 0..FOLDERS {
            let name = format!("f{f:04}");
            let sub = dir.join(&name);
            fs::create_dir_all(&sub).unwrap();
            root_index.push_str(&format!("- [Entry {f}]({name}/)\n"));
            let pages = if f < large { 3000 } else { 8 };
            let mut index = format!("# Folder {f}\n\n");
            for p in 0..pages {
                index.push_str(&format!("- [Page {p}](p{p:04}.md)\n"));
            }
            fs::write(sub.join("_目录.md"), index).unwrap();
            for p in 0..8 {
                fs::write(sub.join(format!("p{p:04}.md")), format!("# Page {p}\n\nBody.\n")).unwrap();
            }
        }
        fs::write(dir.join("_目录.md"), root_index).unwrap();
        let mut list_ms = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let listing = list_with_diffs_and_extras(&dir, &dir, false).unwrap();
            list_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            // Each child folder's badge came with the listing.
            assert_eq!(listing.child_indexes.len(), FOLDERS);
        }
        list_ms.sort_by(|a, b| a.total_cmp(b));
        let l = list_ms[list_ms.len() / 2];
        println!("listing_cost: {FOLDERS} folders ({large} with 3000-entry indexes): list with badges {l:.1} ms");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_leading_heading_reads_the_requested_index_directly() {
        let dir = std::env::temp_dir().join(format!("marklore-file-heading-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir_idx = dir.join("_目录.md");
        let summary = dir.join("SUMMARY.md");
        let empty = dir.join("empty.md");
        fs::write(&dir_idx, "# Dir Heading\n\n- [A](a.md)\n").unwrap();
        fs::write(&summary, "---\ntitle: Meta\n---\n\n# Summary Heading\n\n- [A](a.md)\n").unwrap();
        fs::write(&empty, "- [A](a.md)\n").unwrap();

        assert_eq!(file_leading_heading(&summary).as_deref(), Some("Summary Heading"));
        assert_eq!(file_leading_heading(&dir_idx).as_deref(), Some("Dir Heading"));
        assert_eq!(file_leading_heading(&empty), None);
        assert_eq!(file_leading_heading(&dir.join("missing.md")), None);
        assert_eq!(file_leading_heading(&dir), None);
        assert_eq!(leading_heading_in(Some(&dir), &summary).as_deref(), Some("Summary Heading"));
        assert_eq!(leading_heading_in(None, &summary).as_deref(), Some("Summary Heading"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn leading_heading_in_does_not_follow_a_folder_replaced_by_a_link() {
        let dir = std::env::temp_dir().join(format!("marklore-linked-heading-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (lib, outside) = (dir.join("lib"), dir.join("outside"));
        fs::create_dir_all(&lib).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("SUMMARY.md"), "# Outside\n").unwrap();
        std::os::unix::fs::symlink(&outside, lib.join("folder")).unwrap();
        let note = lib.join("folder").join("SUMMARY.md");
        assert_eq!(file_leading_heading(&note).as_deref(), Some("Outside"));
        assert_eq!(leading_heading_in(Some(&lib), &note), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn heading_and_fixed_head_validate_the_character_across_the_boundary() {
        let path = std::env::temp_dir().join(format!("marklore-head-{}.md", std::process::id()));
        let mut prefix = b"# Title\n\n".to_vec();
        prefix.resize(META_READ_BYTES as usize - 1, b' ');
        for (tail, valid) in [
            (&b"\xf0"[..], false),
            (b"\xf0\x9f", false),
            (b"\xf0\x9f\x98X", false),
            (b"\xf0\x9f\x98\x80", true),
        ] {
            fs::write(&path, [prefix.as_slice(), tail].concat()).unwrap();
            let head = read_text_head(&path, META_READ_BYTES);
            if valid {
                assert_eq!(head.unwrap().as_bytes(), prefix.as_slice());
                assert_eq!(file_leading_heading(&path).as_deref(), Some("Title"));
            } else {
                assert_eq!(head.unwrap_err().kind(), io::ErrorKind::InvalidData);
                assert_eq!(file_leading_heading(&path), None);
            }
        }
        let _ = fs::remove_file(path);
    }

    #[test]
    fn file_leading_heading_reads_past_4kib_frontmatter_in_bounded_steps() {
        let dir = std::env::temp_dir().join(format!("marklore-file-heading-long-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let make_front = |min_len: usize, title: &str| {
            let mut text = String::from("---\n");
            while text.len() < min_len {
                text.push_str("meta: a line of front matter\n");
            }
            text.push_str(&format!("---\n\n# {title}\n\n- [A](a.md)\n"));
            text
        };

        let fm_6k = dir.join("fm6k.md");
        fs::write(&fm_6k, make_front(6 * 1024, "Heading After 6K")).unwrap();
        assert_eq!(file_leading_heading(&fm_6k).as_deref(), Some("Heading After 6K"));

        let fm_20k = dir.join("fm20k.md");
        fs::write(&fm_20k, make_front(20 * 1024, "Heading After 20K")).unwrap();
        assert_eq!(file_leading_heading(&fm_20k).as_deref(), Some("Heading After 20K"));

        let fm_over = dir.join("fmover.md");
        fs::write(&fm_over, make_front(META_READ_MAX_BYTES as usize + 2048, "Too Far")).unwrap();
        assert_eq!(file_leading_heading(&fm_over), None);

        let large = dir.join("large.md");
        let mut text = String::from("# Early Heading\n\n");
        while text.len() < 128 * 1024 {
            text.push_str("Body text line for large file prefix check.\n");
        }
        fs::write(&large, &text).unwrap();
        let mut file = File::open(&large).unwrap();
        let (buf, truncated) = read_meta_prefix(&mut file).unwrap();
        assert_eq!(buf.len() as u64, META_READ_BYTES);
        assert!(truncated);
        assert_eq!(heading(&buf).as_deref(), Some("Early Heading"));
        assert_eq!(file_leading_heading(&large).as_deref(), Some("Early Heading"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_page_name_and_label_use_heading_then_folder() {
        let dir = std::env::temp_dir().join(format!("marklore-index-page-label-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let titled = dir.join("Titled");
        let plain_dir = dir.join("Plain");
        let md_folder = dir.join("notes.md");
        fs::create_dir_all(&titled).unwrap();
        fs::create_dir_all(&plain_dir).unwrap();
        fs::create_dir_all(&md_folder).unwrap();

        let titled_idx = titled.join("_目录.md");
        let plain_idx = plain_dir.join("_目录.md");
        let summary_idx = plain_dir.join("SUMMARY.md");
        let md_folder_idx = md_folder.join("_目录.md");
        fs::write(&titled_idx, "# Custom Title\n\n- [A](a.md)\n").unwrap();
        fs::write(&plain_idx, "- [A](a.md)\n").unwrap();
        fs::write(&summary_idx, "- [A](a.md)\n").unwrap();
        fs::write(&md_folder_idx, "- [A](a.md)\n").unwrap();

        assert_eq!(index_page_name(&titled_idx, Some("  Explicit  ")).as_deref(), Some("Explicit"));
        assert_eq!(index_page_name(&titled_idx, Some("   ")).as_deref(), Some("Titled"));
        assert_eq!(index_page_name(&titled_idx, None).as_deref(), Some("Titled"));
        #[cfg(windows)]
        assert_eq!(index_page_name(Path::new(r"\\?\UNC\srv\share\_目录.md"), None).as_deref(), Some("share"));
        assert_eq!(index_page_name(Path::new("_目录.md"), None), None);
        assert_eq!(index_page_name(Path::new("Guide/intro.md"), Some("Intro")), None);

        assert_eq!(index_page_label(&titled_idx).as_deref(), Some("Custom Title"));
        assert_eq!(index_page_label(&plain_idx).as_deref(), Some("Plain"));
        assert_eq!(index_page_label(&summary_idx).as_deref(), Some("Plain"));
        assert_eq!(index_page_label(&md_folder_idx).as_deref(), Some("notes.md"));
        assert_eq!(index_page_label(Path::new("Guide/intro.md")), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_metadata_is_reported_instead_of_silently_dropped() {
        let dir = std::env::temp_dir().join(format!("marklore-unreadable-meta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("kept.md");
        let blocked = dir.join("blocked.md");
        fs::write(&kept, "# Kept\n").unwrap();
        fs::write(&blocked, "# Blocked\n").unwrap();
        fs::write(dir.join("gone.md"), "# Gone\n").unwrap();

        let listing = list_with_diffs_and_extras_with_meta(&mut crate::treeops::Listings::default(), &dir, &dir, false, |path| {
            if path.file_name().and_then(|n| n.to_str()) == Some("blocked.md") {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
            } else if path.file_name().and_then(|n| n.to_str()) == Some("gone.md") {
                Err(io::ErrorKind::NotFound.into())
            } else {
                fs::symlink_metadata(path)
            }
        })
        .unwrap();

        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["kept.md"]);
        assert_eq!(listing.unreadable.len(), 1);
        assert_eq!(listing.unreadable[0].name, "blocked.md");
        assert!(listing.unreadable[0].error.contains("denied"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_order_leaves_front_matter_out_and_rules_in() {
        for (note, _, inner) in crate::properties::front_samples() {
            let mut rows = vec![entry("SUMMARY.md", false), entry("a.md", false), entry("in.md", false)];
            order_entries(&mut rows, Some(("SUMMARY.md", &scan_index(&note).entries[..])));
            assert_eq!(rows[1].name == "in.md", inner, "{note:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn save_note_does_not_follow_a_folder_replaced_by_a_link() {
        let dir = std::env::temp_dir().join(format!("marklore-save-symlink-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("Notes");
        let sub = root.join("Sub");
        let outside = dir.join("Outside");
        let backups = dir.join("backups");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let orig = "# Plan\n";
        fs::write(sub.join("Plan.md"), orig).unwrap();
        fs::write(outside.join("Plan.md"), orig).unwrap();
        fs::rename(&sub, root.join("Moved")).unwrap();
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        assert!(save_note(Some(&root), &sub.join("Plan.md"), orig, "changed\n", &backups).is_err());
        assert!(
            save_new_or_existing_note_with_identity(
                Some(&root),
                &sub.join("New.md"),
                "# New\n",
                &backups,
                None,
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(outside.join("Plan.md")).unwrap(), orig);
        assert_eq!(fs::read_to_string(root.join("Moved/Plan.md")).unwrap(), orig);
        assert!(!outside.join("New.md").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
