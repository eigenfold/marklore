//! Shared path-prefix normalization across crates.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Strips Windows canonical `\\?\` / `\\?\UNC\` prefixes so stored paths match
/// Electron and compare identically with canonicalized paths.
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
            let prefix = if b[0] == b'/' && b[1] == b'/' { "//" } else { r"\\" };
            return format!("{prefix}{tail}");
        }
        return rest.to_string();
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
}
