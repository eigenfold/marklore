//! Built-in showcase library assets, safe off-thread extraction, manifest
//! verification, and conflict detection (T198).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::backups::sha256_hex;
use crate::font_catalog::{JsonValue, parse_json};
use crate::i18n::{Lang, t, tf};
use crate::library::link;
use crate::treeops::{
    FileIdentity, RemoveDirCheckedError, RenameCheckedError, mark_hidden, path_identity,
    remove_dir_all_matching_identity, rename_no_replace_matching_identity,
};

include!(concat!(env!("OUT_DIR"), "/showcase_assets.rs"));

pub const SHOWCASE_FOLDER_NAME: &str = "Marklore 示例"; // i18n-ignore: on-disk sample library folder name
/// The English library's folder, apart from the Chinese one so neither is
/// ever written into or mixed with the other.
pub const SHOWCASE_FOLDER_NAME_EN: &str = "Marklore Sample";
pub const SHOWCASE_ROOT_INDEX: &str = crate::treeops::INDEX_NAMES[0];
pub const MANIFEST_FILE: &str = ".marklore-showcase";
pub const SHOWCASE_LANG_ZH: &str = "zh";
pub const SHOWCASE_LANG_EN: &str = "en";
pub const SHOWCASE_VERSION: &str = env!("CARGO_PKG_VERSION");

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Which embedded library to open: Chinese for a Chinese interface, English
/// for any other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowcaseLang {
    Zh,
    En,
}

impl ShowcaseLang {
    /// The library for the interface language `ui`.
    pub fn for_ui(ui: Lang) -> Self {
        match ui {
            Lang::Zh => Self::Zh,
            Lang::En => Self::En,
        }
    }

    /// The `lang` the manifest records.
    pub fn code(self) -> &'static str {
        match self {
            Self::Zh => SHOWCASE_LANG_ZH,
            Self::En => SHOWCASE_LANG_EN,
        }
    }

    pub fn folder_name(self) -> &'static str {
        match self {
            Self::Zh => SHOWCASE_FOLDER_NAME,
            Self::En => SHOWCASE_FOLDER_NAME_EN,
        }
    }

    pub fn assets(self) -> &'static [(&'static str, &'static [u8])] {
        match self {
            Self::Zh => SHOWCASE_ZH_FILES,
            Self::En => SHOWCASE_EN_FILES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowcaseDataSource {
    Env,
    Portable,
    ExeDir,
    AppData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShowcaseManifest {
    pub version: String,
    pub lang: String,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShowcaseFolderState {
    Absent,
    CleanCurrent,
    Edited,
    DifferentVersion { found: String },
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictReason {
    Edited,
    DifferentVersion(String),
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShowcaseOpenOutcome {
    Ready(PathBuf),
    Exists {
        parent: PathBuf,
        target: PathBuf,
        next_copy: PathBuf,
        reason: ConflictReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShowcaseError {
    NoTargetDir,
    AlreadyExists(PathBuf),
    ReadOnly(PathBuf),
    DiskFull(PathBuf),
    Io { path: PathBuf, message: String },
    WithLeftover {
        cause: Box<ShowcaseError>,
        leftover: PathBuf,
        cleanup_error: Option<String>,
    },
}

impl ShowcaseError {
    /// User-facing Chinese message without leaking raw filesystem drive paths.
    pub fn user_message(&self) -> String {
        match self {
            Self::NoTargetDir => t("无法定位“文档”文件夹，无法创建示例笔记库。").into(),
            Self::AlreadyExists(_) => t("示例笔记库文件夹已存在，未覆盖现有文件。").into(),
            Self::ReadOnly(_) => t("无法创建示例笔记库：目标文件夹为只读或没有写入权限。").into(),
            Self::DiskFull(_) => t("无法创建示例笔记库：磁盘空间不足。").into(),
            Self::Io { message, .. } => tf!("无法创建示例笔记库：{message}", message => message),
            Self::WithLeftover { cause, leftover, cleanup_error } => {
                let cause = cause.user_message();
                let path = crate::paths::display_path(leftover);
                match cleanup_error {
                    Some(err) => tf!(
                        "{cause} 临时文件夹未能清理（{err}），已保留在：{path}",
                        cause => cause,
                        err => err,
                        path => path
                    ),
                    None => tf!(
                        "{cause} 临时文件夹未能确认身份，已保留在：{path}",
                        cause => cause,
                        path => path
                    ),
                }
            }
        }
    }
}

pub fn build_manifest(version: &str, lang: &str, assets: &[(&str, &[u8])]) -> ShowcaseManifest {
    let mut files = BTreeMap::new();
    for &(rel, bytes) in assets {
        files.insert(rel.to_string(), sha256_hex(bytes));
    }
    ShowcaseManifest {
        version: version.to_string(),
        lang: lang.to_string(),
        files,
    }
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn encode_manifest(manifest: &ShowcaseManifest) -> String {
    let mut out = String::from("{\n");
    out.push_str(&format!("  \"version\": {},\n", escape_json_str(&manifest.version)));
    out.push_str(&format!("  \"lang\": {},\n", escape_json_str(&manifest.lang)));
    out.push_str("  \"files\": {\n");
    for (ix, (rel, sha)) in manifest.files.iter().enumerate() {
        let comma = if ix + 1 < manifest.files.len() { "," } else { "" };
        out.push_str(&format!(
            "    {}: {}{}\n",
            escape_json_str(rel),
            escape_json_str(sha),
            comma
        ));
    }
    out.push_str("  }\n}\n");
    out
}

pub fn parse_manifest(text: &str) -> Option<ShowcaseManifest> {
    let JsonValue::Object(root) = parse_json(text).ok()? else {
        return None;
    };
    let JsonValue::String(version) = root.get("version")? else {
        return None;
    };
    let JsonValue::String(lang) = root.get("lang")? else {
        return None;
    };
    if version.trim().is_empty() || lang.trim().is_empty() {
        return None;
    }
    let JsonValue::Object(files_obj) = root.get("files")? else {
        return None;
    };
    let mut files = BTreeMap::new();
    for (rel, val) in files_obj {
        let JsonValue::String(sha) = val else {
            return None;
        };
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        files.insert(rel.clone(), sha.to_ascii_lowercase());
    }
    Some(ShowcaseManifest {
        version: version.clone(),
        lang: lang.clone(),
        files,
    })
}

fn is_ignored_os_entry(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.eq_ignore_ascii_case("Thumbs.db")
}

fn read_verified_file(root: &Path, rel: &str) -> Option<Vec<u8>> {
    let mut cur = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (ix, part) in parts.iter().enumerate() {
        if part.is_empty() || *part == "." || *part == ".." {
            return None;
        }
        cur.push(part);
        let meta = fs::symlink_metadata(&cur).ok()?;
        if link(&meta) {
            return None;
        }
        if ix + 1 < parts.len() {
            if !meta.is_dir() {
                return None;
            }
        } else if !meta.is_file() {
            return None;
        }
    }
    fs::read(&cur).ok()
}

fn collect_actual_entries(
    dir: &Path,
    prefix: &str,
    expected_dirs: &BTreeSet<String>,
    expected_files: &BTreeMap<String, String>,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return false;
        };
        if is_ignored_os_entry(name_str) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if link(&meta) {
            return false;
        }
        let rel = if prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{prefix}/{name_str}")
        };
        if meta.is_dir() {
            if !expected_dirs.contains(&rel) {
                return false;
            }
            if !collect_actual_entries(&path, &rel, expected_dirs, expected_files) {
                return false;
            }
        } else if meta.is_file() {
            if !expected_files.contains_key(&rel) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

/// What is at `dir`, compared with the library `assets` in `expected_lang`. A
/// library extracted in another language counts as [`ShowcaseFolderState::Foreign`],
/// so it is offered to open or to copy beside, never overwritten.
pub fn inspect_showcase_dir(
    dir: &Path,
    expected_version: &str,
    expected_lang: &str,
    assets: &[(&str, &[u8])],
) -> ShowcaseFolderState {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return ShowcaseFolderState::Absent,
        Err(_) => return ShowcaseFolderState::Foreign,
    };
    if link(&meta) || !meta.is_dir() {
        return ShowcaseFolderState::Foreign;
    }

    let manifest_path = dir.join(MANIFEST_FILE);
    let Ok(m_meta) = fs::symlink_metadata(&manifest_path) else {
        return ShowcaseFolderState::Foreign;
    };
    if link(&m_meta) || !m_meta.is_file() {
        return ShowcaseFolderState::Foreign;
    }
    let Ok(manifest_text) = fs::read_to_string(&manifest_path) else {
        return ShowcaseFolderState::Foreign;
    };
    let Some(manifest) = parse_manifest(&manifest_text) else {
        return ShowcaseFolderState::Foreign;
    };
    if manifest.lang != expected_lang {
        return ShowcaseFolderState::Foreign;
    }
    if manifest.version != expected_version {
        return ShowcaseFolderState::DifferentVersion { found: manifest.version };
    }

    let mut expected_files = BTreeMap::new();
    let mut expected_dirs = BTreeSet::new();
    for &(rel, bytes) in assets {
        expected_files.insert(rel.to_string(), sha256_hex(bytes));
        let mut prefix = String::new();
        let parts: Vec<&str> = rel.split('/').collect();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            expected_dirs.insert(prefix.clone());
        }
    }
    if manifest.files != expected_files {
        return ShowcaseFolderState::Edited;
    }

    for (rel, expected_sha) in &expected_files {
        let Some(bytes) = read_verified_file(dir, rel) else {
            return ShowcaseFolderState::Edited;
        };
        if &sha256_hex(&bytes) != expected_sha {
            return ShowcaseFolderState::Edited;
        }
    }
    if !collect_actual_entries(dir, "", &expected_dirs, &expected_files) {
        return ShowcaseFolderState::Edited;
    }
    ShowcaseFolderState::CleanCurrent
}

pub fn next_available_copy_path(parent: &Path, base_name: &str) -> PathBuf {
    next_available_copy_path_from(parent, base_name, 2).0
}

fn next_available_copy_path_from(parent: &Path, base_name: &str, start: usize) -> (PathBuf, usize) {
    next_available_copy_path_from_with(parent, base_name, start, |candidate| {
        fs::symlink_metadata(candidate).is_ok()
    })
}

fn next_available_copy_path_from_with(
    parent: &Path,
    base_name: &str,
    start: usize,
    mut exists: impl FnMut(&Path) -> bool,
) -> (PathBuf, usize) {
    for n in start.max(2).. {
        let candidate = parent.join(format!("{base_name} {n}"));
        if !exists(&candidate) {
            return (candidate, n);
        }
    }
    unreachable!("unbounded copy counter")
}

pub fn is_dir_writable(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if link(&meta) || !meta.is_dir() {
        return false;
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".marklore-write-probe-{}-{seq}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn resolve_parent_dir(
    source: ShowcaseDataSource,
    exe_dir: Option<&Path>,
    documents_dir: Option<&Path>,
) -> Result<PathBuf, ShowcaseError> {
    match source {
        ShowcaseDataSource::Portable => {
            if let Some(dir) = exe_dir.filter(|d| is_dir_writable(d)) {
                return Ok(dir.to_path_buf());
            }
            documents_dir.map(Path::to_path_buf).ok_or(ShowcaseError::NoTargetDir)
        }
        ShowcaseDataSource::Env | ShowcaseDataSource::ExeDir | ShowcaseDataSource::AppData => {
            documents_dir.map(Path::to_path_buf).ok_or(ShowcaseError::NoTargetDir)
        }
    }
}

pub fn classify_io_error(path: &Path, err: &io::Error) -> ShowcaseError {
    if matches!(err.raw_os_error(), Some(28 | 39 | 112 | 122)) {
        return ShowcaseError::DiskFull(path.to_path_buf());
    }
    if err.kind() == ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(1 | 5 | 13 | 19 | 30))
    {
        return ShowcaseError::ReadOnly(path.to_path_buf());
    }
    ShowcaseError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

struct StagedShowcase {
    path: PathBuf,
    id: FileIdentity,
}

fn attach_leftover(
    cause: ShowcaseError,
    cleanup: Result<(), RemoveDirCheckedError>,
) -> ShowcaseError {
    match cleanup {
        Ok(()) => cause,
        Err(RemoveDirCheckedError::Unrecognised(leftover)) => ShowcaseError::WithLeftover {
            cause: Box::new(cause),
            leftover,
            cleanup_error: None,
        },
        Err(RemoveDirCheckedError::Failed { path, error }) => ShowcaseError::WithLeftover {
            cause: Box::new(cause),
            leftover: path,
            cleanup_error: Some(error.to_string()),
        },
    }
}

pub fn extract_showcase_to(
    target: &Path,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
) -> Result<(), ShowcaseError> {
    extract_showcase_to_with_hooks(
        target,
        version,
        lang,
        assets,
        &mut |_, _| {},
        &mut remove_dir_all_matching_identity,
    )
}

/// `before_publish` runs between the last existence check and the publish,
/// so tests can make the target appear or swap the staging folder there.
fn extract_showcase_to_with_hooks(
    target: &Path,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
    before_publish: &mut dyn FnMut(&Path, &Path),
    cleanup: &mut dyn FnMut(&Path, &FileIdentity) -> Result<(), RemoveDirCheckedError>,
) -> Result<(), ShowcaseError> {
    if fs::symlink_metadata(target).is_ok() {
        return Err(ShowcaseError::AlreadyExists(target.to_path_buf()));
    }
    let parent = target.parent().ok_or_else(|| ShowcaseError::Io {
        path: target.to_path_buf(),
        message: t("无效的目标路径").into(),
    })?;
    let staging = stage_showcase(parent, target, version, lang, assets)?;
    before_publish(&staging.path, target);
    match rename_no_replace_matching_identity(&staging.path, target, &staging.id) {
        Ok(()) => Ok(()),
        Err(err) => {
            let res = cleanup(&staging.path, &staging.id);
            Err(attach_leftover(publish_error(target, err), res))
        }
    }
}

/// Writes the library into a hidden staging folder in `parent`, creating
/// `parent` when missing. Errors name `target`.
fn stage_showcase(
    parent: &Path,
    target: &Path,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
) -> Result<StagedShowcase, ShowcaseError> {
    match fs::symlink_metadata(parent) {
        Ok(m) if !link(&m) && m.is_dir() => {}
        Ok(_) => {
            return Err(ShowcaseError::Io {
                path: parent.to_path_buf(),
                message: t("目标位置不是文件夹。").into(),
            });
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::create_dir_all(parent).map_err(|err| classify_io_error(parent, &err))?;
        }
        Err(e) => return Err(classify_io_error(parent, &e)),
    }

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(".marklore-showcase-tmp-{}-{seq}", std::process::id(),));
    fs::create_dir(&staging).map_err(|e| classify_io_error(parent, &e))?;
    let Some(staging_id) = path_identity(&staging) else {
        return Err(ShowcaseError::WithLeftover {
            cause: Box::new(ShowcaseError::Io {
                path: target.to_path_buf(),
                message: t("无法确认临时文件夹身份，已保留原样").into(),
            }),
            leftover: staging,
            cleanup_error: None,
        });
    };

    let write_res = (|| -> io::Result<()> {
        for &(rel, bytes) in assets {
            let mut dest = staging.clone();
            for part in rel.split('/') {
                dest.push(part);
            }
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut file = OpenOptions::new().write(true).create_new(true).open(&dest)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        let manifest = build_manifest(version, lang, assets);
        let manifest_path = staging.join(MANIFEST_FILE);
        let mut mfile = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&manifest_path)?;
        mfile.write_all(encode_manifest(&manifest).as_bytes())?;
        mfile.sync_all()?;
        drop(mfile);
        let _ = mark_hidden(&manifest_path);
        Ok(())
    })();

    if let Err(err) = write_res {
        let cleanup = remove_dir_all_matching_identity(&staging, &staging_id);
        return Err(attach_leftover(classify_io_error(target, &err), cleanup));
    }
    Ok(StagedShowcase {
        path: staging,
        id: staging_id,
    })
}

fn publish_error(target: &Path, err: RenameCheckedError) -> ShowcaseError {
    match err {
        RenameCheckedError::TargetExists => ShowcaseError::AlreadyExists(target.to_path_buf()),
        RenameCheckedError::SourceChanged => ShowcaseError::Io {
            path: target.to_path_buf(),
            message: t("临时文件夹已被修改或替换，请重试").into(),
        },
        RenameCheckedError::Io(e) => classify_io_error(target, &e),
    }
}

pub fn prepare_open_with(
    source: ShowcaseDataSource,
    exe_dir: Option<&Path>,
    documents_dir: Option<&Path>,
    folder_name: &str,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
) -> Result<ShowcaseOpenOutcome, ShowcaseError> {
    let parent = resolve_parent_dir(source, exe_dir, documents_dir)?;
    let target = parent.join(folder_name);
    let reason = match inspect_showcase_dir(&target, version, lang, assets) {
        ShowcaseFolderState::Absent => {
            extract_showcase_to(&target, version, lang, assets)?;
            return Ok(ShowcaseOpenOutcome::Ready(target));
        }
        ShowcaseFolderState::CleanCurrent => return Ok(ShowcaseOpenOutcome::Ready(target)),
        ShowcaseFolderState::Edited => ConflictReason::Edited,
        ShowcaseFolderState::DifferentVersion { found } => ConflictReason::DifferentVersion(found),
        ShowcaseFolderState::Foreign => ConflictReason::Foreign,
    };
    Ok(ShowcaseOpenOutcome::Exists {
        next_copy: next_available_copy_path(&parent, folder_name),
        parent,
        target,
        reason,
    })
}

/// Opens (extracting when absent) the embedded library in `lang`, in its own
/// folder under the parent the data source picks.
pub fn prepare_open(
    lang: ShowcaseLang,
    source: ShowcaseDataSource,
    exe_dir: Option<&Path>,
    documents_dir: Option<&Path>,
) -> Result<ShowcaseOpenOutcome, ShowcaseError> {
    prepare_open_with(
        source,
        exe_dir,
        documents_dir,
        lang.folder_name(),
        SHOWCASE_VERSION,
        lang.code(),
        lang.assets(),
    )
}

pub fn extract_new_copy_with(
    parent: &Path,
    folder_name: &str,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
) -> Result<PathBuf, ShowcaseError> {
    extract_new_copy_with_hooks(
        parent,
        folder_name,
        version,
        lang,
        assets,
        &mut |_, _| {},
        &mut remove_dir_all_matching_identity,
    )
}

/// How many numbered names "New copy" tries when each one appears on disk
/// between its check and the publish.
const NEW_COPY_ATTEMPTS: usize = 32;

fn extract_new_copy_with_hooks(
    parent: &Path,
    folder_name: &str,
    version: &str,
    lang: &str,
    assets: &[(&str, &[u8])],
    before_publish: &mut dyn FnMut(&Path, &Path),
    cleanup: &mut dyn FnMut(&Path, &FileIdentity) -> Result<(), RemoveDirCheckedError>,
) -> Result<PathBuf, ShowcaseError> {
    let (mut target, mut copy_num) = next_available_copy_path_from(parent, folder_name, 2);
    let staging = stage_showcase(parent, &target, version, lang, assets)?;
    for attempt in 0..NEW_COPY_ATTEMPTS {
        before_publish(&staging.path, &target);
        match rename_no_replace_matching_identity(&staging.path, &target, &staging.id) {
            Ok(()) => return Ok(target),
            Err(RenameCheckedError::TargetExists) => {
                if attempt + 1 < NEW_COPY_ATTEMPTS {
                    let Some(next_start) = copy_num.checked_add(1) else {
                        break;
                    };
                    (target, copy_num) = next_available_copy_path_from(parent, folder_name, next_start);
                }
            }
            Err(err) => {
                let res = cleanup(&staging.path, &staging.id);
                return Err(attach_leftover(publish_error(&target, err), res));
            }
        }
    }
    let res = cleanup(&staging.path, &staging.id);
    Err(attach_leftover(ShowcaseError::AlreadyExists(target), res))
}

pub fn extract_new_copy(lang: ShowcaseLang, parent: &Path) -> Result<PathBuf, ShowcaseError> {
    extract_new_copy_with(parent, lang.folder_name(), SHOWCASE_VERSION, lang.code(), lang.assets())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "marklore-showcase-test-{label}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SAMPLE_ASSETS: &[(&str, &[u8])] = &[
        (SHOWCASE_ROOT_INDEX, b"# Root\n"),
        ("01-group/note.md", b"# Note\nhello\n"),
        ("01-group/assets/img.png", b"\x89PNG\r\n\x1a\n"),
    ];

    #[test]
    fn embedded_zh_assets_include_all_twenty_two_files_and_root_index() {
        assert_eq!(SHOWCASE_ZH_FILES.len(), 22);
        for files in [SHOWCASE_ZH_FILES, SHOWCASE_EN_FILES] {
            assert!(files.iter().any(|(rel, bytes)| *rel == SHOWCASE_ROOT_INDEX && !bytes.is_empty()));
        }
        assert!(SHOWCASE_ZH_FILES.iter().any(|(rel, _)| *rel == "02-理工与排版/assets/filter-response.png"));
        for gif in [
            "03-AI与设置/assets/ai-mark-run.gif",
            "03-AI与设置/assets/ai-proposal-review.gif",
            "03-AI与设置/assets/ai-conflict-guard.gif",
        ] {
            assert!(
                SHOWCASE_ZH_FILES.iter().any(|(rel, bytes)| *rel == gif && !bytes.is_empty()),
                "missing embedded showcase GIF: {gif}"
            );
        }
    }

    #[test]
    fn manifest_round_trips_and_rejects_malformed_input() {
        let m = build_manifest("0.7.0", "zh", SAMPLE_ASSETS);
        let text = encode_manifest(&m);
        let parsed = parse_manifest(&text).expect("valid manifest");
        assert_eq!(parsed, m);
        assert_eq!(parse_manifest("{}"), None);
        assert_eq!(parse_manifest("not json"), None);
        assert_eq!(
            parse_manifest(r#"{"version":"0.7.0","lang":"zh","files":{"a":"not-sha"}}"#),
            None
        );
    }

    #[test]
    fn inspect_detects_absent_clean_edited_version_and_foreign() {
        let tmp = TempDir::new("inspect");
        let target = tmp.0.join(SHOWCASE_FOLDER_NAME);

        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::Absent
        );

        extract_showcase_to(&target, "1.0.0", "zh", SAMPLE_ASSETS).expect("extract");
        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::CleanCurrent
        );
        assert_eq!(
            inspect_showcase_dir(&target, "2.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::DifferentVersion { found: "1.0.0".into() }
        );

        // Windows OS metadata files and dotfiles do not mark the folder as edited.
        fs::write(target.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::CleanCurrent
        );

        // Editing a note marks the folder as Edited.
        fs::write(target.join("01-group/note.md"), b"# Note\nedited\n").unwrap();
        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::Edited
        );

        // Restoring the note and adding an extra user file still counts as Edited.
        fs::write(target.join("01-group/note.md"), b"# Note\nhello\n").unwrap();
        fs::write(target.join("extra.md"), b"mine").unwrap();
        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::Edited
        );

        // Removing the manifest turns it into a Foreign folder.
        fs::remove_file(target.join(MANIFEST_FILE)).unwrap();
        assert_eq!(
            inspect_showcase_dir(&target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::Foreign
        );

        // A regular file at the target path is also Foreign.
        let file_target = tmp.0.join("file-target");
        fs::write(&file_target, b"occupied").unwrap();
        assert_eq!(
            inspect_showcase_dir(&file_target, "1.0.0", "zh", SAMPLE_ASSETS),
            ShowcaseFolderState::Foreign
        );
    }

    #[test]
    fn copy_naming_increments_past_existing_folders_and_files() {
        let tmp = TempDir::new("naming");
        assert_eq!(
            next_available_copy_path(&tmp.0, SHOWCASE_FOLDER_NAME),
            tmp.0.join("Marklore 示例 2")
        );
        fs::create_dir(tmp.0.join("Marklore 示例 2")).unwrap();
        fs::write(tmp.0.join("Marklore 示例 3"), b"file").unwrap();
        assert_eq!(
            next_available_copy_path(&tmp.0, SHOWCASE_FOLDER_NAME),
            tmp.0.join("Marklore 示例 4")
        );
    }

    #[test]
    fn resolve_parent_covers_all_four_data_sources_and_portable_fallback() {
        let tmp = TempDir::new("sources");
        let exe = tmp.0.join("exe");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(&docs).unwrap();

        for src in [
            ShowcaseDataSource::AppData,
            ShowcaseDataSource::ExeDir,
            ShowcaseDataSource::Env,
        ] {
            assert_eq!(
                resolve_parent_dir(src, Some(&exe), Some(&docs)).unwrap(),
                docs
            );
            assert_eq!(
                resolve_parent_dir(src, Some(&exe), None).unwrap_err(),
                ShowcaseError::NoTargetDir
            );
        }

        // Portable prefers writable exe_dir; falls back to docs when exe_dir is absent/unwritable.
        assert_eq!(
            resolve_parent_dir(ShowcaseDataSource::Portable, Some(&exe), Some(&docs)).unwrap(),
            exe
        );
        let missing_exe = tmp.0.join("missing-exe");
        assert_eq!(
            resolve_parent_dir(ShowcaseDataSource::Portable, Some(&missing_exe), Some(&docs)).unwrap(),
            docs
        );
        assert_eq!(
            resolve_parent_dir(ShowcaseDataSource::Portable, Some(&missing_exe), None).unwrap_err(),
            ShowcaseError::NoTargetDir
        );
    }

    #[test]
    fn never_overwrites_existing_target_and_extracts_numbered_copy() {
        let tmp = TempDir::new("no-overwrite");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();

        let first = prepare_open_with(
            ShowcaseDataSource::AppData,
            None,
            Some(&docs),
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
        )
        .unwrap();
        assert_eq!(first, ShowcaseOpenOutcome::Ready(docs.join(SHOWCASE_FOLDER_NAME)));

        // Unedited second open returns Ready directly.
        let second = prepare_open_with(
            ShowcaseDataSource::AppData,
            None,
            Some(&docs),
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
        )
        .unwrap();
        assert_eq!(second, ShowcaseOpenOutcome::Ready(docs.join(SHOWCASE_FOLDER_NAME)));

        // Direct extraction onto an existing path refuses without touching it.
        let err = extract_showcase_to(&docs.join(SHOWCASE_FOLDER_NAME), "1.0.0", "zh", SAMPLE_ASSETS)
            .unwrap_err();
        assert!(matches!(err, ShowcaseError::AlreadyExists(_)));

        // Editing triggers Exists and extract_new_copy_with writes Marklore 示例 2.
        let note_path = docs.join(SHOWCASE_FOLDER_NAME).join("01-group/note.md");
        fs::write(&note_path, b"user change").unwrap();
        let third = prepare_open_with(
            ShowcaseDataSource::AppData,
            None,
            Some(&docs),
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
        )
        .unwrap();
        assert_eq!(
            third,
            ShowcaseOpenOutcome::Exists {
                parent: docs.clone(),
                target: docs.join(SHOWCASE_FOLDER_NAME),
                next_copy: docs.join("Marklore 示例 2"),
                reason: ConflictReason::Edited,
            }
        );

        let copy_path = extract_new_copy_with(&docs, SHOWCASE_FOLDER_NAME, "1.0.0", "zh", SAMPLE_ASSETS).unwrap();
        assert_eq!(copy_path, docs.join("Marklore 示例 2"));
        assert_eq!(fs::read(&note_path).unwrap(), b"user change");
        assert_eq!(
            fs::read(copy_path.join("01-group/note.md")).unwrap(),
            b"# Note\nhello\n"
        );
    }

    /// Entries of `dir` that a failed or finished extraction left behind.
    fn staging_leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with(".marklore-showcase-tmp-"))
            .collect()
    }

    #[test]
    fn new_copy_never_replaces_a_folder_that_appears_before_publish() {
        let tmp = TempDir::new("copy-race");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir(docs.join(SHOWCASE_FOLDER_NAME)).unwrap();

        // Another program creates the chosen name (empty) after the check.
        let mut raced = Vec::new();
        let copy = extract_new_copy_with_hooks(
            &docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "en",
            SAMPLE_ASSETS,
            &mut |_, target| {
                if raced.is_empty() {
                    fs::create_dir(target).unwrap();
                    raced.push(target.to_path_buf());
                }
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap();

        let raced = &raced[0];
        assert_eq!(raced, &docs.join("Marklore 示例 2"));
        assert_eq!(fs::read_dir(raced).unwrap().count(), 0, "the folder that appeared was replaced");
        assert_eq!(copy, docs.join("Marklore 示例 3"));
        assert_eq!(fs::read(copy.join("01-group/note.md")).unwrap(), b"# Note\nhello\n");
        let manifest = parse_manifest(&fs::read_to_string(copy.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(manifest.lang, "en");
        assert!(staging_leftovers(&docs).is_empty());

        // Opening into a fixed name fails cleanly instead.
        let target = docs.join("fixed");
        let err = extract_showcase_to_with_hooks(
            &target,
            "1.0.0",
            "en",
            SAMPLE_ASSETS,
            &mut |_, t| {
                fs::create_dir(t).unwrap();
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        assert_eq!(err, ShowcaseError::AlreadyExists(target.clone()));
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        assert!(staging_leftovers(&docs).is_empty());
    }

    #[test]
    fn new_copy_gives_up_cleanly_when_every_name_keeps_appearing() {
        let tmp = TempDir::new("copy-race-all");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        let err = extract_new_copy_with_hooks(
            &docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |_, t| {
                fs::create_dir(t).unwrap();
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        assert!(matches!(err, ShowcaseError::AlreadyExists(_)), "{err:?}");
        assert!(staging_leftovers(&docs).is_empty());
        for entry in fs::read_dir(&docs).unwrap() {
            assert_eq!(fs::read_dir(entry.unwrap().path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn foreign_folder_in_staging_place_survives_and_reports_path() {
        let tmp = TempDir::new("foreign-staging");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();

        // Fixed target: swap a foreign folder into staging before publish.
        let target = docs.join("fixed");
        let saved_orig = tmp.0.join("saved-orig-fixed");
        let mut swapped = None;
        let err = extract_showcase_to_with_hooks(
            &target,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, _| {
                fs::rename(staging, &saved_orig).unwrap();
                fs::create_dir(staging).unwrap();
                fs::write(staging.join("foreign.txt"), b"foreign").unwrap();
                swapped = Some(staging.to_path_buf());
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        let swapped = swapped.unwrap();
        match &err {
            ShowcaseError::WithLeftover { leftover, cleanup_error, .. } => {
                assert_eq!(leftover, &swapped);
                assert_eq!(cleanup_error, &None);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(err.user_message().contains(&crate::paths::display_path(&swapped)));
        assert_eq!(fs::read(swapped.join("foreign.txt")).unwrap(), b"foreign");
        assert!(!target.exists());

        // New copy: collide on attempt 1, swap a foreign folder into staging before attempt 2.
        let copy_docs = tmp.0.join("copy-docs");
        fs::create_dir_all(&copy_docs).unwrap();
        let saved_copy = tmp.0.join("saved-orig-copy");
        let mut attempts = 0usize;
        let mut swapped_copy = None;
        let err = extract_new_copy_with_hooks(
            &copy_docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, target| {
                attempts += 1;
                if attempts == 1 {
                    fs::create_dir(target).unwrap();
                } else if attempts == 2 {
                    fs::rename(staging, &saved_copy).unwrap();
                    fs::create_dir(staging).unwrap();
                    fs::write(staging.join("keep.txt"), b"keep").unwrap();
                    swapped_copy = Some(staging.to_path_buf());
                }
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        let swapped_copy = swapped_copy.unwrap();
        assert_eq!(attempts, 2);
        match &err {
            ShowcaseError::WithLeftover { leftover, cleanup_error, .. } => {
                assert_eq!(leftover, &swapped_copy);
                assert_eq!(cleanup_error, &None);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(err.user_message().contains(&crate::paths::display_path(&swapped_copy)));
        assert_eq!(fs::read(swapped_copy.join("keep.txt")).unwrap(), b"keep");
        assert!(!copy_docs.join("Marklore 示例 3").exists());
    }

    #[test]
    fn cleanup_error_is_reported_with_leftover_path() {
        let tmp = TempDir::new("cleanup-err");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        let target = docs.join("fixed");
        let mut seen_staging = None;
        let err = extract_showcase_to_with_hooks(
            &target,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, t| {
                seen_staging = Some(staging.to_path_buf());
                fs::create_dir(t).unwrap();
            },
            &mut |staging, _| {
                Err(RemoveDirCheckedError::Failed {
                    path: staging.to_path_buf(),
                    error: io::Error::new(ErrorKind::PermissionDenied, "locked"),
                })
            },
        )
        .unwrap_err();
        let seen_staging = seen_staging.unwrap();
        match &err {
            ShowcaseError::WithLeftover { cause, leftover, cleanup_error } => {
                assert!(matches!(cause.as_ref(), ShowcaseError::AlreadyExists(p) if p == &target));
                assert_eq!(leftover, &seen_staging);
                assert!(cleanup_error.as_deref().is_some_and(|m| m.contains("locked")));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let msg = err.user_message();
        assert!(msg.contains("locked"), "{msg}");
        assert!(msg.contains(&crate::paths::display_path(&seen_staging)), "{msg}");

        // New copy path reports cleanup error too.
        let copy_docs = tmp.0.join("copy-docs");
        fs::create_dir_all(&copy_docs).unwrap();
        let mut copy_staging = None;
        let err = extract_new_copy_with_hooks(
            &copy_docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, t| {
                copy_staging = Some(staging.to_path_buf());
                fs::create_dir(t).unwrap();
            },
            &mut |staging, _| {
                Err(RemoveDirCheckedError::Failed {
                    path: staging.to_path_buf(),
                    error: io::Error::new(ErrorKind::PermissionDenied, "locked"),
                })
            },
        )
        .unwrap_err();
        let copy_staging = copy_staging.unwrap();
        match &err {
            ShowcaseError::WithLeftover { cause, leftover, cleanup_error } => {
                assert!(matches!(cause.as_ref(), ShowcaseError::AlreadyExists(_)));
                assert_eq!(leftover, &copy_staging);
                assert!(cleanup_error.as_deref().is_some_and(|m| m.contains("locked")));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let msg = err.user_message();
        assert!(msg.contains("locked"), "{msg}");
        assert!(msg.contains(&crate::paths::display_path(&copy_staging)), "{msg}");
    }

    #[test]
    fn unopenable_staging_source_reports_its_own_error_even_when_target_exists() {
        let tmp = TempDir::new("missing-staging");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        let target = docs.join("fixed");
        let err = extract_showcase_to_with_hooks(
            &target,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, t| {
                fs::create_dir(t).unwrap();
                fs::remove_dir_all(staging).unwrap();
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        assert!(matches!(err, ShowcaseError::Io { .. }), "{err:?}");

        let copy_docs = tmp.0.join("copy-docs");
        fs::create_dir_all(&copy_docs).unwrap();
        let mut attempts = 0usize;
        let err = extract_new_copy_with_hooks(
            &copy_docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |staging, t| {
                attempts += 1;
                fs::create_dir(t).unwrap();
                fs::remove_dir_all(staging).unwrap();
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert!(matches!(err, ShowcaseError::Io { .. }), "{err:?}");
    }

    #[test]
    fn copy_numbering_continues_past_collided_number_with_one_look_per_number() {
        let tmp = TempDir::new("copy-continue");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir(docs.join("Marklore 示例 2")).unwrap();

        let mut attempts = 0usize;
        let copy = extract_new_copy_with_hooks(
            &docs,
            SHOWCASE_FOLDER_NAME,
            "1.0.0",
            "zh",
            SAMPLE_ASSETS,
            &mut |_, target| {
                attempts += 1;
                if attempts == 1 {
                    assert_eq!(target, docs.join("Marklore 示例 3"));
                    fs::remove_dir(docs.join("Marklore 示例 2")).unwrap();
                    fs::create_dir(target).unwrap();
                }
            },
            &mut remove_dir_all_matching_identity,
        )
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(copy, docs.join("Marklore 示例 4"));
        assert!(!docs.join("Marklore 示例 2").exists());

        // With 2,500 existing copies and 3 collisions, each number is probed once.
        let parent = Path::new("parent");
        let taken: std::cell::RefCell<BTreeSet<PathBuf>> = std::cell::RefCell::new(
            (2..=2501usize)
                .map(|n| parent.join(format!("{SHOWCASE_FOLDER_NAME} {n}")))
                .collect(),
        );
        let probes = std::cell::Cell::new(0usize);
        let mut seen = BTreeSet::new();
        let mut probe = |p: &Path| {
            probes.set(probes.get() + 1);
            assert!(seen.insert(p.to_path_buf()), "probed twice: {p:?}");
            taken.borrow().contains(p)
        };
        let (cand1, num1) = next_available_copy_path_from_with(parent, SHOWCASE_FOLDER_NAME, 2, &mut probe);
        assert_eq!(num1, 2502);
        assert_eq!(cand1, parent.join("Marklore 示例 2502"));
        let before_retries = probes.get();
        assert_eq!(before_retries, 2501);

        let mut num = num1;
        for expected in [2503usize, 2504, 2505] {
            taken.borrow_mut().insert(parent.join(format!("{SHOWCASE_FOLDER_NAME} {num}")));
            let (next_cand, next_num) =
                next_available_copy_path_from_with(parent, SHOWCASE_FOLDER_NAME, num + 1, &mut probe);
            assert_eq!(next_num, expected);
            assert_eq!(next_cand, parent.join(format!("{SHOWCASE_FOLDER_NAME} {expected}")));
            num = next_num;
        }
        assert_eq!(probes.get(), before_retries + 3);
    }

    #[test]
    fn failure_classification_covers_readonly_and_disk_full() {
        let path = Path::new("target");
        let ro = classify_io_error(path, &io::Error::from(ErrorKind::PermissionDenied));
        assert!(matches!(ro, ShowcaseError::ReadOnly(_)));
        assert!(ro.user_message().contains("只读"));

        let full_win = classify_io_error(path, &io::Error::from_raw_os_error(112));
        assert!(matches!(full_win, ShowcaseError::DiskFull(_)));
        assert!(full_win.user_message().contains("磁盘空间不足"));

        let full_unix = classify_io_error(path, &io::Error::from_raw_os_error(28));
        assert!(matches!(full_unix, ShowcaseError::DiskFull(_)));
    }

    #[test]
    fn extraction_into_unwritable_parent_fails_cleanly_without_leaving_staging() {
        let tmp = TempDir::new("unwritable");
        // A regular file as parent prevents creating staging or target directories.
        let file_parent = tmp.0.join("not-a-dir");
        fs::write(&file_parent, b"locked").unwrap();
        let target = file_parent.join(SHOWCASE_FOLDER_NAME);
        let err = extract_showcase_to(&target, "1.0.0", "zh", SAMPLE_ASSETS).unwrap_err();
        assert!(!matches!(err, ShowcaseError::AlreadyExists(_)));
        assert!(!target.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro_dir = tmp.0.join("ro-dir");
            fs::create_dir_all(&ro_dir).unwrap();
            let mut perms = fs::metadata(&ro_dir).unwrap().permissions();
            perms.set_mode(0o555);
            fs::set_permissions(&ro_dir, perms).unwrap();
            let ro_target = ro_dir.join(SHOWCASE_FOLDER_NAME);
            let res = extract_showcase_to(&ro_target, "1.0.0", "zh", SAMPLE_ASSETS);
            let mut reset = fs::metadata(&ro_dir).unwrap().permissions();
            reset.set_mode(0o755);
            let _ = fs::set_permissions(&ro_dir, reset);
            assert!(matches!(res, Err(ShowcaseError::ReadOnly(_))));
        }
    }

    /// Each Chinese file and its English counterpart.
    const ZH_EN_PAIRS: &[(&str, &str)] = &[
        (SHOWCASE_ROOT_INDEX, SHOWCASE_ROOT_INDEX),
        ("01-快速上手/_目录.md", "01-Getting Started/_目录.md"),
        ("01-快速上手/欢迎使用 Marklore.md", "01-Getting Started/Welcome to Marklore.md"),
        ("01-快速上手/目录与子页.md", "01-Getting Started/Index and Subpages.md"),
        ("01-快速上手/链接与反向链接.md", "01-Getting Started/Links and Backlinks.md"),
        ("01-快速上手/随手记.md", "01-Getting Started/Quick Notes.md"),
        ("02-理工与排版/_目录.md", "02-Science and Typesetting/_目录.md"),
        ("02-理工与排版/傅里叶分析.md", "02-Science and Typesetting/Fourier Analysis.md"),
        ("02-理工与排版/卷积定理.md", "02-Science and Typesetting/Convolution Theorem.md"),
        ("02-理工与排版/采样与图表.md", "02-Science and Typesetting/Sampling and Charts.md"),
        ("02-理工与排版/阅读清单与导出.md", "02-Science and Typesetting/Reading List and Export.md"),
        ("02-理工与排版/assets/filter-response.png", "02-Science and Typesetting/assets/filter-response.png"),
        ("02-理工与排版/assets/sampling-aliasing.svg", "02-Science and Typesetting/assets/sampling-aliasing.svg"),
        ("02-理工与排版/assets/spectrum-overview.svg", "02-Science and Typesetting/assets/spectrum-overview.svg"),
        ("02-理工与排版/assets/window-icon-hann.svg", "02-Science and Typesetting/assets/window-icon-hann.svg"),
        ("02-理工与排版/assets/window-icon-rect.svg", "02-Science and Typesetting/assets/window-icon-rect.svg"),
        ("03-AI与设置/_目录.md", "03-AI and Settings/_目录.md"),
        ("03-AI与设置/与 AI 协作审阅.md", "03-AI and Settings/Reviewing with AI.md"),
        ("03-AI与设置/值得了解的设置.md", "03-AI and Settings/Settings Worth Knowing.md"),
        ("03-AI与设置/assets/ai-conflict-guard.gif", "03-AI and Settings/assets/ai-conflict-guard.gif"),
        ("03-AI与设置/assets/ai-mark-run.gif", "03-AI and Settings/assets/ai-mark-run.gif"),
        ("03-AI与设置/assets/ai-proposal-review.gif", "03-AI and Settings/assets/ai-proposal-review.gif"),
    ];

    fn asset<'a>(assets: &'a [(&str, &[u8])], rel: &str) -> &'a [u8] {
        assets
            .iter()
            .find(|(r, _)| *r == rel)
            .map(|(_, b)| *b)
            .unwrap_or_else(|| panic!("missing embedded showcase file: {rel}"))
    }

    /// Counts of the Markdown features a showcase note demonstrates.
    fn feature_counts(text: &str) -> Vec<(&'static str, usize)> {
        let patterns = [
            "$$", "<details", "<summary", "<a id=", "](", "<img", "```", "```mermaid", "[^",
            "class=\"columns\"", "class=\"column\"", "<kbd>", "\\tag", "\\begin{align}",
        ];
        let mut out: Vec<(&'static str, usize)> =
            patterns.iter().map(|p| (*p, text.matches(p).count())).collect();
        let lines = text.lines().map(str::trim_start);
        out.push(("table rows", lines.clone().filter(|l| l.starts_with('|')).count()));
        out.push(("headings", lines.clone().filter(|l| l.starts_with('#') && l.contains("# ")).count()));
        out.push(("front matter", usize::from(crate::properties::split_front(text).is_some())));
        out
    }

    #[test]
    fn interface_language_picks_the_library() {
        assert_eq!(ShowcaseLang::for_ui(Lang::Zh), ShowcaseLang::Zh);
        assert_eq!(ShowcaseLang::for_ui(Lang::En), ShowcaseLang::En);
        assert_eq!(ShowcaseLang::Zh.code(), "zh");
        assert_eq!(ShowcaseLang::En.code(), "en");
        assert_ne!(ShowcaseLang::Zh.folder_name(), ShowcaseLang::En.folder_name());
        assert_eq!(ShowcaseLang::Zh.assets().len(), SHOWCASE_ZH_FILES.len());
        assert_eq!(ShowcaseLang::En.assets().len(), SHOWCASE_EN_FILES.len());
    }

    #[test]
    fn embedded_en_library_mirrors_every_zh_file_and_feature() {
        assert_eq!(SHOWCASE_EN_FILES.len(), 22);
        assert_eq!(ZH_EN_PAIRS.len(), SHOWCASE_ZH_FILES.len());
        for (zh, en) in ZH_EN_PAIRS {
            let zb = asset(SHOWCASE_ZH_FILES, zh);
            let eb = asset(SHOWCASE_EN_FILES, en);
            assert!(!eb.is_empty(), "empty English showcase file: {en}");
            if zh.ends_with(".md") {
                let zt = std::str::from_utf8(zb).unwrap();
                let et = std::str::from_utf8(eb).unwrap();
                assert_eq!(feature_counts(zt), feature_counts(et), "{zh} vs {en}");
            } else if zh.ends_with(".svg") {
                let et = std::str::from_utf8(eb).unwrap();
                assert!(
                    !et.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                    "Chinese text left in {en}"
                );
            }
        }
        for (en, _) in SHOWCASE_EN_FILES {
            assert!(ZH_EN_PAIRS.iter().any(|(_, e)| e == en), "unpaired English file: {en}");
        }
    }

    #[test]
    fn both_libraries_extract_to_their_own_folders_without_mixing() {
        let tmp = TempDir::new("both-langs");
        let docs = tmp.0.join("docs");
        fs::create_dir_all(&docs).unwrap();
        let open = |lang: ShowcaseLang| {
            prepare_open_with(
                ShowcaseDataSource::AppData,
                None,
                Some(&docs),
                lang.folder_name(),
                "1.0.0",
                lang.code(),
                lang.assets(),
            )
            .unwrap()
        };

        let zh_dir = docs.join(SHOWCASE_FOLDER_NAME);
        assert_eq!(open(ShowcaseLang::Zh), ShowcaseOpenOutcome::Ready(zh_dir.clone()));
        // The user edits the Chinese copy; opening in English must leave it alone.
        let zh_note = zh_dir.join("01-快速上手/随手记.md");
        fs::write(&zh_note, "# 随手记\n我的改动\n").unwrap();

        let en_dir = docs.join(SHOWCASE_FOLDER_NAME_EN);
        assert_eq!(open(ShowcaseLang::En), ShowcaseOpenOutcome::Ready(en_dir.clone()));
        assert_eq!(fs::read_to_string(&zh_note).unwrap(), "# 随手记\n我的改动\n");
        for (rel, bytes) in SHOWCASE_EN_FILES {
            assert_eq!(fs::read(en_dir.join(rel)).unwrap(), *bytes, "{rel}");
        }
        assert!(!en_dir.join("01-快速上手").exists());
        assert!(!zh_dir.join("01-Getting Started").exists());

        let manifest = |dir: &Path| parse_manifest(&fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap()).unwrap();
        assert_eq!(manifest(&zh_dir).lang, "zh");
        assert_eq!(manifest(&en_dir).lang, "en");
        assert_eq!(manifest(&en_dir).files.len(), SHOWCASE_EN_FILES.len());

        // Reopening the untouched English copy needs no prompt.
        assert_eq!(open(ShowcaseLang::En), ShowcaseOpenOutcome::Ready(en_dir.clone()));
        // A folder whose manifest records the other language is not this library.
        assert_eq!(
            inspect_showcase_dir(&en_dir, "1.0.0", "zh", SHOWCASE_EN_FILES),
            ShowcaseFolderState::Foreign
        );
    }
}
