//! Data folder resolution, portable mode, and startup block messages shared by
//! the desktop window and the headless MCP server.

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::i18n::{t, tf};

pub const START_MARKLORE: &str = "请先启动一次 Marklore，再重新连接 AI 助手。"; // i18n-key
pub const DATA_DIR_ENV: &str = "MARKLORE_DATA_DIR";
pub const LEGACY_DATA_DIR_ENV: &str = "FOLIO_DATA_DIR";
pub const SESSION_FILE: &str = "marklore-gate.session";
pub const APPDATA_SUBDIR: &str = "Marklore";
const DATA_MARKER: &str = "marklore.data";
const DATA_MARKER_BODY: &str = "Marklore data folder.\n";
pub const FOREIGN_APPDATA_NOTICE: &str =
    "数据目录 %APPDATA%\\Marklore 里已有其他程序的文件，本次使用程序所在文件夹。"; // i18n-key

pub const PORTABLE_FOLDER: &str = "data";
pub const DISABLED_MARK: &str = "DISABLED";
pub const UNINSTALLER: &str = "Uninstall Marklore.exe";
const ELECTRON_BACKUP_SUBDIR: &str = "Marklore-Electron";
const ELECTRON_MARKERS: &[&str] = &[
    "Local Storage",
    "Session Storage",
    "Preferences",
    "Local State",
    "Network",
    "Code Cache",
    "GPUCache",
    "IndexedDB",
    "Partitions",
];
pub const ELECTRON_CLOSE_PROMPT: &str = "请先关闭旧版 Marklore（Electron），然后重试"; // i18n-key
const OWN_DATA: &[&str] = &[
    "marklore-gate.session",
    "marklore-gate.settings",
    "marklore-gate.recent",
    "marklore-gate.image-dirs",
    "marklore-gate.ai",
    "marklore-gate.start-folds",
    "marklore-gate.last-move",
    "fonts",
    "marklore-gate-backups",
];

static DATA: OnceLock<DataPaths> = OnceLock::new();

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DataSource {
    Env,
    Portable,
    #[default]
    ExeDir,
    AppData,
}

impl DataSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Env => "环境变量", // i18n-key
            Self::Portable => "便携", // i18n-key
            Self::ExeDir => "程序所在文件夹", // i18n-key
            Self::AppData => "用户数据目录", // i18n-key
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DataDirInfo {
    pub path: String,
    pub source: DataSource,
    pub foreign_appdata_notice: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub enum AppDataRoot {
    System,
    /// Script runs (tests) never look at the user's AppData.
    Off,
    Fixed(Option<PathBuf>),
}

impl AppDataRoot {
    fn resolve(&self) -> Option<PathBuf> {
        match self {
            Self::System => roaming_app_data(),
            Self::Off => None,
            Self::Fixed(path) => path.clone(),
        }
    }
}

#[cfg(all(windows, not(test)))]
#[repr(C)]
struct KnownFolderGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

// FOLDERID_RoamingAppData: {3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}
#[cfg(all(windows, not(test)))]
const FOLDERID_ROAMING_APPDATA: KnownFolderGuid = KnownFolderGuid {
    data1: 0x3EB6_85DB,
    data2: 0x65F9,
    data3: 0x4CF6,
    data4: [0xA0, 0x3A, 0xE3, 0xEF, 0x65, 0x72, 0x9F, 0x3D],
};

// FOLDERID_Documents: {FDD39AD0-238F-46AF-ADB4-6C85480369C7}
#[cfg(all(windows, not(test)))]
const FOLDERID_DOCUMENTS: KnownFolderGuid = KnownFolderGuid {
    data1: 0xFDD3_9AD0,
    data2: 0x238F,
    data3: 0x46AF,
    data4: [0xAD, 0xB4, 0x6C, 0x85, 0x48, 0x03, 0x69, 0xC7],
};

#[cfg(all(windows, not(test)))]
fn known_folder(rfid: &KnownFolderGuid) -> Option<PathBuf> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr::null_mut;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const KnownFolderGuid,
            flags: u32,
            token: *mut c_void,
            path: *mut *mut u16,
        ) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    let mut raw: *mut u16 = null_mut();
    // SAFETY: valid GUID pointer and out-pointer; SHGetKnownFolderPath allocates `raw` via CoTaskMemAlloc on S_OK.
    let hr = unsafe { SHGetKnownFolderPath(rfid, 0, null_mut(), &mut raw) };
    if hr < 0 || raw.is_null() {
        if !raw.is_null() {
            // SAFETY: non-null pointer allocated by SHGetKnownFolderPath.
            unsafe { CoTaskMemFree(raw as *mut c_void) };
        }
        return None;
    }
    let mut len = 0usize;
    // SAFETY: `raw` is a NUL-terminated UTF-16 buffer allocated by SHGetKnownFolderPath until CoTaskMemFree.
    unsafe {
        while *raw.add(len) != 0 {
            len += 1;
        }
        let os = OsString::from_wide(std::slice::from_raw_parts(raw, len));
        CoTaskMemFree(raw as *mut c_void);
        (!os.is_empty()).then(|| PathBuf::from(os))
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_unix_absolute(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.is_absolute()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().starts_with('/')
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_home_dir_from(val: Option<OsString>) -> Option<PathBuf> {
    let raw = val.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    is_unix_absolute(&path).then_some(path)
}

#[cfg(all(windows, not(test)))]
fn roaming_app_data() -> Option<PathBuf> {
    known_folder(&FOLDERID_ROAMING_APPDATA)
}

#[cfg(all(target_os = "macos", not(test)))]
fn roaming_app_data() -> Option<PathBuf> {
    macos_home_dir_from(std::env::var_os("HOME")).map(|h| h.join("Library/Application Support"))
}

#[cfg(not(any(all(windows, not(test)), all(target_os = "macos", not(test)))))]
fn roaming_app_data() -> Option<PathBuf> {
    None
}

#[cfg(all(windows, not(test)))]
pub fn system_documents_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_DOCUMENTS)
}

#[cfg(all(target_os = "macos", not(test)))]
pub fn system_documents_dir() -> Option<PathBuf> {
    macos_home_dir_from(std::env::var_os("HOME")).map(|h| h.join("Documents"))
}

#[cfg(not(any(all(windows, not(test)), all(target_os = "macos", not(test)))))]
pub fn system_documents_dir() -> Option<PathBuf> {
    None
}

fn write_marker(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

fn create_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

fn rename_path(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

fn remove_dir_all(path: &Path) -> io::Result<()> {
    fs::remove_dir_all(path)
}

fn copy_file(from: &Path, to: &Path) -> io::Result<u64> {
    fs::copy(from, to)
}

pub fn is_abs_env_path(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || s.starts_with(r"\\")
}

pub fn parse_env_dir_with_cwd(val: Option<OsString>, cwd: &Path) -> Option<PathBuf> {
    let raw = val.filter(|v| !v.is_empty() && v.to_str().is_none_or(|s| !s.trim().is_empty()))?;
    let path = PathBuf::from(raw);
    if is_abs_env_path(&path) {
        Some(path)
    } else {
        Some(cwd.join(path))
    }
}

fn resolve_env_dir(
    primary: Option<OsString>,
    legacy: Option<OsString>,
    allow_legacy: bool,
    cwd: &Path,
) -> Option<PathBuf> {
    parse_env_dir_with_cwd(primary, cwd)
        .or_else(|| allow_legacy.then(|| parse_env_dir_with_cwd(legacy, cwd)).flatten())
}

pub fn resolve_mcp_env_dir(
    primary: Option<OsString>,
    legacy: Option<OsString>,
    cwd: &Path,
) -> Option<PathBuf> {
    resolve_env_dir(primary, legacy, true, cwd)
}

fn parse_env_dir(val: Option<OsString>) -> Option<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    parse_env_dir_with_cwd(val, &cwd)
}

fn own_data_markers() -> impl Iterator<Item = &'static str> {
    OWN_DATA.iter().copied().filter(|&name| name != "fonts")
}

fn has_own_data(dir: &Path) -> bool {
    own_data_markers().any(|name| dir.join(name).exists())
}

fn has_exe_dir_data(exe_dir: &Path) -> bool {
    exe_dir.join(DATA_MARKER).is_file() || has_own_data(exe_dir)
}

fn has_uninstaller(exe_dir: &Path) -> bool {
    if exe_dir.join(UNINSTALLER).exists() {
        return true;
    }
    let Ok(entries) = fs::read_dir(exe_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        lower.starts_with("uninstall") && lower.ends_with(".exe")
    })
}

fn norm_win_path(path: &Path) -> String {
    let plain = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    let replaced = plain.replace('/', "\\");
    let trimmed = replaced.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\").to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn system_install_roots() -> Vec<PathBuf> {
    #[cfg(test)]
    {
        Vec::new()
    }
    #[cfg(not(test))]
    {
        let mut roots = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(p) = parse_env_dir(std::env::var_os(key)) {
                roots.push(p);
            }
        }
        if let Some(local) = parse_env_dir(std::env::var_os("LOCALAPPDATA")) {
            roots.push(local.join("Programs"));
        }
        roots
    }
}

fn is_macos_app_bundle(exe_dir: &Path) -> bool {
    let norm = norm_win_path(exe_dir);
    let parts: Vec<&str> = norm.split('\\').filter(|s| !s.is_empty()).collect();
    let len = parts.len();
    len >= 3
        && parts[len - 1] == "macos"
        && parts[len - 2] == "contents"
        && parts[len - 3].ends_with(".app")
        && parts[len - 3].len() > ".app".len()
}

fn is_installed_copy(exe_dir: &Path, has_uninstaller: bool, install_roots: &[PathBuf]) -> bool {
    if has_uninstaller || is_macos_app_bundle(exe_dir) {
        return true;
    }
    let norm = norm_win_path(exe_dir);
    if install_roots.iter().any(|root| {
        let r = norm_win_path(root);
        !r.is_empty() && (norm == r || norm.starts_with(&format!("{r}\\")))
    }) {
        return true;
    }
    let parts: Vec<&str> = norm.split('\\').filter(|s| !s.is_empty()).collect();
    parts.iter().any(|&p| p == "program files" || p == "program files (x86)")
        || parts.windows(3).any(|w| w == ["appdata", "local", "programs"])
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderState {
    Absent,
    NotADir,
    Dir(Vec<String>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataDirProbe {
    pub exe_dir_has_data: bool,
    pub installed: bool,
    pub app_data_available: bool,
    pub marklore_dir: FolderState,
    pub electron_backup_exists: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NormalDataAction {
    UseExeDir { foreign_appdata: bool },
    CreateAppData,
    AdoptAppData { write_marker: bool },
    MoveElectronProfile,
    BlockElectronConflict,
    BlockForeignAppData,
    BlockAppDataUnavailable,
}

fn has_entry(entries: &[String], name: &str) -> bool {
    entries.iter().any(|e| e.eq_ignore_ascii_case(name))
}

pub fn decide_normal_data_dir(probe: &DataDirProbe) -> NormalDataAction {
    if probe.exe_dir_has_data {
        return NormalDataAction::UseExeDir { foreign_appdata: false };
    }
    if !probe.app_data_available {
        return if probe.installed {
            NormalDataAction::BlockAppDataUnavailable
        } else {
            NormalDataAction::UseExeDir { foreign_appdata: false }
        };
    }
    match &probe.marklore_dir {
        FolderState::Absent => NormalDataAction::CreateAppData,
        FolderState::NotADir => {
            if probe.installed {
                NormalDataAction::BlockForeignAppData
            } else {
                NormalDataAction::UseExeDir { foreign_appdata: true }
            }
        }
        FolderState::Dir(entries) => {
            if has_entry(entries, DATA_MARKER) {
                NormalDataAction::AdoptAppData { write_marker: false }
            } else if entries.is_empty() {
                NormalDataAction::AdoptAppData { write_marker: true }
            } else if ELECTRON_MARKERS.iter().any(|m| has_entry(entries, m)) {
                if probe.electron_backup_exists {
                    NormalDataAction::BlockElectronConflict
                } else {
                    NormalDataAction::MoveElectronProfile
                }
            } else if own_data_markers().any(|own| has_entry(entries, own)) {
                NormalDataAction::AdoptAppData { write_marker: true }
            } else if probe.installed {
                NormalDataAction::BlockForeignAppData
            } else {
                NormalDataAction::UseExeDir { foreign_appdata: true }
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StartupBlock {
    NeedsDesktop,
    ElectronBackupExists {
        marklore: PathBuf,
        electron: PathBuf,
    },
    ElectronMoveFailed {
        marklore: PathBuf,
        electron: PathBuf,
        error: String,
    },
    ForeignAppData {
        marklore: PathBuf,
    },
    AppDataUnavailable {
        path: Option<PathBuf>,
        error: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetryChoice {
    Retry,
    Exit,
}

impl StartupBlock {
    pub fn dialog_text(&self) -> (String, bool) {
        let plain = |p: &Path| crate::paths::strip_verbatim_prefix(&p.to_string_lossy());
        match self {
            Self::NeedsDesktop => (t(START_MARKLORE).into(), false),
            Self::ElectronBackupExists { marklore, electron } => (
                tf!(
                    "检测到旧版 Marklore（Electron）的个人数据目录，但备份目录已存在，无法自动迁移：\n{marklore}\n{electron}\n\n为避免覆盖数据，两个文件夹均未改动。请手动处理后再启动 Marklore。",
                    marklore => plain(marklore),
                    electron => plain(electron),
                ),
                false,
            ),
            Self::ElectronMoveFailed { marklore, electron, error } => (
                tf!(
                    "{prompt}\n\n无法将旧版数据目录：\n{marklore}\n移至：\n{electron}\n\n原因：{error}",
                    prompt => t(ELECTRON_CLOSE_PROMPT),
                    marklore => plain(marklore),
                    electron => plain(electron),
                    error => error,
                ),
                true,
            ),
            Self::ForeignAppData { marklore } => (
                tf!(
                    "数据目录已存在其他程序的文件，安装版 Marklore 不会写入该目录或程序安装目录：\n{marklore}\n\n请移走或清空该文件夹后再启动 Marklore。",
                    marklore => plain(marklore),
                ),
                false,
            ),
            Self::AppDataUnavailable { path, error } => {
                let msg = match path {
                    Some(p) => tf!(
                        "无法创建或访问用户数据目录：\n{path}。\n安装版 Marklore 不会将数据写入程序安装目录。\n\n原因：{error}",
                        path => plain(p),
                        error => error,
                    ),
                    None => tf!(
                        "无法创建或访问用户数据目录。\n安装版 Marklore 不会将数据写入程序安装目录。\n\n原因：{error}",
                        error => error,
                    ),
                };
                (msg, false)
            }
        }
    }
}

fn probe_folder(candidate: &Path) -> FolderState {
    match fs::symlink_metadata(candidate) {
        Err(e) if e.kind() == ErrorKind::NotFound => FolderState::Absent,
        Err(_) => FolderState::NotADir,
        Ok(meta) if !meta.is_dir() => FolderState::NotADir,
        Ok(_) => {
            let Ok(entries) = fs::read_dir(candidate) else {
                return FolderState::NotADir;
            };
            let names: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            FolderState::Dir(names)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolveMode {
    Desktop { retire: bool },
    ReadOnly,
}

fn resolve_normal_with(
    mode: ResolveMode,
    exe_dir: &Path,
    installed: bool,
    app_data: &AppDataRoot,
    mut rename_fn: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(PathBuf, DataSource, bool), StartupBlock> {
    let roaming = app_data.resolve();
    let (marklore, electron, marklore_dir, electron_backup_exists) = match &roaming {
        Some(r) => {
            let m = r.join(APPDATA_SUBDIR);
            let e = r.join(ELECTRON_BACKUP_SUBDIR);
            let m_state = probe_folder(&m);
            let e_exists = fs::symlink_metadata(&e).is_ok();
            (Some(m), Some(e), m_state, e_exists)
        }
        None => (None, None, FolderState::Absent, false),
    };
    let probe = DataDirProbe {
        exe_dir_has_data: !is_macos_app_bundle(exe_dir) && has_exe_dir_data(exe_dir),
        installed,
        app_data_available: roaming.is_some(),
        marklore_dir,
        electron_backup_exists,
    };
    match decide_normal_data_dir(&probe) {
        NormalDataAction::CreateAppData | NormalDataAction::MoveElectronProfile
            if mode == ResolveMode::ReadOnly => Err(StartupBlock::NeedsDesktop),
        NormalDataAction::UseExeDir { foreign_appdata } => {
            Ok((exe_dir.to_path_buf(), DataSource::ExeDir, foreign_appdata))
        }
        NormalDataAction::CreateAppData => {
            let dir = marklore.expect("roaming available");
            match ensure_dir(&dir).and_then(|()| write_marker(&dir.join(DATA_MARKER), DATA_MARKER_BODY)) {
                Ok(()) => Ok((dir, DataSource::AppData, false)),
                Err(e) if installed => Err(StartupBlock::AppDataUnavailable {
                    path: Some(dir),
                    error: e.to_string(),
                }),
                Err(_) => Ok((exe_dir.to_path_buf(), DataSource::ExeDir, false)),
            }
        }
        NormalDataAction::AdoptAppData { write_marker: need_marker } => {
            let dir = marklore.expect("roaming available");
            if mode == ResolveMode::ReadOnly
                && matches!(&probe.marklore_dir, FolderState::Dir(entries) if entries.is_empty())
            {
                return Err(StartupBlock::NeedsDesktop);
            }
            if need_marker && mode != ResolveMode::ReadOnly {
                if let Err(e) = write_marker(&dir.join(DATA_MARKER), DATA_MARKER_BODY) {
                    return if installed {
                        Err(StartupBlock::AppDataUnavailable {
                            path: Some(dir),
                            error: e.to_string(),
                        })
                    } else {
                        Ok((exe_dir.to_path_buf(), DataSource::ExeDir, false))
                    };
                }
            }
            Ok((dir, DataSource::AppData, false))
        }
        NormalDataAction::MoveElectronProfile => {
            let src = marklore.expect("roaming available");
            let dst = electron.expect("roaming available");
            if let Err(e) = rename_fn(&src, &dst) {
                if src.join(DATA_MARKER).is_file() {
                    return Ok((src, DataSource::AppData, false));
                }
                let won_rename = fs::symlink_metadata(&dst).is_ok()
                    && match probe_folder(&src) {
                        FolderState::Absent => true,
                        FolderState::Dir(entries) => entries.is_empty(),
                        FolderState::NotADir => false,
                    };
                if !won_rename {
                    return Err(StartupBlock::ElectronMoveFailed {
                        marklore: src,
                        electron: dst,
                        error: e.to_string(),
                    });
                }
            }
            match ensure_dir(&src).and_then(|()| write_marker(&src.join(DATA_MARKER), DATA_MARKER_BODY)) {
                Ok(()) => Ok((src, DataSource::AppData, false)),
                Err(e) => {
                    if src.join(DATA_MARKER).is_file() {
                        return Ok((src, DataSource::AppData, false));
                    }
                    if installed {
                        Err(StartupBlock::AppDataUnavailable {
                            path: Some(src),
                            error: e.to_string(),
                        })
                    } else {
                        Ok((exe_dir.to_path_buf(), DataSource::ExeDir, false))
                    }
                }
            }
        }
        NormalDataAction::BlockElectronConflict => Err(StartupBlock::ElectronBackupExists {
            marklore: marklore.expect("roaming available"),
            electron: electron.expect("roaming available"),
        }),
        NormalDataAction::BlockForeignAppData => Err(StartupBlock::ForeignAppData {
            marklore: marklore.expect("roaming available"),
        }),
        NormalDataAction::BlockAppDataUnavailable => Err(StartupBlock::AppDataUnavailable {
            path: None,
            error: t("系统未返回 AppData 目录").into(),
        }),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PortableStatus {
    #[default]
    Unavailable,
    Installed,
    Off,
    On,
}

#[derive(Clone, Debug)]
pub struct DataPaths {
    exe_dir: PathBuf,
    portable: PathBuf,
    active: PathBuf,
    source: DataSource,
    state: PortableStatus,
    foreign_appdata: bool,
    app_data: AppDataRoot,
    allow_portable: bool,
    install_roots: Vec<PathBuf>,
}

impl DataPaths {
    #[cfg(test)]
    fn resolve_checked(
        executable: &Path,
        allow_portable: bool,
        retire: bool,
        env_dir: Option<PathBuf>,
        app_data: AppDataRoot,
        install_roots: &[PathBuf],
        on_block: impl FnMut(&StartupBlock) -> RetryChoice,
    ) -> Result<Self, StartupBlock> {
        Self::resolve_checked_with(
            executable,
            allow_portable,
            retire,
            env_dir,
            app_data,
            install_roots,
            on_block,
            |_| false,
        )
    }

    pub fn resolve_checked_with(
        executable: &Path,
        allow_portable: bool,
        retire: bool,
        env_dir: Option<PathBuf>,
        app_data: AppDataRoot,
        install_roots: &[PathBuf],
        on_block: impl FnMut(&StartupBlock) -> RetryChoice,
        portable_pipe_active: impl FnMut(&Path) -> bool,
    ) -> Result<Self, StartupBlock> {
        Self::resolve_with(
            executable, allow_portable, ResolveMode::Desktop { retire }, env_dir,
            app_data, install_roots, on_block, portable_pipe_active,
        )
    }

    pub fn resolve_readonly_with(
        executable: &Path,
        allow_portable: bool,
        env_dir: Option<PathBuf>,
        app_data: AppDataRoot,
        install_roots: &[PathBuf],
        portable_pipe_active: impl FnMut(&Path) -> bool,
    ) -> Result<Self, StartupBlock> {
        Self::resolve_with(
            executable,
            allow_portable,
            ResolveMode::ReadOnly,
            env_dir,
            app_data,
            install_roots,
            |_| RetryChoice::Exit,
            portable_pipe_active,
        )
    }

    pub fn is_still_active(&self) -> bool {
        self.is_still_active_with(is_data_dir_pipe_active)
    }

    pub fn is_still_active_with(&self, mut portable_pipe_active: impl FnMut(&Path) -> bool) -> bool {
        if !matches!(
            fs::symlink_metadata(self.active.join(DISABLED_MARK)),
            Err(e) if e.kind() == ErrorKind::NotFound
        ) {
            return false;
        }
        let env_dir = (self.source == DataSource::Env).then(|| self.active.clone());
        let Ok(now) = Self::resolve_with(
            &self.exe_dir.join("marklore.exe"),
            self.allow_portable,
            ResolveMode::ReadOnly,
            env_dir,
            self.app_data.clone(),
            &self.install_roots,
            |_| RetryChoice::Exit,
            |path| self.source != DataSource::Portable && portable_pipe_active(path),
        ) else {
            return false;
        };
        if now.source != self.source {
            return false;
        }
        if cfg!(windows) {
            norm_win_path(&now.active) == norm_win_path(&self.active)
        } else {
            now.active == self.active
        }
    }

    fn resolve_with(
        executable: &Path,
        allow_portable: bool,
        mode: ResolveMode,
        env_dir: Option<PathBuf>,
        app_data: AppDataRoot,
        install_roots: &[PathBuf],
        mut on_block: impl FnMut(&StartupBlock) -> RetryChoice,
        mut portable_pipe_active: impl FnMut(&Path) -> bool,
    ) -> Result<Self, StartupBlock> {
        let exe_dir = executable.parent().unwrap_or(Path::new(".")).to_path_buf();
        let portable = exe_dir.join(PORTABLE_FOLDER);
        let in_bundle = is_macos_app_bundle(&exe_dir);
        let installed = in_bundle
            || (allow_portable && is_installed_copy(&exe_dir, has_uninstaller(&exe_dir), install_roots));

        if let Some(dir) = env_dir {
            if mode == ResolveMode::ReadOnly {
                if !dir.is_dir() {
                    return Err(StartupBlock::NeedsDesktop);
                }
            } else {
                let _ = ensure_dir(&dir);
            }
            let state = if installed { PortableStatus::Installed } else { PortableStatus::Unavailable };
            return Ok(Self {
                exe_dir,
                portable,
                active: dir,
                source: DataSource::Env,
                state,
                foreign_appdata: false,
                app_data,
                allow_portable,
                install_roots: install_roots.to_vec(),
            });
        }

        if allow_portable && !installed {
            let disabled = portable.is_dir() && portable.join(DISABLED_MARK).exists();
            let in_use = disabled && portable_pipe_active(&portable);
            if disabled && !in_use && matches!(mode, ResolveMode::Desktop { retire: true }) {
                retire_disabled(&portable);
            }
            if in_use || (portable.is_dir() && !portable.join(DISABLED_MARK).exists()) {
                return Ok(Self {
                    exe_dir,
                    portable: portable.clone(),
                    active: portable,
                    source: DataSource::Portable,
                    state: PortableStatus::On,
                    foreign_appdata: false,
                    app_data,
                    allow_portable,
                    install_roots: install_roots.to_vec(),
                });
            }
        }

        let (active, source, foreign_appdata) = loop {
            match resolve_normal_with(mode, &exe_dir, installed, &app_data, rename_path) {
                Ok(res) => break res,
                Err(block) => {
                    let choice = on_block(&block);
                    if matches!(block, StartupBlock::ElectronMoveFailed { .. })
                        && choice == RetryChoice::Retry
                    {
                        continue;
                    }
                    return Err(block);
                }
            }
        };
        if mode == ResolveMode::ReadOnly && !active.is_dir() {
            return Err(StartupBlock::NeedsDesktop);
        }
        let state = if !allow_portable {
            PortableStatus::Unavailable
        } else if installed {
            PortableStatus::Installed
        } else {
            PortableStatus::Off
        };
        Ok(Self {
            exe_dir,
            portable,
            active,
            source,
            state,
            foreign_appdata,
            app_data,
            allow_portable,
            install_roots: install_roots.to_vec(),
        })
    }

    #[cfg(test)]
    fn resolve(
        executable: &Path,
        allow_portable: bool,
        retire: bool,
        env_dir: Option<PathBuf>,
        app_data: AppDataRoot,
    ) -> Self {
        Self::resolve_checked(executable, allow_portable, retire, env_dir, app_data, &[], |_| RetryChoice::Exit)
            .expect("resolve without block")
    }

    fn resolve_current_checked_with(
        allow_portable: bool,
        mode: ResolveMode,
        allow_legacy_env: bool,
        app_data: AppDataRoot,
        install_roots: Option<&[PathBuf]>,
        on_block: impl FnMut(&StartupBlock) -> RetryChoice,
        portable_pipe_active: impl FnMut(&Path) -> bool,
    ) -> Result<Self, StartupBlock> {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let env_dir = resolve_env_dir(
            std::env::var_os(DATA_DIR_ENV),
            std::env::var_os(LEGACY_DATA_DIR_ENV),
            allow_legacy_env,
            &cwd,
        );
        let owned_roots;
        let roots = match install_roots {
            Some(r) => r,
            None => {
                owned_roots = system_install_roots();
                &owned_roots
            }
        };
        Self::resolve_with(
            &exe,
            allow_portable,
            mode,
            env_dir,
            app_data,
            roots,
            on_block,
            portable_pipe_active,
        )
    }

    pub fn resolve_current_with(
        allow_portable: bool,
        retire: bool,
        app_data: AppDataRoot,
        install_roots: Option<&[PathBuf]>,
        portable_pipe_active: impl FnMut(&Path) -> bool,
    ) -> Self {
        Self::resolve_current_checked_with(
            allow_portable,
            ResolveMode::Desktop { retire },
            false,
            app_data,
            install_roots,
            |_| RetryChoice::Exit,
            portable_pipe_active,
        )
        .unwrap_or_else(|_| Self {
            exe_dir: PathBuf::from("."),
            portable: PathBuf::from("data"),
            active: PathBuf::from("."),
            source: DataSource::ExeDir,
            state: PortableStatus::Unavailable,
            foreign_appdata: false,
            app_data: AppDataRoot::Off,
            allow_portable: false,
            install_roots: Vec::new(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.active
    }

    pub fn exe_dir(&self) -> &Path {
        &self.exe_dir
    }

    pub fn source(&self) -> DataSource {
        self.source
    }

    pub fn state(&self) -> PortableStatus {
        self.state
    }

    pub fn info(&self) -> DataDirInfo {
        DataDirInfo {
            path: crate::paths::strip_verbatim_prefix(&self.active.to_string_lossy()),
            source: self.source,
            foreign_appdata_notice: self.foreign_appdata.then_some(FOREIGN_APPDATA_NOTICE),
        }
    }

    pub fn switch(&self, enable: bool) -> io::Result<()> {
        match (self.state, enable) {
            (PortableStatus::Off, true) => self.enable(),
            (PortableStatus::On, false) => self.disable(),
            (PortableStatus::On, true) | (PortableStatus::Off, false) => Ok(()),
            (PortableStatus::Unavailable | PortableStatus::Installed, _) => {
                Err(io::Error::new(ErrorKind::Unsupported, t("当前版本不支持便携模式")))
            }
        }
    }

    fn disable(&self) -> io::Result<()> {
        let roaming = self.app_data.resolve();
        let (marklore, electron, marklore_dir, electron_backup_exists) = match &roaming {
            Some(r) => {
                let m = r.join(APPDATA_SUBDIR);
                let e = r.join(ELECTRON_BACKUP_SUBDIR);
                (Some(m.clone()), Some(e.clone()), probe_folder(&m), fs::symlink_metadata(&e).is_ok())
            }
            None => (None, None, FolderState::Absent, false),
        };
        let probe = DataDirProbe {
            exe_dir_has_data: has_exe_dir_data(&self.exe_dir),
            installed: false,
            app_data_available: roaming.is_some(),
            marklore_dir,
            electron_backup_exists,
        };
        let (target, create_fresh, need_marker) = match decide_normal_data_dir(&probe) {
            NormalDataAction::UseExeDir { .. } => (self.exe_dir.clone(), false, false),
            NormalDataAction::CreateAppData => (marklore.expect("roaming available"), true, true),
            NormalDataAction::AdoptAppData { write_marker: need } => {
                (marklore.expect("roaming available"), false, need)
            }
            NormalDataAction::MoveElectronProfile => {
                let src = marklore.expect("roaming available");
                let dst = electron.expect("roaming available");
                rename_path(&src, &dst).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        StartupBlock::ElectronMoveFailed {
                            marklore: src.clone(),
                            electron: dst,
                            error: e.to_string(),
                        }
                        .dialog_text()
                        .0,
                    )
                })?;
                (src, true, true)
            }
            NormalDataAction::BlockElectronConflict => {
                return Err(io::Error::other(
                    StartupBlock::ElectronBackupExists {
                        marklore: marklore.expect("roaming available"),
                        electron: electron.expect("roaming available"),
                    }
                    .dialog_text()
                    .0,
                ));
            }
            NormalDataAction::BlockForeignAppData => {
                return Err(io::Error::other(
                    StartupBlock::ForeignAppData {
                        marklore: marklore.expect("roaming available"),
                    }
                    .dialog_text()
                    .0,
                ));
            }
            NormalDataAction::BlockAppDataUnavailable => {
                return Err(io::Error::other(
                    StartupBlock::AppDataUnavailable {
                        path: None,
                        error: t("系统未返回 AppData 目录").into(),
                    }
                    .dialog_text()
                    .0,
                ));
            }
        };

        if create_fresh {
            let parent = target.parent().unwrap_or(Path::new("."));
            ensure_dir(parent)?;
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| APPDATA_SUBDIR.to_string());
            let staging = parent.join(format!("{name}.partial-{}", std::process::id()));
            create_dir(&staging)?;
            let res = copy_data(&self.portable, &staging)
                .and_then(|()| {
                    if need_marker {
                        write_marker(&staging.join(DATA_MARKER), DATA_MARKER_BODY)
                    } else {
                        Ok(())
                    }
                })
                .and_then(|()| rename_path(&staging, &target));
            if res.is_err() {
                let _ = remove_dir_all(&staging);
                return res;
            }
        } else {
            ensure_dir(&target)?;
            for name in OWN_DATA {
                if target.join(name).symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err(io::Error::new(ErrorKind::InvalidData, t("无法迁移指向其他位置的数据链接")));
                }
            }
            let staging = target.join(format!(".marklore-switch.partial-{}", std::process::id()));
            create_dir(&staging)?;
            let copy_res = copy_data(&self.portable, &staging).and_then(|()| {
                if need_marker {
                    write_marker(&staging.join(DATA_MARKER), DATA_MARKER_BODY)
                } else {
                    Ok(())
                }
            });
            if copy_res.is_err() {
                let _ = remove_dir_all(&staging);
                return copy_res;
            }
            let swap_res = commit_staged_entries(&staging, &target, need_marker);
            let _ = remove_dir_all(&staging);
            swap_res?;
        }
        write_marker(
            &self.portable.join(DISABLED_MARK),
            "Marklore portable mode was switched off.\n",
        )
    }

    pub fn cancel_switch(&self, enable: bool) -> io::Result<()> {
        let marker = self.portable.join(DISABLED_MARK);
        if enable {
            write_marker(&marker, "Marklore portable mode change was canceled.\n")?;
            retire_disabled(&self.portable);
            Ok(())
        } else {
            remove_file(&marker)
        }
    }

    fn enable(&self) -> io::Result<()> {
        if self.portable.try_exists()? {
            return Err(io::Error::new(ErrorKind::AlreadyExists, t("程序目录中已有 data 文件夹")));
        }
        let staging = self.exe_dir.join(format!("data.partial-{}", std::process::id()));
        create_dir(&staging)?;
        let result = copy_data(&self.active, &staging).and_then(|()| rename_path(&staging, &self.portable));
        if result.is_err() {
            let _ = remove_dir_all(&staging);
        }
        result
    }
}

pub fn init_with(
    allow_portable: bool,
    retire: bool,
    allow_legacy_env: bool,
    app_data: AppDataRoot,
    install_roots: Option<&[PathBuf]>,
    on_block: impl FnMut(&StartupBlock) -> RetryChoice,
    portable_pipe_active: impl FnMut(&Path) -> bool,
) -> Result<(), StartupBlock> {
    let paths = DataPaths::resolve_current_checked_with(
        allow_portable,
        ResolveMode::Desktop { retire },
        allow_legacy_env,
        app_data,
        install_roots,
        on_block,
        portable_pipe_active,
    )?;
    let _ = DATA.set(paths);
    Ok(())
}

pub fn init_headless() -> Result<(), StartupBlock> {
    let paths = DataPaths::resolve_current_checked_with(
        cfg!(windows),
        ResolveMode::ReadOnly,
        true,
        AppDataRoot::System,
        None,
        |_| RetryChoice::Exit,
        is_data_dir_pipe_active,
    )?;
    let _ = DATA.set(paths);
    Ok(())
}

pub fn pipe_name_for_data_dir(data_dir: &Path) -> String {
    let canon = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    let plain = crate::paths::strip_verbatim_prefix(&canon.to_string_lossy());
    let mut normalized = plain.replace('\\', "/");
    while normalized.ends_with('/') && normalized.len() > 1 {
        if normalized.len() == 3 && normalized.as_bytes()[1] == b':' {
            break;
        }
        normalized.pop();
    }
    normalized.make_ascii_lowercase();
    let digest = crate::backups::sha256_hex(normalized.as_bytes());
    format!("marklore-gate-{}", &digest[..32])
}

#[cfg(windows)]
pub fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

#[cfg(windows)]
pub fn is_data_dir_pipe_active(data_dir: &Path) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
    }
    let target = pipe_path(&pipe_name_for_data_dir(data_dir));
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the NUL-terminated name stays alive for the call.
    if unsafe { WaitNamedPipeW(wide.as_ptr(), 1) } != 0 {
        return true;
    }
    // A busy pipe, access denied or a timeout all mean a listener exists.
    matches!(io::Error::last_os_error().raw_os_error(), Some(231 | 5 | 121))
}

#[cfg(not(windows))]
fn is_data_dir_pipe_active(_: &Path) -> bool {
    false // Portable mode is Windows-only.
}

pub fn path_with_app_data(
    name: &str,
    app_data: AppDataRoot,
    install_roots: Option<&[PathBuf]>,
) -> PathBuf {
    if let Some(paths) = DATA.get() {
        return paths.root().join(name);
    }
    DataPaths::resolve_current_with(cfg!(windows), false, app_data, install_roots, |_| false)
        .root()
        .join(name)
}

pub fn path(name: &str) -> PathBuf {
    path_with_app_data(name, AppDataRoot::System, None)
}

pub fn session_path() -> PathBuf {
    path(SESSION_FILE)
}

pub fn is_initialized() -> bool {
    DATA.get().is_some()
}

pub fn info() -> DataDirInfo {
    DATA.get().map(DataPaths::info).unwrap_or_default()
}

pub fn status() -> PortableStatus {
    DATA.get().map_or(PortableStatus::Unavailable, |paths| paths.state)
}

pub fn paths() -> Option<DataPaths> {
    DATA.get().cloned()
}

pub fn active_root() -> Option<PathBuf> {
    DATA.get().map(|p| p.root().to_path_buf())
}

pub fn exe_dir() -> Option<PathBuf> {
    DATA.get()
        .map(|p| p.exe_dir.clone())
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
}

pub fn existing_data_dir_readonly(
    app_data: AppDataRoot,
    install_roots: Option<&[PathBuf]>,
    portable_pipe_active: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    DataPaths::resolve_current_checked_with(
        cfg!(windows),
        ResolveMode::ReadOnly,
        false,
        app_data,
        install_roots,
        |_| RetryChoice::Exit,
        portable_pipe_active,
    )
    .ok()
    .map(|paths| paths.active)
}

/// The folder a client would use without a data directory override.
pub fn default_data_dir_readonly() -> Option<PathBuf> {
    let paths = DATA.get()?;
    existing_data_dir_readonly_with(
        &std::env::current_exe().ok()?,
        cfg!(windows),
        None,
        &paths.app_data,
        &system_install_roots(),
        is_data_dir_pipe_active,
    )
}

pub fn existing_data_dir_readonly_with(
    executable: &Path,
    allow_portable: bool,
    env_dir: Option<PathBuf>,
    app_data: &AppDataRoot,
    install_roots: &[PathBuf],
    portable_pipe_active: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    DataPaths::resolve_readonly_with(
        executable,
        allow_portable,
        env_dir,
        app_data.clone(),
        install_roots,
        portable_pipe_active,
    )
    .ok()
    .map(|paths| paths.active)
}

fn retire_disabled(portable: &Path) {
    if !portable.join(DISABLED_MARK).exists() {
        return;
    }
    let Some(parent) = portable.parent() else { return };
    for n in 1.. {
        let kept = parent.join(if n == 1 { "data-disabled".into() } else { format!("data-disabled-{n}") });
        if !kept.exists() {
            let _ = rename_path(portable, &kept);
            return;
        }
    }
}

fn commit_staged_entries_with(
    staging: &Path,
    target: &Path,
    include_marker: bool,
    mut rename_fn: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let pid = std::process::id();
    let names: Vec<&str> = OWN_DATA
        .iter()
        .copied()
        .chain(include_marker.then_some(DATA_MARKER))
        .collect();

    // 1. Set aside every existing target entry (including ones absent from staging).
    let mut moved_aside: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    for &name in &names {
        let dest = target.join(name);
        match fs::symlink_metadata(&dest) {
            Ok(meta) => {
                let prev = target.join(format!(".{name}.prev-{pid}"));
                if let Ok(prev_meta) = fs::symlink_metadata(&prev) {
                    let _ = if prev_meta.is_dir() { remove_dir_all(&prev) } else { remove_file(&prev) };
                }
                if let Err(err) = rename_fn(&dest, &prev) {
                    for (orig, backup, _) in moved_aside.into_iter().rev() {
                        let _ = rename_path(&backup, &orig);
                    }
                    return Err(err);
                }
                moved_aside.push((dest, prev, meta.is_dir()));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                for (orig, backup, _) in moved_aside.into_iter().rev() {
                    let _ = rename_path(&backup, &orig);
                }
                return Err(e);
            }
        }
    }

    // 2. Move every staged entry into target; roll back everything on any failure.
    let mut moved_in: Vec<(PathBuf, PathBuf)> = Vec::new();
    for &name in &names {
        let src = staging.join(name);
        match fs::symlink_metadata(&src) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                for (s, d) in moved_in.into_iter().rev() {
                    let _ = rename_path(&d, &s);
                }
                for (orig, backup, _) in moved_aside.into_iter().rev() {
                    let _ = rename_path(&backup, &orig);
                }
                return Err(e);
            }
            Ok(_) => {}
        }
        let dest = target.join(name);
        if let Err(err) = rename_fn(&src, &dest) {
            for (s, d) in moved_in.into_iter().rev() {
                let _ = rename_path(&d, &s);
            }
            for (orig, backup, _) in moved_aside.into_iter().rev() {
                let _ = rename_path(&backup, &orig);
            }
            return Err(err);
        }
        moved_in.push((src, dest));
    }

    // 3. Remove set-aside copies only after every entry succeeded.
    for (_, prev, is_dir) in moved_aside {
        let _ = if is_dir { remove_dir_all(&prev) } else { remove_file(&prev) };
    }
    Ok(())
}

fn commit_staged_entries(staging: &Path, target: &Path, include_marker: bool) -> io::Result<()> {
    commit_staged_entries_with(staging, target, include_marker, rename_path)
}

fn copy_data(from: &Path, to: &Path) -> io::Result<()> {
    for name in OWN_DATA {
        match fs::symlink_metadata(from.join(name)) {
            Ok(meta) => copy_item(&from.join(name), &to.join(name), meta.file_type())?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn copy_item(from: &Path, to: &Path, kind: fs::FileType) -> io::Result<()> {
    if kind.is_symlink() || to.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
        return Err(io::Error::new(ErrorKind::InvalidData, t("无法迁移指向其他位置的数据链接")));
    }
    if kind.is_dir() {
        ensure_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_item(&entry.path(), &to.join(entry.file_name()), entry.file_type()?)?;
        }
    } else if kind.is_file() {
        copy_file(from, to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let name = format!("portable-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn paths(&self, retire: bool) -> DataPaths {
            DataPaths::resolve(&self.0.join("marklore.exe"), true, retire, None, AppDataRoot::Fixed(None))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn portable_moves_owned_data_and_keeps_a_disabled_copy() {
        let fixture = Fixture::new();
        let paths = fixture.paths(false);
        let sidecars = [
            "marklore-gate.session", "marklore-gate.settings",
            "marklore-gate.recent", "marklore-gate.image-dirs",
        ];
        for name in sidecars.into_iter().chain(["cache"]) {
            fs::write(paths.exe_dir.join(name), "original").unwrap();
        }
        fs::create_dir(paths.exe_dir.join("marklore-gate.ai")).unwrap();
        fs::write(paths.exe_dir.join("marklore-gate.ai/proposals"), "proposal").unwrap();
        assert_eq!(paths.state, PortableStatus::Off);

        paths.switch(true).unwrap();
        let portable = fixture.paths(false);
        assert_eq!(portable.state, PortableStatus::On);
        assert!(paths.switch(true).is_err());
        assert!(!portable.root().join("cache").exists());
        assert_eq!(fs::read_to_string(portable.root().join("marklore-gate.ai/proposals")).unwrap(), "proposal");
        for name in sidecars {
            assert_eq!(fs::read_to_string(portable.root().join(name)).unwrap(), "original");
            fs::write(portable.root().join(name), "portable update").unwrap();
        }
        portable.switch(false).unwrap();
        assert_eq!(fixture.paths(false).state, PortableStatus::Off);
        assert!(portable.root().join(DISABLED_MARK).exists());
        for name in sidecars {
            assert_eq!(fs::read_to_string(paths.root().join(name)).unwrap(), "portable update");
        }
        let paths = fixture.paths(true);
        assert!(!paths.portable.exists());
        assert!(paths.exe_dir.join("data-disabled").is_dir());
        paths.switch(true).unwrap();
        fixture.paths(false).switch(false).unwrap();
        fixture.paths(true);
        assert!(paths.exe_dir.join("data-disabled-2").is_dir());
    }

    #[test]
    fn portable_switch_on_and_off_from_appdata_root() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");

        let paths = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        let roaming_marklore = appdata.join(APPDATA_SUBDIR);
        assert_eq!(paths.source, DataSource::AppData);
        assert_eq!(paths.state, PortableStatus::Off);
        assert_eq!(paths.root(), roaming_marklore);
        assert!(roaming_marklore.join(DATA_MARKER).is_file());

        fs::write(paths.root().join("marklore-gate.settings"), "zoom=125\n").unwrap();
        fs::write(paths.root().join("marklore-gate.last-move"), "move1").unwrap();
        fs::write(paths.root().join("marklore-gate.start-folds"), "fold1").unwrap();

        paths.switch(true).unwrap();
        let portable = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(portable.state, PortableStatus::On);
        assert_eq!(portable.source, DataSource::Portable);
        assert_eq!(portable.root(), exe_dir.join(PORTABLE_FOLDER));
        assert_eq!(fs::read_to_string(portable.root().join("marklore-gate.settings")).unwrap(), "zoom=125\n");
        assert_eq!(fs::read_to_string(portable.root().join("marklore-gate.last-move")).unwrap(), "move1");
        assert_eq!(fs::read_to_string(portable.root().join("marklore-gate.start-folds")).unwrap(), "fold1");

        fs::write(portable.root().join("marklore-gate.settings"), "zoom=150\n").unwrap();
        portable.switch(false).unwrap();
        let back = DataPaths::resolve(&exe, true, true, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(back.state, PortableStatus::Off);
        assert_eq!(back.source, DataSource::AppData);
        assert_eq!(back.root(), roaming_marklore);
        assert_eq!(fs::read_to_string(back.root().join("marklore-gate.settings")).unwrap(), "zoom=150\n");
        assert!(exe_dir.join("data-disabled").is_dir());

        // Portable off when AppData\Marklore does not exist yet creates it and writes marker.
        back.switch(true).unwrap();
        fs::remove_dir_all(&roaming_marklore).unwrap();
        let portable2 = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(portable2.state, PortableStatus::On);
        portable2.switch(false).unwrap();
        assert!(roaming_marklore.join(DATA_MARKER).is_file());
        assert_eq!(fs::read_to_string(roaming_marklore.join("marklore-gate.settings")).unwrap(), "zoom=150\n");

        // Portable off when AppData\Marklore is foreign never writes it and falls back to exe_dir.
        let portable3 = DataPaths::resolve(&exe, true, true, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(portable3.state, PortableStatus::Off);
        portable3.switch(true).unwrap();
        fs::remove_dir_all(&roaming_marklore).unwrap();
        fs::create_dir_all(&roaming_marklore).unwrap();
        fs::write(roaming_marklore.join("foreign.bin"), b"keep-me").unwrap();
        let portable4 = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        portable4.switch(false).unwrap();
        assert!(!roaming_marklore.join(DATA_MARKER).exists());
        assert_eq!(fs::read(roaming_marklore.join("foreign.bin")).unwrap(), b"keep-me");
        assert_eq!(fs::read_to_string(exe_dir.join("marklore-gate.settings")).unwrap(), "zoom=150\n");
    }

    #[test]
    fn rule_1_env_var_wins_over_portable_exe_and_appdata() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        let env_dir = fixture.0.join("env-override/sub");
        fs::create_dir_all(exe_dir.join(PORTABLE_FOLDER)).unwrap();
        fs::write(exe_dir.join("marklore-gate.settings"), "zoom=120\n").unwrap();
        let exe = exe_dir.join("marklore.exe");

        let paths = DataPaths::resolve(
            &exe,
            true,
            false,
            Some(env_dir.clone()),
            AppDataRoot::Fixed(Some(appdata.clone())),
        );
        assert_eq!(paths.source, DataSource::Env);
        assert_eq!(paths.root(), env_dir);
        assert_eq!(paths.state, PortableStatus::Unavailable);
        assert!(!paths.foreign_appdata);
        assert!(env_dir.is_dir());
        assert!(!appdata.join(APPDATA_SUBDIR).exists());

        // Empty or whitespace-only env var values are ignored.
        assert_eq!(parse_env_dir(None), None);
        assert_eq!(parse_env_dir(Some(OsString::from(""))), None);
        assert_eq!(parse_env_dir(Some(OsString::from("   \t "))), None);
        assert_eq!(
            parse_env_dir(Some(OsString::from(r"D:\scratch\data"))),
            Some(PathBuf::from(r"D:\scratch\data"))
        );
    }

    #[test]
    fn rule_2_portable_wins_over_exe_and_appdata() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        let portable_dir = exe_dir.join(PORTABLE_FOLDER);
        fs::create_dir_all(&portable_dir).unwrap();
        fs::write(exe_dir.join("marklore-gate.settings"), "zoom=120\n").unwrap();
        let exe = exe_dir.join("marklore.exe");

        let paths = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(paths.source, DataSource::Portable);
        assert_eq!(paths.state, PortableStatus::On);
        assert_eq!(paths.root(), portable_dir);
        assert!(!paths.foreign_appdata);
        assert!(!appdata.join(APPDATA_SUBDIR).exists());
    }

    #[test]
    fn rule_3_existing_exe_data_wins_over_appdata() {
        for name in own_data_markers() {
            let fixture = Fixture::new();
            let exe_dir = fixture.0.join("exe");
            let appdata = fixture.0.join("appdata");
            fs::create_dir_all(&exe_dir).unwrap();
            let item = exe_dir.join(name);
            if matches!(name, "marklore-gate.ai" | "fonts" | "marklore-gate-backups") {
                fs::create_dir(&item).unwrap();
            } else {
                fs::write(&item, "x").unwrap();
            }
            let exe = exe_dir.join("marklore.exe");
            let paths = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
            assert_eq!(paths.source, DataSource::ExeDir, "for {name}");
            assert_eq!(paths.state, PortableStatus::Off, "for {name}");
            assert_eq!(paths.root(), exe_dir, "for {name}");
            assert!(!paths.foreign_appdata, "for {name}");
            assert!(!appdata.join(APPDATA_SUBDIR).exists(), "for {name}");
        }
    }

    #[test]
    fn rule_4_appdata_creates_folder_and_writes_marker_and_reuses_marked_folder() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");
        let target = appdata.join(APPDATA_SUBDIR);

        // Absent AppData\Marklore -> created + marker written.
        let p1 = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(p1.source, DataSource::AppData);
        assert_eq!(p1.root(), target);
        assert!(!p1.foreign_appdata);
        assert_eq!(fs::read_to_string(target.join(DATA_MARKER)).unwrap(), DATA_MARKER_BODY);

        // Marked non-empty folder -> reused without warning.
        fs::write(target.join("marklore-gate.settings"), "zoom=115\n").unwrap();
        let p2 = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(p2.source, DataSource::AppData);
        assert_eq!(p2.root(), target);
        assert!(!p2.foreign_appdata);

        // Existing empty AppData\Marklore -> marker written and adopted.
        fs::remove_dir_all(&target).unwrap();
        fs::create_dir_all(&target).unwrap();
        let p3 = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata)));
        assert_eq!(p3.source, DataSource::AppData);
        assert_eq!(p3.root(), target);
        assert!(!p3.foreign_appdata);
        assert!(target.join(DATA_MARKER).is_file());
    }

    #[test]
    fn rule_4_foreign_nonempty_appdata_never_written_and_falls_back() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        let target = appdata.join(APPDATA_SUBDIR);
        fs::create_dir_all(target.join("nested")).unwrap();
        let payload_a = b"\x00\x01foreign-config\xff";
        let payload_b = b"{\"v\":2}\n";
        fs::write(target.join("config.json"), payload_a).unwrap();
        fs::write(target.join("nested/state.dat"), payload_b).unwrap();
        let exe = exe_dir.join("marklore.exe");

        let paths = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(paths.source, DataSource::ExeDir);
        assert_eq!(paths.state, PortableStatus::Off);
        assert_eq!(paths.root(), exe_dir);
        assert!(paths.foreign_appdata);
        assert_eq!(paths.info().foreign_appdata_notice, Some(FOREIGN_APPDATA_NOTICE));
        assert!(!target.join(DATA_MARKER).exists());

        let mut top_names: Vec<String> = fs::read_dir(&target)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        top_names.sort();
        assert_eq!(top_names, vec!["config.json", "nested"]);
        assert_eq!(fs::read(target.join("config.json")).unwrap(), payload_a);
        assert_eq!(fs::read(target.join("nested/state.dat")).unwrap(), payload_b);

        // If AppData\Marklore is a regular file, it is also treated as foreign and untouched.
        fs::remove_dir_all(&target).unwrap();
        fs::write(&target, b"not-a-dir").unwrap();
        let file_fallback = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata)));
        assert_eq!(file_fallback.source, DataSource::ExeDir);
        assert!(file_fallback.foreign_appdata);
        assert_eq!(fs::read(&target).unwrap(), b"not-a-dir");
    }

    #[test]
    fn installed_and_isolated_runs_ignore_the_portable_folder() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");
        fs::create_dir(exe_dir.join(PORTABLE_FOLDER)).unwrap();
        assert_eq!(
            DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone()))).state,
            PortableStatus::On
        );

        // Installed copy with clean AppData and no exe-dir OWN_DATA -> Installed + AppData.
        fs::write(exe_dir.join(UNINSTALLER), "").unwrap();
        let installed_appdata =
            DataPaths::resolve(&exe, true, true, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(installed_appdata.state, PortableStatus::Installed);
        assert_eq!(installed_appdata.source, DataSource::AppData);
        assert_eq!(installed_appdata.root(), appdata.join(APPDATA_SUBDIR));
        assert!(appdata.join(APPDATA_SUBDIR).join(DATA_MARKER).is_file());
        assert!(installed_appdata.switch(true).is_err());

        // Installed copy with exe-dir OWN_DATA -> Installed + ExeDir.
        fs::write(exe_dir.join("marklore-gate.settings"), "zoom=100\n").unwrap();
        let installed_exe = DataPaths::resolve(&exe, true, true, None, AppDataRoot::Fixed(Some(appdata)));
        assert_eq!(installed_exe.state, PortableStatus::Installed);
        assert_eq!(installed_exe.source, DataSource::ExeDir);
        assert_eq!(installed_exe.root(), exe_dir);

        let isolated = DataPaths::resolve(
            &exe_dir.join("gate.exe"),
            false,
            false,
            None,
            AppDataRoot::Fixed(None),
        );
        assert_eq!(isolated.state, PortableStatus::Unavailable);
        assert_eq!(isolated.root(), exe_dir);
    }

    #[test]
    fn portable_moves_and_rolls_back_all_own_data_including_fonts_and_backups() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        fs::create_dir_all(&exe_dir).unwrap();
        let paths = DataPaths::resolve(&exe_dir.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));

        let files = [
            "marklore-gate.session",
            "marklore-gate.settings",
            "marklore-gate.recent",
            "marklore-gate.image-dirs",
            "marklore-gate.start-folds",
            "marklore-gate.last-move",
        ];
        for name in files {
            fs::write(exe_dir.join(name), format!("src-{name}")).unwrap();
        }
        fs::create_dir_all(exe_dir.join("marklore-gate.ai")).unwrap();
        fs::write(exe_dir.join("marklore-gate.ai/proposals"), "prop-1").unwrap();
        fs::create_dir_all(exe_dir.join("fonts/prepared")).unwrap();
        fs::write(exe_dir.join("fonts/NotoSerifSC.ttf"), b"font-bytes").unwrap();
        fs::write(exe_dir.join("fonts/prepared/face.ttf"), b"prep-bytes").unwrap();
        fs::create_dir_all(exe_dir.join("marklore-gate-backups/2026-12-07")).unwrap();
        fs::write(exe_dir.join("marklore-gate-backups/2026-12-07/note.md"), "bak-1").unwrap();

        paths.switch(true).unwrap();
        let portable = DataPaths::resolve(&exe_dir.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));
        assert_eq!(portable.state, PortableStatus::On);
        for name in files {
            assert_eq!(fs::read_to_string(portable.root().join(name)).unwrap(), format!("src-{name}"));
        }
        assert_eq!(fs::read_to_string(portable.root().join("marklore-gate.ai/proposals")).unwrap(), "prop-1");
        assert_eq!(fs::read(portable.root().join("fonts/NotoSerifSC.ttf")).unwrap(), b"font-bytes");
        assert_eq!(fs::read(portable.root().join("fonts/prepared/face.ttf")).unwrap(), b"prep-bytes");
        assert_eq!(
            fs::read_to_string(portable.root().join("marklore-gate-backups/2026-12-07/note.md")).unwrap(),
            "bak-1"
        );

        // Switching off copies updated fonts and backups back and marks data DISABLED.
        fs::write(portable.root().join("fonts/NotoSerifSC.ttf"), b"font-updated").unwrap();
        fs::write(portable.root().join("marklore-gate-backups/2026-12-07/note.md"), "bak-updated").unwrap();
        portable.switch(false).unwrap();
        assert!(portable.root().join(DISABLED_MARK).exists());
        assert_eq!(fs::read(exe_dir.join("fonts/NotoSerifSC.ttf")).unwrap(), b"font-updated");
        assert_eq!(
            fs::read_to_string(exe_dir.join("marklore-gate-backups/2026-12-07/note.md")).unwrap(),
            "bak-updated"
        );

        // Rollback of switch-off restores portable On without losing data.
        portable.cancel_switch(false).unwrap();
        let still_portable = DataPaths::resolve(&exe_dir.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));
        assert_eq!(still_portable.state, PortableStatus::On);
        assert!(!still_portable.root().join(DISABLED_MARK).exists());
        assert_eq!(fs::read(still_portable.root().join("fonts/NotoSerifSC.ttf")).unwrap(), b"font-updated");

        // Rollback of switch-on retires data to data-disabled without losing source files.
        still_portable.cancel_switch(true).unwrap();
        let rolled_back = DataPaths::resolve(&exe_dir.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));
        assert_eq!(rolled_back.state, PortableStatus::Off);
        assert!(!exe_dir.join(PORTABLE_FOLDER).exists());
        assert!(exe_dir.join("data-disabled").is_dir());
        assert_eq!(fs::read(exe_dir.join("fonts/NotoSerifSC.ttf")).unwrap(), b"font-updated");
        assert_eq!(
            fs::read_to_string(exe_dir.join("marklore-gate-backups/2026-12-07/note.md")).unwrap(),
            "bak-updated"
        );

        // Failed enable() (e.g. symlink inside fonts) cleans up staging and preserves source data.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(exe_dir.join("fonts/NotoSerifSC.ttf"), exe_dir.join("fonts/bad-link.ttf")).unwrap();
            assert!(rolled_back.switch(true).is_err());
            assert!(!exe_dir.join(PORTABLE_FOLDER).exists());
            let leftovers: Vec<_> = fs::read_dir(&exe_dir)
                .unwrap()
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .filter(|n| n.starts_with("data.partial-"))
                .collect();
            assert!(leftovers.is_empty(), "leftover staging: {leftovers:?}");
            assert_eq!(fs::read(exe_dir.join("fonts/NotoSerifSC.ttf")).unwrap(), b"font-updated");
        }
    }

    #[test]
    fn decide_normal_data_dir_covers_every_branch() {
        let base = DataDirProbe {
            exe_dir_has_data: false,
            installed: true,
            app_data_available: true,
            marklore_dir: FolderState::Absent,
            electron_backup_exists: false,
        };

        // 1. Existing exe_dir data wins over AppData regardless of installed flag.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { exe_dir_has_data: true, ..base.clone() }),
            NormalDataAction::UseExeDir { foreign_appdata: false }
        );

        // 2. AppData unavailable: installed blocks, non-installed falls back to exe_dir.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { app_data_available: false, installed: true, ..base.clone() }),
            NormalDataAction::BlockAppDataUnavailable
        );
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { app_data_available: false, installed: false, ..base.clone() }),
            NormalDataAction::UseExeDir { foreign_appdata: false }
        );

        // 3. Absent AppData\Marklore -> create.
        assert_eq!(decide_normal_data_dir(&base), NormalDataAction::CreateAppData);

        // 4. Non-directory AppData\Marklore -> installed blocks, non-installed falls back with notice.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { marklore_dir: FolderState::NotADir, installed: true, ..base.clone() }),
            NormalDataAction::BlockForeignAppData
        );
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { marklore_dir: FolderState::NotADir, installed: false, ..base.clone() }),
            NormalDataAction::UseExeDir { foreign_appdata: true }
        );

        // 5. Existing marklore.data marker -> adopt without rewriting marker (even if Electron markers exist).
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe {
                marklore_dir: FolderState::Dir(vec!["marklore.data".into(), "Local Storage".into()]),
                ..base.clone()
            }),
            NormalDataAction::AdoptAppData { write_marker: false }
        );

        // 6. Empty AppData\Marklore -> adopt and write marker.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { marklore_dir: FolderState::Dir(vec![]), ..base.clone() }),
            NormalDataAction::AdoptAppData { write_marker: true }
        );

        // 7. All 9 Electron markers without marklore.data -> MoveElectronProfile (or BlockElectronConflict).
        for marker in ELECTRON_MARKERS {
            assert_eq!(
                decide_normal_data_dir(&DataDirProbe {
                    marklore_dir: FolderState::Dir(vec![(*marker).into(), "fonts".into()]),
                    electron_backup_exists: false,
                    ..base.clone()
                }),
                NormalDataAction::MoveElectronProfile,
                "marker {marker}"
            );
            assert_eq!(
                decide_normal_data_dir(&DataDirProbe {
                    marklore_dir: FolderState::Dir(vec![(*marker).into()]),
                    electron_backup_exists: true,
                    ..base.clone()
                }),
                NormalDataAction::BlockElectronConflict,
                "conflict marker {marker}"
            );
        }

        // 8. Own data without marker (and without Electron markers) -> adopt and write marker.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe {
                marklore_dir: FolderState::Dir(vec!["marklore-gate.settings".into()]),
                ..base.clone()
            }),
            NormalDataAction::AdoptAppData { write_marker: true }
        );

        // 9. Foreign non-empty AppData\Marklore -> installed blocks, non-installed falls back.
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe {
                marklore_dir: FolderState::Dir(vec!["other.dat".into()]),
                installed: true,
                ..base.clone()
            }),
            NormalDataAction::BlockForeignAppData
        );
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe {
                marklore_dir: FolderState::Dir(vec!["other.dat".into()]),
                installed: false,
                ..base
            }),
            NormalDataAction::UseExeDir { foreign_appdata: true }
        );
    }

    #[test]
    fn installed_copy_detection_checks_uninstaller_and_install_paths() {
        let fixture = Fixture::new();
        let pf = fixture.0.join("Program Files/Marklore");
        let pf86 = fixture.0.join("Program Files (x86)/Marklore");
        let local_prog = fixture.0.join("Users/me/AppData/Local/Programs/Marklore");
        let portable_zip = fixture.0.join("Portable/Marklore");
        for dir in [&pf, &pf86, &local_prog, &portable_zip] {
            fs::create_dir_all(dir).unwrap();
        }
        assert!(is_installed_copy(&pf, false, &[]));
        assert!(is_installed_copy(&pf86, false, &[]));
        assert!(is_installed_copy(&local_prog, false, &[]));
        assert!(!is_installed_copy(&portable_zip, false, &[]));
        assert!(is_installed_copy(&portable_zip, false, &[fixture.0.join("Portable")]));

        fs::write(portable_zip.join("uninstALl-marklore.exe"), "").unwrap();
        assert!(has_uninstaller(&portable_zip));
        assert!(is_installed_copy(&portable_zip, has_uninstaller(&portable_zip), &[]));
    }

    #[test]
    fn electron_profile_is_moved_aside_once_and_conflicts_never_write_elsewhere() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("Program Files/Marklore");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::write(exe_dir.join(UNINSTALLER), "").unwrap();
        let exe = exe_dir.join("marklore.exe");
        let marklore = appdata.join(APPDATA_SUBDIR);
        let electron = appdata.join(ELECTRON_BACKUP_SUBDIR);

        // Electron profile in AppData\Marklore -> renamed to AppData\Marklore-Electron, new AppData\Marklore created.
        fs::create_dir_all(marklore.join("Local Storage")).unwrap();
        fs::write(marklore.join("Preferences"), b"{\"theme\":\"dark\"}").unwrap();
        fs::write(marklore.join("session.json"), b"{\"tabs\":[]}").unwrap();

        let paths = DataPaths::resolve_checked(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(paths.source, DataSource::AppData);
        assert_eq!(paths.state, PortableStatus::Installed);
        assert_eq!(paths.root(), marklore);
        assert_eq!(fs::read_to_string(marklore.join(DATA_MARKER)).unwrap(), DATA_MARKER_BODY);
        assert!(!marklore.join("Preferences").exists());
        assert!(electron.join("Local Storage").is_dir());
        assert_eq!(fs::read(electron.join("Preferences")).unwrap(), b"{\"theme\":\"dark\"}");
        assert_eq!(fs::read(electron.join("session.json")).unwrap(), b"{\"tabs\":[]}");

        // Next scenario: both Marklore (Electron) and Marklore-Electron exist -> blocks, names both, leaves both intact.
        fs::remove_dir_all(&marklore).unwrap();
        fs::create_dir_all(marklore.join("GPUCache")).unwrap();
        fs::write(marklore.join("Preferences"), b"new-electron").unwrap();
        let mut seen = Vec::new();
        let err = DataPaths::resolve_checked(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |block| {
                seen.push(block.clone());
                RetryChoice::Exit
            },
        )
        .unwrap_err();
        let (msg, can_retry) = err.dialog_text();
        assert!(!can_retry);
        assert!(msg.contains("Marklore-Electron") && msg.contains("Marklore"));
        assert_eq!(seen.len(), 1);
        assert_eq!(fs::read(marklore.join("Preferences")).unwrap(), b"new-electron");
        assert_eq!(fs::read(electron.join("Preferences")).unwrap(), b"{\"theme\":\"dark\"}");
        assert!(!exe_dir.join(DATA_MARKER).exists());

        // Simulated sharing violation on rename -> prompts Retry/Exit with exact Chinese text, retries cleanly.
        fs::remove_dir_all(&electron).unwrap();
        let mut attempts = 0usize;
        let res_fail = resolve_normal_with(
            ResolveMode::Desktop { retire: false },
            &exe_dir,
            true,
            &AppDataRoot::Fixed(Some(appdata.clone())),
            |_, _| {
                attempts += 1;
                Err(io::Error::from(ErrorKind::PermissionDenied))
            },
        );
        let block = res_fail.unwrap_err();
        let (msg, can_retry) = block.dialog_text();
        assert!(can_retry);
        assert!(msg.contains(ELECTRON_CLOSE_PROMPT));
        assert_eq!(attempts, 1);
        assert!(marklore.join("GPUCache").is_dir());
        assert!(!electron.exists());
        assert!(!exe_dir.join(DATA_MARKER).exists());

        // Retry succeeds on second attempt.
        let mut retry_calls = 0usize;
        let (dir, src, _) = loop {
            match resolve_normal_with(
                ResolveMode::Desktop { retire: false },
                &exe_dir,
                true,
                &AppDataRoot::Fixed(Some(appdata.clone())),
                |from, to| {
                    retry_calls += 1;
                    if retry_calls == 1 {
                        Err(io::Error::from(ErrorKind::PermissionDenied))
                    } else {
                        rename_path(from, to)
                    }
                },
            ) {
                Ok(ok) => break ok,
                Err(StartupBlock::ElectronMoveFailed { .. }) if retry_calls == 1 => continue,
                Err(other) => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(retry_calls, 2);
        assert_eq!(src, DataSource::AppData);
        assert_eq!(dir, marklore);
        assert!(electron.join("GPUCache").is_dir());
        assert!(marklore.join(DATA_MARKER).is_file());
    }

    #[test]
    fn installed_copy_blocks_foreign_appdata_and_adopts_unmarked_own_data_and_honors_exe_marker() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("Program Files/Marklore");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::write(exe_dir.join(UNINSTALLER), "").unwrap();
        let exe = exe_dir.join("marklore.exe");
        let marklore = appdata.join(APPDATA_SUBDIR);

        // Foreign non-empty AppData\Marklore -> installed copy refuses fallback to exe_dir.
        fs::create_dir_all(&marklore).unwrap();
        fs::write(marklore.join("unrelated.bin"), b"keep").unwrap();
        let err = DataPaths::resolve_checked(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap_err();
        assert!(matches!(err, StartupBlock::ForeignAppData { .. }));
        assert!(!marklore.join(DATA_MARKER).exists());
        assert!(!exe_dir.join("marklore-gate.settings").exists());

        // Unmarked AppData\Marklore containing own data -> adopted with marklore.data written.
        fs::remove_dir_all(&marklore).unwrap();
        fs::create_dir_all(&marklore).unwrap();
        fs::write(marklore.join("marklore-gate.settings"), "zoom=110\n").unwrap();
        let adopted = DataPaths::resolve_checked(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(adopted.source, DataSource::AppData);
        assert_eq!(adopted.root(), marklore);
        assert!(marklore.join(DATA_MARKER).is_file());

        // Existing marklore.data beside exe keeps exe-dir mode even for an installed path.
        fs::write(exe_dir.join(DATA_MARKER), DATA_MARKER_BODY).unwrap();
        let exe_mode = DataPaths::resolve_checked(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata)),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(exe_mode.source, DataSource::ExeDir);
        assert_eq!(exe_mode.root(), exe_dir);
    }

    #[test]
    fn mcp_honours_marklore_then_folio_before_appdata_and_absolutizes_relative() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        let cwd = fixture.0.join("cwd");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let exe = exe_dir.join("marklore.exe");

        // Relative MARKLORE_DATA_DIR is made absolute against cwd and beats FOLIO_DATA_DIR & AppData.
        let env_both = resolve_env_dir(
            Some(OsString::from("rel-marklore")),
            Some(OsString::from("rel-folio")),
            true,
            &cwd,
        );
        assert_eq!(env_both, Some(cwd.join("rel-marklore")));
        let p_both = DataPaths::resolve_checked(
            &exe,
            true,
            false,
            env_both,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(p_both.source, DataSource::Env);
        assert_eq!(p_both.root(), cwd.join("rel-marklore"));
        assert!(!appdata.join(APPDATA_SUBDIR).exists());

        // When MARKLORE_DATA_DIR is absent, --mcp (allow_legacy = true) honours FOLIO_DATA_DIR before AppData.
        let env_folio = resolve_env_dir(None, Some(OsString::from("rel-folio")), true, &cwd);
        assert_eq!(env_folio, Some(cwd.join("rel-folio")));
        let p_folio = DataPaths::resolve_checked(
            &exe,
            true,
            false,
            env_folio,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(p_folio.source, DataSource::Env);
        assert_eq!(p_folio.root(), cwd.join("rel-folio"));
        assert!(!appdata.join(APPDATA_SUBDIR).exists());

        // Non-mcp mode (allow_legacy = false) ignores FOLIO_DATA_DIR.
        assert_eq!(
            resolve_env_dir(None, Some(OsString::from("rel-folio")), false, &cwd),
            None
        );
    }

    #[test]
    fn switch_off_stages_copy_and_leaves_target_untouched_on_failure() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");
        let roaming_marklore = appdata.join(APPDATA_SUBDIR);

        // Fresh AppData creation via switch(false) leaves no partial staging folder behind.
        let portable_dir = exe_dir.join(PORTABLE_FOLDER);
        fs::create_dir_all(portable_dir.join("marklore-gate-backups")).unwrap();
        fs::write(portable_dir.join("marklore-gate.settings"), "zoom=125\n").unwrap();
        fs::write(portable_dir.join("marklore-gate-backups/a.bak"), "bak-a").unwrap();
        let portable = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(portable.state, PortableStatus::On);
        portable.switch(false).unwrap();
        assert!(roaming_marklore.join(DATA_MARKER).is_file());
        assert_eq!(fs::read_to_string(roaming_marklore.join("marklore-gate.settings")).unwrap(), "zoom=125\n");
        assert_eq!(fs::read_to_string(roaming_marklore.join("marklore-gate-backups/a.bak")).unwrap(), "bak-a");
        let partial_parent: Vec<_> = fs::read_dir(&appdata)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".partial-"))
            .collect();
        assert!(partial_parent.is_empty(), "leftover staging: {partial_parent:?}");

        // Existing target: failing copy (e.g. symlink inside portable backups) leaves target untouched.
        #[cfg(unix)]
        {
            fs::remove_file(portable_dir.join(DISABLED_MARK)).unwrap();
            fs::write(portable_dir.join("marklore-gate.settings"), "zoom=200\n").unwrap();
            std::os::unix::fs::symlink(
                portable_dir.join("marklore-gate-backups/a.bak"),
                portable_dir.join("marklore-gate-backups/bad-link.bak"),
            )
            .unwrap();
            let err = portable.switch(false).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
            assert_eq!(fs::read_to_string(roaming_marklore.join("marklore-gate.settings")).unwrap(), "zoom=125\n");
            assert!(!portable_dir.join(DISABLED_MARK).exists());
            let leftovers: Vec<_> = fs::read_dir(&roaming_marklore)
                .unwrap()
                .flatten()
                .filter(|e| {
                    let n = e.file_name();
                    let s = n.to_string_lossy();
                    s.contains(".partial-") || s.contains(".prev-")
                })
                .collect();
            assert!(leftovers.is_empty(), "leftover staging/prev: {leftovers:?}");
        }
    }

    #[test]
    fn fonts_alone_does_not_identify_own_data_dir() {
        // 1. Standalone exe_dir with only fonts\ does not hijack AppData\Marklore.
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(exe_dir.join("fonts")).unwrap();
        fs::write(exe_dir.join("fonts/test.ttf"), b"font").unwrap();
        let exe = exe_dir.join("marklore.exe");

        let standalone = DataPaths::resolve_checked(
            &exe,
            true,
            false,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(standalone.source, DataSource::AppData);
        assert_eq!(standalone.root(), appdata.join(APPDATA_SUBDIR));
        assert!(appdata.join(APPDATA_SUBDIR).join(DATA_MARKER).is_file());
        assert!(!exe_dir.join(DATA_MARKER).exists());

        // 2. Installed exe_dir with only fonts\ also uses AppData\Marklore.
        let fixture2 = Fixture::new();
        let inst_dir = fixture2.0.join("inst");
        let appdata2 = fixture2.0.join("appdata");
        fs::create_dir_all(inst_dir.join("fonts")).unwrap();
        fs::write(inst_dir.join("fonts/test.ttf"), b"font").unwrap();
        fs::write(inst_dir.join(UNINSTALLER), "").unwrap();
        let inst_exe = inst_dir.join("marklore.exe");
        let installed = DataPaths::resolve_checked(
            &inst_exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata2.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(installed.source, DataSource::AppData);
        assert_eq!(installed.state, PortableStatus::Installed);

        // 3. Foreign AppData\Marklore containing only fonts\ is never adopted.
        let base_probe = DataDirProbe {
            exe_dir_has_data: false,
            installed: true,
            app_data_available: true,
            marklore_dir: FolderState::Dir(vec!["fonts".into()]),
            electron_backup_exists: false,
        };
        assert_eq!(decide_normal_data_dir(&base_probe), NormalDataAction::BlockForeignAppData);
        assert_eq!(
            decide_normal_data_dir(&DataDirProbe { installed: false, ..base_probe }),
            NormalDataAction::UseExeDir { foreign_appdata: true }
        );

        let fixture3 = Fixture::new();
        let exe_dir3 = fixture3.0.join("exe");
        let appdata3 = fixture3.0.join("appdata");
        fs::create_dir_all(&exe_dir3).unwrap();
        fs::create_dir_all(appdata3.join(APPDATA_SUBDIR).join("fonts")).unwrap();
        fs::write(appdata3.join(APPDATA_SUBDIR).join("fonts/other.ttf"), b"foreign").unwrap();
        let foreign = DataPaths::resolve_checked(
            &exe_dir3.join("marklore.exe"),
            true,
            false,
            None,
            AppDataRoot::Fixed(Some(appdata3.clone())),
            &[],
            |_| RetryChoice::Exit,
        )
        .unwrap();
        assert_eq!(foreign.source, DataSource::ExeDir);
        assert!(foreign.foreign_appdata);
        assert!(!appdata3.join(APPDATA_SUBDIR).join(DATA_MARKER).exists());

        // 4. fonts\ is still copied on portable switch-on and switch-off when real own data is present.
        fs::create_dir_all(exe_dir3.join("fonts")).unwrap();
        fs::write(exe_dir3.join("fonts/own.ttf"), b"own-font").unwrap();
        fs::write(exe_dir3.join("marklore-gate.settings"), "zoom=110\n").unwrap();
        let with_own = DataPaths::resolve(&exe_dir3.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));
        with_own.switch(true).unwrap();
        let portable = DataPaths::resolve(&exe_dir3.join("marklore.exe"), true, false, None, AppDataRoot::Fixed(None));
        assert_eq!(fs::read(portable.root().join("fonts/own.ttf")).unwrap(), b"own-font");
        fs::write(portable.root().join("fonts/own.ttf"), b"own-font-2").unwrap();
        portable.switch(false).unwrap();
        assert_eq!(fs::read(exe_dir3.join("fonts/own.ttf")).unwrap(), b"own-font-2");
    }

    #[test]
    fn switch_off_removes_stale_entries_and_rolls_back_all_on_failure() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");
        let roaming = appdata.join(APPDATA_SUBDIR);

        // Existing AppData profile with settings and last-move.
        let initial = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(initial.source, DataSource::AppData);
        fs::write(roaming.join("marklore-gate.settings"), "zoom=100\n").unwrap();
        fs::write(roaming.join("marklore-gate.last-move"), "stale-move").unwrap();

        // Switch to portable, update settings, and remove last-move during portable mode.
        initial.switch(true).unwrap();
        let portable = DataPaths::resolve(&exe, true, false, None, AppDataRoot::Fixed(Some(appdata.clone())));
        assert_eq!(portable.state, PortableStatus::On);
        fs::write(portable.root().join("marklore-gate.settings"), "zoom=150\n").unwrap();
        fs::remove_file(portable.root().join("marklore-gate.last-move")).unwrap();

        // Switching off into existing AppData removes stale last-move.
        portable.switch(false).unwrap();
        assert_eq!(fs::read_to_string(roaming.join("marklore-gate.settings")).unwrap(), "zoom=150\n");
        assert!(!roaming.join("marklore-gate.last-move").exists());

        // Phase 1 and Phase 2 mid-swap failures roll back every entry and leave zero .prev-* leftovers.
        let swap_target = fixture.0.join("swap-target");
        let swap_staging = fixture.0.join("swap-staging");
        fs::create_dir_all(swap_target.join("marklore-gate-backups")).unwrap();
        fs::create_dir_all(swap_staging.join("marklore-gate-backups")).unwrap();
        fs::write(swap_target.join("marklore-gate.settings"), "orig-settings").unwrap();
        fs::write(swap_target.join("marklore-gate.last-move"), "orig-move").unwrap();
        fs::write(swap_target.join("marklore-gate-backups/a.bak"), "orig-bak").unwrap();
        fs::write(swap_staging.join("marklore-gate.settings"), "new-settings").unwrap();
        fs::write(swap_staging.join("marklore-gate-backups/a.bak"), "new-bak").unwrap();

        // Phase 1 failure setting aside marklore-gate-backups restores earlier set-aside entries.
        let err1 = commit_staged_entries_with(&swap_staging, &swap_target, false, |from, to| {
            if from.file_name().is_some_and(|n| n == "marklore-gate-backups") {
                Err(io::Error::from(ErrorKind::PermissionDenied))
            } else {
                rename_path(from, to)
            }
        })
        .unwrap_err();
        assert_eq!(err1.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate.settings")).unwrap(), "orig-settings");
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate.last-move")).unwrap(), "orig-move");
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate-backups/a.bak")).unwrap(), "orig-bak");
        assert_eq!(fs::read_to_string(swap_staging.join("marklore-gate.settings")).unwrap(), "new-settings");

        // Phase 2 failure moving staged marklore-gate-backups rolls back moved-in entries AND all set-aside entries.
        let err2 = commit_staged_entries_with(&swap_staging, &swap_target, false, |from, to| {
            if from.parent() == Some(swap_staging.as_path())
                && from.file_name().is_some_and(|n| n == "marklore-gate-backups")
            {
                Err(io::Error::from(ErrorKind::PermissionDenied))
            } else {
                rename_path(from, to)
            }
        })
        .unwrap_err();
        assert_eq!(err2.kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate.settings")).unwrap(), "orig-settings");
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate.last-move")).unwrap(), "orig-move");
        assert_eq!(fs::read_to_string(swap_target.join("marklore-gate-backups/a.bak")).unwrap(), "orig-bak");
        assert_eq!(fs::read_to_string(swap_staging.join("marklore-gate.settings")).unwrap(), "new-settings");
        assert_eq!(fs::read_to_string(swap_staging.join("marklore-gate-backups/a.bak")).unwrap(), "new-bak");
        let leftovers: Vec<_> = fs::read_dir(&swap_target)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".prev-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover prev entries: {leftovers:?}");
    }

    #[test]
    fn electron_move_race_loser_adopts_marker_instead_of_blocking() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("Program Files/Marklore");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let marklore = appdata.join(APPDATA_SUBDIR);
        let electron = appdata.join(ELECTRON_BACKUP_SUBDIR);
        fs::create_dir_all(marklore.join("Local Storage")).unwrap();
        fs::write(marklore.join("Preferences"), b"{\"theme\":\"dark\"}").unwrap();

        // Simulate Instance 1 winning the rename and writing marklore.data before Instance 2's rename runs.
        let (dir, src, foreign) = resolve_normal_with(
            ResolveMode::Desktop { retire: false },
            &exe_dir,
            true,
            &AppDataRoot::Fixed(Some(appdata.clone())),
            |from, to| {
                rename_path(from, to).unwrap();
                fs::create_dir_all(from).unwrap();
                fs::write(from.join(DATA_MARKER), DATA_MARKER_BODY).unwrap();
                Err(io::Error::from(ErrorKind::AlreadyExists))
            },
        )
        .unwrap();
        assert_eq!(dir, marklore);
        assert_eq!(src, DataSource::AppData);
        assert!(!foreign);
        assert!(electron.join("Local Storage").is_dir());
        assert!(marklore.join(DATA_MARKER).is_file());

        // Intermediate race window: winner renamed Marklore -> Marklore-Electron, marker not yet written.
        fs::remove_dir_all(&marklore).unwrap();
        fs::remove_dir_all(&electron).unwrap();
        fs::create_dir_all(marklore.join("Local Storage")).unwrap();
        let (dir2, src2, _) = resolve_normal_with(
            ResolveMode::Desktop { retire: false },
            &exe_dir,
            true,
            &AppDataRoot::Fixed(Some(appdata.clone())),
            |from, to| {
                rename_path(from, to).unwrap();
                Err(io::Error::from(ErrorKind::NotFound))
            },
        )
        .unwrap();
        assert_eq!(dir2, marklore);
        assert_eq!(src2, DataSource::AppData);
        assert!(electron.join("Local Storage").is_dir());
        assert!(marklore.join(DATA_MARKER).is_file());

        // Genuine Electron lock (no backup created, markers still in Marklore) still blocks with ElectronMoveFailed.
        fs::remove_dir_all(&marklore).unwrap();
        fs::remove_dir_all(&electron).unwrap();
        fs::create_dir_all(marklore.join("Local Storage")).unwrap();
        let err = resolve_normal_with(
            ResolveMode::Desktop { retire: false },
            &exe_dir,
            true,
            &AppDataRoot::Fixed(Some(appdata)),
            |_, _| Err(io::Error::from(ErrorKind::PermissionDenied)),
        )
        .unwrap_err();
        assert!(matches!(err, StartupBlock::ElectronMoveFailed { .. }));
    }

    #[test]
    fn existing_data_dir_readonly_never_creates_folders() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("Program Files/Marklore");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("marklore.exe");

        // Installed copy with absent AppData\Marklore returns None and creates nothing on disk.
        assert_eq!(
            existing_data_dir_readonly_with(&exe, true, None, &AppDataRoot::Fixed(Some(appdata.clone())), &[], |_| false),
            None
        );
        assert!(!appdata.join(APPDATA_SUBDIR).exists());

        // Existing AppData\Marklore with marker is returned without mutating disk.
        let marklore = appdata.join(APPDATA_SUBDIR);
        fs::create_dir_all(&marklore).unwrap();
        fs::write(marklore.join(DATA_MARKER), DATA_MARKER_BODY).unwrap();
        assert_eq!(
            existing_data_dir_readonly_with(&exe, true, None, &AppDataRoot::Fixed(Some(appdata.clone())), &[], |_| false),
            Some(marklore)
        );

        // Standalone copy with active portable pipe resolves to portable folder even with DISABLED marker.
        let sa_dir = fixture.0.join("standalone");
        let portable = sa_dir.join(PORTABLE_FOLDER);
        fs::create_dir_all(&portable).unwrap();
        fs::write(portable.join(DISABLED_MARK), "off").unwrap();
        let sa_exe = sa_dir.join("marklore.exe");
        assert_eq!(
            existing_data_dir_readonly_with(&sa_exe, true, None, &AppDataRoot::Fixed(None), &[], |_| true),
            Some(portable)
        );
        assert_eq!(
            existing_data_dir_readonly_with(&sa_exe, true, None, &AppDataRoot::Fixed(None), &[], |_| false),
            Some(sa_dir)
        );
    }

    #[test]
    fn macos_home_dir_requires_non_empty_absolute_path() {
        assert_eq!(macos_home_dir_from(None), None);
        assert_eq!(macos_home_dir_from(Some(OsString::from(""))), None);
        assert_eq!(macos_home_dir_from(Some(OsString::from("   "))), None);
        assert_eq!(macos_home_dir_from(Some(OsString::from("Users/me"))), None);
        assert_eq!(macos_home_dir_from(Some(OsString::from("./home"))), None);

        let home = macos_home_dir_from(Some(OsString::from("/opt/marklore-home"))).unwrap();
        assert_eq!(home, PathBuf::from("/opt/marklore-home"));
        assert_eq!(
            home.join("Library/Application Support"),
            PathBuf::from("/opt/marklore-home/Library/Application Support")
        );
        assert_eq!(home.join("Documents"), PathBuf::from("/opt/marklore-home/Documents"));
    }

    #[test]
    fn macos_app_bundle_resolves_to_appdata_or_blocks_and_never_writes_bundle() {
        let fixture = Fixture::new();
        let bundle_macos = fixture.0.join("Applications/Marklore.app/Contents/MacOS");
        let bundle_exe = bundle_macos.join("marklore-gate");
        let appdata = fixture.0.join("appdata");
        fs::create_dir_all(&bundle_macos).unwrap();

        // Read-only lookup with absent AppData returns None even if bundle dir has data files.
        fs::write(bundle_macos.join("marklore-gate.settings"), "zoom=100\n").unwrap();
        fs::write(bundle_macos.join(DATA_MARKER), DATA_MARKER_BODY).unwrap();
        fs::create_dir_all(bundle_macos.join(PORTABLE_FOLDER)).unwrap();
        assert_eq!(
            existing_data_dir_readonly_with(
                &bundle_exe,
                false,
                None,
                &AppDataRoot::Fixed(Some(appdata.clone())),
                &[],
                |_| false,
            ),
            None
        );

        // Bundle copy ignores data files / portable folder inside Contents/MacOS and resolves to AppData.
        for allow_portable in [false, true] {
            let clean_app = fixture.0.join(format!("appdata-{allow_portable}"));
            let paths = DataPaths::resolve_checked_with(
                &bundle_exe,
                allow_portable,
                true,
                None,
                AppDataRoot::Fixed(Some(clean_app.clone())),
                &[],
                |_| RetryChoice::Exit,
                |_| false,
            )
            .unwrap();
            assert_eq!(paths.source, DataSource::AppData);
            let state = if allow_portable { PortableStatus::Installed } else { PortableStatus::Unavailable };
            assert_eq!(paths.state, state);
            assert_eq!(paths.root(), clean_app.join(APPDATA_SUBDIR));
            assert!(clean_app.join(APPDATA_SUBDIR).join(DATA_MARKER).is_file());
        }

        // Once AppData\Marklore exists with marker, readonly lookup returns it (not Contents/MacOS).
        let first_marklore = fixture.0.join("appdata-false").join(APPDATA_SUBDIR);
        assert_eq!(
            existing_data_dir_readonly_with(
                &bundle_exe,
                false,
                None,
                &AppDataRoot::Fixed(Some(fixture.0.join("appdata-false"))),
                &[],
                |_| false,
            ),
            Some(first_marklore)
        );

        // Unavailable AppData blocks instead of falling back to Contents/MacOS.
        let err_unavail = DataPaths::resolve_checked_with(
            &bundle_exe,
            false,
            true,
            None,
            AppDataRoot::Fixed(None),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap_err();
        assert!(matches!(err_unavail, StartupBlock::AppDataUnavailable { .. }));

        // Foreign file or foreign dir at AppData\Marklore blocks instead of writing into the bundle.
        let foreign_root = fixture.0.join("foreign-appdata");
        fs::create_dir_all(&foreign_root).unwrap();
        fs::write(foreign_root.join(APPDATA_SUBDIR), b"file").unwrap();
        let err_file = DataPaths::resolve_checked_with(
            &bundle_exe,
            false,
            true,
            None,
            AppDataRoot::Fixed(Some(foreign_root.clone())),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap_err();
        assert!(matches!(err_file, StartupBlock::ForeignAppData { .. }));

        fs::remove_file(foreign_root.join(APPDATA_SUBDIR)).unwrap();
        fs::create_dir_all(foreign_root.join(APPDATA_SUBDIR)).unwrap();
        fs::write(foreign_root.join(APPDATA_SUBDIR).join("other.bin"), b"foreign").unwrap();
        let err_dir = DataPaths::resolve_checked_with(
            &bundle_exe,
            false,
            true,
            None,
            AppDataRoot::Fixed(Some(foreign_root)),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap_err();
        assert!(matches!(err_dir, StartupBlock::ForeignAppData { .. }));

        // Plain folder path (not a bundle) with allow_portable = false falls back to exe_dir.
        let plain_dir = fixture.0.join("plain");
        fs::create_dir_all(&plain_dir).unwrap();
        let plain_exe = plain_dir.join("marklore-gate");
        let plain_fallback = DataPaths::resolve_checked_with(
            &plain_exe,
            false,
            true,
            None,
            AppDataRoot::Fixed(None),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        assert_eq!(plain_fallback.source, DataSource::ExeDir);
        assert_eq!(plain_fallback.root(), plain_dir);

        fs::write(plain_dir.join("marklore-gate.settings"), "zoom=110\n").unwrap();
        let plain_with_data = DataPaths::resolve_checked_with(
            &plain_exe,
            false,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        assert_eq!(plain_with_data.source, DataSource::ExeDir);
        assert_eq!(plain_with_data.root(), plain_dir);

        // Paths containing ".app" that are NOT <name>.app/Contents/MacOS must not count as a bundle.
        for non_bundle_exe in [
            fixture.0.join("Users/x/my.app-notes/marklore-gate"),
            fixture.0.join("Marklore.app/marklore-gate"),
            fixture.0.join(".app/Contents/MacOS/marklore-gate"),
            fixture.0.join("Marklore.app/Contents/MacOS/sub/marklore-gate"),
        ] {
            let dir = non_bundle_exe.parent().unwrap();
            assert!(!is_macos_app_bundle(dir), "should not match bundle: {dir:?}");
            assert!(!is_installed_copy(dir, false, &[]), "should not be installed: {dir:?}");
        }
        let app_notes_dir = fixture.0.join("Users/x/my.app-notes");
        fs::create_dir_all(&app_notes_dir).unwrap();
        let app_notes_res = DataPaths::resolve_checked_with(
            &app_notes_dir.join("marklore-gate"),
            false,
            true,
            None,
            AppDataRoot::Fixed(None),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        assert_eq!(app_notes_res.source, DataSource::ExeDir);
        assert_eq!(app_notes_res.root(), app_notes_dir);
    }

    #[test]
    fn headless_resolution_before_desktop_start_leaves_every_name_in_place() {
        fn names(dir: &Path) -> Vec<PathBuf> {
            let mut all = Vec::new();
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    all.extend(names(&path));
                }
                all.push(path);
            }
            all.sort();
            all
        }

        let f = Fixture::new();
        let appdata = f.0.join("appdata");
        let profile = appdata.join(APPDATA_SUBDIR);
        let portable = f.0.join(PORTABLE_FOLDER);
        let resolve = |env_dir, pipe| {
            let before = names(&f.0);
            let result = DataPaths::resolve_with(
                &f.0.join("marklore-mcp.exe"), true, ResolveMode::ReadOnly, env_dir,
                AppDataRoot::Fixed(Some(appdata.clone())), &[], |_| RetryChoice::Exit,
                |path| {
                    assert_eq!(path, portable);
                    pipe
                },
            );
            assert_eq!(names(&f.0), before);
            result
        };
        assert_eq!(resolve(None, false).unwrap_err(), StartupBlock::NeedsDesktop);
        let env = resolve_mcp_env_dir(Some("missing/profile".into()), None, &f.0);
        assert_eq!(resolve(env, false).unwrap_err(), StartupBlock::NeedsDesktop);
        fs::create_dir_all(&profile).unwrap();
        assert_eq!(resolve(None, false).unwrap_err(), StartupBlock::NeedsDesktop);
        fs::create_dir_all(profile.join("Local Storage")).unwrap();
        fs::write(profile.join("Preferences"), "old").unwrap();
        assert_eq!(resolve(None, false).unwrap_err(), StartupBlock::NeedsDesktop);
        fs::create_dir(&portable).unwrap();
        fs::write(portable.join(DISABLED_MARK), "off").unwrap();
        assert_eq!(resolve(None, true).unwrap().root(), portable);
        assert_eq!(resolve(None, false).unwrap_err(), StartupBlock::NeedsDesktop);
        fs::create_dir(f.0.join("existing")).unwrap();
        let legacy = resolve_mcp_env_dir(None, Some("existing".into()), &f.0);
        assert_eq!(resolve(legacy, false).unwrap().root(), f.0.join("existing"));
    }

    #[test]
    fn headless_adoption_does_not_write_a_marker() {
        let f = Fixture::new();
        let profile = f.0.join(APPDATA_SUBDIR);
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join(SESSION_FILE), "").unwrap();
        assert_eq!(
            existing_data_dir_readonly_with(
                &f.0.join("marklore-mcp.exe"), true, None,
                &AppDataRoot::Fixed(Some(f.0.clone())), &[], |_| false,
            ),
            Some(profile.clone())
        );
        assert!(!profile.join(DATA_MARKER).exists());
    }

    #[test]
    fn headless_mcp_binary_resolves_same_data_folder_and_session_as_app() {
        let resolve_pair = |dir: &Path, env_dir: Option<PathBuf>, appdata: Option<PathBuf>| {
            let app = DataPaths::resolve_checked_with(
                &dir.join("Marklore.exe"),
                true,
                false,
                env_dir.clone(),
                AppDataRoot::Fixed(appdata.clone()),
                &[],
                |_| RetryChoice::Exit,
                |_| false,
            );
            let mcp = DataPaths::resolve_with(
                &dir.join("marklore-mcp.exe"),
                true,
                ResolveMode::ReadOnly,
                env_dir,
                AppDataRoot::Fixed(appdata),
                &[],
                |_| RetryChoice::Exit,
                |_| false,
            );
            (app, mcp)
        };

        // 1. Installed copy (Uninstall Marklore.exe present) with clean AppData.
        let f1 = Fixture::new();
        let inst = f1.0.join("inst");
        let appdata1 = f1.0.join("appdata");
        fs::create_dir_all(&inst).unwrap();
        fs::write(inst.join(UNINSTALLER), "").unwrap();
        let (app, mcp) = resolve_pair(&inst, None, Some(appdata1.clone()));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::AppData);
        assert_eq!(mcp.source(), app.source());
        assert_eq!(mcp.root(), app.root());
        assert_eq!(mcp.root().join(SESSION_FILE), appdata1.join(APPDATA_SUBDIR).join(SESSION_FILE));

        // 2. Installed copy with marklore.data beside exe.
        let f2 = Fixture::new();
        let inst2 = f2.0.join("inst");
        let appdata2 = f2.0.join("appdata");
        fs::create_dir_all(&inst2).unwrap();
        fs::write(inst2.join(UNINSTALLER), "").unwrap();
        fs::write(inst2.join(DATA_MARKER), DATA_MARKER_BODY).unwrap();
        let (app, mcp) = resolve_pair(&inst2, None, Some(appdata2));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::ExeDir);
        assert_eq!(mcp.source(), app.source());
        assert_eq!(mcp.root(), inst2);
        assert_eq!(mcp.root().join(SESSION_FILE), app.root().join(SESSION_FILE));

        // 3. Portable copy (data/ without DISABLED).
        let f3 = Fixture::new();
        let port = f3.0.join("port");
        let appdata3 = f3.0.join("appdata");
        fs::create_dir_all(port.join(PORTABLE_FOLDER)).unwrap();
        let (app, mcp) = resolve_pair(&port, None, Some(appdata3));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::Portable);
        assert_eq!(mcp.source(), app.source());
        assert_eq!(mcp.root(), port.join(PORTABLE_FOLDER));
        assert_eq!(mcp.root().join(SESSION_FILE), app.root().join(SESSION_FILE));

        // 4. Standalone copy with absent AppData\Marklore.
        let f4 = Fixture::new();
        let standalone = f4.0.join("standalone");
        let appdata4 = f4.0.join("appdata");
        fs::create_dir_all(&standalone).unwrap();
        let (app, mcp) = resolve_pair(&standalone, None, Some(appdata4.clone()));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::AppData);
        assert_eq!(mcp.source(), app.source());
        assert_eq!(mcp.root(), appdata4.join(APPDATA_SUBDIR));
        assert_eq!(mcp.root().join(SESSION_FILE), app.root().join(SESSION_FILE));

        // 5. Standalone copy with foreign AppData\Marklore falls back with the same notice.
        let f5 = Fixture::new();
        let standalone5 = f5.0.join("standalone");
        let appdata5 = f5.0.join("appdata");
        fs::create_dir_all(&standalone5).unwrap();
        fs::create_dir_all(appdata5.join(APPDATA_SUBDIR)).unwrap();
        fs::write(appdata5.join(APPDATA_SUBDIR).join("other.dat"), b"x").unwrap();
        let (app, mcp) = resolve_pair(&standalone5, None, Some(appdata5));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::ExeDir);
        assert_eq!(mcp.source(), app.source());
        assert_eq!(mcp.root(), standalone5);
        assert_eq!(mcp.info().foreign_appdata_notice, Some(FOREIGN_APPDATA_NOTICE));
        assert_eq!(app.info().foreign_appdata_notice, Some(FOREIGN_APPDATA_NOTICE));

        // 6. Installed copy with foreign AppData\Marklore returns the same StartupBlock and message.
        let f6 = Fixture::new();
        let inst6 = f6.0.join("inst");
        let appdata6 = f6.0.join("appdata");
        fs::create_dir_all(&inst6).unwrap();
        fs::write(inst6.join(UNINSTALLER), "").unwrap();
        fs::create_dir_all(appdata6.join(APPDATA_SUBDIR)).unwrap();
        fs::write(appdata6.join(APPDATA_SUBDIR).join("other.dat"), b"x").unwrap();
        let (app, mcp) = resolve_pair(&inst6, None, Some(appdata6));
        let (app_err, mcp_err) = (app.unwrap_err(), mcp.unwrap_err());
        assert!(matches!(app_err, StartupBlock::ForeignAppData { .. }));
        assert_eq!(mcp_err, app_err);
        assert_eq!(mcp_err.dialog_text(), app_err.dialog_text());

        // 7. MARKLORE_DATA_DIR override.
        let f7 = Fixture::new();
        let env_dir = f7.0.join("custom-env");
        let cwd = f7.0.join("cwd");
        let resolved_primary = resolve_env_dir(
            Some(OsString::from(&env_dir)),
            Some(OsString::from(f7.0.join("legacy-env"))),
            true,
            &cwd,
        );
        let (app, mcp) = resolve_pair(&inst, resolved_primary, Some(f7.0.join("appdata")));
        let (app, mcp) = (app.unwrap(), mcp.unwrap());
        assert_eq!(app.source(), DataSource::Env);
        assert_eq!(mcp.source(), DataSource::Env);
        assert_eq!(mcp.root(), env_dir);
        assert_eq!(mcp.root().join(SESSION_FILE), app.root().join(SESSION_FILE));

        // 8. FOLIO_DATA_DIR fallback for headless MCP when MARKLORE_DATA_DIR is unset.
        let f8 = Fixture::new();
        let legacy_dir = f8.0.join("legacy-env");
        let cwd8 = f8.0.join("cwd");
        let resolved_legacy = resolve_mcp_env_dir(None, Some(OsString::from(&legacy_dir)), &cwd8);
        let resolve_legacy = || DataPaths::resolve_with(
            &inst.join("marklore-mcp.exe"),
            true,
            ResolveMode::ReadOnly,
            resolved_legacy.clone(),
            AppDataRoot::Fixed(Some(f8.0.join("appdata"))),
            &[],
            |_| RetryChoice::Exit,
            |_| false,
        );
        assert_eq!(resolve_legacy().unwrap_err(), StartupBlock::NeedsDesktop);
        assert!(!legacy_dir.exists());
        fs::create_dir(&legacy_dir).unwrap();
        let mcp = resolve_legacy().unwrap();
        assert_eq!(mcp.source(), DataSource::Env);
        assert_eq!(mcp.root(), legacy_dir);
        assert_eq!(mcp.root().join(SESSION_FILE), legacy_dir.join(SESSION_FILE));
    }
}
