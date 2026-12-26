//! Shared path-prefix normalization across crates.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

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

/// What [`local_entry`] found at a path.
#[derive(Debug)]
pub enum LocalEntry {
    /// It is there: its path as the file system spells it (as `canonicalize`
    /// does, without a verbatim prefix) and what it is.
    Found(PathBuf, std::fs::Metadata),
    /// Every folder on the way is there and the last part is not: its path,
    /// the folder spelled as for `Found`.
    Missing(PathBuf),
}

impl LocalEntry {
    pub fn path(&self) -> &Path {
        match self {
            Self::Found(path, _) | Self::Missing(path) => path,
        }
    }
}

/// Walks the absolute `path` one part at a time on a local disk and looks at
/// each part without following it, so that nothing on the network is touched
/// before a path is refused. A share, a device path and a mapped network drive
/// are refused before any part is looked at; a link or junction anywhere on
/// the way is refused like a library root replaced by one
/// ([`crate::library::resolve`]), since it can lead anywhere, a share
/// included. `\\?\C:\` stands for `C:\`. None when the path is refused, a part
/// on the way is not a folder, or a part cannot be looked at: one answer for
/// all of them, which tells nothing about what lies behind.
pub fn local_entry(path: &Path) -> Option<LocalEntry> {
    use std::path::Component;
    let path = strip_verbatim_path(path);
    if !path.is_absolute() {
        return None;
    }
    let mut at = PathBuf::new();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        match part {
            Component::Prefix(prefix) if !local_prefix(prefix.kind()) => return None,
            Component::Prefix(_) | Component::RootDir => at.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                at.pop();
            }
            Component::Normal(name) => {
                at.push(name);
                let last = parts.peek().is_none();
                match std::fs::symlink_metadata(&at) {
                    Ok(meta) if crate::library::link(&meta) => return None,
                    Ok(meta) if last || meta.is_dir() => {}
                    Err(error) if last && error.kind() == std::io::ErrorKind::NotFound => {
                        let folder = at.parent()?.canonicalize().ok()?;
                        return Some(LocalEntry::Missing(strip_verbatim_path(&folder).join(name)));
                    }
                    _ => return None,
                }
            }
        }
    }
    let meta = std::fs::symlink_metadata(&at).ok()?;
    let real = at.canonicalize().ok()?;
    Some(LocalEntry::Found(strip_verbatim_path(&real).into_owned(), meta))
}

/// Whether a drive is on this computer, asked without touching the network.
#[cfg(windows)]
fn local_prefix(prefix: std::path::Prefix<'_>) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;
    let std::path::Prefix::Disk(letter) = prefix else {
        return false;
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // The root is a NUL-terminated UTF-16 string that outlives the call.
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    !matches!(kind, 0 | DRIVE_NO_ROOT_DIR | DRIVE_REMOTE)
}

/// Paths have no prefix outside Windows.
#[cfg(not(windows))]
fn local_prefix(_: std::path::Prefix<'_>) -> bool {
    false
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
    // The borrowed descriptor stays open, and F_GETPATH writes at most
    // MAXPATHLEN bytes, the closing NUL included.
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
        // The borrowed handle stays valid, and the buffer has the reported
        // capacity in UTF-16 code units. Zero flags match std canonicalize.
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
    fn local_entry_walks_local_folders_and_refuses_the_rest() {
        let dir = canonical_temp_dir().join(format!("marklore-paths-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Lib")).unwrap();
        std::fs::write(dir.join("Lib").join("a.png"), b"x").unwrap();
        let real = strip_verbatim_path(&dir).into_owned();
        let found = local_entry(&dir.join("Lib").join("..").join("Lib").join("a.png"));
        assert!(
            matches!(&found, Some(LocalEntry::Found(at, meta)) if *at == real.join("Lib").join("a.png") && meta.is_file()),
            "{found:?}"
        );
        let missing = local_entry(&dir.join("Lib").join("b.png"));
        assert!(matches!(&missing, Some(LocalEntry::Missing(at)) if *at == real.join("Lib").join("b.png")));
        // Missing only when the folder it would be in is there.
        assert!(local_entry(&dir.join("Gone").join("b.png")).is_none());
        assert!(local_entry(&dir.join("Lib").join("a.png").join("b.png")).is_none());
        assert!(local_entry(Path::new("Lib/a.png")).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("Lib"), dir.join("Link")).unwrap();
            assert!(local_entry(&dir.join("Link").join("a.png")).is_none());
            assert!(local_entry(&dir.join("Link").join("b.png")).is_none());
            assert!(local_entry(&dir.join("Link")).is_none());
        }
        #[cfg(windows)]
        {
            for share in [r"\\server\share\a.png", r"\\?\UNC\server\share\a.png", r"\\.\pipe\a", r"\\?\Volume{0a1b2c3d-0000-0000-0000-100000000000}\a.png"] {
                assert!(local_entry(Path::new(share)).is_none(), "{share}");
            }
            let verbatim = PathBuf::from(format!(r"\\?\{}", real.join("Lib").join("a.png").display()));
            assert!(matches!(local_entry(&verbatim), Some(LocalEntry::Found(at, _)) if at == real.join("Lib").join("a.png")));
        }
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
