//! Updates from Marklore's GitHub releases (T15), as Electron's
//! `desktop/updater.mjs` does them for its zip copy: the public releases API
//! is asked without credentials, the portable `.zip` archive in a newer
//! release is downloaded (capped at 128 MiB) and checked against the release's
//! SHA256SUMS file before parsing, and `Marklore.exe` from it is put in place
//! of this program (`marklore_core::selfupdate`), so the program path, the
//! file association and the startup entry stay the same. Network through
//! WinHTTP, on the background executor, with timeouts.
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use marklore_core::i18n::{t, tf};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const FEED: &str = "https://api.github.com/repos/eigenfold/marklore/releases?per_page=50";
const RELEASES_PAGE: &str = "https://github.com/eigenfold/marklore/releases";
/// A local test feed instead of GitHub (Electron's `FOLIO_UPDATE_FEED`).
const FEED_ENV: &str = "MARKLORE_UPDATE_FEED";
/// The script a scripted run restarts into; without it a scripted run does
/// not restart (it would open a shown window).
pub(crate) const RESTART_SCRIPT_ENV: &str = "MARKLORE_RESTART_SCRIPT";
const STAGING: &str = "marklore-gate-update";
/// Electron checks 5 s after the start.
pub(crate) const CHECK_DELAY_MS: u64 = 5000;
/// Minimum interval between automatic startup update checks (24 hours).
pub(crate) const AUTO_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// Hard cap on downloaded update archive bytes (128 MiB).
pub(crate) const MAX_DOWNLOAD_BYTES: usize = 128 * 1024 * 1024;
const MAX_SUMS_BYTES: usize = 1024 * 1024;
/// How often the download's progress is shown.
pub(crate) const PROGRESS_MS: u64 = 250;
pub(crate) const READ_ONLY_DIR_ERROR: &str = "程序所在文件夹不可写入，请从发布页下载"; // i18n-key

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrepareError {
    ReadOnlyDir(String),
    Other(String),
}

impl PrepareError {
    pub(crate) fn is_read_only_dir(&self) -> bool {
        matches!(self, Self::ReadOnlyDir(_))
    }

    pub(crate) fn into_message(self) -> String {
        match self {
            Self::ReadOnlyDir(msg) | Self::Other(msg) => msg,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateAction {
    Check,
    Download,
    OpenPage,
    Restart,
}

pub(crate) fn can_replace_in_place(exe: &Path) -> bool {
    exe.parent().is_some_and(marklore_core::selfupdate::dir_writable)
}

pub(crate) fn now_epoch_secs() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
        .filter(|&s| s > 0)
}

/// Whether an automatic startup check is due given `last_checked_secs` and `now_secs`.
pub(crate) fn auto_check_due(last_checked_secs: Option<u64>, now_secs: u64) -> bool {
    match last_checked_secs.filter(|&t| t > 0) {
        Some(last) if now_secs >= last => now_secs - last >= AUTO_CHECK_INTERVAL_SECS,
        _ => true,
    }
}

pub(crate) fn should_auto_check(
    check_updates: bool,
    scripted: bool,
    last_checked_secs: Option<u64>,
    now_secs: Option<u64>,
) -> bool {
    check_updates && !scripted && now_secs.is_none_or(|now| auto_check_due(last_checked_secs, now))
}

use marklore_core::selfupdate::release_assets;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asset {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdatePlatform {
    Windows,
    Macos,
}

impl UpdatePlatform {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Windows
        }
    }
}

fn macos_release_asset(version: &str) -> String {
    let version = version.strip_prefix('v').unwrap_or(version);
    format!("Marklore-v{version}-macos-arm64.dmg")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Release {
    pub version: String,
    pub page: String,
    /// The portable `.zip` asset holding `Marklore.exe`.
    pub archive: Option<Asset>,
    pub sums: Option<Asset>,
    /// True on platforms without self-replacement (macOS opens the release page).
    pub page_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UpdateStatus {
    /// This copy updates itself: Windows, and scripted runs only with a test feed.
    pub available: bool,
    pub checking: bool,
    /// Download progress in percent.
    pub downloading: Option<u8>,
    /// The latest release the last check found.
    pub release: Option<Release>,
    /// The install folder is read-only: offer the release page instead of downloading.
    pub page_only: bool,
    /// The version put in place, running after a restart.
    pub ready: Option<String>,
    pub error: Option<String>,
    checked: bool,
}

impl UpdateStatus {
    pub(crate) fn new(scripted: bool) -> Self {
        let available = cfg!(any(windows, target_os = "macos"))
            && !cfg!(test)
            && (!scripted || std::env::var_os(FEED_ENV).is_some());
        Self { available, page_only: cfg!(target_os = "macos"), ..Self::default() }
    }

    /// The release to update to: newer than this copy, carrying its native
    /// download (Windows portable zip and sums) or, on macOS, only the release page.
    pub(crate) fn offer(&self) -> Option<&Release> {
        self.release
            .as_ref()
            .filter(|r| newer(&r.version, CURRENT) && (r.page_only || (r.archive.is_some() && r.sums.is_some())))
    }

    pub(crate) fn busy(&self) -> bool {
        self.checking || self.downloading.is_some()
    }

    pub(crate) fn set_release(&mut self, release: Option<Release>, writable: bool) {
        self.checked = true;
        self.page_only = !writable || release.as_ref().is_some_and(|r| r.page_only);
        self.release = release;
    }

    #[cfg(any(test, feature = "shot"))]
    pub(crate) fn set_fake_release(&mut self, version: Option<&str>, writable: bool) {
        match version.map(str::trim).filter(|v| !v.is_empty() && *v != "none") {
            Some(raw) => {
                let ver = raw.strip_prefix('v').unwrap_or(raw);
                let assets = release_assets(ver);
                self.available = true;
                self.set_release(
                    Some(Release {
                        version: ver.to_string(),
                        page: format!("{RELEASES_PAGE}/tag/v{ver}"),
                        archive: Some(Asset {
                            name: assets.archive,
                            url: format!("https://example.invalid/{ver}"),
                        }),
                        sums: Some(Asset {
                            name: assets.sums,
                            url: format!("https://example.invalid/{ver}/sums"),
                        }),
                        page_only: false,
                    }),
                    writable,
                );
            }
            None => self.set_release(None, writable),
        }
    }

    pub(crate) fn action(&self) -> UpdateAction {
        if self.ready.is_some() {
            UpdateAction::Restart
        } else if let Some(offer) = self.offer() {
            if self.page_only || offer.page_only {
                UpdateAction::OpenPage
            } else {
                UpdateAction::Download
            }
        } else {
            UpdateAction::Check
        }
    }

    /// Electron's `#update-status` line (shown in the row's info tooltip).
    pub(crate) fn note(&self) -> String {
        if let Some(progress) = self.downloading {
            let latest = self.release.as_ref().map_or("", |r| r.version.as_str());
            tf!("正在下载 v{latest}… {progress}%", latest => latest, progress => progress)
        } else if self.checking {
            t("正在检查…").into()
        } else if let Some(error) = &self.error {
            format!("v{CURRENT} · {error}")
        } else if let Some(ready) = &self.ready {
            tf!("v{CURRENT}，v{ready} 已下载；重新启动后生效", CURRENT => CURRENT, ready => ready)
        } else if let Some(offer) = self.offer() {
            if self.page_only || offer.page_only {
                tf!(
                    "v{CURRENT}，有新版本 v{latest}，请从发布页下载",
                    CURRENT => CURRENT,
                    latest => offer.version,
                )
            } else {
                tf!(
                    "v{CURRENT}，有新版本 v{latest}；更新后自动重新打开",
                    CURRENT => CURRENT,
                    latest => offer.version,
                )
            }
        } else if self.checked || self.release.is_some() {
            tf!("v{CURRENT}，已是最新版本", CURRENT => CURRENT)
        } else {
            format!("v{CURRENT}")
        }
    }

    /// The note as the row's second line: only while something goes on, was found
    /// or failed. At rest the row stays quiet (DESIGN.md §11, info icons).
    pub(crate) fn row_line(&self) -> Option<String> {
        (self.busy() || self.error.is_some() || self.ready.is_some() || self.offer().is_some()).then(|| self.note())
    }

    pub(crate) fn action_label(&self) -> String {
        match self.action() {
            UpdateAction::Restart => t("立即重启").into(),
            UpdateAction::OpenPage => t("前往下载").into(),
            UpdateAction::Download => tf!("更新到 v{}", self.offer().map_or("", |r| r.version.as_str())),
            UpdateAction::Check => t("检查更新").into(),
        }
    }

    pub(crate) fn page(&self) -> &str {
        let allow_http = custom_feed().is_some();
        self.offer()
            .or(self.release.as_ref())
            .map(|r| r.page.as_str().trim())
            .filter(|p| allowed_url(p, allow_http))
            .unwrap_or(RELEASES_PAGE)
    }

    /// One line for the log and the script runner.
    pub(crate) fn summary(&self) -> String {
        format!(
            "available={} checking={} latest={} offer={} page_only={} downloading={:?} ready={:?} error={:?} page={}",
            self.available,
            self.checking,
            self.release.as_ref().map_or("-", |r| r.version.as_str()),
            self.offer().is_some(),
            self.page_only,
            self.downloading,
            self.ready,
            self.error,
            self.page(),
        )
    }
}

fn custom_feed() -> Option<String> {
    std::env::var(FEED_ENV).ok().filter(|f| !f.trim().is_empty())
}

fn allowed_url(url: &str, allow_http: bool) -> bool {
    !url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        && matches!(
            marklore_core::http::split_url(url),
            Some((secure, _, _, _)) if secure || allow_http
        )
}

fn staging(exe: &Path) -> PathBuf {
    exe.with_file_name(STAGING)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => std::cmp::Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => std::cmp::Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SemVer {
    core: [u64; 3],
    pre: Option<Vec<PreIdent>>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.core.cmp(&other.core).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let without_v = raw.strip_prefix('v').unwrap_or(raw);
    let (without_build, build) = match without_v.split_once('+') {
        Some((head, build)) => (head, Some(build)),
        None => (without_v, None),
    };
    if let Some(meta) = build
        && (meta.is_empty()
            || meta.split('.').any(|id| id.is_empty() || !id.bytes().all(is_ident_char)))
    {
        return None;
    }
    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };
    let mut nums = core_str.split('.');
    let major = nums.next().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    let minor = nums.next().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    let patch = nums.next().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()?;
    if nums.next().is_some() {
        return None;
    }
    let pre = match pre_str {
        Some(raw_pre) => {
            if raw_pre.is_empty() {
                return None;
            }
            let mut idents = Vec::new();
            for id in raw_pre.split('.') {
                if id.is_empty() || !id.bytes().all(is_ident_char) {
                    return None;
                }
                if id.bytes().all(|b| b.is_ascii_digit()) {
                    idents.push(PreIdent::Num(id.parse().ok()?));
                } else {
                    idents.push(PreIdent::Alpha(id.to_string()));
                }
            }
            Some(idents)
        }
        None => None,
    };
    Some(SemVer { core: [major, minor, patch], pre })
}

/// Whether release version `a` is later than `b` ("v0.3.0" > "0.2.9", SemVer 2.0.0 pre-releases).
fn newer(a: &str, b: &str) -> bool {
    matches!((parse_semver(a), parse_semver(b)), (Some(va), Some(vb)) if va > vb)
}

/// Picks the newest non-draft release carrying the native program and sums
/// assets and not older than `current` from GitHub's `/releases?per_page=50`.
#[cfg(test)]
fn parse_releases(json: &str, current: &str) -> Result<Option<Release>, String> {
    parse_releases_with(json, current, false)
}

#[cfg(test)]
fn parse_releases_with(json: &str, current: &str, allow_http: bool) -> Result<Option<Release>, String> {
    parse_releases_for(json, current, allow_http, UpdatePlatform::Windows)
}

fn parse_releases_for(
    json: &str,
    current: &str,
    allow_http: bool,
    platform: UpdatePlatform,
) -> Result<Option<Release>, String> {
    let invalid = || t("无效更新信息").to_string();
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| invalid())?;
    let items = value.as_array().ok_or_else(invalid)?;
    let current_ver = parse_semver(current);
    let mut best: Option<(SemVer, Release)> = None;
    for item in items {
        let obj = item.as_object().ok_or_else(invalid)?;
        if obj.get("draft").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(raw_tag) = obj.get("tag_name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(ver) = parse_semver(raw_tag) else {
            continue;
        };
        let is_prerelease =
            obj.get("prerelease").and_then(|v| v.as_bool()) == Some(true) || ver.pre.is_some();
        if current_ver.as_ref().is_some_and(|c| c.pre.is_none()) && is_prerelease {
            continue;
        }
        if current_ver.as_ref().is_some_and(|c| ver < *c) {
            continue;
        }
        let version = raw_tag.strip_prefix('v').unwrap_or(raw_tag);
        let find = |name: &str| {
            obj.get("assets")?.as_array()?.iter().find(|a| a["name"].as_str() == Some(name)).and_then(|a| {
                let url = a["browser_download_url"].as_str()?.trim();
                allowed_url(url, allow_http).then(|| Asset { url: url.to_string(), name: name.to_string() })
            })
        };
        let (archive, sums, page_only) = match platform {
            UpdatePlatform::Windows => {
                let assets = release_assets(version);
                let Some(archive) = find(&assets.archive) else {
                    continue;
                };
                let Some(sums) = find(&assets.sums) else {
                    continue;
                };
                (Some(archive), Some(sums), false)
            }
            UpdatePlatform::Macos => {
                if find(&macos_release_asset(version)).is_none() {
                    continue;
                }
                (None, None, true)
            }
        };
        let page = obj
            .get("html_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| allowed_url(s, allow_http))
            .map(str::to_string)
            .unwrap_or_else(|| format!("{RELEASES_PAGE}/tag/{raw_tag}"));
        let release = Release {
            version: version.to_string(),
            page,
            archive,
            sums,
            page_only,
        };
        if best.as_ref().is_none_or(|(b, _)| ver > *b) {
            best = Some((ver, release));
        }
    }
    Ok(best.map(|(_, r)| r))
}

/// `<sha256>  <name>` lines, as sha256sum writes them.
fn parse_sums(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (sum, rest) = line.split_once(char::is_whitespace)?;
            let name = rest.trim_start().trim_start_matches('*').trim_end();
            let ok = sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && !name.is_empty();
            ok.then(|| (name.to_string(), sum.to_ascii_lowercase()))
        })
        .collect()
}

/// `http(s)://host[:port]/path` as (secure, host, port, path).
#[cfg(test)]
fn split_url(url: &str) -> Option<(bool, &str, u16, &str)> {
    marklore_core::http::split_url(url)
}

fn fetch_release_from(
    url: &str,
    current: &str,
    allow_http: bool,
    platform: UpdatePlatform,
) -> Result<Option<Release>, String> {
    let mut text = String::new();
    http::get(url)?.read_to_string(&mut text).map_err(|e| e.to_string())?;
    parse_releases_for(&text, current, allow_http, platform)
}

/// Asks the feed for the latest release (background executor).
pub(crate) fn fetch_release() -> Result<Option<Release>, String> {
    let custom = custom_feed();
    fetch_release_from(custom.as_deref().unwrap_or(FEED), CURRENT, custom.is_some(), UpdatePlatform::current())
}

fn zip_error_message(err: &marklore_core::selfupdate::ZipError) -> String {
    use marklore_core::selfupdate::ZipError;
    match err {
        ZipError::MissingEntry(name) => tf!("更新包中缺少 {name}", name => name),
        ZipError::TooLarge { .. } => t("更新包中的程序文件过大，已放弃更新").into(),
        ZipError::InvalidArchive(_)
        | ZipError::Zip64
        | ZipError::Encrypted
        | ZipError::UnsupportedMethod(_)
        | ZipError::SizeMismatch
        | ZipError::BadCrc => t("更新包无效或已损坏，已放弃更新").into(),
    }
}

/// Downloads the release's portable zip archive (capped at 128 MiB), checks
/// its SHA-256 against the release's sums before parsing, extracts
/// `Marklore.exe`, and puts it in place of `exe` (background executor). Any
/// mismatch, oversize download, or invalid archive stops before writing.
pub(crate) fn prepare(release: &Release, exe: &Path, progress: &AtomicU8) -> Result<(), PrepareError> {
    if release.page_only {
        return Err(PrepareError::ReadOnlyDir(t(READ_ONLY_DIR_ERROR).into()));
    }
    prepare_with_limit(release, exe, progress, MAX_DOWNLOAD_BYTES)
}

fn prepare_with_limit(
    release: &Release,
    exe: &Path,
    progress: &AtomicU8,
    max_download_bytes: usize,
) -> Result<(), PrepareError> {
    prepare_with_limits(
        release,
        exe,
        progress,
        max_download_bytes,
        marklore_core::selfupdate::MAX_ARCHIVE_ENTRY_BYTES,
    )
}

fn prepare_with_limits(
    release: &Release,
    exe: &Path,
    progress: &AtomicU8,
    max_download_bytes: usize,
    max_entry_bytes: usize,
) -> Result<(), PrepareError> {
    let missing = |name: String| PrepareError::Other(tf!("发布中缺少 {name}", name => name));
    let assets = release_assets(&release.version);
    let archive = release.archive.as_ref().ok_or_else(|| missing(assets.archive))?;
    let sums = release.sums.as_ref().ok_or_else(|| missing(assets.sums))?;
    if !can_replace_in_place(exe) {
        return Err(PrepareError::ReadOnlyDir(t(READ_ONLY_DIR_ERROR).into()));
    }
    marklore_core::selfupdate::check_update_target(&staging(exe), exe)
        .map_err(|e| PrepareError::Other(e.to_string()))?;
    let mut sums_resp = http::get(&sums.url).map_err(PrepareError::Other)?;
    let mut sums_bytes = Vec::new();
    sums_resp
        .by_ref()
        .take((MAX_SUMS_BYTES as u64).saturating_add(1))
        .read_to_end(&mut sums_bytes)
        .map_err(|e| PrepareError::Other(e.to_string()))?;
    if sums_bytes.len() > MAX_SUMS_BYTES {
        return Err(PrepareError::Other(t("无效更新信息").into()));
    }
    let text = String::from_utf8(sums_bytes).map_err(|_| PrepareError::Other(t("无效更新信息").into()))?;
    let expected = parse_sums(&text)
        .remove(&archive.name)
        .ok_or_else(|| PrepareError::Other(tf!("校验文件中没有 {}", archive.name)))?;
    let mut body = http::get(&archive.url).map_err(PrepareError::Other)?;
    let total = body.length.filter(|&n| n > 0);
    let initial_cap = total.unwrap_or(0).min(max_download_bytes as u64) as usize;
    let mut bytes = Vec::with_capacity(initial_cap);
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = body.read(&mut buf).map_err(|e| PrepareError::Other(e.to_string()))?;
        if n == 0 {
            break;
        }
        if bytes.len().saturating_add(n) > max_download_bytes {
            return Err(PrepareError::Other(t("下载的更新包过大，已放弃更新").into()));
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some(total) = total {
            progress.store((bytes.len() as u64 * 100 / total).min(99) as u8, Ordering::Relaxed);
        }
    }
    if marklore_core::backups::sha256_hex(&bytes) != expected {
        return Err(PrepareError::Other(t("下载的文件校验不符，已放弃更新").into()));
    }
    let program = marklore_core::selfupdate::read_zip_entry(
        &bytes,
        marklore_core::selfupdate::PROGRAM_ENTRY,
        max_entry_bytes,
    )
    .map_err(|err| PrepareError::Other(zip_error_message(&err)))?;
    let mcp = match marklore_core::selfupdate::read_zip_entry(
        &bytes,
        marklore_core::selfupdate::MCP_EXE_NAME,
        max_entry_bytes,
    ) {
        Ok(mcp_bytes) => Some(mcp_bytes),
        Err(marklore_core::selfupdate::ZipError::MissingEntry(_)) => None,
        Err(err) => return Err(PrepareError::Other(zip_error_message(&err))),
    };
    drop(bytes);
    marklore_core::selfupdate::install(&staging(exe), exe, &program, mcp.as_deref(), &release.version)
        .map_err(|e| PrepareError::Other(tf!("程序所在文件夹不可写入，请从发布页下载（{e}）", e => e)))
}

/// After a start: whether the last update landed, as Electron reports it.
pub(crate) fn settle(exe: &Path) -> Option<String> {
    let settled = marklore_core::selfupdate::settle(&staging(exe), exe)?;
    Some(if settled.updated {
        tf!("已更新到 v{}", settled.version)
    } else {
        tf!("未能更新到 v{}；可从发布页下载安装", settled.version)
    })
}

#[cfg(any(target_os = "macos", all(unix, test)))]
pub(crate) fn open_uri_with_command(open_bin: &Path, uri: &str) -> Result<(), String> {
    let checked = super::validate_update_page_uri(uri)?;
    let out = std::process::Command::new(open_bin)
        .arg(checked)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !stderr.is_empty() {
            Err(stderr)
        } else {
            Err(format!("open exited with {}", out.status))
        }
    }
}

mod http {
    use marklore_core::http::{self, HttpError, HttpResponse};
    use marklore_core::i18n::{t, tf};

    pub(super) fn get(url: &str) -> Result<HttpResponse, String> {
        let agent = format!("Marklore/{}", super::CURRENT);
        http::get(url, &agent, Some("Accept: application/vnd.github+json\r\n")).map_err(|err| match err {
            HttpError::InvalidUrl => t("无效更新信息").into(),
            HttpError::Status(status) => tf!("更新服务器返回 {status}", status => status),
            HttpError::Offline(code) | HttpError::Io(code) => tf!("无法连接更新服务器（{code}）", code => code),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_electron_does() {
        assert!(newer("v0.3.0", "0.2.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(newer("0.0.10", "0.0.9"));
        assert!(!newer("0.2.9", "v0.3.0"));
        assert!(!newer("0.3.0", "0.3.0"));
        assert!(!newer("0.3.0-beta", "0.3.0"));
        assert!(newer("0.3.1+build", "0.3.0"));
    }

    #[test]
    fn versions_compare_prereleases_as_semver() {
        assert!(newer("0.7.0-preview.2", "0.7.0-preview.1"));
        assert!(newer("0.7.0", "0.7.0-preview.9"));
        assert!(newer("0.7.1-preview.1", "0.7.0"));
        assert!(newer("0.7.0-preview.10", "0.7.0-preview.9"));
        assert!(!newer("0.7.0-preview.9", "0.7.0"));
        assert!(newer("0.7.0-rc.1", "0.7.0-preview.9"));
        assert!(newer("0.7.0-preview.1", "0.7.0-preview"));
        assert!(newer("0.7.0-alpha", "0.7.0-1"));
        assert!(!newer("0.7.0-preview.1", "0.7.0-preview.1"));
        assert!(!newer("0.7.0-preview.1+build", "0.7.0-preview.1"));
    }

    #[test]
    fn prerelease_tag_parses_release() {
        let json = r#"[{"tag_name":"v0.7.0-preview.1","html_url":"https://example.test/r/v0.7.0-preview.1","assets":[
            {"name":"Marklore-v0.7.0-preview.1-win-x64-portable.zip","browser_download_url":"https://example.test/portable"},
            {"name":"SHA256SUMS-v0.7.0-preview.1.txt","browser_download_url":"https://example.test/sums"}]}]"#;
        let release = parse_releases(json, "0.7.0-preview.0").unwrap().unwrap();
        assert_eq!(release.version, "0.7.0-preview.1");
        assert_eq!(release.archive.unwrap().name, "Marklore-v0.7.0-preview.1-win-x64-portable.zip");
        for ignored_tag in [
            r#"[{"tag_name":"nightly","assets":[{"name":"Marklore-vnightly-win-x64-portable.zip","browser_download_url":"https://example.test/u"}]}]"#,
            r#"[{"tag_name":"v1.2"}]"#,
            r#"[{"tag_name":"v0.7.0-"}]"#,
            r#"[{"tag_name":"v0.7.0-preview."}]"#,
            r#"[{"tag_name":"v0.7.0-preview..1"}]"#,
            r#"[{"tag_name":"vv0.7.0"}]"#,
            r#"[{"tag_name":"v0.7.0-a_b"}]"#,
        ] {
            assert_eq!(parse_releases(ignored_tag, "0.7.0-preview.0"), Ok(None), "expected skipped tag for {ignored_tag}");
        }
    }

    #[test]
    fn feed_queries_releases_list_and_picks_newest_native_prerelease() {
        assert_eq!(FEED, "https://api.github.com/repos/eigenfold/marklore/releases?per_page=50");
        assert_eq!(
            split_url(FEED),
            Some((true, "api.github.com", 443, "/repos/eigenfold/marklore/releases?per_page=50"))
        );
        let list_json = r#"[
            {"tag_name":"v0.6.9","prerelease":false,"draft":false,"html_url":"https://github.com/eigenfold/marklore/releases/tag/v0.6.9","assets":[
                {"name":"Marklore-v0.6.9-win-x64.zip","browser_download_url":"https://example.test/e-zip"},
                {"name":"Marklore-Setup-v0.6.9-x64.exe","browser_download_url":"https://example.test/e-setup"}
            ]},
            {"tag_name":"v0.7.0-preview.3","prerelease":true,"draft":true,"html_url":"https://github.com/eigenfold/marklore/releases/tag/v0.7.0-preview.3","assets":[
                {"name":"Marklore-v0.7.0-preview.3-win-x64-portable.zip","browser_download_url":"https://example.test/draft"},
                {"name":"SHA256SUMS-v0.7.0-preview.3.txt","browser_download_url":"https://example.test/draft-sums"}
            ]},
            {"tag_name":"fonts-v1","prerelease":false,"draft":false,"assets":[]},
            {"tag_name":"v0.7.0-preview.0","prerelease":true,"draft":false,"html_url":"https://github.com/eigenfold/marklore/releases/tag/v0.7.0-preview.0","assets":[
                {"name":"Marklore-v0.7.0-preview.0-win-x64-portable.zip","browser_download_url":"https://example.test/old"},
                {"name":"SHA256SUMS-v0.7.0-preview.0.txt","browser_download_url":"https://example.test/old-sums"}
            ]},
            {"tag_name":"v0.7.0-preview.2","prerelease":true,"draft":false,"html_url":"https://github.com/eigenfold/marklore/releases/tag/v0.7.0-preview.2","assets":[
                {"name":"Marklore-v0.7.0-preview.2-win-x64-portable.zip","browser_download_url":"https://example.test/p2"},
                {"name":"SHA256SUMS-v0.7.0-preview.2.txt","browser_download_url":"https://example.test/p2-sums"}
            ]}
        ]"#;
        let found = parse_releases(list_json, "0.7.0-preview.1").unwrap().unwrap();
        assert_eq!(found.version, "0.7.0-preview.2");
        assert_eq!(found.page, "https://github.com/eigenfold/marklore/releases/tag/v0.7.0-preview.2");

        // Newer Electron-only release does not hide native preview.
        let electron_newer = r#"[
            {"tag_name":"v0.8.0","prerelease":false,"draft":false,"assets":[{"name":"Marklore-v0.8.0-win-x64.zip","browser_download_url":"https://example.test/z"}]},
            {"tag_name":"v0.7.0-preview.2","prerelease":true,"draft":false,"assets":[
                {"name":"Marklore-v0.7.0-preview.2-win-x64-portable.zip","browser_download_url":"https://example.test/p2"},
                {"name":"SHA256SUMS-v0.7.0-preview.2.txt","browser_download_url":"https://example.test/p2-sums"}
            ]}
        ]"#;
        assert_eq!(parse_releases(electron_newer, "0.7.0-preview.1").unwrap().unwrap().version, "0.7.0-preview.2");

        // Unsorted numeric pre-release ordering (preview.10 > preview.9 > preview.2) and stable > pre-release.
        let unsorted = r#"[
            {"tag_name":"v0.7.0-preview.2","assets":[
                {"name":"Marklore-v0.7.0-preview.2-win-x64-portable.zip","browser_download_url":"https://example.test/u2"},
                {"name":"SHA256SUMS-v0.7.0-preview.2.txt","browser_download_url":"https://example.test/s2"}
            ]},
            {"tag_name":"v0.7.0-preview.10","assets":[
                {"name":"Marklore-v0.7.0-preview.10-win-x64-portable.zip","browser_download_url":"https://example.test/u10"},
                {"name":"SHA256SUMS-v0.7.0-preview.10.txt","browser_download_url":"https://example.test/s10"}
            ]},
            {"tag_name":"v0.7.0-preview.9","assets":[
                {"name":"Marklore-v0.7.0-preview.9-win-x64-portable.zip","browser_download_url":"https://example.test/u9"},
                {"name":"SHA256SUMS-v0.7.0-preview.9.txt","browser_download_url":"https://example.test/s9"}
            ]}
        ]"#;
        assert_eq!(parse_releases(unsorted, "0.7.0-preview.1").unwrap().unwrap().version, "0.7.0-preview.10");

        let with_stable = r#"[
            {"tag_name":"v0.7.0-preview.9","prerelease":true,"assets":[
                {"name":"Marklore-v0.7.0-preview.9-win-x64-portable.zip","browser_download_url":"https://example.test/u9"},
                {"name":"SHA256SUMS-v0.7.0-preview.9.txt","browser_download_url":"https://example.test/s9"}
            ]},
            {"tag_name":"v0.7.0","prerelease":false,"assets":[
                {"name":"Marklore-v0.7.0-win-x64-portable.zip","browser_download_url":"https://example.test/u0"},
                {"name":"SHA256SUMS-v0.7.0.txt","browser_download_url":"https://example.test/s0"}
            ]}
        ]"#;
        assert_eq!(parse_releases(with_stable, "0.7.0-preview.1").unwrap().unwrap().version, "0.7.0");

        // Only Electron, drafts, fonts, legacy gate, bare-exe-only, and older native -> Ok(None) and "已是最新版本".
        let no_offer = r#"[
            {"tag_name":"v0.8.0","assets":[{"name":"Marklore-v0.8.0-win-x64.zip","browser_download_url":"https://example.test/z"}]},
            {"tag_name":"v0.7.0-preview.4","assets":[
                {"name":"Marklore-v0.7.0-preview.4-win-x64.exe","browser_download_url":"https://example.test/bare"},
                {"name":"SHA256SUMS-v0.7.0-preview.4.txt","browser_download_url":"https://example.test/bare-sums"}
            ]},
            {"tag_name":"v0.7.0-preview.3","draft":true,"assets":[
                {"name":"Marklore-v0.7.0-preview.3-win-x64-portable.zip","browser_download_url":"https://example.test/d"},
                {"name":"SHA256SUMS-v0.7.0-preview.3.txt","browser_download_url":"https://example.test/ds"}
            ]},
            {"tag_name":"fonts-v1","assets":[]},
            {"tag_name":"v0.7.0-preview.2","assets":[{"name":"Marklore-gate-v0.7.0-preview.2-win-x64.exe","browser_download_url":"https://example.test/g"}]},
            {"tag_name":"v0.7.0-preview.0","assets":[
                {"name":"Marklore-v0.7.0-preview.0-win-x64-portable.zip","browser_download_url":"https://example.test/o"},
                {"name":"SHA256SUMS-v0.7.0-preview.0.txt","browser_download_url":"https://example.test/os"}
            ]}
        ]"#;
        assert_eq!(parse_releases(no_offer, "0.7.0-preview.1"), Ok(None));
        let mut status = UpdateStatus::default();
        status.set_release(None, true);
        assert!(status.offer().is_none());
        assert_eq!(status.action(), UpdateAction::Check);
        assert!(status.note().ends_with("已是最新版本"));

        // Running version equal to release offers nothing and reports up to date.
        let same_ver = r#"[{"tag_name":"v0.7.0-preview.1","assets":[
            {"name":"Marklore-v0.7.0-preview.1-win-x64-portable.zip","browser_download_url":"https://example.test/u"},
            {"name":"SHA256SUMS-v0.7.0-preview.1.txt","browser_download_url":"https://example.test/s"}
        ]}]"#;
        let same = parse_releases(same_ver, "0.7.0-preview.1").unwrap();
        assert!(same.is_some());
        assert_eq!(parse_releases("[]", "0.7.0-preview.1"), Ok(None));
        for bad in ["{}", "not json", "[123]"] {
            assert_eq!(parse_releases(bad, "0.7.0-preview.1"), Err("无效更新信息".into()));
        }
    }

    #[test]
    fn the_release_gives_the_portable_zip_and_the_sums() {
        let json = r#"[{"tag_name":"v0.4.2","html_url":"https://example.test/r/v0.4.2","assets":[
            {"name":"Marklore-v0.4.2-win-x64.zip","browser_download_url":"https://example.test/zip"},
            {"name":"Marklore-gate-v0.4.2-win-x64.exe","browser_download_url":"https://example.test/gate"},
            {"name":"Marklore-v0.4.2-win-x64.exe","browser_download_url":"https://example.test/bare"},
            {"name":"Marklore-v0.4.2-win-x64-portable.zip","browser_download_url":"https://example.test/portable"},
            {"name":"SHA256SUMS-v0.4.2.txt","browser_download_url":"https://example.test/sums"}]}]"#;
        let release = parse_releases(json, "0.0.1").unwrap().unwrap();
        assert_eq!(release.version, "0.4.2");
        assert_eq!(release.page, "https://example.test/r/v0.4.2");
        assert_eq!(release.archive, Some(Asset { name: release_assets("0.4.2").archive, url: "https://example.test/portable".into() }));
        assert_eq!(release.sums.unwrap().url, "https://example.test/sums");
        // A release without the portable zip (Electron's zip only, or bare exe + sums only) offers nothing.
        let electron_only = parse_releases(r#"[{"tag_name":"v9.0.0","assets":[{"name":"Marklore-v9.0.0-win-x64.zip","browser_download_url":"u"}]}]"#, "0.0.1").unwrap();
        assert!(electron_only.is_none());
        let bare_exe_only = parse_releases(
            r#"[{"tag_name":"v9.0.0","assets":[
                {"name":"Marklore-v9.0.0-win-x64.exe","browser_download_url":"https://example.test/bare"},
                {"name":"SHA256SUMS-v9.0.0.txt","browser_download_url":"https://example.test/sums"}
            ]}]"#,
            "0.0.1",
        ).unwrap();
        assert!(bare_exe_only.is_none());
        let mut status = UpdateStatus::default();
        status.set_release(bare_exe_only, true);
        assert!(status.offer().is_none());
        assert_eq!(status.action_label(), "检查更新");
        assert!(status.note().ends_with("已是最新版本"));
        for bad in ["{}", "not json"] {
            assert_eq!(parse_releases(bad, "0.0.1"), Err("无效更新信息".into()));
        }
    }

    #[test]
    fn native_asset_uses_portable_zip_not_bare_exe_or_electron_zip() {
        let json = r#"[{"tag_name":"v0.7.0","html_url":"https://example.test/r/v0.7.0","assets":[
            {"name":"Marklore-v0.7.0-win-x64.zip","browser_download_url":"https://example.test/zip"},
            {"name":"Marklore-gate-v0.7.0-win-x64.exe","browser_download_url":"https://example.test/gate"},
            {"name":"Marklore-v0.7.0-win-x64.exe","browser_download_url":"https://example.test/native"},
            {"name":"Marklore-v0.7.0-win-x64-portable.zip","browser_download_url":"https://example.test/portable"},
            {"name":"SHA256SUMS-v0.7.0.txt","browser_download_url":"https://example.test/sums"}]}]"#;
        let release = parse_releases(json, "0.0.1").unwrap().unwrap();
        assert_eq!(
            release.archive,
            Some(Asset { name: "Marklore-v0.7.0-win-x64-portable.zip".into(), url: "https://example.test/portable".into() })
        );
        let gate_only = parse_releases(r#"[{"tag_name":"v0.7.0","assets":[{"name":"Marklore-gate-v0.7.0-win-x64.exe","browser_download_url":"u"}]}]"#, "0.0.1").unwrap();
        assert!(gate_only.is_none());
        let bare_only = parse_releases(
            r#"[{"tag_name":"v0.7.0","assets":[
                {"name":"Marklore-v0.7.0-win-x64.exe","browser_download_url":"https://example.test/native"},
                {"name":"SHA256SUMS-v0.7.0.txt","browser_download_url":"https://example.test/sums"}
            ]}]"#,
            "0.0.1",
        ).unwrap();
        assert!(bare_only.is_none());
    }

    #[test]
    fn sums_parse_as_sha256sum_writes_them() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!("{a}  Marklore-v1.0.0-win-x64.exe\r\n{b} *Marklore-v1.0.0-win-x64.zip\nnot a line\n{}  short\n", "c".repeat(10));
        let sums = parse_sums(&text);
        assert_eq!(sums.len(), 2);
        assert_eq!(sums["Marklore-v1.0.0-win-x64.exe"], a);
        assert_eq!(sums["Marklore-v1.0.0-win-x64.zip"], "b".repeat(64));
    }

    #[test]
    fn urls_split_for_winhttp() {
        assert_eq!(
            split_url("https://api.github.com/repos/eigenfold/marklore/releases/latest"),
            Some((true, "api.github.com", 443, "/repos/eigenfold/marklore/releases/latest"))
        );
        assert_eq!(split_url("http://127.0.0.1:8765/good/latest"), Some((false, "127.0.0.1", 8765, "/good/latest")));
        assert_eq!(split_url("http://localhost"), Some((false, "localhost", 80, "/")));
        assert_eq!(split_url("ftp://x/y"), None);
        assert_eq!(split_url("http://:80/"), None);
    }

    #[test]
    fn status_lines_follow_electron() {
        let release = Release {
            version: "99.0.0".into(),
            page: "p".into(),
            archive: Some(Asset::default()),
            sums: Some(Asset::default()),
            page_only: false,
        };
        let mut status = UpdateStatus { release: Some(release), ..UpdateStatus::default() };
        assert_eq!(status.action_label(), "更新到 v99.0.0");
        assert_eq!(status.note(), format!("v{CURRENT}，有新版本 v99.0.0；更新后自动重新打开"));
        status.downloading = Some(42);
        assert_eq!(status.note(), "正在下载 v99.0.0… 42%");
        status.downloading = None;
        status.ready = Some("99.0.0".into());
        assert_eq!(status.action_label(), "立即重启");
    }

    #[test]
    fn release_page_opens_found_release_url_not_latest() {
        assert_eq!(RELEASES_PAGE, "https://github.com/eigenfold/marklore/releases");
        assert!(!RELEASES_PAGE.ends_with("/latest"));

        let missing_url = r#"[{"tag_name":"v99.0.0-preview.2","html_url":" ","assets":[
            {"name":"Marklore-v99.0.0-preview.2-win-x64-portable.zip","browser_download_url":"https://example.test/p2"},
            {"name":"SHA256SUMS-v99.0.0-preview.2.txt","browser_download_url":"https://example.test/p2-sums"}]}]"#;
        let fallback_release = parse_releases(missing_url, "0.7.0-preview.1").unwrap().unwrap();
        assert_eq!(fallback_release.page, "https://github.com/eigenfold/marklore/releases/tag/v99.0.0-preview.2");

        let found_json = r#"[{"tag_name":"v99.0.0-preview.2","html_url":"https://github.com/eigenfold/marklore/releases/tag/v99.0.0-preview.2","assets":[
            {"name":"Marklore-v99.0.0-preview.2-win-x64-portable.zip","browser_download_url":"https://example.test/p2"},
            {"name":"SHA256SUMS-v99.0.0-preview.2.txt","browser_download_url":"https://example.test/p2-sums"}]}]"#;
        let found = parse_releases(found_json, "0.7.0-preview.1").unwrap().unwrap();

        let mut desktop = crate::desktop::DesktopState::with_os(
            r"C:\Program Files\Marklore\Marklore.exe".into(),
            true,
            Box::new(crate::desktop::RecordingOs::default()),
        );
        assert_eq!(desktop.status.update.page(), "https://github.com/eigenfold/marklore/releases");

        desktop.status.update.set_release(Some(found), false);
        assert_eq!(desktop.status.update.action(), UpdateAction::OpenPage);
        assert_eq!(desktop.status.update.action_label(), "前往下载");
        assert_eq!(
            desktop.status.update.page(),
            "https://github.com/eigenfold/marklore/releases/tag/v99.0.0-preview.2"
        );
        desktop.open_update_page().unwrap();
        assert_eq!(
            desktop.dry_run_log(),
            vec!["OPEN_URI https://github.com/eigenfold/marklore/releases/tag/v99.0.0-preview.2"]
        );
    }

    #[test]
    fn current_prerelease_version_works_across_status_offer_and_settle() {
        // CURRENT changes with every release, so no version is spelled out here.
        assert_eq!(UpdateStatus::default().note(), format!("v{CURRENT}"));

        let mk = |ver: &str| Release {
            version: ver.into(),
            page: format!("https://github.com/eigenfold/marklore/releases/tag/v{ver}"),
            archive: Some(Asset { name: release_assets(ver).archive, url: "https://example.test/portable.zip".into() }),
            sums: Some(Asset { name: release_assets(ver).sums, url: "https://example.test/sums".into() }),
            page_only: false,
        };
        let stable = CURRENT.split('-').next().unwrap();
        let mut newer_versions = vec!["99.0.0-preview.1", "99.0.0"];
        if stable != CURRENT {
            newer_versions.push(stable);
        }
        for newer_ver in newer_versions {
            let status = UpdateStatus { release: Some(mk(newer_ver)), checked: true, ..UpdateStatus::default() };
            assert_eq!(status.offer().map(|r| r.version.as_str()), Some(newer_ver));
        }
        for not_newer in [CURRENT, "0.6.9"] {
            let status = UpdateStatus { release: Some(mk(not_newer)), checked: true, ..UpdateStatus::default() };
            assert!(status.offer().is_none(), "should not offer {not_newer} over {CURRENT}");
            assert_eq!(status.note(), format!("v{CURRENT}，已是最新版本"));
        }

        let tmp = std::env::temp_dir().join(format!("marklore-settle-pre-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let exe = tmp.join("Marklore.exe");
        std::fs::write(&exe, b"old").unwrap();
        marklore_core::selfupdate::install(&staging(&exe), &exe, b"new", None, "0.7.0-preview.2").unwrap();
        assert_eq!(settle(&exe), Some("已更新到 v0.7.0-preview.2".into()));
        std::fs::write(&exe, b"old").unwrap();
        marklore_core::selfupdate::install(&staging(&exe), &exe, b"new", None, "0.7.0-preview.2").unwrap();
        std::fs::write(&exe, b"other").unwrap();
        assert_eq!(settle(&exe), Some("未能更新到 v0.7.0-preview.2；可从发布页下载安装".into()));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_install_dir_rejects_prepare_before_downloading() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicU32;

        static NEXT: AtomicU32 = AtomicU32::new(0);
        struct RoFixture(PathBuf);
        impl Drop for RoFixture {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("updater-ro-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let fixture = RoFixture(dir.clone());
        let exe = fixture.0.join("marklore-gate.exe");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::set_permissions(&fixture.0, std::fs::Permissions::from_mode(0o555)).unwrap();

        let assets = release_assets("99.0.0");
        let release = Release {
            version: "99.0.0".into(),
            page: "https://example.test/r/v99.0.0".into(),
            archive: Some(Asset { name: assets.archive, url: "ftp://never-fetched/portable.zip".into() }),
            sums: Some(Asset { name: assets.sums, url: "ftp://never-fetched/sums".into() }),
            page_only: false,
        };
        let progress = AtomicU8::new(0);
        assert_eq!(
            prepare(&release, &exe, &progress),
            Err(PrepareError::ReadOnlyDir(READ_ONLY_DIR_ERROR.to_string()))
        );
        assert!(prepare(&release, &exe, &progress).unwrap_err().is_read_only_dir());
        assert_eq!(progress.load(Ordering::Relaxed), 0);

        assert!(!can_replace_in_place(&exe));
        let mut ro_status = UpdateStatus::default();
        ro_status.set_release(Some(release.clone()), can_replace_in_place(&exe));
        assert!(ro_status.page_only);
        assert_eq!(ro_status.action(), UpdateAction::OpenPage);
        assert_eq!(ro_status.action_label(), "前往下载");
        assert_eq!(
            ro_status.note(),
            format!("v{CURRENT}，有新版本 v99.0.0，请从发布页下载")
        );

        let rw_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("updater-rw-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&rw_dir).unwrap();
        let rw_fixture = RoFixture(rw_dir);
        let rw_exe = rw_fixture.0.join("marklore-gate.exe");
        std::fs::write(&rw_exe, b"old").unwrap();
        assert!(can_replace_in_place(&rw_exe));
        let mut rw_status = UpdateStatus::default();
        rw_status.set_release(Some(release), can_replace_in_place(&rw_exe));
        assert!(!rw_status.page_only);
        assert_eq!(rw_status.action(), UpdateAction::Download);
        assert_eq!(rw_status.action_label(), "更新到 v99.0.0");
        assert_eq!(
            rw_status.note(),
            format!("v{CURRENT}，有新版本 v99.0.0；更新后自动重新打开")
        );
    }

    #[test]
    fn parse_releases_hardens_urls_sums_prereleases_and_page_size() {
        assert_eq!(FEED, "https://api.github.com/repos/eigenfold/marklore/releases?per_page=50");

        let json = r#"[
            {"tag_name":"v0.7.1-preview.1","prerelease":true,"html_url":"https://example.test/r/pre","assets":[
                {"name":"Marklore-v0.7.1-preview.1-win-x64-portable.zip","browser_download_url":"https://example.test/pre.zip"},
                {"name":"SHA256SUMS-v0.7.1-preview.1.txt","browser_download_url":"https://example.test/pre.sums"}
            ]},
            {"tag_name":"v0.7.2","prerelease":false,"html_url":"https://example.test/r/nosums","assets":[
                {"name":"Marklore-v0.7.2-win-x64-portable.zip","browser_download_url":"https://example.test/nosums.zip"}
            ]},
            {"tag_name":"v0.7.1","prerelease":false,"html_url":"\\\\attacker\\share\\x.exe","assets":[
                {"name":"Marklore-v0.7.1-win-x64-portable.zip","browser_download_url":"http://insecure.test/v0.7.1.zip"},
                {"name":"SHA256SUMS-v0.7.1.txt","browser_download_url":"https://example.test/v0.7.1.sums"}
            ]},
            {"tag_name":"v0.7.0","prerelease":false,"html_url":"file:///C:/Windows/System32/calc.exe","assets":[
                {"name":"Marklore-v0.7.0-win-x64-portable.zip","browser_download_url":"https://example.test/v0.7.0.zip"},
                {"name":"SHA256SUMS-v0.7.0.txt","browser_download_url":"https://example.test/v0.7.0.sums"}
            ]}
        ]"#;
        let found = parse_releases(json, "0.6.9").unwrap().unwrap();
        assert_eq!(found.version, "0.7.0");
        assert_eq!(found.page, "https://github.com/eigenfold/marklore/releases/tag/v0.7.0");

        // With MARKLORE_UPDATE_FEED (allow_http=true), http:// works while file:// and UNC stay blocked.
        let custom = parse_releases_with(json, "0.6.9", true).unwrap().unwrap();
        assert_eq!(custom.version, "0.7.1");
        assert_eq!(custom.page, "https://github.com/eigenfold/marklore/releases/tag/v0.7.1");

        // offer() requires sums, and page() rejects unsafe URLs.
        let mut status = UpdateStatus::default();
        status.set_release(
            Some(Release {
                version: "99.0.0".into(),
                page: r"\\attacker\share\x.exe".into(),
                archive: Some(Asset { name: "p".into(), url: "https://example.test/p".into() }),
                sums: None,
                page_only: false,
            }),
            false,
        );
        assert!(status.offer().is_none());
        assert_eq!(status.page(), RELEASES_PAGE);
    }

    #[test]
    fn prepare_error_read_only_flag_is_independent_of_localized_text() {
        let en_msg = marklore_core::i18n::lookup_en(READ_ONLY_DIR_ERROR).expect("en entry");
        let ro_en = PrepareError::ReadOnlyDir(en_msg.to_string());
        assert!(ro_en.is_read_only_dir());
        assert_eq!(ro_en.into_message(), en_msg);

        let other = PrepareError::Other(READ_ONLY_DIR_ERROR.to_string());
        assert!(!other.is_read_only_dir());
    }

    #[test]
    fn macos_releases_require_dmg_never_offer_windows_and_stay_page_only() {
        let win_only = r#"[{"tag_name":"v99.0.0","html_url":"https://example.test/r/v99.0.0","assets":[
            {"name":"Marklore-v99.0.0-win-x64.exe","browser_download_url":"https://example.test/win.exe"},
            {"name":"SHA256SUMS-v99.0.0.txt","browser_download_url":"https://example.test/sums.txt"}]}]"#;
        assert_eq!(parse_releases_for(win_only, "0.6.9", false, UpdatePlatform::Macos), Ok(None));

        let both = r#"[{"tag_name":"v99.0.0","html_url":"https://example.test/r/v99.0.0","assets":[
            {"name":"Marklore-v99.0.0-win-x64.exe","browser_download_url":"https://example.test/win.exe"},
            {"name":"SHA256SUMS-v99.0.0.txt","browser_download_url":"https://example.test/sums.txt"},
            {"name":"Marklore-v99.0.0-macos-arm64.dmg","browser_download_url":"https://example.test/mac.dmg"}]}]"#;
        let release = parse_releases_for(both, "0.6.9", false, UpdatePlatform::Macos)
            .unwrap()
            .expect("macOS DMG release");
        assert!(release.page_only);
        assert!(release.archive.is_none());
        assert!(release.sums.is_none());
        assert_eq!(release.page, "https://example.test/r/v99.0.0");

        let mut status = UpdateStatus::default();
        status.set_release(Some(release.clone()), true);
        assert!(status.page_only);
        assert_eq!(status.action(), UpdateAction::OpenPage);
        assert_eq!(status.action_label(), "前往下载");
        assert!(status.note().contains("请从发布页下载"));
        assert!(!status.note().contains("自动重新打开"));
        assert_eq!(
            prepare(&release, Path::new("/Applications/Marklore.app/Contents/MacOS/marklore-gate"), &AtomicU8::new(0)),
            Err(PrepareError::ReadOnlyDir(READ_ONLY_DIR_ERROR.to_string()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn open_uri_with_command_validates_https_and_reports_failure() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("marklore-open-uri-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let arg_file = dir.join("arg.txt");
        let ok_bin = dir.join("open-ok");
        std::fs::write(
            &ok_bin,
            format!("#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\n", arg_file.display()),
        )
        .unwrap();
        std::fs::set_permissions(&ok_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let url = "https://github.com/eigenfold/marklore/releases/tag/v99.0.0";
        open_uri_with_command(&ok_bin, url).unwrap();
        assert_eq!(std::fs::read_to_string(&arg_file).unwrap(), url);

        for bad in ["http://example.com", "file:///etc/passwd", "ms-settings:startupapps"] {
            assert!(open_uri_with_command(&ok_bin, bad).is_err(), "{bad}");
        }

        let fail_bin = dir.join("open-fail");
        std::fs::write(&fail_bin, "#!/bin/sh\necho 'launch failed' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&fail_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(open_uri_with_command(&fail_bin, url).unwrap_err(), "launch failed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Clone)]
    enum TestBody {
        Fixed(Vec<u8>),
        Chunked(Vec<Vec<u8>>),
    }

    /// Ends a response cleanly with FIN + drain so Windows WinHTTP does not treat
    /// socket close as a connection reset (`Offline`).
    fn finish_http_conn(
        stream: &std::net::TcpStream,
        reader: &mut std::io::BufReader<std::net::TcpStream>,
    ) {
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = reader
            .get_ref()
            .set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut sink = [0u8; 256];
        while matches!(std::io::Read::read(reader, &mut sink), Ok(n) if n > 0) {}
    }

    fn build_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use marklore_core::export_multi::export_zip::ZipWriter;
        let mut archive = Vec::new();
        {
            let mut zw = ZipWriter::new(&mut archive);
            for (name, data) in entries {
                zw.add_file(name, data).unwrap();
            }
            zw.finish().unwrap();
        }
        archive
    }

    fn spawn_test_feed_server<F>(build_routes: F) -> String
    where
        F: FnOnce(&str) -> HashMap<String, TestBody>,
    {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let routes = build_routes(&base);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() {
                    continue;
                }
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let mut stream = stream;
                match routes.get(path) {
                    Some(TestBody::Fixed(body)) => {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(body);
                    }
                    Some(TestBody::Chunked(chunks)) => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        );
                        for chunk in chunks {
                            let head = format!("{:x}\r\n", chunk.len());
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(chunk);
                            let _ = stream.write_all(b"\r\n");
                        }
                        let _ = stream.write_all(b"0\r\n\r\n");
                    }
                    None => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                finish_http_conn(&stream, &mut reader);
            }
        });
        base
    }

    #[test]
    fn prepare_extracts_exe_from_portable_zip_over_local_feed() {
        use marklore_core::backups::sha256_hex;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let new_exe = b"MZ-MARKLORE-NEW-EXE-FROM-PORTABLE-ZIP-".repeat(64);
        let portable_zip = build_test_zip(&[
            ("LICENSE", b"MIT\n"),
            ("Marklore.exe", &new_exe),
            ("README.txt", b"Marklore portable\n"),
            ("THIRD-PARTY-NOTICES.txt", b"Third-party notices\n"),
        ]);
        let zip_sha = sha256_hex(&portable_zip);

        let no_exe_zip = build_test_zip(&[("README.txt", b"only readme\n")]);
        let no_exe_sha = sha256_hex(&no_exe_zip);

        let assets = release_assets("99.0.0");
        let base = spawn_test_feed_server(|base| {
            let feed_json = format!(
                r#"[{{"tag_name":"v99.0.0","html_url":"{base}/r/v99.0.0","assets":[
                    {{"name":"{}","browser_download_url":"{base}/portable.zip"}},
                    {{"name":"{}","browser_download_url":"{base}/sums-good"}}
                ]}}]"#,
                assets.archive, assets.sums
            );
            let mut routes = HashMap::new();
            routes.insert("/releases".into(), TestBody::Fixed(feed_json.into_bytes()));
            routes.insert("/sums-good".into(), TestBody::Fixed(format!("{zip_sha}  {}\n", assets.archive).into_bytes()));
            routes.insert("/portable.zip".into(), TestBody::Fixed(portable_zip));
            routes.insert("/sums-no-exe".into(), TestBody::Fixed(format!("{no_exe_sha}  {}\n", assets.archive).into_bytes()));
            routes.insert("/no-exe.zip".into(), TestBody::Fixed(no_exe_zip));
            routes.insert(
                "/sums-bad-zip".into(),
                TestBody::Fixed(format!("{}  {}\n", sha256_hex(b"expected-zip"), assets.archive).into_bytes()),
            );
            routes.insert("/not-a-zip".into(), TestBody::Fixed(b"not-a-zip".to_vec()));
            routes
        });

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-update-zip-test-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let exe = dir.0.join("Marklore.exe");
        std::fs::write(&exe, b"old-exe-bytes").unwrap();

        let release = fetch_release_from(&format!("{base}/releases"), CURRENT, true, UpdatePlatform::Windows)
            .unwrap()
            .expect("expected release from test feed");
        let progress = AtomicU8::new(0);
        prepare(&release, &exe, &progress).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_exe);
        assert_eq!(settle(&exe), Some("已更新到 v99.0.0".into()));

        // SHA-256 verification fails before any ZIP parsing when non-zip bytes have a mismatched sum.
        let bad_sum_release = Release {
            version: "99.0.0".into(),
            page: format!("{base}/r/v99.0.0"),
            archive: Some(Asset { name: assets.archive.clone(), url: format!("{base}/not-a-zip") }),
            sums: Some(Asset { name: assets.sums.clone(), url: format!("{base}/sums-bad-zip") }),
            page_only: false,
        };
        std::fs::write(&exe, b"keep-old-exe").unwrap();
        let err = prepare(&bad_sum_release, &exe, &AtomicU8::new(0)).unwrap_err();
        assert_eq!(err, PrepareError::Other("下载的文件校验不符，已放弃更新".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), b"keep-old-exe");

        // Valid outer SHA-256 for a zip missing `Marklore.exe` reports missing entry cleanly.
        let no_exe_release = Release {
            version: "99.0.0".into(),
            page: format!("{base}/r/v99.0.0"),
            archive: Some(Asset { name: assets.archive, url: format!("{base}/no-exe.zip") }),
            sums: Some(Asset { name: assets.sums, url: format!("{base}/sums-no-exe") }),
            page_only: false,
        };
        let err = prepare(&no_exe_release, &exe, &AtomicU8::new(0)).unwrap_err();
        assert_eq!(err, PrepareError::Other("更新包中缺少 Marklore.exe".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), b"keep-old-exe");
    }

    #[test]
    fn prepare_extracts_and_validates_mcp_exe_from_portable_zip_over_local_feed() {
        use marklore_core::backups::sha256_hex;
        use marklore_core::selfupdate::{MCP_EXE_NAME, PROGRAM_ENTRY};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let new_exe = b"MZ-MARKLORE-APP-WITH-MCP-".repeat(16);
        let new_mcp = b"MZ-MARKLORE-MCP-V2-PAYLOAD-".repeat(16);
        let app_only_exe = b"MZ-MARKLORE-APP-ONLY-".repeat(16);

        let both_zip = build_test_zip(&[
            (PROGRAM_ENTRY, &new_exe),
            (MCP_EXE_NAME, &new_mcp),
            ("README.txt", b"Marklore portable\n"),
        ]);
        let app_only_zip = build_test_zip(&[(PROGRAM_ENTRY, &app_only_exe)]);

        // Corrupt the first payload byte of marklore-mcp.exe while keeping the outer SHA-256 valid.
        let mut damaged_mcp_zip = both_zip.clone();
        let name_bytes = MCP_EXE_NAME.as_bytes();
        let name_pos = damaged_mcp_zip
            .windows(name_bytes.len())
            .position(|w| w == name_bytes)
            .expect("mcp entry name in local header");
        damaged_mcp_zip[name_pos + name_bytes.len()] ^= 0xff;

        let big_mcp = vec![b'M'; 1024];
        let small_app = b"small-app";
        let oversized_mcp_zip = build_test_zip(&[
            (PROGRAM_ENTRY, small_app),
            (MCP_EXE_NAME, &big_mcp),
        ]);

        let assets = release_assets("99.0.0");
        let sums_line = |bytes: &[u8]| format!("{}  {}\n", sha256_hex(bytes), assets.archive).into_bytes();
        let base = spawn_test_feed_server(|_| {
            let mut routes = HashMap::new();
            routes.insert("/sums-both".into(), TestBody::Fixed(sums_line(&both_zip)));
            routes.insert("/both.zip".into(), TestBody::Fixed(both_zip));
            routes.insert("/sums-app-only".into(), TestBody::Fixed(sums_line(&app_only_zip)));
            routes.insert("/app-only.zip".into(), TestBody::Fixed(app_only_zip));
            routes.insert("/sums-damaged".into(), TestBody::Fixed(sums_line(&damaged_mcp_zip)));
            routes.insert("/damaged.zip".into(), TestBody::Fixed(damaged_mcp_zip));
            routes.insert("/sums-oversized".into(), TestBody::Fixed(sums_line(&oversized_mcp_zip)));
            routes.insert("/oversized.zip".into(), TestBody::Fixed(oversized_mcp_zip));
            routes
        });

        let release_for = |archive_path: &str, sums_path: &str| Release {
            version: "99.0.0".into(),
            page: format!("{base}/r/v99.0.0"),
            archive: Some(Asset { name: assets.archive.clone(), url: format!("{base}{archive_path}") }),
            sums: Some(Asset { name: assets.sums.clone(), url: format!("{base}{sums_path}") }),
            page_only: false,
        };

        let dir = TempDir(std::env::temp_dir().join(format!("marklore-update-mcp-test-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let exe = dir.0.join(PROGRAM_ENTRY);
        let mcp = dir.0.join(MCP_EXE_NAME);
        std::fs::write(&exe, b"old-app").unwrap();

        // 1. Both present in zip adds missing marklore-mcp.exe.
        prepare(&release_for("/both.zip", "/sums-both"), &exe, &AtomicU8::new(0)).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_exe);
        assert_eq!(std::fs::read(&mcp).unwrap(), new_mcp);
        assert_eq!(settle(&exe), Some("已更新到 v99.0.0".into()));

        // 2. Both present in zip swaps existing marklore-mcp.exe as well.
        std::fs::write(&exe, b"old-app-2").unwrap();
        std::fs::write(&mcp, b"old-mcp-2").unwrap();
        prepare(&release_for("/both.zip", "/sums-both"), &exe, &AtomicU8::new(0)).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new_exe);
        assert_eq!(std::fs::read(&mcp).unwrap(), new_mcp);
        assert_eq!(settle(&exe), Some("已更新到 v99.0.0".into()));

        // 3. Zip without marklore-mcp.exe updates app and leaves existing marklore-mcp.exe alone.
        std::fs::write(&mcp, b"keep-existing-mcp").unwrap();
        prepare(&release_for("/app-only.zip", "/sums-app-only"), &exe, &AtomicU8::new(0)).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), app_only_exe);
        assert_eq!(std::fs::read(&mcp).unwrap(), b"keep-existing-mcp");
        assert_eq!(settle(&exe), Some("已更新到 v99.0.0".into()));

        // 4. Damaged marklore-mcp.exe fails before writing anything.
        std::fs::write(&exe, b"keep-app-damaged").unwrap();
        std::fs::write(&mcp, b"keep-mcp-damaged").unwrap();
        let err = prepare(&release_for("/damaged.zip", "/sums-damaged"), &exe, &AtomicU8::new(0)).unwrap_err();
        assert_eq!(err, PrepareError::Other("更新包无效或已损坏，已放弃更新".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), b"keep-app-damaged");
        assert_eq!(std::fs::read(&mcp).unwrap(), b"keep-mcp-damaged");
        assert!(!staging(&exe).exists());

        // 5. Oversized marklore-mcp.exe fails before writing anything.
        let err = prepare_with_limits(
            &release_for("/oversized.zip", "/sums-oversized"),
            &exe,
            &AtomicU8::new(0),
            MAX_DOWNLOAD_BYTES,
            512,
        )
        .unwrap_err();
        assert_eq!(err, PrepareError::Other("更新包中的程序文件过大，已放弃更新".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), b"keep-app-damaged");
        assert_eq!(std::fs::read(&mcp).unwrap(), b"keep-mcp-damaged");
        assert!(!staging(&exe).exists());
    }

    #[test]
    fn prepare_caps_download_regardless_of_content_length() {
        use marklore_core::backups::sha256_hex;

        assert_eq!(MAX_DOWNLOAD_BYTES, 128 * 1024 * 1024);

        let dir = std::env::temp_dir().join(format!("marklore-update-cap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Marklore.exe");
        std::fs::write(&exe, b"old-exe").unwrap();

        let payload = vec![b'Z'; 2048];
        let assets = release_assets("99.0.0");
        let sums = format!("{}  {}\n", sha256_hex(&payload), assets.archive);
        let base = spawn_test_feed_server(|_| {
            let mut routes = HashMap::new();
            routes.insert("/sums".into(), TestBody::Fixed(sums.into_bytes()));
            routes.insert("/oversized-fixed".into(), TestBody::Fixed(payload.clone()));
            routes.insert(
                "/oversized-chunked".into(),
                TestBody::Chunked(vec![vec![b'Z'; 700], vec![b'Z'; 700], vec![b'Z'; 648]]),
            );
            routes
        });

        for path in ["/oversized-fixed", "/oversized-chunked"] {
            let release = Release {
                version: "99.0.0".into(),
                page: format!("{base}/r/v99.0.0"),
                archive: Some(Asset { name: assets.archive.clone(), url: format!("{base}{path}") }),
                sums: Some(Asset { name: assets.sums.clone(), url: format!("{base}/sums") }),
                page_only: false,
            };
            let err = prepare_with_limit(&release, &exe, &AtomicU8::new(0), 1024).unwrap_err();
            assert_eq!(
                err,
                PrepareError::Other("下载的更新包过大，已放弃更新".into()),
                "path={path}"
            );
            assert_eq!(std::fs::read(&exe).unwrap(), b"old-exe");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_check_respects_24h_interval_and_scripted_flag() {
        assert_eq!(AUTO_CHECK_INTERVAL_SECS, 24 * 60 * 60);

        let now = 1_700_100_000u64;
        assert!(auto_check_due(None, now));
        assert!(auto_check_due(Some(0), now));
        assert!(!auto_check_due(Some(now), now));
        assert!(!auto_check_due(Some(now - (AUTO_CHECK_INTERVAL_SECS - 1)), now));
        assert!(auto_check_due(Some(now - AUTO_CHECK_INTERVAL_SECS), now));
        // Clock moved backwards -> allow checking rather than locking out indefinitely.
        assert!(auto_check_due(Some(now + 60), now));

        assert!(!should_auto_check(false, false, None, Some(now)));
        assert!(!should_auto_check(true, true, None, Some(now)));
        assert!(!should_auto_check(true, false, Some(now - 3600), Some(now)));
        assert!(should_auto_check(true, false, Some(now - AUTO_CHECK_INTERVAL_SECS), Some(now)));
        assert!(should_auto_check(true, false, Some(now - 10), None));
    }
}
