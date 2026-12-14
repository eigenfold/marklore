use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_assets(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read showcase dir {}: {e}", dir.display()))
        .map(|entry| entry.unwrap_or_else(|e| panic!("failed to read entry in {}: {e}", dir.display())))
        .collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        let meta = fs::symlink_metadata(&path)
            .unwrap_or_else(|e| panic!("failed to stat {}: {e}", path.display()));
        if meta.is_dir() {
            collect_assets(root, &path, out);
        } else if meta.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path
                .strip_prefix(root)
                .unwrap_or_else(|e| panic!("strip_prefix failed for {}: {e}", path.display()));
            let rel_posix = rel
                .components()
                .map(|c| {
                    c.as_os_str()
                        .to_str()
                        .unwrap_or_else(|| panic!("non-UTF-8 showcase path: {}", path.display()))
                })
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_posix, path));
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // One embedded library per language: `assets/showcase/<lang>` becomes
    // `SHOWCASE_<LANG>_FILES`.
    let mut generated = String::new();
    for (lang, konst) in [("zh", "SHOWCASE_ZH_FILES"), ("en", "SHOWCASE_EN_FILES")] {
        let assets_root = manifest_dir.join("../../assets/showcase").join(lang);
        let mut files = Vec::new();
        collect_assets(&assets_root, &assets_root, &mut files);
        files.sort_by(|a, b| a.0.cmp(&b.0));

        assert!(!files.is_empty(), "showcase assets directory is empty: {}", assets_root.display());
        assert!(
            files.iter().any(|(rel, _)| rel == "_目录.md"),
            "showcase assets ({lang}) missing root _目录.md"
        );

        generated.push_str(&format!("pub const {konst}: &[(&str, &[u8])] = &[\n"));
        for (rel, abs) in &files {
            let abs_str = abs
                .to_str()
                .unwrap_or_else(|| panic!("non-UTF-8 showcase path: {}", abs.display()));
            generated.push_str(&format!("    ({rel:?}, include_bytes!({abs_str:?})),\n"));
        }
        generated.push_str("];\n");
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("showcase_assets.rs");
    fs::write(&out_file, generated)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", out_file.display()));

    generate_i18n_table(&manifest_dir, &out_dir);
}

fn unescape_tsv(raw: &str, line_no: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => panic!("locales/en.tsv:{line_no}: unknown escape \\{other}"),
                None => panic!("locales/en.tsv:{line_no}: trailing backslash"),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn generate_i18n_table(manifest_dir: &Path, out_dir: &Path) {
    let tsv_path = manifest_dir.join("locales/en.tsv");
    println!("cargo:rerun-if-changed={}", tsv_path.display());
    let content = fs::read_to_string(&tsv_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", tsv_path.display()));

    let mut entries: Vec<(String, String)> = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_zh, raw_en)) = line.split_once('\t') else {
            panic!("locales/en.tsv:{line_no}: expected tab-separated zh\\ten");
        };
        assert!(
            !raw_en.contains('\t'),
            "locales/en.tsv:{line_no}: unexpected extra tab (escape literal tabs as \\t)"
        );
        let zh = unescape_tsv(raw_zh, line_no);
        let en = unescape_tsv(raw_en, line_no);
        assert!(!zh.is_empty(), "locales/en.tsv:{line_no}: empty Chinese key");
        entries.push((zh, en));
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for pair in entries.windows(2) {
        assert!(
            pair[0].0 != pair[1].0,
            "locales/en.tsv: duplicate key {:?}",
            pair[0].0
        );
    }

    let mut generated = String::from("const EN: &[(&str, &str)] = &[\n");
    for (zh, en) in &entries {
        generated.push_str(&format!("    ({zh:?}, {en:?}),\n"));
    }
    generated.push_str("];\n");

    let out_file = out_dir.join("i18n_en.rs");
    fs::write(&out_file, generated)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", out_file.display()));
}
