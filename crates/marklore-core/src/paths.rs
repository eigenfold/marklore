//! Shared path-prefix normalization across crates.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Strips Windows canonical `\\?\` / `\\?\UNC\` prefixes before a drive letter
/// or `UNC\` share so stored paths match Electron and compare identically with
/// canonicalized paths without corrupting volume/device paths.
pub fn strip_verbatim_prefix(p: &str) -> String {
    let b = p.as_bytes();
    if b.len() >= 4
        && matches!(b[0], b'\\' | b'/')
        && matches!(b[1], b'\\' | b'/')
        && b[2] == b'?'
        && matches!(b[3], b'\\' | b'/')
    {
        let rest = &p[4..];
        let rb = rest.as_bytes();
        if rb.len() >= 4 && rb[..3].eq_ignore_ascii_case(b"UNC") && matches!(rb[3], b'\\' | b'/') {
            let tail = &rest[4..];
            if !tail.is_empty() {
                let prefix = if b[0] == b'/' && b[1] == b'/' { "//" } else { r"\\" };
                return format!("{prefix}{tail}");
            }
            return p.to_string();
        }
        if rb.len() >= 3
            && rb[0].is_ascii_alphabetic()
            && rb[1] == b':'
            && matches!(rb[2], b'\\' | b'/')
        {
            return rest.to_string();
        }
    }
    p.to_string()
}

/// Strips a Windows verbatim prefix from a `Path` when it is valid UTF-8,
/// borrowing the input unchanged if no prefix is present.
pub fn strip_verbatim_path(path: &Path) -> Cow<'_, Path> {
    match path.to_str() {
        Some(s) => {
            let plain = strip_verbatim_prefix(s);
            if plain == s {
                Cow::Borrowed(path)
            } else {
                Cow::Owned(PathBuf::from(plain))
            }
        }
        None => Cow::Borrowed(path),
    }
}

/// Formats `path` for a user-visible message, stripping any Windows verbatim
/// prefix before a drive letter or `UNC\`.
pub fn display_path(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy())
}

/// `path` as a percent-encoded `file:` address without a verbatim prefix:
/// `file:///C:/…` for a drive, `file://server/share/…` for a network share.
/// None for a relative path, a device path and one that is not UTF-8.
pub fn file_url(path: &Path) -> Option<String> {
    let plain = strip_verbatim_prefix(path.to_str()?);
    let b = plain.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let share = plain.starts_with(r"\\") || plain.starts_with("//");
    let slashes = if drive || share { plain.replace('\\', "/") } else { plain };
    let host = slashes.strip_prefix("//").and_then(|rest| rest.split('/').next());
    if matches!(host, Some("?" | ".")) {
        return None;
    }
    let scheme = if drive {
        "file:///"
    } else if share {
        "file:"
    } else if slashes.starts_with('/') {
        "file://"
    } else {
        return None;
    };
    let encoded = crate::ctxanchor::js_encode_uri(&slashes).replace('#', "%23").replace('?', "%3F");
    Some(format!("{scheme}{encoded}"))
}

/// Adds Windows' extended-length prefix (`\\?\` or `\\?\UNC\`) to an absolute
/// UTF-16 path so Win32 APIs handle paths longer than 260 characters.
#[cfg(any(windows, test))]
pub(crate) fn win_extended_wide_from_abs(wide: &[u16]) -> Vec<u16> {
    const BS: u16 = b'\\' as u16;
    const SL: u16 = b'/' as u16;
    const Q: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;
    const COLON: u16 = b':' as u16;
    let is_sep = |c: u16| c == BS || c == SL;

    if wide.len() >= 4 && is_sep(wide[0]) && is_sep(wide[1]) && (wide[2] == Q || wide[2] == DOT) && is_sep(wide[3]) {
        if wide[0] == BS && wide[1] == BS && wide[3] == BS {
            return wide.to_vec();
        }
        return wide.iter().map(|&c| if c == SL { BS } else { c }).collect();
    }
    if wide.len() >= 3
        && u8::try_from(wide[0]).is_ok_and(|b| b.is_ascii_alphabetic())
        && wide[1] == COLON
        && is_sep(wide[2])
    {
        let mut out = Vec::with_capacity(wide.len() + 4);
        out.extend_from_slice(&[BS, BS, Q, BS]);
        out.extend(wide.iter().map(|&c| if c == SL { BS } else { c }));
        return out;
    }
    if wide.len() >= 3 && is_sep(wide[0]) && is_sep(wide[1]) && !is_sep(wide[2]) {
        let mut out = Vec::with_capacity(wide.len() + 6);
        out.extend_from_slice(&[BS, BS, Q, BS, b'U' as u16, b'N' as u16, b'C' as u16, BS]);
        out.extend(wide[2..].iter().map(|&c| if c == SL { BS } else { c }));
        return out;
    }
    wide.to_vec()
}

/// Resolves `path` to an absolute path and returns its extended-length UTF-16
/// spelling (without a trailing NUL) for Win32 APIs.
#[cfg(windows)]
pub(crate) fn win_extended_wide(path: &Path) -> std::io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(path)?;
    let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    Ok(win_extended_wide_from_abs(&wide))
}

/// `path` as the file system spells it, without a verbatim prefix: its
/// longest existing ancestor resolved by `canonicalize` (long names for 8.3
/// short ones such as `PROGRA~1`, the case on disk) and the rest
/// appended as written. Two spellings of one note compare equal this way
/// even when the note itself does not exist yet. None when nothing resolves,
/// the path steps up with `..`, or it is on a network share (resolving that
/// can wait on the network).
pub fn resolve_spelling(path: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let network = |prefix: Prefix<'_>| matches!(prefix, Prefix::UNC(..) | Prefix::VerbatimUNC(..));
    if path.components().any(|part| match part {
        Component::ParentDir => true,
        Component::Prefix(prefix) => network(prefix.kind()),
        _ => false,
    }) {
        return None;
    }
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            let mut out = strip_verbatim_path(&real).into_owned();
            out.extend(rest.iter().rev());
            return Some(out);
        }
        rest.push(at.file_name()?.to_os_string());
        at = at.parent()?;
    }
}

/// Normalized file path key. Strips Windows verbatim prefixes, unifies separators to
/// `/`, lexically folds `.` and `..` without crossing the root, drops trailing
/// `/` (except on roots `/`, `c:/`, `//server/share/`), and lowercases Windows
/// drive letters and UNC share roots.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathKey(String);

impl PathKey {
    /// Normalized key where `is_case_sensitive_dir` decides for each parent
    /// folder (passed with `/` separators, e.g. `"D:/"` or `"D:/Lib"`) whether
    /// child names keep their exact capitals (`true`) or fold with full Unicode
    /// lowercase (`false`).
    pub fn with_folder_case(raw: &str, mut is_case_sensitive_dir: impl FnMut(&str) -> bool) -> Self {
        let s = strip_verbatim_prefix(raw).replace('\\', "/");
        let b = s.as_bytes();
        let (root_key, root_raw, rooted, rest) = if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'/')
        {
            (s[..2].to_ascii_lowercase(), &s[..2], true, &s[2..])
        } else if let Some(after) = s.strip_prefix("//") {
            let mut segs = after.split('/');
            match (segs.next(), segs.next()) {
                (Some(srv), Some(sh)) if !srv.is_empty() && !sh.is_empty() => {
                    let end = 2 + srv.len() + 1 + sh.len();
                    (
                        format!("//{}/{}", srv.to_lowercase(), sh.to_lowercase()),
                        &s[..end],
                        true,
                        &s[end..],
                    )
                }
                _ => (String::new(), "", true, &s[1..]),
            }
        } else if let Some(after) = s.strip_prefix('/') {
            (String::new(), "", true, after)
        } else {
            (String::new(), "", false, s.as_str())
        };

        let mut parts: Vec<&str> = Vec::new();
        for part in rest.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if rooted {
                        parts.pop();
                    } else if parts.last().is_some_and(|last| *last != "..") {
                        parts.pop();
                    } else {
                        parts.push("..");
                    }
                }
                _ => parts.push(part),
            }
        }

        if parts.is_empty() {
            return Self(if !rooted {
                String::new()
            } else if root_key.is_empty() {
                "/".to_string()
            } else {
                format!("{root_key}/")
            });
        }

        let mut cur_dir = if !root_raw.is_empty() {
            format!("{root_raw}/")
        } else if rooted {
            "/".to_string()
        } else {
            ".".to_string()
        };
        let mut key = root_key;
        for (idx, part) in parts.into_iter().enumerate() {
            let cs = part == ".." || is_case_sensitive_dir(&cur_dir);
            if rooted || idx > 0 {
                key.push('/');
            }
            if cs {
                key.push_str(part);
            } else {
                key.push_str(&part.to_lowercase());
            }
            if cur_dir == "." {
                cur_dir.clear();
                cur_dir.push_str(part);
            } else if cur_dir.ends_with('/') {
                cur_dir.push_str(part);
            } else {
                cur_dir.push('/');
                cur_dir.push_str(part);
            }
        }
        Self(key)
    }

    /// Disk-aware normalized key (never call while drawing): expands existing
    /// local ancestors on disk (8.3 short names, real spelling) and folds case
    /// only in folders that do not tell capitals apart.
    pub fn for_disk(path: &Path) -> Self {
        let spelled = resolve_spelling_cleaned(path);
        let target = spelled.as_deref().unwrap_or(path);
        // A share is not asked: it may be gone, and the answer would be waited for.
        let network = on_network(&strip_verbatim_path(target));
        Self::with_folder_case(&target.to_string_lossy(), |dir| !network && dir_is_case_sensitive(Path::new(dir)))
    }

    /// The key of `path` as it is written: only the folders on its way are
    /// asked whether they tell capitals apart, those of a share too.
    pub(crate) fn as_spelled(path: &Path) -> Self {
        Self::with_folder_case(&path.to_string_lossy(), |dir| dir_is_case_sensitive(Path::new(dir)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `self` names `folder` itself or an entry inside `folder`
    /// (`c:/Box` never matches `c:/Boxes`).
    pub fn is_same_or_under(&self, folder: &Self) -> bool {
        if self == folder {
            return true;
        }
        if folder.0.is_empty() {
            return false;
        }
        if folder.0.ends_with('/') {
            self.0.starts_with(&folder.0)
        } else {
            self.0.strip_prefix(&folder.0).is_some_and(|rest| rest.starts_with('/'))
        }
    }
}

/// Whether `a` and `b` name the same file on disk, accounting for verbatim
/// prefixes, slashes, `.`/`..`, 8.3 short names, and non-ASCII letter case in
/// case-insensitive folders while keeping `Note.md` and `note.md` distinct in
/// folders that tell capitals apart. Do not call while drawing.
pub fn same_file_path(a: &Path, b: &Path) -> bool {
    !a.as_os_str().is_empty()
        && !b.as_os_str().is_empty()
        && PathKey::for_disk(a) == PathKey::for_disk(b)
}

/// Whether `path` names `folder` itself or lies inside `folder` on disk, under
/// the same folder case-sensitivity rules as [`same_file_path`]. Do not call
/// while drawing.
pub fn path_is_same_or_under(path: &Path, folder: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !folder.as_os_str().is_empty()
        && PathKey::for_disk(path).is_same_or_under(&PathKey::for_disk(folder))
}

fn resolve_spelling_cleaned(path: &Path) -> Option<PathBuf> {
    if let Some(spelled) = resolve_spelling(path) {
        return Some(spelled);
    }
    use std::path::{Component, Prefix};
    let stripped = strip_verbatim_path(path);
    let mut cleaned = PathBuf::new();
    let mut normal_depth = 0usize;
    for comp in stripped.components() {
        match comp {
            Component::Prefix(p) => {
                if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)) {
                    return None;
                }
                cleaned.push(comp.as_os_str());
            }
            Component::RootDir => cleaned.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    cleaned.pop();
                    normal_depth -= 1;
                } else if !cleaned.has_root() {
                    return None;
                }
            }
            Component::Normal(name) => {
                cleaned.push(name);
                normal_depth += 1;
            }
        }
    }
    resolve_spelling(&cleaned)
}

#[cfg(windows)]
fn dir_is_case_sensitive(dir: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, RawHandle},
    };
    #[repr(C)]
    struct IoStatusBlock {
        status: usize,
        information: usize,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(
            handle: RawHandle,
            io: *mut IoStatusBlock,
            info: *mut c_void,
            len: u32,
            class: u32,
        ) -> i32;
    }
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_CASE_SENSITIVE_INFORMATION: u32 = 71;
    const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 1;

    let Ok(wide) = win_extended_wide(dir) else {
        return false;
    };
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(std::ffi::OsString::from_wide(&wide))
    else {
        return false;
    };
    let mut io = IoStatusBlock { status: 0, information: 0 };
    let mut flags = 0u32;
    // SAFETY: `file` keeps the directory handle open for the call; `io` and `flags` match
    // `IO_STATUS_BLOCK` and `FILE_CASE_SENSITIVE_INFORMATION` (`u32` flags).
    let status = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut io,
            (&mut flags as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            FILE_CASE_SENSITIVE_INFORMATION,
        )
    };
    status >= 0 && (flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR) != 0
}

#[cfg(not(windows))]
fn dir_is_case_sensitive(_dir: &Path) -> bool {
    true
}

/// A folder on a local disk, opened one part at a time from the root of its
/// drive. Every part after the first is opened relative to the handle of the
/// folder before it and without following it ([`LocalDir::child`]), so a
/// folder renamed, or replaced by a link, after it was opened leads nowhere
/// else, and nothing on the network is touched before a path is refused. A
/// share, a device path and a mapped network drive are refused before any
/// part is opened, and so is, before anything in it is, a folder another file
/// system that is not on this computer is mounted on; `\\?\C:\` stands for
/// `C:\`. The folders above the one asked for are only passed through, so they
/// need not be readable.
#[derive(Debug)]
pub struct LocalDir {
    handle: std::fs::File,
    path: PathBuf,
    /// Reading its names would fetch some of them (`recalls_names`).
    recalls: bool,
    /// Where file systems that are not on this computer are mounted, as it was
    /// when the way here was begun ([`network_mounts`]).
    elsewhere: Arc<[PathBuf]>,
}

/// A name in a [`LocalDir`], opened.
#[derive(Debug)]
pub enum LocalChild {
    Folder(LocalDir),
    /// Anything else that is not a link: a file, a pipe, a device. With its
    /// metadata and its path, both asked of the handle.
    Other(std::fs::File, std::fs::Metadata, PathBuf),
}

/// What a name in a [`LocalDir`] is, as the listing tells it: nothing was
/// opened to learn it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalKind {
    Folder,
    File,
    /// What [`LocalDir::child`] refuses or no text is in: a link, a pipe, a
    /// cloud file that is not on this computer.
    Closed,
    /// The file system does not say.
    Unknown,
}

/// Where a path leads once every link on the way is followed.
#[derive(Debug, PartialEq, Eq)]
pub enum LocalPlace {
    /// The real path of what is there, on a local disk.
    Found(PathBuf),
    /// Off this computer: nothing there was touched, and no [`LocalDir`]
    /// opens it.
    Elsewhere,
}

/// The most links followed for one path before they count as a loop, as Linux
/// counts them.
const MAX_LINKS: usize = 40;

/// What a folder or file is opened for.
#[derive(Clone, Copy)]
enum Rights {
    /// Only to open names in it: a folder on the way to another one, which
    /// may be a folder this user cannot list. Opens folders alone.
    Pass,
    Read,
    /// Only to ask what and where it is.
    Look,
}

/// Why a name in a [`LocalDir`] did not open.
#[derive(Debug, PartialEq, Eq)]
pub enum LocalRefusal {
    /// The folder surely has no such name.
    Missing,
    /// Anything else: a link or junction, a cloud file that is not on this
    /// computer, a name that is not one part, or an open that failed. One
    /// answer for all of them, which tells nothing about what lies behind.
    Refused,
}

impl LocalDir {
    /// Opens the folder at the absolute `path`, its `.` and `..` taken as
    /// written (no link on the way can make them mean another folder). None
    /// when the path is refused, a part on the way is not a folder, or a part
    /// does not open.
    pub fn open(path: &Path) -> Option<Self> {
        let path = strip_verbatim_path(path);
        let (root, parts) = local_parts(&path)?;
        let elsewhere: Arc<[PathBuf]> = network_mounts().ok()?.into();
        let Some((last, above)) = parts.split_last() else {
            return Self::root(&root, Rights::Read, &elsewhere);
        };
        let mut dir = Self::root(&root, Rights::Pass, &elsewhere)?;
        for name in above {
            dir = dir.folder(name, Rights::Pass)?;
        }
        dir.folder(last, Rights::Read)
    }

    /// Every folder on the way to the absolute `path`, itself included, from
    /// the root of its drive: its path as the file system spells it, with the
    /// rest of `path` as written. What a path spelled otherwise (another
    /// letter case, an 8.3 short name) is matched by. Opened like
    /// [`Self::open`], so it ends at the first part that does not open.
    pub fn spellings(path: &Path) -> Vec<(PathBuf, PathBuf)> {
        let path = strip_verbatim_path(path);
        let mut found = Vec::new();
        let (Some((root, parts)), Ok(elsewhere)) = (local_parts(&path), network_mounts()) else {
            return found;
        };
        let mut dir = Self::root(&root, Rights::Pass, &elsewhere.into());
        for n in 0..=parts.len() {
            let Some(at) = dir else { break };
            found.push((at.path.clone(), parts[n..].iter().collect()));
            dir = parts.get(n).and_then(|name| at.folder(name, Rights::Pass));
        }
        found
    }

    /// Where the absolute `path` leads, a file or a folder: opened like
    /// [`Self::open`], but a link on the way is read and its target gone
    /// through the same way, so a target off this computer is told by its
    /// name. A `..` leads out of the folder a link before it led to, or to the
    /// folder another file system is mounted in; only Windows takes that of a
    /// path it is given as written. What is there is not read. None when there
    /// is nothing or it cannot be told.
    pub fn place(path: &Path) -> Option<LocalPlace> {
        Self::followed(path, &network_mounts().ok()?.into())
    }

    fn followed(path: &Path, elsewhere: &Arc<[PathBuf]>) -> Option<LocalPlace> {
        use std::path::Component;
        let path = strip_verbatim_path(path);
        if on_network(&path) {
            return Some(LocalPlace::Elsewhere);
        }
        // The steps of a path, last one first; None is a `..`.
        let steps = |path: &Path| -> Vec<Option<std::ffi::OsString>> {
            let step = |part: Component<'_>| match part {
                Component::Normal(name) => Some(Some(name.to_owned())),
                Component::ParentDir => Some(None),
                _ => None,
            };
            path.components().rev().filter_map(step).collect()
        };
        let (root, parts) = local_parts(&path)?;
        let written: PathBuf = parts.into_iter().collect();
        // The folders gone through, and the steps still ahead.
        let mut way = vec![Self::root(&root, Rights::Pass, elsewhere)?];
        let mut ahead = steps(if cfg!(windows) { written.as_path() } else { &*path });
        let mut links = 0;
        while let Some(step) = ahead.pop() {
            let Some(name) = step else {
                way.truncate((way.len() - 1).max(1));
                continue;
            };
            let dir = way.last()?;
            let named = dir.names_mount(&name);
            let link = if named { None } else { link_at(&dir.handle, &name).ok()? };
            if let Some(target) = link {
                links += 1;
                if links > MAX_LINKS {
                    return None;
                }
                let target = strip_verbatim_path(&target).into_owned();
                if on_network(&target) {
                    return Some(LocalPlace::Elsewhere);
                }
                if matches!(target.components().next(), Some(Component::Prefix(_))) {
                    way = vec![Self::root(&local_parts(&target)?.0, Rights::Pass, elsewhere)?];
                } else if target.has_root() {
                    way.truncate(1);
                }
                ahead.extend(steps(&target));
                continue;
            }
            if named || dir.mounted(&name).ok()? {
                match ahead.last() {
                    // Straight out again, to the folder it is mounted in.
                    Some(None) => {
                        ahead.pop();
                        continue;
                    }
                    // Only what is mounted there tells where its folders lie.
                    _ if ahead.contains(&None) => return None,
                    _ => return Some(LocalPlace::Elsewhere),
                }
            }
            if ahead.is_empty() {
                let last = open_at(&dir.handle, &name, Rights::Look).ok()?;
                let place = plain_opened(&last)?;
                let still = !last.metadata().ok()?.is_symlink() && dir.holds(&place);
                return still.then_some(LocalPlace::Found(place));
            }
            let next = dir.folder(&name, Rights::Pass)?;
            way.push(next);
        }
        Some(LocalPlace::Found(way.pop()?.path))
    }

    /// The root folder of a drive, or `/`.
    fn root(path: &Path, rights: Rights, elsewhere: &Arc<[PathBuf]>) -> Option<Self> {
        if elsewhere.iter().any(|at| at == path) {
            return None;
        }
        let handle = open_root(path, rights)?;
        let path = plain_opened(&handle)?;
        let meta = handle.metadata().ok()?;
        meta.is_dir().then(|| Self { handle, path, recalls: recalls_names(&meta), elsewhere: elsewhere.clone() })
    }

    fn folder(&self, name: &std::ffi::OsStr, rights: Rights) -> Option<Self> {
        match self.opened(name, rights) {
            Ok(LocalChild::Folder(dir)) => Some(dir),
            _ => None,
        }
    }

    /// The folder `name` in this one, by the rule of [`Self::child`] but only
    /// to go through: this user need not be able to list it.
    pub fn pass(&self, name: &std::ffi::OsStr) -> Option<Self> {
        self.folder(name, Rights::Pass)
    }

    /// The folder's path as the file system spells it now, asked of the
    /// handle when it was opened (as `canonicalize` spells it, without a
    /// verbatim prefix).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens `name`, one part, in this folder without following it. A link or
    /// junction is refused; on Windows a reparse point that is no link, such
    /// as a OneDrive folder or a file kept on this computer, opens, while a
    /// cloud file that is not on this computer is refused. Once this folder
    /// itself was moved, every name in it is refused, a missing one too.
    pub fn child(&self, name: &std::ffi::OsStr) -> Result<LocalChild, LocalRefusal> {
        self.opened(name, Rights::Read)
    }

    fn opened(&self, name: &std::ffi::OsStr, rights: Rights) -> Result<LocalChild, LocalRefusal> {
        let mut parts = Path::new(name).components();
        let one = matches!(parts.next(), Some(std::path::Component::Normal(part)) if part == name)
            && parts.next().is_none();
        if !one || (cfg!(windows) && name.to_string_lossy().contains(':')) {
            return Err(LocalRefusal::Refused);
        }
        let opened = self.mounted(name).and_then(|mounted| {
            if mounted { Err(LocalRefusal::Refused) } else { open_at(&self.handle, name, rights) }
        });
        let file = match opened {
            Err(LocalRefusal::Missing) if !self.in_place() => return Err(LocalRefusal::Refused),
            opened => opened?,
        };
        let meta = file.metadata().map_err(|_| LocalRefusal::Refused)?;
        if meta.file_type().is_symlink() || away(&meta) {
            return Err(LocalRefusal::Refused);
        }
        let path = plain_opened(&file).ok_or(LocalRefusal::Refused)?;
        if !self.holds(&path) {
            return Err(LocalRefusal::Refused);
        }
        Ok(if meta.is_dir() {
            LocalChild::Folder(LocalDir {
                handle: file,
                path,
                recalls: recalls_names(&meta),
                elsewhere: self.elsewhere.clone(),
            })
        } else {
            LocalChild::Other(file, meta, path)
        })
    }

    /// Whether `name`, spelled just so, is where a file system that is not on
    /// this computer is mounted in this folder. Nothing is opened to tell.
    fn names_mount(&self, name: &std::ffi::OsStr) -> bool {
        self.elsewhere.contains(&self.path.join(name))
    }

    /// Whether a file system that is not on this computer is mounted on `name`
    /// in this folder. Which names are one folder is for its volume to say (it
    /// may ignore letter case, or how an accent is written), so beside such a
    /// mount any other name is opened, as its place alone where the system has
    /// that, and asked for its real path. An error when it cannot be told.
    fn mounted(&self, name: &std::ffi::OsStr) -> Result<bool, LocalRefusal> {
        if self.names_mount(name) {
            return Ok(true);
        }
        if !self.elsewhere.iter().any(|at| at.parent() == Some(self.path.as_path())) {
            return Ok(false);
        }
        let looked = open_at(&self.handle, name, Rights::Look)?;
        let at = plain_opened(&looked).ok_or(LocalRefusal::Refused)?;
        Ok(self.elsewhere.contains(&at))
    }

    /// Whether `opened`, the real path of a name opened in this folder, is in
    /// it still and on this computer.
    fn holds(&self, opened: &Path) -> bool {
        opened.parent() == Some(self.path.as_path()) && !self.elsewhere.iter().any(|at| at == opened)
    }

    /// Whether the folder is still where it was opened.
    fn in_place(&self) -> bool {
        plain_opened(&self.handle).as_ref() == Some(&self.path)
    }

    /// Whether `name` may be in this folder: only a name surely missing is
    /// not, so a name that does not open still counts.
    pub fn has(&self, name: &str) -> bool {
        !matches!(self.child(std::ffi::OsStr::new(name)), Err(LocalRefusal::Missing))
    }

    /// The names in this folder and what each is, read from its handle. Not
    /// those of a folder that was moved, or that would fetch some from where
    /// the cloud keeps them.
    pub fn names(&self) -> std::io::Result<Vec<(std::ffi::OsString, LocalKind)>> {
        if self.recalls {
            return Err(std::io::Error::other("some of the folder is not on this computer"));
        }
        let names = names_in(&self.handle)?;
        if self.in_place() { Ok(names) } else { Err(std::io::ErrorKind::NotFound.into()) }
    }
}

/// The path `file` was opened as, without a verbatim prefix.
fn plain_opened(file: &std::fs::File) -> Option<PathBuf> {
    opened_path(file).ok().map(|path| strip_verbatim_path(&path).into_owned())
}

/// The drive or `/` that the absolute `path` starts at and the names below
/// it, its `.` and `..` taken as written. None for a path that is relative or
/// not on a local disk.
fn local_parts(path: &Path) -> Option<(PathBuf, Vec<&std::ffi::OsStr>)> {
    use std::path::Component;
    if !path.is_absolute() {
        return None;
    }
    let mut root = PathBuf::new();
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Prefix(prefix) if !local_prefix(prefix.kind()) => return None,
            Component::Prefix(_) | Component::RootDir => root.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(name) => parts.push(name),
        }
    }
    Some((root, parts))
}

/// Opening never follows the last name, waits for a pipe or takes a terminal.
/// A folder to pass through is opened as its place alone where the system has
/// that (Linux); elsewhere it must be readable.
#[cfg(unix)]
fn open_flags(rights: Rights) -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    let read = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY;
    let kind = match rights {
        Rights::Read => read,
        #[cfg(target_os = "linux")]
        Rights::Pass => OFlags::PATH | OFlags::DIRECTORY,
        #[cfg(not(target_os = "linux"))]
        Rights::Pass => OFlags::RDONLY | OFlags::DIRECTORY,
        #[cfg(target_os = "linux")]
        Rights::Look => OFlags::PATH,
        #[cfg(not(target_os = "linux"))]
        Rights::Look => read,
    };
    kind | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(unix)]
fn open_root(path: &Path, rights: Rights) -> Option<std::fs::File> {
    rustix::fs::open(path, open_flags(rights), rustix::fs::Mode::empty()).ok().map(std::fs::File::from)
}

/// Opens `name` in the folder `dir` without following it.
#[cfg(unix)]
fn open_at(dir: &std::fs::File, name: &std::ffi::OsStr, rights: Rights) -> Result<std::fs::File, LocalRefusal> {
    match rustix::fs::openat(dir, name, open_flags(rights), rustix::fs::Mode::empty()) {
        Ok(fd) => Ok(std::fs::File::from(fd)),
        Err(error) if error == rustix::io::Errno::NOENT => Err(LocalRefusal::Missing),
        Err(_) => Err(LocalRefusal::Refused),
    }
}

/// Where the link `name` in the folder `dir` leads, as it is written; None
/// when it is no link.
#[cfg(unix)]
fn link_at(dir: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    match rustix::fs::readlinkat(dir, name, Vec::<u8>::new()) {
        Ok(target) => Ok(Some(std::ffi::OsString::from_vec(target.into_bytes()).into())),
        Err(error) if error == rustix::io::Errno::INVAL => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The access an open asks for, of `<winnt.h>`. `CreateFileW` adds SYNCHRONIZE
/// and FILE_READ_ATTRIBUTES by itself; `NtCreateFile` has to be asked, and
/// refuses a synchronous open without the first.
#[cfg(windows)]
fn access(rights: Rights) -> u32 {
    const GENERIC_READ: u32 = 0x8000_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_TRAVERSE: u32 = 0x20;
    let kind = match rights {
        Rights::Read => GENERIC_READ,
        Rights::Pass => FILE_TRAVERSE,
        Rights::Look => 0,
    };
    kind | SYNCHRONIZE | FILE_READ_ATTRIBUTES
}

#[cfg(windows)]
fn open_root(path: &Path, rights: Rights) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Without it no folder opens.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .access_mode(access(rights))
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()
}

/// Opens `name` in the folder `dir` as `NtCreateFile` does relative to a
/// handle, the reparse point itself rather than where it leads, for
/// synchronous reading like `std::fs::File`. Letter case is ignored, as for
/// any Windows path.
#[cfg(windows)]
fn open_at(dir: &std::fs::File, name: &std::ffi::OsStr, rights: Rights) -> Result<std::fs::File, LocalRefusal> {
    use std::ffi::c_void;
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, RawHandle},
    };
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }
    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: RawHandle,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *const c_void,
        security_quality_of_service: *const c_void,
    }
    #[repr(C)]
    struct IoStatusBlock {
        status: usize,
        information: usize,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            handle: *mut RawHandle,
            access: u32,
            attributes: *const ObjectAttributes,
            io: *mut IoStatusBlock,
            allocation: *const i64,
            file_attributes: u32,
            share: u32,
            disposition: u32,
            options: u32,
            ea: *const c_void,
            ea_length: u32,
        ) -> i32;
    }
    // <winternl.h>, <ntstatus.h> and <winnt.h>.
    const FILE_SHARE_ALL: u32 = 7;
    const FILE_OPEN: u32 = 1;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
    let wide: Vec<u16> = name.encode_wide().collect();
    let bytes = u16::try_from(wide.len() * 2).map_err(|_| LocalRefusal::Refused)?;
    let object_name = UnicodeString { length: bytes, maximum_length: bytes, buffer: wide.as_ptr() };
    let attributes = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: dir.as_raw_handle(),
        object_name: &object_name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    };
    let folder = match rights {
        Rights::Pass => FILE_DIRECTORY_FILE,
        Rights::Read | Rights::Look => 0,
    };
    let mut handle: RawHandle = std::ptr::null_mut();
    let mut io = IoStatusBlock { status: 0, information: 0 };
    // SAFETY: Every pointer is to a value that outlives the call; `wide` holds the
    // name the UNICODE_STRING counts in bytes, and `dir` stays open.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access(rights),
            &attributes,
            &mut io,
            std::ptr::null(),
            0,
            FILE_SHARE_ALL,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | folder,
            std::ptr::null(),
            0,
        )
    };
    if status >= 0 {
        // SAFETY: A successful `NtCreateFile` returns a unique open handle owned by the caller.
        Ok(unsafe { std::fs::File::from_raw_handle(handle) })
    } else if status == STATUS_OBJECT_NAME_NOT_FOUND {
        Err(LocalRefusal::Missing)
    } else {
        Err(LocalRefusal::Refused)
    }
}

/// See the Unix version. Junctions are links too.
#[cfg(windows)]
fn link_at(dir: &std::fs::File, name: &std::ffi::OsStr) -> std::io::Result<Option<PathBuf>> {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: RawHandle,
            code: u32,
            input: *const c_void,
            input_size: u32,
            output: *mut c_void,
            output_size: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    // <winioctl.h> and MAXIMUM_REPARSE_DATA_BUFFER_SIZE of <winnt.h>.
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const MAX_REPARSE_DATA: usize = 16 * 1024;
    let link = open_at(dir, name, Rights::Look).map_err(|_| std::io::Error::other("the name does not open"))?;
    if !link.metadata()?.is_symlink() {
        return Ok(None);
    }
    let mut words = vec![0u64; MAX_REPARSE_DATA / 8];
    let mut returned = 0;
    // SAFETY: `words` is 8-byte aligned and its size is given in bytes; `link` stays open
    // and was opened for synchronous use, so no `OVERLAPPED` is needed.
    let done = unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            words.as_mut_ptr().cast(),
            (words.len() * 8) as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if done == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let data: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).take(returned as usize).collect();
    reparse_target(&data)
        .map(|target| Some(target.into()))
        .ok_or_else(|| std::io::Error::other("a link of an unknown kind"))
}

/// Where the `REPARSE_DATA_BUFFER` of `<ntifs.h>` of a symbolic link or a
/// junction leads: its substitute name, without the prefix of an NT path.
#[cfg(any(windows, test))]
fn reparse_target(data: &[u8]) -> Option<String> {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    // ReparseDataLength, which counts what follows the header it ends, then
    // SubstituteNameOffset and SubstituteNameLength, all in bytes.
    const DATA_LENGTH: usize = 4;
    const HEADER: usize = 8;
    const NAME_OFFSET: usize = 8;
    const NAME_LENGTH: usize = 10;
    let two = |at: usize| Some(u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]));
    // Where PathBuffer starts: a symbolic link has its flags before it.
    let names = match u32::from(two(0)?) | (u32::from(two(2)?) << 16) {
        IO_REPARSE_TAG_MOUNT_POINT => 16,
        IO_REPARSE_TAG_SYMLINK => 20,
        _ => return None,
    };
    let (offset, length) = (usize::from(two(NAME_OFFSET)?), usize::from(two(NAME_LENGTH)?));
    // Both count whole UTF-16 units.
    if offset % 2 != 0 || length % 2 != 0 {
        return None;
    }
    let told = data.get(..HEADER + usize::from(two(DATA_LENGTH)?))?;
    let name = told.get(names + offset..names + offset + length)?;
    let wide: Vec<u16> = name.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    let target = String::from_utf16(&wide).ok()?;
    Some(match target.strip_prefix(r"\??\") {
        Some(rest) => strip_verbatim_prefix(&format!(r"\\?\{rest}")),
        None => target,
    })
}

#[cfg(not(any(unix, windows)))]
fn link_at(_: &std::fs::File, _: &std::ffi::OsStr) -> std::io::Result<Option<PathBuf>> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "links cannot be read by handle here"))
}

#[cfg(not(any(unix, windows)))]
fn open_root(_: &Path, _: Rights) -> Option<std::fs::File> {
    None
}

#[cfg(not(any(unix, windows)))]
fn open_at(_: &std::fs::File, _: &std::ffi::OsStr, _: Rights) -> Result<std::fs::File, LocalRefusal> {
    Err(LocalRefusal::Refused)
}

/// FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS of `<winnt.h>`: reading a file, or the
/// names of a folder, fetches what is not on this computer.
#[cfg(any(windows, test))]
const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Whether opening what has these Windows attributes would fetch it from the
/// cloud, or reading it, for a file. A folder can be gone through without
/// reading its names, so what it holds on this computer stays open.
#[cfg(any(windows, test))]
fn away_by(attributes: u32, folder: bool) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x0004_0000;
    attributes & (OFFLINE | RECALL_ON_OPEN) != 0 || (!folder && attributes & RECALL_ON_DATA_ACCESS != 0)
}

#[cfg(windows)]
fn away(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    away_by(meta.file_attributes(), meta.is_dir())
}

#[cfg(not(windows))]
fn away(_: &std::fs::Metadata) -> bool {
    false
}

/// Whether reading the names of this folder would fetch some of them.
#[cfg(windows)]
fn recalls_names(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.is_dir() && meta.file_attributes() & RECALL_ON_DATA_ACCESS != 0
}

#[cfg(not(windows))]
fn recalls_names(_: &std::fs::Metadata) -> bool {
    false
}

/// What an entry of a Windows folder is, by its attributes and, for a reparse
/// point, its tag.
#[cfg(any(windows, test))]
fn listed_kind(attributes: u32, tag: u32) -> LocalKind {
    const DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    // Set in the tags of links and junctions, which lead to another name.
    const NAME_SURROGATE: u32 = 0x2000_0000;
    let folder = attributes & DIRECTORY != 0;
    if (attributes & REPARSE_POINT != 0 && tag & NAME_SURROGATE != 0) || away_by(attributes, folder) {
        LocalKind::Closed
    } else if folder {
        LocalKind::Folder
    } else {
        LocalKind::File
    }
}

#[cfg(unix)]
fn names_in(dir: &std::fs::File) -> std::io::Result<Vec<(std::ffi::OsString, LocalKind)>> {
    use std::os::unix::ffi::OsStrExt;
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        let kind = match entry.file_type() {
            rustix::fs::FileType::RegularFile => LocalKind::File,
            rustix::fs::FileType::Directory => LocalKind::Folder,
            rustix::fs::FileType::Unknown => LocalKind::Unknown,
            _ => LocalKind::Closed,
        };
        if name != b"." && name != b".." {
            names.push((std::ffi::OsStr::from_bytes(name).to_owned(), kind));
        }
    }
    Ok(names)
}

/// Reads the folder as `FILE_FULL_DIR_INFO` records of `<winbase.h>`.
#[cfg(windows)]
fn names_in(dir: &std::fs::File) -> std::io::Result<Vec<(std::ffi::OsString, LocalKind)>> {
    use std::os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, RawHandle},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(file: RawHandle, class: i32, info: *mut std::ffi::c_void, size: u32) -> i32;
    }
    const FILE_FULL_DIRECTORY_INFO: i32 = 14;
    const FILE_FULL_DIRECTORY_RESTART_INFO: i32 = 15;
    const ERROR_NO_MORE_FILES: i32 = 18;
    // NextEntryOffset, FileAttributes, FileNameLength in bytes, EaSize, which
    // holds the tag of a reparse point (MS-FSCC 2.4.14), and FileName.
    const NEXT: usize = 0;
    const ATTRIBUTES: usize = 56;
    const NAME_LENGTH: usize = 60;
    const EA_SIZE: usize = 64;
    const NAME: usize = 68;
    let damaged = || std::io::Error::other("a folder entry is cut short");
    let mut words = vec![0u64; 8192];
    let mut class = FILE_FULL_DIRECTORY_RESTART_INFO;
    let mut names = Vec::new();
    loop {
        // SAFETY: `dir` stays open; `words` is 8-byte aligned and its exact byte size is passed.
        let done = unsafe {
            GetFileInformationByHandleEx(dir.as_raw_handle(), class, words.as_mut_ptr().cast(), (words.len() * 8) as u32)
        };
        if done == 0 {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) { Ok(names) } else { Err(error) };
        }
        class = FILE_FULL_DIRECTORY_INFO;
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
        let word = |at: usize| -> std::io::Result<u32> {
            let four = bytes.get(at..at + 4).ok_or_else(damaged)?;
            Ok(u32::from_ne_bytes([four[0], four[1], four[2], four[3]]))
        };
        let mut at = 0;
        loop {
            let length = word(at + NAME_LENGTH)? as usize;
            let name = bytes.get(at + NAME..at + NAME + length).ok_or_else(damaged)?;
            let wide: Vec<u16> = name.chunks_exact(2).map(|pair| u16::from_ne_bytes([pair[0], pair[1]])).collect();
            let name = std::ffi::OsString::from_wide(&wide);
            if name != "." && name != ".." {
                names.push((name, listed_kind(word(at + ATTRIBUTES)?, word(at + EA_SIZE)?)));
            }
            match word(at + NEXT)? {
                0 => break,
                next => at += next as usize,
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn names_in(_: &std::fs::File) -> std::io::Result<Vec<(std::ffi::OsString, LocalKind)>> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "folders cannot be read by handle here"))
}

#[cfg(windows)]
const DRIVE_REMOTE: u32 = 4;

/// What kind of drive a letter is, asked of `GetDriveTypeW` without touching
/// the network. 0, unknown, for every other prefix.
#[cfg(windows)]
fn drive_type(prefix: std::path::Prefix<'_>) -> u32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let std::path::Prefix::Disk(letter) = prefix else {
        return 0;
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// Whether a drive is on this computer.
#[cfg(windows)]
fn local_prefix(prefix: std::path::Prefix<'_>) -> bool {
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    !matches!(drive_type(prefix), 0 | DRIVE_NO_ROOT_DIR | DRIVE_REMOTE)
}

/// Paths have no prefix outside Windows.
#[cfg(not(windows))]
fn local_prefix(_: std::path::Prefix<'_>) -> bool {
    false
}

/// Whether `path` is on a share or a mapped network drive, told by its prefix
/// alone. A drive that is not there now is neither local nor on the network.
#[cfg(windows)]
fn on_network(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            kind => drive_type(kind) == DRIVE_REMOTE,
        },
        _ => false,
    }
}

#[cfg(not(windows))]
fn on_network(_: &Path) -> bool {
    false
}

/// Where file systems that are not on this computer are mounted, as the
/// kernel's own table tells it: no file system is asked, so none waits for a
/// server that is gone.
#[cfg(target_os = "linux")]
fn network_mounts() -> std::io::Result<Vec<PathBuf>> {
    std::fs::read("/proc/self/mountinfo").map(|table| network_mounts_in(&table))
}

/// The mounts of the `mountinfo` of proc(5) that are not on this computer: a
/// network file system, one a program serves (FUSE), which tells nobody where
/// its files are, unless it has a disk (`fuseblk`), and a place where one of
/// them is mounted when it is entered (`autofs`). Of several mounted on one
/// place the last covers the others.
#[cfg(target_os = "linux")]
fn network_mounts_in(table: &[u8]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut mounts = std::collections::BTreeMap::new();
    for line in table.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let (Some(at), Some(kind)) = (fields.nth(4), fields.skip_while(|field| *field != b"-").nth(1)) else {
            continue;
        };
        let network = kind == b"fuse"
            || kind.starts_with(b"fuse.")
            || matches!(
                kind,
                b"9p" | b"afs" | b"autofs" | b"beegfs" | b"ceph" | b"cifs" | b"coda" | b"gpfs" | b"lustre" | b"ncpfs" | b"nfs"
                    | b"nfs4" | b"orangefs" | b"smb3" | b"smbfs"
            );
        mounts.insert(std::ffi::OsString::from_vec(unescaped(at)), network);
    }
    mounts.into_iter().filter(|(_, network)| *network).map(|(at, _)| at.into()).collect()
}

/// A field of `mountinfo`, in which a space, tab, line break and backslash
/// stand as a backslash and three octal digits.
#[cfg(target_os = "linux")]
fn unescaped(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut at = 0;
    while at < field.len() {
        match field[at..] {
            [b'\\', a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', ..] => {
                out.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                at += 4;
            }
            _ => {
                out.push(field[at]);
                at += 1;
            }
        }
    }
    out
}

/// See the Linux version. macOS marks each mount that is on this computer.
#[cfg(target_os = "macos")]
fn network_mounts() -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    // `struct statfs` of <sys/mount.h> with 64-bit inode numbers, which Intel
    // Macs give under a name of its own.
    #[repr(C)]
    struct StatFs {
        _sizes: [u64; 8],
        flags: u32,
        _subtype: u32,
        _kind: [u8; 16],
        mounted_on: [u8; 1024],
        _mounted_from: [u8; 1024],
        _rest: [u32; 8],
    }
    unsafe extern "C" {
        #[cfg_attr(target_arch = "x86_64", link_name = "getfsstat$INODE64")]
        fn getfsstat(buffer: *mut StatFs, size: i32, flags: i32) -> i32;
    }
    const MNT_NOWAIT: i32 = 2;
    const MNT_LOCAL: u32 = 0x1000;
    // The volume that `/Users` and other folders of `/` lie on, which a path
    // names with it or without.
    const DATA: &str = "/System/Volumes/Data";
    let mut room = 64;
    let mounts = loop {
        let mut mounts = Vec::<StatFs>::with_capacity(room);
        let Ok(buf_bytes) = i32::try_from(room.saturating_mul(std::mem::size_of::<StatFs>())) else {
            return Err(std::io::Error::other("too many mounts"));
        };
        // SAFETY: `mounts` has capacity for `room` `StatFs` records matching `buf_bytes`;
        // `MNT_NOWAIT` reads the kernel table without probing file systems.
        let count = unsafe {
            getfsstat(mounts.as_mut_ptr(), buf_bytes, MNT_NOWAIT)
        };
        let Ok(count) = usize::try_from(count) else {
            return Err(std::io::Error::last_os_error());
        };
        if count < room {
            // SAFETY: `getfsstat` returned `count < room` and initialized that many integer/byte-array `StatFs` records.
            unsafe { mounts.set_len(count) };
            break mounts;
        }
        room *= 2;
    };
    let mut network = Vec::new();
    for mount in mounts.iter().filter(|mount| mount.flags & MNT_LOCAL == 0) {
        let name = mount.mounted_on.split(|&b| b == 0).next().unwrap_or_default();
        let at = Path::new(std::ffi::OsStr::from_bytes(name));
        if let Ok(short) = at.strip_prefix(DATA) {
            network.push(Path::new("/").join(short));
        }
        network.push(at.to_owned());
    }
    Ok(network)
}

/// Windows tells a share by its path ([`on_network`]) and mounts nothing else
/// from the network; elsewhere no [`LocalDir`] opens.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn network_mounts() -> std::io::Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

/// The real path of the file `file` was opened as, asked of the handle: what a
/// reader checks before it reads, in case an ancestor or the file was swapped
/// for a symlink after its path was checked. Spelled as `canonicalize` spells
/// it.
#[cfg(target_os = "linux")]
pub fn opened_path(file: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// See the Linux version.
#[cfg(target_os = "macos")]
pub fn opened_path(file: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    // <sys/fcntl.h> and <sys/param.h>.
    const F_GETPATH: i32 = 50;
    const MAXPATHLEN: usize = 1024;
    let mut path = [0u8; MAXPATHLEN];
    // SAFETY: The borrowed descriptor stays open, and `F_GETPATH` writes at most
    // `MAXPATHLEN` bytes into `path`, the closing NUL included.
    if unsafe { fcntl(file.as_raw_fd(), F_GETPATH, path.as_mut_ptr()) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let len = path.iter().position(|&b| b == 0).ok_or_else(|| std::io::Error::other("unterminated path"))?;
    Ok(std::ffi::OsStr::from_bytes(&path[..len]).into())
}

/// See the Linux version.
#[cfg(windows)]
pub fn opened_path(file: &std::fs::File) -> std::io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: std::os::windows::io::RawHandle, path: *mut u16, len: u32, flags: u32,
        ) -> u32;
    }
    let mut path = vec![0; 512];
    loop {
        // SAFETY: The borrowed handle stays valid, and `path` has the reported capacity
        // in UTF-16 code units. Zero flags match `std::fs::canonicalize`.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0)
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < path.len() {
            return Ok(std::ffi::OsString::from_wide(&path[..len]).into());
        }
        path.resize(len + 1, 0);
    }
}

/// Where the handle cannot be asked, there is no answer: a reader refuses.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn opened_path(_: &std::fs::File) -> std::io::Result<PathBuf> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "the path of an open file cannot be asked here"))
}

/// The system temp folder as the app holds a library root it opened:
/// canonical, so long names rather than 8.3 short ones and, on Windows, the
/// `\\?\` form. Tests make their libraries here, so the paths they pass in
/// are spelled like the ones the code under test returns.
pub fn canonical_temp_dir() -> PathBuf {
    let dir = std::env::temp_dir();
    dir.canonicalize().unwrap_or(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_verbatim_prefix_keeps_unc_paths_absolute_across_cases_and_slashes() {
        for (raw, expected) in [
            (r"\\?\UNC\server\share", r"\\server\share"),
            (r"\\?\unc\server\share\docs\a.md", r"\\server\share\docs\a.md"),
            ("//?/UNC/server/share", "//server/share"),
            ("//?/unc/server/share/docs/a.md", "//server/share/docs/a.md"),
            (r"\\?/Unc/server/share/sub", r"\\server/share/sub"),
            (r"\\?\C:\Notes", r"C:\Notes"),
            ("//?/C:/Notes", "C:/Notes"),
        ] {
            let stripped = strip_verbatim_prefix(raw);
            assert_eq!(stripped, expected, "for {raw}");
            assert!(
                crate::excluded::is_absolute_path(&stripped),
                "expected absolute path for {stripped}"
            );
            assert_eq!(strip_verbatim_path(Path::new(raw)), Path::new(expected));
        }
        let plain = Path::new(r"C:\Notes\a.md");
        assert!(matches!(strip_verbatim_path(plain), Cow::Borrowed(p) if p == plain));
    }

    #[test]
    fn strip_verbatim_prefix_preserves_volume_and_non_drive_paths() {
        let volume_win = r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\notes\a.md";
        let volume_slash = "//?/Volume{0a1b2c3d-0000-0000-0000-100000000000}/notes/a.md";
        let globalroot = r"\\?\GLOBALROOT\Device\HarddiskVolume1\a.md";
        for raw in [volume_win, volume_slash, globalroot] {
            assert_eq!(strip_verbatim_prefix(raw), raw, "for {raw}");
            let p = Path::new(raw);
            assert!(matches!(strip_verbatim_path(p), Cow::Borrowed(out) if out == p), "for {raw}");
            assert!(crate::excluded::is_absolute_path(raw), "expected absolute path for {raw}");
        }
        for raw in [r"\\?\C:", r"\\?\UNC\"] {
            assert_eq!(strip_verbatim_prefix(raw), raw, "for {raw}");
            let p = Path::new(raw);
            assert!(matches!(strip_verbatim_path(p), Cow::Borrowed(out) if out == p), "for {raw}");
        }
    }

    #[test]
    fn display_path_strips_verbatim_prefix_for_messages() {
        assert_eq!(display_path(Path::new(r"\\?\D:\notes\a.md")), r"D:\notes\a.md");
        assert_eq!(display_path(Path::new(r"\\?\UNC\srv\share\a.md")), r"\\srv\share\a.md");
        let volume = r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\a.md";
        assert_eq!(display_path(Path::new(volume)), volume);
        assert_eq!(display_path(Path::new("/tmp/a.md")), "/tmp/a.md");
    }

    #[test]
    fn file_url_encodes_drive_share_and_unix_paths() {
        for (raw, expected) in [
            (r"C:\Notes\a b.png", Some("file:///C:/Notes/a%20b.png")),
            (r"\\?\C:\Notes\100%#1?.png", Some("file:///C:/Notes/100%25%231%3F.png")),
            (r"D:\笔记\图.png", Some("file:///D:/%E7%AC%94%E8%AE%B0/%E5%9B%BE.png")),
            (r"\\server\share\a b.png", Some("file://server/share/a%20b.png")),
            (r"\\?\UNC\server\share\图.png", Some("file://server/share/%E5%9B%BE.png")),
            ("/srv/notes/a b.png", Some("file:///srv/notes/a%20b.png")),
            (r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\a.png", None),
            (r"\\.\pipe\a.png", None),
            ("assets/a.png", None),
        ] {
            assert_eq!(file_url(Path::new(raw)).as_deref(), expected, "for {raw}");
        }
    }

    #[test]
    fn resolve_spelling_resolves_the_existing_part_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("marklore-paths-spelling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib")).unwrap();
        let real = strip_verbatim_path(&dir.canonicalize().unwrap()).into_owned();
        assert_eq!(resolve_spelling(&dir.join("Lib")), Some(real.join("Lib")));
        assert_eq!(
            resolve_spelling(&dir.join("Lib").join("New").join("a.md")),
            Some(real.join("Lib").join("New").join("a.md"))
        );
        assert_eq!(resolve_spelling(&dir.join("Missing").join("..").join("a.md")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opened_path_is_where_the_open_file_is_now() {
        let dir = std::env::temp_dir().join(format!("marklore-paths-opened-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let path = dir.join("a.png");
        std::fs::write(&path, b"x").unwrap();
        let detour = dir.join("sub").join("..").join("a.png");
        let file = std::fs::File::open(&detour).unwrap();
        assert_eq!(opened_path(&file).unwrap(), path.canonicalize().unwrap());
        // Asked of the handle, not of a path: the file moved, the answer follows it.
        let moved = dir.join("sub").join("b.png");
        std::fs::rename(&path, &moved).unwrap();
        assert_eq!(opened_path(&file).unwrap(), moved.canonicalize().unwrap());
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_dir_opens_one_part_at_a_time_and_refuses_the_rest() {
        use std::ffi::{OsStr, OsString};
        let dir = canonical_temp_dir().join(format!("marklore-paths-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib").join("Sub")).unwrap();
        std::fs::write(dir.join("Lib").join("a.png"), b"x").unwrap();
        let real = strip_verbatim_path(&dir).into_owned();
        let lib = LocalDir::open(&dir.join("Lib").join("..").join("Lib")).expect("a local folder opens");
        assert_eq!(lib.path(), real.join("Lib"));
        let mut names = lib.names().unwrap();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(names, vec![(OsString::from("Sub"), LocalKind::Folder), (OsString::from("a.png"), LocalKind::File)]);
        let file = lib.child(OsStr::new("a.png"));
        assert!(
            matches!(&file, Ok(LocalChild::Other(_, meta, at)) if meta.is_file() && *at == real.join("Lib").join("a.png")),
            "{file:?}"
        );
        assert!(matches!(lib.child(OsStr::new("Sub")), Ok(LocalChild::Folder(sub)) if sub.path() == real.join("Lib").join("Sub")));
        assert_eq!(lib.child(OsStr::new("b.png")).err(), Some(LocalRefusal::Missing));
        assert!(!lib.has("b.png") && lib.has("a.png") && lib.has("Sub"));
        for name in ["", ".", "..", "Sub/a.png"] {
            assert_eq!(lib.child(OsStr::new(name)).err(), Some(LocalRefusal::Refused), "{name}");
        }
        // Folders only, from an absolute path.
        assert!(LocalDir::open(&dir.join("Gone")).is_none());
        assert!(LocalDir::open(&dir.join("Lib").join("a.png")).is_none());
        assert!(LocalDir::open(Path::new("Lib")).is_none());
        // Names are looked up in the folder that was opened: once it moved,
        // nothing in it answers for the path it had.
        drop(file);
        std::fs::rename(dir.join("Lib"), dir.join("Moved")).unwrap();
        assert_eq!(lib.child(OsStr::new("a.png")).err(), Some(LocalRefusal::Refused));
        // Nor is a missing name told apart from one that is there.
        assert_eq!(lib.child(OsStr::new("b.png")).err(), Some(LocalRefusal::Refused));
        assert!(lib.names().is_err());
        drop(lib);
        assert!(LocalDir::open(&dir.join("Lib")).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("Moved"), dir.join("Link")).unwrap();
            let top = LocalDir::open(&dir).unwrap();
            assert_eq!(top.child(OsStr::new("Link")).err(), Some(LocalRefusal::Refused));
            assert!(top.has("Link"), "a link is no missing name");
            assert!(top.names().unwrap().contains(&("Link".into(), LocalKind::Closed)));
            assert!(LocalDir::open(&dir.join("Link")).is_none());
            assert!(LocalDir::open(&dir.join("Link").join("Sub")).is_none());
        }
        #[cfg(windows)]
        {
            for share in [r"\\server\share", r"\\?\UNC\server\share", r"\\.\pipe", r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\"] {
                assert!(LocalDir::open(Path::new(share)).is_none(), "{share}");
            }
            let verbatim = PathBuf::from(format!(r"\\?\{}", real.join("Moved").display()));
            assert_eq!(LocalDir::open(&verbatim).map(|moved| moved.path().to_owned()), Some(real.join("Moved")));
            let top = LocalDir::open(&dir).unwrap();
            assert_eq!(top.child(OsStr::new("Moved:stream")).err(), Some(LocalRefusal::Refused));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Told by the table of mounts, before the folder is entered.
    #[test]
    fn local_dir_refuses_a_folder_mounted_from_elsewhere() {
        use std::ffi::OsStr;
        let dir = canonical_temp_dir().join(format!("marklore-paths-mounted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib").join("Share").join("Sub")).unwrap();
        std::fs::create_dir(dir.join("Lib").join("Sub")).unwrap();
        let real = strip_verbatim_path(&dir).into_owned();
        let elsewhere: Arc<[PathBuf]> = vec![real.join("Lib").join("Share")].into();
        let lib = LocalDir { elsewhere: elsewhere.clone(), ..LocalDir::open(&dir.join("Lib")).unwrap() };
        assert_eq!(lib.child(OsStr::new("Share")).err(), Some(LocalRefusal::Refused));
        assert!(lib.pass(OsStr::new("Share")).is_none());
        // Asked about in every folder below the one opened first, too.
        let sub = lib.pass(OsStr::new("Sub")).unwrap();
        assert_eq!(sub.elsewhere, elsewhere);
        let place = |path: &[&str]| LocalDir::followed(&path.iter().fold(dir.clone(), |at, name| at.join(name)), &elsewhere);
        assert_eq!(place(&["Lib", "Share"]), Some(LocalPlace::Elsewhere));
        assert_eq!(place(&["Lib", "Share", "Sub"]), Some(LocalPlace::Elsewhere));
        assert_eq!(place(&["Lib", "Sub"]), Some(LocalPlace::Found(real.join("Lib").join("Sub"))));
        let root = real.ancestors().last().unwrap().to_owned();
        assert!(LocalDir::root(&root, Rights::Pass, &vec![root.clone()].into()).is_none());
        // Spelled otherwise than the mount it is that folder where the volume
        // says so, and there is no such name where it does not.
        let one = real.join("Lib").join("share").exists();
        let refusal = if one { LocalRefusal::Refused } else { LocalRefusal::Missing };
        assert_eq!(lib.child(OsStr::new("share")).err(), Some(refusal));
        assert!(lib.pass(OsStr::new("SHARE")).is_none());
        assert_eq!(place(&["Lib", "share"]), one.then_some(LocalPlace::Elsewhere));
        assert_eq!(place(&["Lib", "SHARE", "Sub"]), one.then_some(LocalPlace::Elsewhere));
        // A `..` straight out of the mount leads to the folder it is in.
        assert_eq!(place(&["Lib", "Share", ".."]), Some(LocalPlace::Found(real.join("Lib"))));
        assert_eq!(place(&["Lib", "Share", "..", "Sub"]), Some(LocalPlace::Found(real.join("Lib").join("Sub"))));
        assert_eq!(place(&["Lib", "Share", "..", "Share"]), Some(LocalPlace::Elsewhere));
        #[cfg(unix)]
        {
            // Out of a folder in it, only the server could tell.
            assert_eq!(place(&["Lib", "Share", "Sub", "..", "..", "Sub"]), None);
            std::os::unix::fs::symlink("Share/../Sub", real.join("Lib").join("Out")).unwrap();
            std::os::unix::fs::symlink("Share/Sub", real.join("Lib").join("In")).unwrap();
            assert_eq!(place(&["Lib", "Out"]), Some(LocalPlace::Found(real.join("Lib").join("Sub"))));
            assert_eq!(place(&["Lib", "In"]), Some(LocalPlace::Elsewhere));
        }
        // Another name that is not there is just missing.
        assert_eq!(lib.child(OsStr::new("Shared")).err(), Some(LocalRefusal::Missing));
        // Where the folder has both, they are two.
        #[cfg(target_os = "linux")]
        {
            std::fs::create_dir(real.join("Lib").join("share")).unwrap();
            assert!(matches!(lib.child(OsStr::new("share")), Ok(LocalChild::Folder(_))));
            assert!(lib.pass(OsStr::new("share")).is_some());
            assert_eq!(place(&["Lib", "share"]), Some(LocalPlace::Found(real.join("Lib").join("share"))));
            assert_eq!(place(&["Lib", "Share"]), Some(LocalPlace::Elsewhere));
        }
        drop((lib, sub));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whichever names the volume of the test takes for one, the mount is not
    /// opened by any of them, and every other name is just missing.
    #[test]
    fn a_name_is_the_mount_where_its_volume_says_so() {
        let dir = canonical_temp_dir().join(format!("marklore-paths-spelled-{}", std::process::id()));
        for (n, (mount, name, maybe)) in [
            ("Share", "sHARE", true),
            ("Caf\u{e9}", "CAFE\u{301}", true),
            ("Stra\u{df}e", "STRASSE", true),
            ("Stra\u{df}e", "Stra\u{1e9e}e", true),
            ("\u{17f}hare", "share", true),
            ("sha\u{200d}re", "share", true),
            ("笔记", "笔记", true),
            ("Share", "Shared", false),
            ("Cafe", "Caf\u{e9}", false),
            ("笔记", "筆記", false),
        ]
        .into_iter()
        .enumerate()
        {
            let lib = dir.join(n.to_string());
            let _ = std::fs::remove_dir_all(&lib);
            std::fs::create_dir_all(lib.join(mount).join("Sub")).unwrap();
            let elsewhere: Arc<[PathBuf]> = vec![LocalDir::open(&lib.join(mount)).unwrap().path().to_owned()].into();
            let one = lib.join(name).exists();
            assert!(maybe || !one, "{mount} {name}");
            let opened = LocalDir { elsewhere: elsewhere.clone(), ..LocalDir::open(&lib).unwrap() };
            let refusal = if one { LocalRefusal::Refused } else { LocalRefusal::Missing };
            assert_eq!(opened.child(name.as_ref()).err(), Some(refusal), "{mount} {name}");
            assert!(opened.pass(name.as_ref()).is_none(), "{mount} {name}");
            for path in [lib.join(name), lib.join(name).join("Sub")] {
                assert_eq!(LocalDir::followed(&path, &elsewhere), one.then_some(LocalPlace::Elsewhere), "{mount} {name}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The mount is told from its neighbour also where nobody may list them,
    /// and a link beside it is still followed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_is_told_from_its_neighbours_in_a_folder_that_cannot_be_listed() {
        use std::ffi::OsStr;
        use std::os::unix::fs::PermissionsExt;
        let dir = canonical_temp_dir().join(format!("marklore-paths-neighbours-{}", std::process::id()));
        let closed = dir.join("p");
        let mode = |mode| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(mode));
        let _ = mode(0o755);
        let _ = std::fs::remove_dir_all(&dir);
        for folder in ["p/Share", "p/share", "private"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        std::os::unix::fs::symlink("../private", closed.join("SHARE")).unwrap();
        let elsewhere: Arc<[PathBuf]> = vec![closed.join("Share")].into();
        mode(0o311).unwrap();
        let passed = LocalDir::open(&dir).unwrap().pass(OsStr::new("p")).unwrap();
        let passed = LocalDir { elsewhere: elsewhere.clone(), ..passed };
        let share = passed.child(OsStr::new("share"));
        let mount = passed.child(OsStr::new("Share"));
        let places = ["Share", "share", "SHARE", "shARE"].map(|name| LocalDir::followed(&closed.join(name), &elsewhere));
        mode(0o755).unwrap();
        assert!(matches!(&share, Ok(LocalChild::Folder(dir)) if dir.path() == closed.join("share")), "{share:?}");
        assert_eq!(mount.err(), Some(LocalRefusal::Refused));
        assert_eq!(
            places,
            [
                Some(LocalPlace::Elsewhere),
                Some(LocalPlace::Found(closed.join("share"))),
                Some(LocalPlace::Found(dir.join("private"))),
                None,
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn network_mounts_are_read_from_the_table_of_mounts() {
        let table = b"22 28 0:21 / /proc rw,nosuid shared:12 - proc proc rw\n\
            28 1 259:2 / / rw,relatime shared:1 - ext4 /dev/disk/by-path/pci-0000:00:1f.2 rw\n\
            40 28 0:45 / /mnt/my\\040notes rw - nfs4 server:/export rw,vers=4.2\n\
            41 28 0:46 / /mnt/cloud rw shared:30 master:2 - fuse.rclone remote: rw\n\
            42 28 8:17 / /media/usb rw - fuseblk /dev/sdb1 rw\n\
            43 28 0:47 / /srv/auto rw - autofs systemd-1 rw\n\
            44 43 8:33 / /srv/auto rw - ext4 /dev/sdc1 rw\n\
            45 28 0:48 / /srv/late rw - autofs systemd-1 rw\n";
        assert_eq!(network_mounts_in(table), ["/mnt/cloud", "/mnt/my notes", "/srv/late"].map(PathBuf::from));
        assert!(!network_mounts().unwrap().contains(&PathBuf::from("/proc")));
    }

    #[test]
    fn place_is_where_the_links_on_the_way_lead() {
        let dir = canonical_temp_dir().join(format!("marklore-paths-place-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib").join("Sub")).unwrap();
        std::fs::write(dir.join("Lib").join("a.md"), "x").unwrap();
        let real = strip_verbatim_path(&dir).into_owned();
        let found = |path: PathBuf| Some(LocalPlace::Found(path));
        assert_eq!(LocalDir::place(&dir.join("Lib").join("..").join("Lib").join("Sub")), found(real.join("Lib").join("Sub")));
        assert_eq!(LocalDir::place(&dir.join("Lib").join("a.md")), found(real.join("Lib").join("a.md")));
        let root = real.ancestors().last().unwrap();
        assert_eq!(LocalDir::place(root), found(root.to_owned()));
        for path in [dir.join("Gone"), dir.join("Lib").join("a.md").join("b"), PathBuf::from("Lib")] {
            assert_eq!(LocalDir::place(&path), None, "{}", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(real.join("Lib"), dir.join("Absolute")).unwrap();
            symlink("../Absolute/Sub/../a.md", dir.join("Lib").join("Relative")).unwrap();
            symlink("Loop", dir.join("Loop")).unwrap();
            symlink("Gone", dir.join("Dangling")).unwrap();
            assert_eq!(LocalDir::place(&dir.join("Absolute").join("Sub")), found(real.join("Lib").join("Sub")));
            assert_eq!(LocalDir::place(&dir.join("Absolute").join("Relative")), found(real.join("Lib").join("a.md")));
            assert_eq!(LocalDir::place(&dir.join("Loop")), None);
            assert_eq!(LocalDir::place(&dir.join("Dangling")), None);
            // A `..` after a link leads out of where the link led.
            std::fs::create_dir(dir.join("Lib").join("Private")).unwrap();
            std::fs::create_dir(dir.join("Private")).unwrap();
            symlink("Lib/Sub", dir.join("Deep")).unwrap();
            assert_eq!(LocalDir::place(&dir.join("Deep").join("..").join("Private")), found(real.join("Lib").join("Private")));
            assert_eq!(LocalDir::place(&dir.join("Deep").join("..")), found(real.join("Lib")));
            assert_eq!(LocalDir::place(&dir.join("Lib").join("..").join("Private")), found(real.join("Private")));
            assert_eq!(LocalDir::place(&dir.join("Gone").join("..").join("Lib")), None);
        }
        #[cfg(windows)]
        {
            // Told by the name: nothing waits for a server.
            for share in [r"\\server\share\Notes", r"\\?\UNC\server\share\Notes"] {
                assert_eq!(LocalDir::place(Path::new(share)), Some(LocalPlace::Elsewhere), "{share}");
            }
            // Symbolic links need a right of their own, junctions do not.
            let junction = |link: &Path, target: &str| {
                let status = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).status();
                assert!(status.unwrap().success());
            };
            junction(&real.join("Junction"), &real.join("Lib").to_string_lossy());
            assert_eq!(LocalDir::place(&dir.join("Junction").join("Sub")), found(real.join("Lib").join("Sub")));
            assert_eq!(LocalDir::place(&dir.join("Junction")), found(real.join("Lib")));
            assert!(LocalDir::open(&dir.join("Junction")).is_none());
            let names = LocalDir::open(&dir).unwrap().names().unwrap();
            assert!(names.contains(&("Junction".into(), LocalKind::Closed)), "{names:?}");
            std::fs::rename(dir.join("Lib"), dir.join("Moved")).unwrap();
            assert_eq!(LocalDir::place(&dir.join("Junction")), None);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_target_of_a_windows_link_is_read_from_its_data() {
        let data = |tag: u32, name: &str| {
            let wide: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let mut data = tag.to_le_bytes().to_vec();
            data.extend([0; 4]);
            // The print name, `C:`, stands before the substitute name.
            for value in [4, wide.len() as u16, 0, 4] {
                data.extend(value.to_le_bytes());
            }
            if tag == 0xA000_000C {
                data.extend([0; 4]);
            }
            data.extend(b"C\0:\0");
            data.extend(wide);
            let length = (data.len() - 8) as u16;
            data[4..6].copy_from_slice(&length.to_le_bytes());
            data
        };
        for (tag, name, target) in [
            (0xA000_000C, r"\??\D:\Notes\Secret", r"D:\Notes\Secret"),
            (0xA000_0003, r"\??\D:\Notes\Secret", r"D:\Notes\Secret"),
            (0xA000_000C, r"\??\UNC\server\share\a", r"\\server\share\a"),
            (0xA000_000C, r"..\Other", r"..\Other"),
        ] {
            assert_eq!(reparse_target(&data(tag, name)).as_deref(), Some(target), "{name}");
        }
        let whole = data(0xA000_0003, r"\??\D:\Notes");
        assert_eq!(reparse_target(&whole[..whole.len() - 1]), None);
        // What lies behind the length the data tells is no part of it, and an
        // odd offset or length counts no UTF-16 units.
        let with = |at: usize, value: u16| {
            let mut data = whole.clone();
            data[at..at + 2].copy_from_slice(&value.to_le_bytes());
            data
        };
        let two = |at: usize| u16::from_le_bytes([whole[at], whole[at + 1]]);
        let (told, length) = (two(4), two(10));
        assert_eq!(reparse_target(&with(4, told)).as_deref(), Some(r"D:\Notes"));
        assert_eq!(reparse_target(&with(4, told - 2)), None);
        assert_eq!(reparse_target(&with(4, told + 2)), None);
        assert_eq!(reparse_target(&with(8, 3)), None);
        assert_eq!(reparse_target(&with(10, length - 1)), None);
        let padded = [whole.as_slice(), &[0; 6]].concat();
        assert_eq!(reparse_target(&padded).as_deref(), Some(r"D:\Notes"));
        assert_eq!(reparse_target(&data(0xA000_001D, "/mnt/d")), None);
        assert_eq!(reparse_target(&[]), None);
    }

    #[test]
    fn a_cloud_folder_is_gone_through_but_a_cloud_file_is_refused() {
        const FOLDER: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        // A OneDrive folder is a reparse point that is no link.
        const CLOUD: u32 = 0x9000_001A;
        assert!(!away_by(FOLDER | REPARSE | RECALL_ON_DATA_ACCESS, true));
        assert!(away_by(REPARSE | RECALL_ON_DATA_ACCESS, false));
        for elsewhere in [0x1000, 0x0004_0000] {
            assert!(away_by(FOLDER | elsewhere, true) && away_by(elsewhere, false));
        }
        assert_eq!(listed_kind(FOLDER | REPARSE | RECALL_ON_DATA_ACCESS, CLOUD), LocalKind::Folder);
        assert_eq!(listed_kind(REPARSE | RECALL_ON_DATA_ACCESS, CLOUD), LocalKind::Closed);
        assert_eq!(listed_kind(REPARSE, CLOUD), LocalKind::File);
        for link in [0xA000_0003, 0xA000_000C] {
            assert_eq!(listed_kind(FOLDER | REPARSE, link), LocalKind::Closed);
        }
        // Without a reparse point the field holds something else.
        assert_eq!(listed_kind(0x20, 0xA000_0003), LocalKind::File);
    }

    #[test]
    fn spellings_name_every_folder_on_the_way_with_the_rest() {
        let dir = canonical_temp_dir().join(format!("marklore-paths-spellings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib").join("Sub")).unwrap();
        let real = strip_verbatim_path(&dir).into_owned();
        let found = LocalDir::spellings(&dir.join("Lib").join("Sub").join("New.md"));
        assert_eq!(found.first().unwrap().0, real.ancestors().last().unwrap());
        assert_eq!(
            found[found.len() - 3..],
            [
                (real.clone(), Path::new("Lib").join("Sub").join("New.md")),
                (real.join("Lib"), Path::new("Sub").join("New.md")),
                (real.join("Lib").join("Sub"), PathBuf::from("New.md")),
            ]
        );
        #[cfg(windows)]
        {
            let upper = PathBuf::from(dir.join("Lib").to_string_lossy().to_ascii_uppercase());
            assert_eq!(LocalDir::spellings(&upper).last(), Some(&(real.join("Lib"), PathBuf::new())));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Told by the path alone: nothing is opened, so nothing waits for a server.
    #[test]
    fn local_parts_refuse_a_path_that_is_not_on_a_local_disk() {
        for path in ["Lib", "../Lib", ""] {
            assert_eq!(local_parts(Path::new(path)), None, "{path}");
        }
        #[cfg(unix)]
        assert_eq!(
            local_parts(Path::new("/a/./b/../c")),
            Some((PathBuf::from("/"), vec![std::ffi::OsStr::new("a"), std::ffi::OsStr::new("c")]))
        );
        #[cfg(windows)]
        for path in [r"\\server\share\a", r"\\?\UNC\server\share\a", r"\\.\pipe\a", r"C:a", r"\a"] {
            assert_eq!(local_parts(Path::new(path)), None, "{path}");
        }
    }

    /// A folder that can be passed through but not listed holds libraries like
    /// any other.
    #[cfg(target_os = "linux")]
    #[test]
    fn local_dir_opens_below_a_folder_that_cannot_be_listed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = canonical_temp_dir().join(format!("marklore-paths-unlisted-{}", std::process::id()));
        let closed = dir.join("closed");
        let mode = |mode| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(mode));
        let _ = mode(0o755);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(closed.join("Lib")).unwrap();
        mode(0o311).unwrap();
        let lib = LocalDir::open(&closed.join("Lib"));
        let place = LocalDir::place(&closed.join("Lib"));
        let passed = LocalDir::open(&dir).unwrap().pass(std::ffi::OsStr::new("closed"));
        mode(0o755).unwrap();
        assert_eq!(lib.expect("the library opens").path(), closed.join("Lib"));
        assert_eq!(place, Some(LocalPlace::Found(closed.join("Lib"))));
        assert_eq!(passed.expect("the folder is gone through").path(), closed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn win_extended_wide_adds_long_path_prefix_for_drive_and_unc() {
        let conv = |s: &str| {
            let wide: Vec<u16> = s.encode_utf16().collect();
            String::from_utf16(&win_extended_wide_from_abs(&wide)).unwrap()
        };
        assert_eq!(conv(r"C:\a\b"), r"\\?\C:\a\b");
        assert_eq!(conv("C:/a/b"), r"\\?\C:\a\b");
        let long_drive = format!(r"C:\{}\{}\note.md", "a".repeat(140), "b".repeat(140));
        assert!(long_drive.encode_utf16().count() > 260);
        assert_eq!(conv(&long_drive), format!(r"\\?\{long_drive}"));
        assert_eq!(conv(r"\\srv\share\a"), r"\\?\UNC\srv\share\a");
        assert_eq!(conv("//srv/share/a"), r"\\?\UNC\srv\share\a");
        assert_eq!(conv(r"\\?\C:\a"), r"\\?\C:\a");
        assert_eq!(conv(r"\\?\UNC\srv\share\a"), r"\\?\UNC\srv\share\a");
        let volume = r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\a";
        assert_eq!(conv(volume), volume);
        assert_eq!(conv(r"\\.\pipe\x"), r"\\.\pipe\x");
        assert_eq!(conv("//?/C:/a"), r"\\?\C:\a");
        assert_eq!(conv(r"rel\a"), r"rel\a");
    }
}
