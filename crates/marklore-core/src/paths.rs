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
}
