//! Library folders left out of search and backlinks (`desktop/excluded.mjs`):
//! normalized absolute paths, case-insensitive prefix matching, max 200 entries.

use std::collections::HashSet;
use std::path::Path;

pub const MAX_EXCLUDED: usize = 200;
pub const MAX_EXCLUDED_LEN: usize = 1024;

pub use crate::paths::{strip_verbatim_path, strip_verbatim_prefix};

/// A drive (`C:\`), a network share (`\\server`), or a POSIX root (`/Users`).
pub fn is_absolute_path(p: &str) -> bool {
    let s = strip_verbatim_prefix(p);
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        return true;
    }
    if b.len() >= 3 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/') && !matches!(b[2], b'\\' | b'/') {
        return true;
    }
    if b.starts_with(b"/") && !b.get(1).is_some_and(|c| matches!(c, b'\\' | b'/')) {
        return true;
    }
    false
}

/// Case-insensitive normalized key matching `desktop/excluded.mjs::key`:
/// collapses slash runs to `\`, trims trailing `\`, and lowercases.
pub fn excluded_key(p: &str) -> String {
    let s = strip_verbatim_prefix(p);
    let mut out = String::with_capacity(s.len());
    let mut prev_slash = false;
    for ch in s.chars() {
        if ch == '\\' || ch == '/' {
            if !prev_slash {
                out.push('\\');
                prev_slash = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_slash = false;
        }
    }
    if out.ends_with('\\') {
        out.pop();
    }
    out
}

/// Keeps absolute paths up to 1024 bytes, deduplicated case-insensitively,
/// capped at `MAX_EXCLUDED`.
pub fn normalize_excluded(list: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in list {
        let p = strip_verbatim_prefix(raw.trim());
        if p.is_empty() || p.len() > MAX_EXCLUDED_LEN || !is_absolute_path(&p) {
            continue;
        }
        let k = excluded_key(&p);
        if !seen.insert(k) {
            continue;
        }
        out.push(p);
        if out.len() >= MAX_EXCLUDED {
            break;
        }
    }
    out
}

/// Precomputes normalized keys for repeated checks.
pub fn excluded_keys(excluded: &[String]) -> Vec<String> {
    excluded.iter().map(|e| excluded_key(e)).collect()
}

/// Whether `path` matches any precomputed excluded key or lies inside one.
pub fn is_excluded_by_keys(keys: &[String], path: &Path) -> bool {
    if keys.is_empty() {
        return false;
    }
    let k = excluded_key(&path.to_string_lossy());
    keys.iter().any(|e| {
        k == *e
            || (k.len() > e.len() && k.starts_with(e.as_str()) && k.as_bytes()[e.len()] == b'\\')
    })
}

/// Whether `path` is one of `excluded` or inside one.
pub fn is_excluded_path(excluded: &[String], path: &Path) -> bool {
    let keys = excluded_keys(excluded);
    is_excluded_by_keys(&keys, path)
}

/// Whether `path` itself (not only an ancestor) is in `excluded`.
pub fn is_own_excluded(excluded: &[String], path: &Path) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let k = excluded_key(&path.to_string_lossy());
    excluded.iter().any(|e| excluded_key(e) == k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_path_and_normalization_match_electron() {
        assert!(is_absolute_path(r"C:\notes\out"));
        assert!(is_absolute_path("C:/notes/out"));
        assert!(is_absolute_path(r"\\server\share\notes"));
        assert!(is_absolute_path("/Users/alice/notes"));
        assert!(!is_absolute_path("relative/path"));
        assert!(!is_absolute_path("./local"));
        assert!(!is_absolute_path(r"C:no-slash"));

        let long = format!(r"C:\{}", "a".repeat(1025));
        let input = vec![
            "relative".into(),
            long,
            r"C:/Notes/Exp/".into(),
            r"c:\notes\exp".into(),
            r"\\?\C:\Notes\Sub".into(),
            "/tmp/data".into(),
        ];
        assert_eq!(
            normalize_excluded(&input),
            vec![
                r"C:/Notes/Exp/".to_string(),
                r"C:\Notes\Sub".to_string(),
                "/tmp/data".to_string(),
            ]
        );
    }

    #[test]
    fn normalize_caps_at_max_excluded() {
        let input: Vec<String> = (0..MAX_EXCLUDED + 25)
            .map(|i| format!(r"C:\lib\dir_{i}"))
            .collect();
        let out = normalize_excluded(&input);
        assert_eq!(out.len(), MAX_EXCLUDED);
        assert_eq!(out.first().unwrap(), r"C:\lib\dir_0");
        assert_eq!(out.last().unwrap(), r"C:\lib\dir_199");
    }

    #[test]
    fn exclusion_matches_folder_and_children_not_siblings() {
        let excluded = vec![r"C:\Lib\Outputs".to_string(), "/var/cache".to_string()];
        assert!(is_excluded_path(&excluded, Path::new(r"c:/lib/outputs")));
        assert!(is_excluded_path(&excluded, Path::new(r"\\?\C:\Lib\Outputs\sub\exp.md")));
        assert!(!is_excluded_path(&excluded, Path::new(r"C:\Lib\Outputs2")));
        assert!(!is_excluded_path(&excluded, Path::new(r"C:\Lib\Notes")));
        assert!(is_excluded_path(&excluded, Path::new("/var/cache/a.md")));
        assert!(!is_excluded_path(&excluded, Path::new("/var/cache2/a.md")));

        assert!(is_own_excluded(&excluded, Path::new(r"\\?\C:\lib\outputs\")));
        assert!(!is_own_excluded(&excluded, Path::new(r"C:\Lib\Outputs\sub")));
    }
}
