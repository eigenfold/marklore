use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::backlinks::same_path as same_path_ci;
use crate::backups;
use crate::i18n::{t, tf};
use crate::index_list;
use crate::library;
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedLinkCheck {
    pub path: PathBuf,
    pub before_hash: String,
    pub after_hash: String,
    pub links: usize,
}

/// The index page and entry that initiated a rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexOrigin {
    pub page: PathBuf,
    pub scan: std::sync::Arc<index_list::IndexScan>,
    pub entry: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartOutcome {
    Unchanged,
    Written,
    Failed,
}

impl PartOutcome {
    pub fn ok(self) -> bool {
        !matches!(self, Self::Failed)
    }

    pub fn written(self) -> bool {
        matches!(self, Self::Written)
    }
}

/// The resolved per-part result of a rename, checked against live open drafts
/// when present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenameParts {
    pub moved: bool,
    pub heading: PartOutcome,
    pub index: PartOutcome,
}

impl RenameParts {
    pub fn achieved(self) -> bool {
        self.heading.ok() && self.index.ok()
    }
}

#[derive(Debug, Clone)]
pub struct RenamePlan {
    pub source: PathBuf,
    pub target: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub directory: bool,
    pub title: String,
    pub heading: Option<String>,
    pub entry_title: Option<String>,
    pub anchors: Vec<AnchorMove>,
    pub affected: Vec<AffectedNote>,
    /// Exact per-note pre/post hashes computed at plan time.
    pub planned_links: Vec<PlannedLinkCheck>,
    pub source_id: Option<FileIdentity>,
    /// A rename after a save (`plan_saved_rename_checked`): the note holds its
    /// new heading already, so only its front-matter `title` follows.
    pub keep_heading: bool,
    pub case_recovery: CaseRecoveryReport,
    /// Initiating index page and entry (when requested from an index page).
    pub origin: Option<IndexOrigin>,
    /// Original entry file name in the index when retrying after the file
    /// already moved but the index entry was not written yet.
    pub index_old_name: Option<String>,
}

pub fn plan_library_rename(
    root: &Path,
    folder: &Path,
    old_name: &str,
    typed: &str,
    drafts: &HashMap<String, String>,
    scope: LinkScope<'_>,
) -> Result<RenamePlan, String> {
    plan_rename_with(root, folder, old_name, typed, drafts, Some(scope), false, None, None)
}

pub fn plan_index_rename(
    root: &Path,
    folder: &Path,
    old_name: &str,
    typed: &str,
    drafts: &HashMap<String, String>,
    scope: LinkScope<'_>,
    origin: IndexOrigin,
    index_old_name: Option<String>,
) -> Result<RenamePlan, String> {
    plan_rename_with(root, folder, old_name, typed, drafts, Some(scope), false, Some(origin), index_old_name)
}

/// A note saved with another leading heading than it had on disk
/// (Electron's `syncName`): the heading now and the one before ("" when it
/// had none), or None when the save leaves its name as it was.
pub fn saved_heading_change(before: &str, after: &str) -> Option<(String, String)> {
    let now = leading_heading(after)?;
    let was = leading_heading(before).map(|h| h.raw).unwrap_or_default();
    (now.raw != was && !now.raw.trim().is_empty()).then_some((now.raw, was))
}

/// Identity-verified rename after a save with a new leading heading (Electron's
/// `syncName`, `renameEntry` with `previous`): verifies that `note` still
/// refers to `expected_source_id` before planning and locks that identity onto
/// the returned `RenamePlan`. None for an index file.
pub fn plan_saved_rename_checked(
    root: &Path,
    note: &Path,
    heading: &str,
    previous: &str,
    expected_source_id: Option<&FileIdentity>,
) -> Result<Option<RenamePlan>, String> {
    let _lock = lock_tree_writes();
    plan_saved_rename_inner(root, note, heading, previous, expected_source_id)
}

pub(super) fn plan_saved_rename_inner(
    root: &Path,
    note: &Path,
    heading: &str,
    previous: &str,
    expected_source_id: Option<&FileIdentity>,
) -> Result<Option<RenamePlan>, String> {
    let Some(expected) = expected_source_id else {
        return Err(t("无法确认已保存文件的身份，未自动改名").to_string());
    };
    let name = note.file_name().ok_or_else(|| t("无效路径"))?.to_string_lossy().into_owned();
    if is_index_name(&name) {
        return Ok(None);
    }
    if path_identity(note).as_ref() != Some(expected) {
        return Err(t("源文件已被修改或替换，未自动改名").to_string());
    }
    let folder = note.parent().ok_or_else(|| t("无效路径"))?;
    let mut plan = plan_rename_with(root, folder, &name, heading, &HashMap::new(), None, true, None, None)?;
    plan.keep_heading = true;
    plan.anchors.clear();
    if !previous.is_empty()
        && let Ok(after_text) = library::read_text_capped(note)
    {
        let before_text = replace_leading_heading_raw(&after_text, previous);
        plan.anchors = leading_heading_anchor_moves(
            &before_text,
            &after_text,
            &plan.target.to_string_lossy(),
        );
    }
    plan.source_id = Some(expected.clone());
    Ok(Some(plan))
}

pub(super) fn format_stranded_case_temps(stranded: &[(PathBuf, Option<String>)]) -> String {
    stranded
        .iter()
        .map(|(p, orig)| match orig {
            Some(name) => tf!("{tmp_s} (原文件名：{name})", tmp_s => crate::paths::display_path(p), name => name),
            None => crate::paths::display_path(p),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn origin_matches_folder(folders: &mut Listings, origin: &IndexOrigin, folder: &Path) -> bool {
    origin
        .page
        .parent()
        .is_some_and(|p| same_path_ci(p, folder) || same_entry(folders, p, folder))
}

fn is_regular_index_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .ok()
        .is_some_and(|meta| meta.is_file() && !library::link(&meta))
}

fn index_path_for_rename(
    folders: &mut Listings,
    folder: &Path,
    origin: Option<&IndexOrigin>,
    drafts: &HashMap<String, String>,
) -> Option<PathBuf> {
    match origin {
        Some(orig) => {
            if !origin_matches_folder(folders, orig, folder) {
                return None;
            }
            let key = path_key(&orig.page.to_string_lossy());
            (drafts.contains_key(&key) || is_regular_index_file(&orig.page))
                .then(|| orig.page.clone())
        }
        None => find_index_in(folders, folder),
    }
}

pub(super) fn plan_rename_with(
    root: &Path,
    folder: &Path,
    old_name: &str,
    typed: &str,
    drafts: &HashMap<String, String>,
    scope: Option<LinkScope<'_>>,
    recover_locked: bool,
    origin: Option<IndexOrigin>,
    index_old_name: Option<String>,
) -> Result<RenamePlan, String> {
    let folder_canon = ensure_inside_root(root, folder)?;
    let case_recovery = if recover_locked {
        recover_case_rename_temps_locked(&folder_canon)
    } else {
        recover_case_rename_temps(&folder_canon)
    };
    let source = match ensure_inside_root(root, &folder_canon.join(old_name)) {
        Ok(s) => s,
        Err(e) => {
            if !case_recovery.stranded.is_empty() {
                let items = format_stranded_case_temps(&case_recovery.stranded);
                return Err(tf!("{e}；发现上次未完成改名的临时文件：{items}", e => e, items => items));
            }
            return Err(e);
        }
    };
    let source_id = path_identity(&source);
    let directory = source.is_dir();
    let heading_present = !directory
        && library::read_text_capped(&source)
            .ok()
            .and_then(|t| leading_heading(&t))
            .is_some();

    let typed_trimmed = typed.trim();
    if typed_trimmed.is_empty() {
        return Err(t("名称不能为空").to_string());
    }
    let typed_ext = if directory || heading_present {
        None
    } else {
        openable_extension(typed_trimmed)
    };
    let title = match typed_ext {
        Some(ext) => &typed_trimmed[..typed_trimmed.len() - ext.len()],
        None => typed_trimmed,
    };
    let same_ext = typed_ext
        .is_some_and(|e| old_name.to_lowercase().ends_with(&e.to_lowercase()));
    let wanted_ext = if same_ext { None } else { typed_ext };

    let plain = if directory {
        title.trim().to_string()
    } else {
        plain_title(title)
    };
    let ext = if directory {
        ""
    } else if let Some(we) = wanted_ext {
        we
    } else if let Some(oe) = openable_extension(old_name) {
        oe
    } else {
        ".md"
    };
    let folder_len = folder_canon.to_string_lossy().encode_utf16().count();
    let ext_len = ext.encode_utf16().count();
    let max = 250usize
        .saturating_sub(folder_len + ext_len + 6)
        .min(120)
        .max(MIN_NAME);
    let base = safe_base(&plain, max);
    if base.is_empty() {
        return Err(t("名称不能为空").to_string());
    }
    let new_name = free_name(&folder_canon, &format!("{base}{ext}"), Some(&source))?;
    check_name(&new_name)?;
    let target = folder_canon.join(&new_name);

    let mut heading = None;
    let mut entry_title = None;
    let mut anchors = Vec::new();
    if directory {
        entry_title = Some(new_name.clone());
    } else if !is_index_name(old_name) {
        let text = drafts
            .get(&path_key(&source.to_string_lossy()))
            .cloned()
            .or_else(|| library::read_text_capped(&source).ok());
        if let Some(before_text) = text.as_deref()
            && leading_heading(before_text).is_some()
        {
            let h = index_list::collapse_whitespace(title);
            let et = plain_title(&h);
            let after_text = set_note_name(before_text, Some(&h), None, false)
                .unwrap_or_else(|| before_text.to_string());
            anchors = leading_heading_anchor_moves(
                before_text,
                &after_text,
                &target.to_string_lossy(),
            );
            heading = Some(h);
            entry_title = Some(et);
        } else {
            entry_title = Some(base_name(&new_name).to_string());
        }
    }

    let moves = if target != source {
        vec![(
            source.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        )]
    } else {
        Vec::new()
    };

    let mut folders = Listings::default();
    let own_index = index_path_for_rename(&mut folders, &folder_canon, origin.as_ref(), drafts)
        .map(|p| path_key(&p.to_string_lossy()));
    let (affected, planned_links) = scope
        .filter(|_| !moves.is_empty() || !anchors.is_empty())
        .map_or_else(
            || (Vec::new(), Vec::new()),
            |scope| {
                let twins = CaseTwins::present(&mut folders, moves.iter().map(|(from, _)| from));
                compute_affected_notes(&scope.notes(), &moves, &twins, &anchors, own_index.as_deref(), drafts)
            },
        );

    Ok(RenamePlan {
        source,
        target,
        old_name: old_name.to_string(),
        new_name,
        directory,
        title: title.to_string(),
        heading,
        entry_title,
        anchors,
        affected,
        planned_links,
        source_id,
        keep_heading: false,
        case_recovery,
        origin,
        index_old_name,
    })
}

pub(super) enum PreparedNoteLink {
    Draft {
        now_path: PathBuf,
        before_text: String,
        after_text: String,
        links: usize,
        check: PlannedLinkCheck,
    },
    Disk {
        orig_path: PathBuf,
        now_path: PathBuf,
        before_bytes: Vec<u8>,
        after_bytes: Vec<u8>,
        links: usize,
        check: PlannedLinkCheck,
        /// Identity and open handle of the read `before_bytes` came from
        /// (`prepare_held_note_link_update`).
        read: Option<(FileIdentity, HeldFile)>,
    },
}

pub(super) fn prepare_note_link_update(
    file: &Path,
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
    drafts: &HashMap<String, String>,
) -> Option<PreparedNoteLink> {
    let orig_str = file.to_string_lossy().into_owned();
    let key = path_key(&orig_str);
    let now_str = twins.moved_path(&orig_str, moves);
    let now_path = PathBuf::from(&now_str);

    if let Some(dtext) = drafts.get(&key) {
        let res = rewrite_links(dtext, &now_str, &orig_str, moves, twins, anchors);
        if res.count == 0 || res.text == *dtext {
            return None;
        }
        let check = PlannedLinkCheck {
            path: file.to_path_buf(),
            before_hash: backups::sha256_hex(dtext.as_bytes()),
            after_hash: backups::sha256_hex(res.text.as_bytes()),
            links: res.count,
        };
        return Some(PreparedNoteLink::Draft {
            now_path,
            before_text: dtext.clone(),
            after_text: res.text,
            links: res.count,
            check,
        });
    }

    let before_bytes = fs::read(file).ok()?;
    disk_link_update(file, now_path, before_bytes, None, moves, twins, anchors, None)
}

/// `prepare_note_link_update` of a saved note a rename will rewrite. The
/// edit, original bytes and identity come from one held read. Later chunks
/// recheck that read when opening their files for writing. A note that
/// cannot be read so (it became a link, say) but would be rewritten counts
/// as drift; it is never read through a link.
pub(super) fn prepare_held_note_link_update(
    file: &Path,
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
    unchecked: &mut Vec<PathBuf>,
) -> Result<Option<PreparedNoteLink>, String> {
    let now_path = PathBuf::from(twins.moved_path(&file.to_string_lossy(), moves));
    match read_file_held(file) {
        Ok((bytes, id, held)) => Ok(disk_link_update(file, now_path, bytes, Some((id, held)), moves, twins, anchors, Some(unchecked))),
        Err(_) => match prepare_note_link_update(file, moves, twins, anchors, &HashMap::new()) {
            Some(_) => Err(t("关联文件刚被修改，请重试").to_string()),
            None => {
                if !matches!(fs::symlink_metadata(file), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                    push_unchecked(unchecked, file);
                }
                Ok(None)
            }
        },
    }
}

fn disk_link_update(
    file: &Path,
    now_path: PathBuf,
    before_bytes: Vec<u8>,
    read: Option<(FileIdentity, HeldFile)>,
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
    unchecked: Option<&mut Vec<PathBuf>>,
) -> Option<PreparedNoteLink> {
    let orig_str = file.to_string_lossy().into_owned();
    let now_str = now_path.to_string_lossy().into_owned();
    let Ok(raw_text) = library::decode_note_str(&before_bytes) else {
        if let Some(unchecked) = unchecked {
            push_unchecked(unchecked, file);
        }
        return None;
    };
    let res = rewrite_links(raw_text, &now_str, &orig_str, moves, twins, anchors);
    if res.count == 0 {
        return None;
    }
    let after_bytes = res.text.into_bytes();
    if after_bytes == before_bytes {
        return None;
    }
    let check = PlannedLinkCheck {
        path: file.to_path_buf(),
        before_hash: backups::sha256_hex(&before_bytes),
        after_hash: backups::sha256_hex(&after_bytes),
        links: res.count,
    };
    Some(PreparedNoteLink::Disk {
        orig_path: file.to_path_buf(),
        now_path,
        before_bytes,
        after_bytes,
        links: res.count,
        check,
        read,
    })
}

pub(super) fn compute_affected_notes(
    notes: &[PathBuf],
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
    skip_index: Option<&str>,
    drafts: &HashMap<String, String>,
) -> (Vec<AffectedNote>, Vec<PlannedLinkCheck>) {
    let mut affected = Vec::new();
    let mut checks = Vec::new();
    for file in notes {
        let key = path_key(&file.to_string_lossy());
        if skip_index == Some(key.as_str()) {
            continue;
        }
        let Some(prep) = prepare_note_link_update(file, moves, twins, anchors, drafts) else {
            continue;
        };
        let (links, check) = match prep {
            PreparedNoteLink::Draft { links, check, .. }
            | PreparedNoteLink::Disk { links, check, .. } => (links, check),
        };
        let name = file_label(file);
        affected.push(AffectedNote { path: file.clone(), name, links });
        checks.push(check);
    }
    affected.sort_by(|a, b| library::name_order(&a.name, &b.name));
    checks.sort_by(|a, b| path_key(&a.path.to_string_lossy()).cmp(&path_key(&b.path.to_string_lossy())));
    (affected, checks)
}

pub(super) fn rename_collision_message(to: &Path) -> String {
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    tf!("已有同名文件或文件夹“{name}”，未覆盖", name => name)
}

pub(super) fn format_rename_error(err: std::io::Error, to: &Path) -> String {
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        rename_collision_message(to)
    } else if err.kind() == std::io::ErrorKind::InvalidData && err.to_string().contains("marklore-identity-mismatch") {
        t("源文件已被修改或替换，请重试").to_string()
    } else {
        err.to_string()
    }
}

pub(crate) fn try_lock_exclusive(file: &File) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
        const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
        #[repr(C)]
        #[expect(non_snake_case, reason = "the field names of `OVERLAPPED` in the Windows headers")]
        struct Overlapped {
            Internal: usize,
            InternalHigh: usize,
            Offset: u32,
            OffsetHigh: u32,
            hEvent: *mut std::ffi::c_void,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LockFileEx(
                hFile: *mut std::ffi::c_void,
                dwFlags: u32,
                dwReserved: u32,
                nNumberOfBytesToLockLow: u32,
                nNumberOfBytesToLockHigh: u32,
                lpOverlapped: *mut Overlapped,
            ) -> i32;
        }
        let mut ov = Overlapped {
            Internal: 0,
            InternalHigh: 0,
            Offset: 0,
            OffsetHigh: 0,
            hEvent: std::ptr::null_mut(),
        };
        // SAFETY: `file` stays open; `ov` is a zeroed stack `#[repr(C)] Overlapped` matching
        // `OVERLAPPED` and outlives the synchronous non-blocking call.
        unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut ov,
            ) != 0
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        unsafe extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        // SAFETY: `file` stays open; `flock` takes only the file descriptor and integer flags.
        unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) == 0 }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = file;
        true
    }
}

pub(super) fn is_live_marklore_process(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let self_base = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default();
    #[cfg(windows)]
    {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(
                dwDesiredAccess: u32,
                bInheritHandle: i32,
                dwProcessId: u32,
            ) -> *mut std::ffi::c_void;
            fn GetExitCodeProcess(
                hProcess: *mut std::ffi::c_void,
                lpExitCode: *mut u32,
            ) -> i32;
            fn QueryFullProcessImageNameW(
                hProcess: *mut std::ffi::c_void,
                dwFlags: u32,
                lpExeName: *mut u16,
                lpdwSize: *mut u32,
            ) -> i32;
        }
        // SAFETY: `OpenProcess` takes only integer access flags and PID, returning a handle or null.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            return false;
        }
        let handle = WinHandle(raw);
        let mut code: u32 = 0;
        // SAFETY: `handle.0` is an open process handle owned by `handle`; `&mut code` is a valid stack `u32`.
        if unsafe { GetExitCodeProcess(handle.0, &mut code) } == 0 || code != STILL_ACTIVE {
            return false;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `handle.0` stays open; `buf` holds `len` (1024) `u16` elements and Windows writes
        // fewer than `len` elements on success.
        if unsafe { QueryFullProcessImageNameW(handle.0, 0, buf.as_mut_ptr(), &mut len) } == 0 {
            return false;
        }
        let exe = String::from_utf16_lossy(&buf[..len as usize]);
        let base = Path::new(&exe)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        base.contains("marklore") || (!self_base.is_empty() && base == self_base)
    }
    #[cfg(unix)]
    {
        let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
            return false;
        };
        if status.lines().any(|l| l.starts_with("State:") && l.contains("\tZ")) {
            return false;
        }
        let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe")) else {
            return false;
        };
        let raw_base = exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let base = raw_base.strip_suffix(" (deleted)").unwrap_or(&raw_base);
        base.contains("marklore") || (!self_base.is_empty() && base == self_base)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = self_base;
        false
    }
}

pub(super) fn is_single_normal_segment(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(s)), None) if s == std::ffi::OsStr::new(name)
    )
}

pub(super) fn case_meta_path(tmp: &Path) -> PathBuf {
    let mut os = tmp.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

pub(super) const CASE_JOURNAL_HEADER: &str = "marklore-case-rename 1";

pub(super) fn parse_case_temp_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix(".marklore-case-")?;
    let (pid_s, seq_s) = rest.split_once('-')?;
    if pid_s.is_empty()
        || seq_s.is_empty()
        || !pid_s.bytes().all(|b| b.is_ascii_digit())
        || !seq_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((pid_s.parse::<u32>().ok()?, seq_s.parse::<u64>().ok()?))
}

pub(super) fn parse_case_meta_name(name: &str) -> Option<(&str, u32, u64)> {
    let stem = name.strip_suffix(".meta")?;
    let (pid, seq) = parse_case_temp_name(stem)?;
    Some((stem, pid, seq))
}

/// Returns `true` if `name` is a case-rename temp entry or its `.meta` journal.
pub fn is_case_rename_temp_name(name: &str) -> bool {
    parse_case_temp_name(name).is_some() || parse_case_meta_name(name).is_some()
}

/// Read-only scan for leftover case-rename temp entries or journals in `folder`.
pub fn folder_has_case_rename_temps(folder: &Path) -> bool {
    let Ok(rd) = fs::read_dir(folder) else {
        return false;
    };
    rd.flatten()
        .any(|e| is_case_rename_temp_name(&e.file_name().to_string_lossy()))
}

pub(super) fn parse_case_journal_file(file: &mut fs::File) -> Option<(String, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut text = String::new();
    file.take(4097).read_to_string(&mut text).ok()?;
    if text.len() > 4096 {
        return None;
    }
    let mut lines = text.lines();
    if lines.next()? != CASE_JOURNAL_HEADER {
        return None;
    }
    let from = lines.next()?.to_string();
    let to = lines.next()?.to_string();
    if lines.next().is_some()
        || !is_single_normal_segment(&from)
        || !is_single_normal_segment(&to)
        || from == to
        || from.to_lowercase() != to.to_lowercase()
    {
        return None;
    }
    Some((from, to))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseRecoveryReport {
    pub restored: Vec<(PathBuf, PathBuf)>,
    pub stranded: Vec<(PathBuf, Option<String>)>,
}

impl CaseRecoveryReport {
    pub fn is_empty(&self) -> bool {
        self.restored.is_empty() && self.stranded.is_empty()
    }
}

/// Scans `folder` for leftover `.marklore-case-<pid>-<seq>` temporary entries
/// from an interrupted two-hop case-only rename and restores them without
/// overwriting. Journals held by this or another live Marklore process, or
/// unrecognized `.meta` files, are left untouched.
pub fn recover_case_rename_temps(folder: &Path) -> CaseRecoveryReport {
    let _lock = lock_tree_writes();
    recover_case_rename_temps_locked(folder)
}

pub(super) fn recover_case_rename_temps_locked(folder: &Path) -> CaseRecoveryReport {
    let mut report = CaseRecoveryReport::default();
    let Ok(rd) = fs::read_dir(folder) else {
        return report;
    };
    let mut payloads: Vec<(PathBuf, u32)> = Vec::new();
    let mut metas: Vec<(PathBuf, u32)> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((_, pid, _)) = parse_case_meta_name(&name) {
            metas.push((entry.path(), pid));
        } else if let Some((pid, _)) = parse_case_temp_name(&name) {
            payloads.push((entry.path(), pid));
        }
    }
    for (payload, pid) in payloads {
        if is_live_marklore_process(pid) {
            continue;
        }
        let meta = case_meta_path(&payload);
        let meta_ok = fs::symlink_metadata(&meta)
            .ok()
            .is_some_and(|m| !library::link(&m) && m.is_file() && m.len() <= 4096);
        let mut meta_lock = if meta_ok {
            let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(&meta) else {
                continue;
            };
            if !try_lock_exclusive(&f) {
                continue;
            }
            Some(f)
        } else {
            None
        };
        let Some((orig, _to)) = meta_lock.as_mut().and_then(parse_case_journal_file) else {
            drop(meta_lock);
            report.stranded.push((payload, None));
            continue;
        };
        let orig_path = folder.join(&orig);
        match rename_no_replace(&payload, &orig_path) {
            Ok(()) => {
                drop(meta_lock);
                let _ = fs::remove_file(&meta);
                report.restored.push((payload, orig_path));
            }
            Err(_) => {
                drop(meta_lock);
                report.stranded.push((payload, Some(orig)));
            }
        }
    }
    for (meta, pid) in metas {
        let s = meta.to_string_lossy();
        if let Some(stem) = s.strip_suffix(".meta") {
            let payload = PathBuf::from(stem);
            if !is_live_marklore_process(pid)
                && fs::symlink_metadata(&payload).is_err()
                && fs::symlink_metadata(&meta)
                    .ok()
                    .is_some_and(|m| !library::link(&m) && m.is_file() && m.len() <= 4096)
                && let Ok(mut f) = fs::OpenOptions::new().read(true).write(true).open(&meta)
                && try_lock_exclusive(&f)
                && parse_case_journal_file(&mut f).is_some()
            {
                drop(f);
                let _ = fs::remove_file(&meta);
            }
        }
    }
    report
}

pub(super) fn relocate_single_step(
    from: &Path,
    to: &Path,
    expected_id: Option<&FileIdentity>,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        move_handle_no_replace(from, to, expected_id)
    }
    #[cfg(not(windows))]
    {
        if let Some(exp) = expected_id {
            if path_identity(from).as_ref() != Some(exp) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    t("源文件已被修改或替换，请重试"),
                ));
            }
        }
        rename_no_replace(from, to)?;
        if let Some(exp) = expected_id
            && path_identity(to).as_ref() != Some(exp)
        {
            let _ = rename_no_replace(to, from);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                t("源文件已被修改或替换，请重试"),
            ));
        }
        Ok(())
    }
}

pub(super) fn relocate_case_only_two_hop_with<S1, S2>(
    from: &Path,
    to: &Path,
    expected_id: Option<&FileIdentity>,
    step1: S1,
    step2: S2,
) -> Result<(), String>
where
    S1: FnOnce(&Path, &Path, Option<&FileIdentity>) -> std::io::Result<()>,
    S2: Fn(&Path, &Path) -> std::io::Result<()>,
{
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static CASE_SEQ: AtomicU64 = AtomicU64::new(0);
    let from_name = from.file_name().unwrap_or_default().to_string_lossy();
    let to_name = to.file_name().unwrap_or_default().to_string_lossy();
    let (tmp, meta, meta_file) = loop {
        let seq = CASE_SEQ.fetch_add(1, Relaxed);
        let candidate = from.with_file_name(format!(".marklore-case-{}-{seq}", std::process::id()));
        if fs::symlink_metadata(&candidate).is_ok() {
            continue;
        }
        let meta = case_meta_path(&candidate);
        match File::create_new(&meta) {
            Ok(mut f) => {
                // A recovery scan (another thread or process) may hold the new,
                // still empty journal for a moment while it reads it and finds
                // nothing; wait for it rather than fail the rename.
                let locked = (0..200).any(|attempt| {
                    if attempt > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    try_lock_exclusive(&f)
                });
                if !locked
                    || f.write_all(format!("{CASE_JOURNAL_HEADER}\n{from_name}\n{to_name}\n").as_bytes()).is_err()
                    || f.sync_all().is_err()
                {
                    drop(f);
                    let _ = fs::remove_file(&meta);
                    return Err(t("无法创建重命名临时记录").to_string());
                }
                break (candidate, meta, f);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Err(e) = step1(from, &tmp, expected_id) {
        drop(meta_file);
        let _ = fs::remove_file(&meta);
        return Err(format_rename_error(e, to));
    }
    if let Err(e) = step2(&tmp, to) {
        if step2(&tmp, from).is_ok() {
            drop(meta_file);
            let _ = fs::remove_file(&meta);
            return Err(format_rename_error(e, to));
        }
        drop(meta_file);
        return Err(tf!(
            "{err}；原文件已保留在临时路径：{path}",
            err => format_rename_error(e, to),
            path => crate::paths::display_path(&tmp)
        ));
    }
    drop(meta_file);
    let _ = fs::remove_file(&meta);
    Ok(())
}

pub(super) fn relocate_path_checked(
    from: &Path,
    to: &Path,
    expected_id: Option<&FileIdentity>,
) -> Result<(), String> {
    if from == to {
        if let Some(exp) = expected_id
            && path_identity(from).as_ref() != Some(exp)
        {
            return Err(t("源文件已被修改或替换，请重试").to_string());
        }
        return Ok(());
    }
    if same_path_ci(from, to) {
        #[cfg(windows)]
        {
            match relocate_single_step(from, to, expected_id) {
                Ok(()) if actual_entry_name_matches(to) => return Ok(()),
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format_rename_error(e, to)),
            }
            return relocate_case_only_two_hop_with(
                from,
                to,
                expected_id,
                relocate_single_step,
                rename_no_replace,
            );
        }
        #[cfg(not(windows))]
        {
            match relocate_single_step(from, to, expected_id) {
                Ok(()) => return Ok(()),
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        && path_identity(from).is_some()
                        && path_identity(from) == path_identity(to) =>
                {
                    return relocate_case_only_two_hop_with(
                        from,
                        to,
                        expected_id,
                        relocate_single_step,
                        rename_no_replace,
                    );
                }
                Err(e) => return Err(format_rename_error(e, to)),
            }
        }
    }
    relocate_single_step(from, to, expected_id).map_err(|e| format_rename_error(e, to))
}

pub fn validate_rename_plan(root: &Path, plan: &RenamePlan) -> Result<(), String> {
    let src_canon = ensure_inside_root(root, &plan.source)?;
    if src_canon.is_dir() != plan.directory {
        return Err(t("文件状态已变化，请重试").to_string());
    }
    if let Some(expected_id) = &plan.source_id
        && path_identity(&plan.source).as_ref() != Some(expected_id)
    {
        return Err(t("源文件已被修改或替换，请重试").to_string());
    }
    if plan.target != plan.source {
        let Some(src_parent) = src_canon.parent() else {
            return Err(t("无效路径").to_string());
        };
        let Some(dst_parent) = plan.target.parent() else {
            return Err(t("无效路径").to_string());
        };
        let dst_parent_canon = ensure_inside_root(root, dst_parent)?;
        if !same_path_ci(&dst_parent_canon, src_parent) {
            return Err(t("目标路径无效").to_string());
        }
        if !same_path_ci(&plan.source, &plan.target)
            && fs::symlink_metadata(&plan.target).is_ok()
        {
            return Err(rename_collision_message(&plan.target));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PreparedDiskWrite {
    pub orig_path: PathBuf,
    pub now_path: PathBuf,
    pub expected_id: Option<FileIdentity>,
    /// The file as read, kept open until it is written (`held_for_batch`).
    pub held: Option<HeldFile>,
    pub before_bytes: Vec<u8>,
    pub after_bytes: Vec<u8>,
    pub counts_as_link_rewrite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RenameWrite {
    NotNeeded,
    Already,
    Done,
    Draft(PathBuf),
    NoPage,
    Failed,
}

/// Whether everything a rename had to write is written: the note's leading
/// heading (when changed) and the entry on the originating index page, whether
/// on disk or as an open draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameEffect {
    moved: bool,
    heading: RenameWrite,
    heading_want: Option<String>,
    note_path: PathBuf,
    index: RenameWrite,
    index_path: Option<PathBuf>,
    origin: Option<IndexOrigin>,
    index_expected: Option<(String, usize)>,
    folder: PathBuf,
    old_name: String,
    index_old_name: String,
    new_name: String,
    twins: CaseTwins,
    directory: bool,
    entry_title: Option<String>,
    entry_only: bool,
    target_id: Option<FileIdentity>,
}

fn has_requested_heading(text: &str, title: &str) -> bool {
    leading_heading(text).is_some_and(|h| h.raw == heading_text(title))
}

fn entry_has_target(
    entry: &index_list::IndexListEntry,
    old_name: &str,
    new_name: &str,
    want_title: Option<&str>,
) -> bool {
    let want_lower = new_name.to_lowercase();
    entry
        .name
        .as_deref()
        .is_some_and(|n| n == new_name || (old_name == new_name && n.to_lowercase() == want_lower))
        && want_title.is_none_or(|t| entry.title == t)
}

fn find_origin_entry(orig: &IndexOrigin, text: &str) -> Option<(index_list::IndexScan, usize)> {
    let scan = index_list::scan_index(text);
    let idx = if orig.scan.source == text {
        (orig.entry < scan.entries.len()).then_some(orig.entry)
    } else {
        index_list::same_entry(&orig.scan, orig.entry, &scan)
    }?;
    Some((scan, idx))
}

fn map_byte_offset_through_edits(pos: usize, edits: &[TextPatchEdit]) -> Option<usize> {
    let mut delta: isize = 0;
    for e in edits {
        if pos < e.start {
            break;
        }
        if pos < e.end {
            return None;
        }
        delta += e.new.len() as isize - (e.end - e.start) as isize;
    }
    Some(pos.saturating_add_signed(delta))
}

fn index_entry_in_place(
    text: &str,
    folder: &Path,
    old_name: &str,
    new_name: &str,
    twins: &CaseTwins,
    directory: bool,
    title: Option<&str>,
) -> bool {
    if rename_in_index_for_kind(text, folder, old_name, new_name, twins, directory, title).is_some()
    {
        return false;
    }
    let want_title = title.and_then(index_list::writable_title);
    index_list::scan_index(text)
        .entries
        .iter()
        .any(|e| entry_has_target(e, old_name, new_name, want_title.as_deref()))
}

impl RenameEffect {
    pub fn note_path(&self) -> &Path {
        &self.note_path
    }

    pub fn index_path(&self) -> Option<&Path> {
        self.index_path.as_deref()
    }

    pub fn target_id(&self) -> Option<&FileIdentity> {
        self.target_id.as_ref()
    }

    fn verify_index_entry(
        &self,
        text: &str,
        applied_edits: Option<(&str, &[TextPatchEdit])>,
    ) -> Option<usize> {
        let want_title = self.entry_title.as_deref().and_then(index_list::writable_title);
        if let Some((expected_text, expected_idx)) = &self.index_expected
            && text == expected_text
        {
            let scan = index_list::scan_index(text);
            return scan
                .entries
                .get(*expected_idx)
                .filter(|e| entry_has_target(e, &self.index_old_name, &self.new_name, want_title.as_deref()))
                .map(|_| *expected_idx);
        }
        if let Some((before_text, edits)) = applied_edits
            && let Some(orig) = &self.origin
            && let Some((before_scan, before_at)) = find_origin_entry(orig, before_text)
        {
            let line = &before_scan.lines[before_scan.entries[before_at].line];
            if let Some(mapped_start) = map_byte_offset_through_edits(line.start, edits) {
                let scan = index_list::scan_index(text);
                if let Some(at) = scan.entries.iter().position(|e| {
                    scan.lines.get(e.line).is_some_and(|l| l.start == mapped_start)
                        && entry_has_target(e, &self.index_old_name, &self.new_name, want_title.as_deref())
                }) {
                    return Some(at);
                }
            }
        }
        let orig = self.origin.as_ref()?;
        let scan = index_list::scan_index(text);
        if let Some(at) = index_list::same_entry(&orig.scan, orig.entry, &scan) {
            return entry_has_target(&scan.entries[at], &self.index_old_name, &self.new_name, want_title.as_deref())
                .then_some(at);
        }
        let at = index_list::same_entry_after_rename(
            &orig.scan,
            orig.entry,
            &scan,
            &self.index_old_name,
            &self.new_name,
            self.entry_title.as_deref(),
        )?;
        entry_has_target(&scan.entries[at], &self.index_old_name, &self.new_name, want_title.as_deref())
            .then_some(at)
    }

    pub fn confirmed_index_entry(
        &self,
        live_index: Option<&str>,
        applied_edits: Option<(&str, &[TextPatchEdit])>,
    ) -> Option<usize> {
        let live = live_index?;
        if self.origin.is_some() {
            if let Some((expected_text, expected_idx)) = &self.index_expected
                && live == expected_text
            {
                return Some(*expected_idx);
            }
            if let Some((before_text, edits)) = applied_edits
                && let Some(orig) = &self.origin
                && let Some((before_scan, before_at)) = find_origin_entry(orig, before_text)
            {
                let line = &before_scan.lines[before_scan.entries[before_at].line];
                if let Some(mapped_start) = map_byte_offset_through_edits(line.start, edits) {
                    let scan = index_list::scan_index(live);
                    if let Some(at) = scan
                        .entries
                        .iter()
                        .position(|e| scan.lines.get(e.line).is_some_and(|l| l.start == mapped_start))
                    {
                        return Some(at);
                    }
                }
            }
            self.verify_index_entry(live, applied_edits)
        } else {
            None
        }
    }

    pub fn resolve(
        &self,
        live_note: Option<&str>,
        live_index: Option<&str>,
        applied_index_edits: Option<(&str, &[TextPatchEdit])>,
        from_index: bool,
    ) -> RenameParts {
        let heading = match &self.heading {
            RenameWrite::NotNeeded => PartOutcome::Unchanged,
            RenameWrite::Failed | RenameWrite::NoPage => PartOutcome::Failed,
            RenameWrite::Already => {
                if let (Some(live), Some(want)) = (live_note, self.heading_want.as_deref())
                    && !has_requested_heading(live, want)
                {
                    PartOutcome::Failed
                } else {
                    PartOutcome::Unchanged
                }
            }
            RenameWrite::Done => {
                if let (Some(live), Some(want)) = (live_note, self.heading_want.as_deref())
                    && !has_requested_heading(live, want)
                {
                    PartOutcome::Failed
                } else {
                    PartOutcome::Written
                }
            }
            RenameWrite::Draft(_) => match (live_note, self.heading_want.as_deref()) {
                (Some(live), Some(want)) if has_requested_heading(live, want) => PartOutcome::Written,
                _ => PartOutcome::Failed,
            },
        };
        let index_matches_live = |live: &str| {
            if self.origin.is_some() {
                self.verify_index_entry(live, applied_index_edits).is_some()
            } else {
                index_entry_in_place(
                    live,
                    &self.folder,
                    &self.index_old_name,
                    &self.new_name,
                    &self.twins,
                    self.directory,
                    self.entry_title.as_deref(),
                )
            }
        };
        let index = match &self.index {
            RenameWrite::NotNeeded => PartOutcome::Unchanged,
            RenameWrite::Failed => PartOutcome::Failed,
            RenameWrite::NoPage => {
                if from_index || self.entry_only {
                    PartOutcome::Failed
                } else {
                    PartOutcome::Unchanged
                }
            }
            RenameWrite::Already => {
                if let Some(live) = live_index
                    && !index_matches_live(live)
                {
                    PartOutcome::Failed
                } else {
                    PartOutcome::Unchanged
                }
            }
            RenameWrite::Done => {
                if let Some(live) = live_index
                    && !index_matches_live(live)
                {
                    PartOutcome::Failed
                } else {
                    PartOutcome::Written
                }
            }
            RenameWrite::Draft(_) => match live_index {
                Some(live) if index_matches_live(live) => PartOutcome::Written,
                _ => PartOutcome::Failed,
            },
        };
        RenameParts { moved: self.moved, heading, index }
    }

    pub fn achieved(&self, live_note: Option<&str>, live_index: Option<&str>, from_index: bool) -> bool {
        self.resolve(live_note, live_index, None, from_index).achieved()
    }
}

#[derive(Debug, Clone)]
pub enum CommitRenameOutcome {
    Committed(OpOutcome),
    LinksChanged(RenamePlan),
}

pub fn execute_library_rename(
    root: &Path,
    scope: LinkScope<'_>,
    plan: &RenamePlan,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
) -> Result<CommitRenameOutcome, BatchError> {
    let _lock = lock_tree_writes();
    execute_library_rename_locked(
        Some(root),
        scope,
        plan,
        update_links,
        drafts,
        true,
        backups,
        last_move_path,
        None,
    )
}

pub fn execute_library_rename_continuing(
    root: &Path,
    scope: LinkScope<'_>,
    plan: &RenamePlan,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
    continue_undo: Option<&UndoBatch>,
) -> Result<CommitRenameOutcome, BatchError> {
    let _lock = lock_tree_writes();
    execute_library_rename_locked(
        Some(root),
        scope,
        plan,
        update_links,
        drafts,
        true,
        backups,
        last_move_path,
        continue_undo,
    )
}

pub fn execute_saved_heading_rename(
    root: &Path,
    note: &Path,
    heading: &str,
    previous: &str,
    expected_source_id: Option<&FileIdentity>,
    scope: LinkScope<'_>,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
) -> Result<Option<(RenamePlan, OpOutcome)>, BatchError> {
    let _lock = lock_tree_writes();
    let Some(plan) = plan_saved_rename_inner(root, note, heading, previous, expected_source_id)?
    else {
        return Ok(None);
    };
    match execute_library_rename_locked(
        None,
        scope,
        &plan,
        update_links,
        drafts,
        false,
        backups,
        last_move_path,
        None,
    )? {
        CommitRenameOutcome::Committed(outcome) => Ok(Some((plan, outcome))),
        CommitRenameOutcome::LinksChanged(_) => Err(t("引用链接刚被修改，请重试").into()),
    }
}

pub(super) fn execute_library_rename_locked(
    root: Option<&Path>,
    scope: LinkScope<'_>,
    plan: &RenamePlan,
    update_links: bool,
    drafts: &HashMap<String, String>,
    check_plan_links: bool,
    backups: &Path,
    last_move_path: Option<&Path>,
    continue_undo: Option<&UndoBatch>,
) -> Result<CommitRenameOutcome, BatchError> {
    execute_library_rename_with_hooks_continuing(
        root,
        scope,
        plan,
        update_links,
        drafts,
        check_plan_links,
        backups,
        last_move_path,
        continue_undo,
        RenameHooks::none(),
    )
}

/// Test seams of `execute_library_rename_with_hooks`: called once validation
/// passed, with the folder's index once found (before it is read), with each
/// saved file once its edit was computed from its read, once backups and undo
/// were saved, and with each file before it is written.
pub(super) struct RenameHooks<A, I, R, B, W> {
    pub(super) after_validate: A,
    pub(super) index_found: I,
    pub(super) after_read: R,
    pub(super) after_backups: B,
    pub(super) before_write: W,
}

impl RenameHooks<fn(), fn(&Path), fn(&Path), fn(), fn(usize, &Path)> {
    pub(super) fn none() -> Self {
        RenameHooks {
            after_validate: || {},
            index_found: |_| {},
            after_read: |_| {},
            after_backups: || {},
            before_write: |_, _| {},
        }
    }
}

#[cfg(test)]
pub(super) fn execute_library_rename_with_hooks(
    root: Option<&Path>,
    scope: LinkScope<'_>,
    plan: &RenamePlan,
    update_links: bool,
    drafts: &HashMap<String, String>,
    check_plan_links: bool,
    backups: &Path,
    last_move_path: Option<&Path>,
    hooks: RenameHooks<
        impl FnMut(),
        impl FnMut(&Path),
        impl FnMut(&Path),
        impl FnMut(),
        impl FnMut(usize, &Path),
    >,
) -> Result<CommitRenameOutcome, BatchError> {
    execute_library_rename_with_hooks_continuing(
        root,
        scope,
        plan,
        update_links,
        drafts,
        check_plan_links,
        backups,
        last_move_path,
        None,
        hooks,
    )
}

pub(super) fn execute_library_rename_with_hooks_continuing(
    root: Option<&Path>,
    scope: LinkScope<'_>,
    plan: &RenamePlan,
    update_links: bool,
    drafts: &HashMap<String, String>,
    check_plan_links: bool,
    backups: &Path,
    last_move_path: Option<&Path>,
    continue_undo: Option<&UndoBatch>,
    hooks: RenameHooks<
        impl FnMut(),
        impl FnMut(&Path),
        impl FnMut(&Path),
        impl FnMut(),
        impl FnMut(usize, &Path),
    >,
) -> Result<CommitRenameOutcome, BatchError> {
    let RenameHooks {
        after_validate: mut after_validate_hook,
        index_found: mut index_found_hook,
        after_read: mut after_read_hook,
        after_backups: mut after_backups_hook,
        before_write: before_write_hook,
    } = hooks;
    if let Some(r) = root {
        validate_rename_plan(r, plan)?;
    } else if let Some(expected_id) = &plan.source_id
        && path_identity(&plan.source).as_ref() != Some(expected_id)
    {
        return Err(t("源文件已被修改或替换，请重试").into());
    }
    after_validate_hook();

    let moved = plan.target != plan.source;
    let folder = plan.source.parent().ok_or_else(|| t("无效路径"))?;
    // What the folders held before anything moves, asked by every step below.
    let mut folders = Listings::default();
    let _ = folders.folder_names(folder, root)?;
    enum RenameIndexTarget {
        Draft(PathBuf),
        Disk(SelectedIndex),
    }
    let own_index_target = match &plan.origin {
        Some(orig) if origin_matches_folder(&mut folders, orig, folder) => {
            let key = path_key(&orig.page.to_string_lossy());
            if drafts.contains_key(&key) {
                Some(RenameIndexTarget::Draft(orig.page.clone()))
            } else if is_regular_index_file(&orig.page) {
                Some(RenameIndexTarget::Disk(SelectedIndex::open_in(&mut folders, orig.page.clone())))
            } else {
                None
            }
        }
        Some(_) => None,
        None => index_text::find_index_with(&mut folders, folder, SelectedIndex::open_in)
            .map(RenameIndexTarget::Disk),
    };
    let own_index_path = own_index_target.as_ref().map(|t| match t {
        RenameIndexTarget::Draft(p) => p.clone(),
        RenameIndexTarget::Disk(s) => s.path.clone(),
    });
    let is_own_index = own_index_path.as_ref().is_some_and(|p| same_path_ci(p, &plan.source));
    let own_index_key = own_index_path.as_ref().map(|p| path_key(&p.to_string_lossy()));

    let index_from_name = plan.index_old_name.as_deref().unwrap_or(&plan.old_name);
    let moves_str: Vec<(String, String)> = if moved {
        vec![(
            plan.source.to_string_lossy().into_owned(),
            plan.target.to_string_lossy().into_owned(),
        )]
    } else {
        Vec::new()
    };
    let twins = CaseTwins::present(&mut folders, [&plan.source]);
    let index_twins = if index_from_name == plan.old_name {
        twins.clone()
    } else {
        CaseTwins::present(&mut folders, [folder.join(index_from_name)])
    };
    let old_path_reoccupied = index_from_name != plan.old_name
        && fs::symlink_metadata(folder.join(index_from_name)).is_ok();

    let mut disk_writes: Vec<PreparedDiskWrite> = Vec::new();
    let mut draft_map: HashMap<String, (PathBuf, String, String)> = HashMap::new();
    let mut unchecked = Vec::new();

    let transform_own_index = |idx_str: &str, t: &str, only_label_from: Option<usize>| -> Option<(String, bool)> {
        let step1 = rename_in_index_for_entry(
            t,
            folder,
            index_from_name,
            &plan.new_name,
            &index_twins,
            plan.directory,
            plan.entry_title.as_deref(),
            only_label_from,
        );
        let base = step1.as_deref().unwrap_or(t);
        let final_s = if update_links && (!moves_str.is_empty() || !plan.anchors.is_empty()) {
            let res = rewrite_links(
                base,
                idx_str,
                idx_str,
                &moves_str,
                &twins,
                &plan.anchors,
            );
            if res.count > 0 { res.text } else { base.to_string() }
        } else {
            base.to_string()
        };
        // The index rename already updates plain references as well as the entry.
        (final_s != t).then(|| {
            let rewritten = index_text::index_references(t) != index_text::index_references(&final_s);
            (final_s, rewritten)
        })
    };

    let want_entry_title = plan.entry_title.as_deref().and_then(index_list::writable_title);
    let mut index_draft_links = false;
    let mut own_index_write: Option<PathBuf> = None;
    let mut index_expected: Option<(String, usize)> = None;
    let mut index_effect = if is_own_index {
        RenameWrite::NotNeeded
    } else {
        RenameWrite::NoPage
    };
    let entry_in_place = |text: &str| {
        index_entry_in_place(
            text,
            folder,
            index_from_name,
            &plan.new_name,
            &index_twins,
            plan.directory,
            plan.entry_title.as_deref(),
        )
    };
    let evaluate_index_transform = |idx_str: &str, before_text: &str| -> (RenameWrite, Option<(String, bool)>, Option<(String, usize)>) {
        if let Some(orig) = &plan.origin {
            let before_scan = index_list::scan_index(before_text);
            let before_at = if orig.scan.source == before_text {
                (orig.entry < before_scan.entries.len()).then_some(orig.entry)
            } else {
                index_list::same_entry(&orig.scan, orig.entry, &before_scan)
            };
            let Some(before_at) = before_at else {
                let already_at = index_list::same_entry_after_rename(
                    &orig.scan,
                    orig.entry,
                    &before_scan,
                    index_from_name,
                    &plan.new_name,
                    plan.entry_title.as_deref(),
                )
                .filter(|&at| entry_has_target(&before_scan.entries[at], index_from_name, &plan.new_name, want_entry_title.as_deref()));
                return match already_at {
                    Some(at) => (RenameWrite::Already, None, Some((before_text.to_string(), at))),
                    None => (RenameWrite::NoPage, None, None),
                };
            };
            let only_label_from = old_path_reoccupied.then(|| {
                let e = &before_scan.entries[before_at];
                before_scan.lines[e.line].start + e.label_from
            });
            if let Some((next, rewritten)) = transform_own_index(idx_str, before_text, only_label_from) {
                let after_scan = index_list::scan_index(&next);
                let after_at = (before_scan.lines.len() == after_scan.lines.len())
                    .then(|| {
                        let line = before_scan.entries[before_at].line;
                        after_scan.entries.iter().position(|e| e.line == line)
                    })
                    .flatten();
                let exp = after_at
                    .filter(|&at| entry_has_target(&after_scan.entries[at], index_from_name, &plan.new_name, want_entry_title.as_deref()))
                    .map(|at| (next.clone(), at));
                let status = if exp.is_some() { RenameWrite::Done } else { RenameWrite::Failed };
                (status, Some((next, rewritten)), exp)
            } else if entry_has_target(&before_scan.entries[before_at], index_from_name, &plan.new_name, want_entry_title.as_deref()) {
                (RenameWrite::Already, None, Some((before_text.to_string(), before_at)))
            } else {
                (RenameWrite::Failed, None, None)
            }
        } else if let Some((next, rewritten)) = transform_own_index(idx_str, before_text, None) {
            let ok = entry_in_place(&next);
            let status = if ok { RenameWrite::Done } else { RenameWrite::NoPage };
            (status, Some((next, rewritten)), None)
        } else if entry_in_place(before_text) {
            (RenameWrite::Already, None, None)
        } else {
            (RenameWrite::NoPage, None, None)
        }
    };
    if let Some(target) = own_index_target.filter(|_| !is_own_index) {
        let idx_path = match &target {
            RenameIndexTarget::Draft(p) => p.clone(),
            RenameIndexTarget::Disk(s) => s.path.clone(),
        };
        let idx_str = idx_path.to_string_lossy().into_owned();
        let idx_key = path_key(&idx_str);
        if let Some(dtext) = drafts.get(&idx_key) {
            let (status, changed, exp) = evaluate_index_transform(&idx_str, dtext);
            index_expected = exp;
            if let Some((next, rewritten)) = changed {
                index_draft_links = rewritten;
                index_effect = match status {
                    RenameWrite::Done => RenameWrite::Draft(idx_path.clone()),
                    other => other,
                };
                draft_map.insert(idx_key, (idx_path.clone(), dtext.clone(), next));
            } else {
                index_effect = status;
            }
        } else if let RenameIndexTarget::Disk(index) = target {
            index_found_hook(&idx_path);
            // A replacement counts as drift; an index that is gone has
            // nothing to edit.
            let read = match index.read_at(&idx_path) {
                Ok(read) => Some(read),
                Err(_) if fs::symlink_metadata(&idx_path).is_err() => None,
                Err(_) => return Err(t("关联文件刚被修改，请重试").into()),
            };
            if let Some((before_bytes, read_id, held)) = read {
                match library::decode_note_str(&before_bytes) {
                    Ok(raw_text) => {
                        let (status, changed, exp) = evaluate_index_transform(&idx_str, raw_text);
                        index_expected = exp;
                        if let Some((final_text, rewritten)) = changed {
                            after_read_hook(&idx_path);
                            let after_bytes = final_text.into_bytes();
                            if after_bytes != before_bytes {
                                let held = held_for_batch(&disk_writes, &idx_path, &idx_path, held);
                                disk_writes.push(PreparedDiskWrite {
                                    orig_path: idx_path.clone(),
                                    now_path: idx_path.clone(),
                                    expected_id: Some(read_id),
                                    held,
                                    before_bytes,
                                    after_bytes,
                                    counts_as_link_rewrite: rewritten,
                                });
                                if matches!(status, RenameWrite::Done) {
                                    own_index_write = Some(idx_path.clone());
                                    index_effect = RenameWrite::Failed;
                                } else {
                                    index_effect = status;
                                }
                            } else {
                                index_effect = match status {
                                    RenameWrite::Done => RenameWrite::Already,
                                    other => other,
                                };
                            }
                        } else {
                            index_effect = status;
                        }
                    }
                    Err(_) => {
                        push_unchecked(&mut unchecked, &idx_path);
                        index_effect = RenameWrite::Failed;
                    }
                }
            }
        }
    }

    let wanted_heading = (!plan.keep_heading)
        .then(|| plan.heading.as_deref())
        .flatten();
    let mut heading_effect = if wanted_heading.is_some() {
        RenameWrite::Failed
    } else {
        RenameWrite::NotNeeded
    };
    if let Some(h) = &plan.heading {
        let src_key = path_key(&plan.source.to_string_lossy());
        let dst_key = path_key(&plan.target.to_string_lossy());
        let et = plan.entry_title.as_deref();
        let h_opt = (!plan.keep_heading).then_some(h.as_str());
        if let Some(dtext) = drafts.get(&src_key) {
            if let Some(next) = set_note_name(dtext, h_opt, et, false) {
                if h_opt.is_some() {
                    heading_effect = RenameWrite::Draft(plan.target.clone());
                }
                draft_map.insert(dst_key, (plan.target.clone(), dtext.clone(), next));
            } else if let Some(want) = h_opt {
                heading_effect = if has_requested_heading(dtext, want) {
                    RenameWrite::Already
                } else {
                    RenameWrite::Failed
                };
            }
        } else {
            upsert_disk_write(
                &mut folders,
                &mut disk_writes,
                &plan.source,
                plan.target.clone(),
                plan.source_id.as_ref(),
                false,
                &mut unchecked,
                |t| {
                    if let Some(want) = h_opt
                        && has_requested_heading(t, want)
                    {
                        heading_effect = RenameWrite::Already;
                    }
                    set_note_name(t, h_opt, et, false)
                },
            )?;
        }
    }
    let build_effect = |heading: RenameWrite, index: RenameWrite, target_id: Option<FileIdentity>| RenameEffect {
        moved,
        heading,
        heading_want: wanted_heading.map(str::to_owned),
        note_path: plan.target.clone(),
        index,
        index_path: own_index_path.clone(),
        origin: plan.origin.clone(),
        index_expected: index_expected.clone(),
        folder: folder.to_path_buf(),
        old_name: plan.old_name.clone(),
        index_old_name: index_from_name.to_string(),
        new_name: plan.new_name.clone(),
        twins: index_twins.clone(),
        directory: plan.directory,
        entry_title: plan.entry_title.clone(),
        entry_only: !moved && plan.heading.is_none(),
        target_id,
    };

    let mut current_affected = Vec::new();
    let mut current_checks = Vec::new();

    if update_links && (!moves_str.is_empty() || !plan.anchors.is_empty()) {
        for note in scope.notes() {
            let key = path_key(&note.to_string_lossy());
            let is_skip_own = !is_own_index && own_index_key.as_deref() == Some(key.as_str());
            if is_skip_own {
                continue;
            }
            // Compute a saved note's edit from a held read if this is its
            // first planned rewrite.
            let prep = if drafts.contains_key(&key)
                || disk_writes.iter().any(|w| same_entry(&mut folders, &w.orig_path, &note))
            {
                prepare_note_link_update(&note, &moves_str, &twins, &plan.anchors, drafts)
            } else {
                prepare_held_note_link_update(&note, &moves_str, &twins, &plan.anchors, &mut unchecked)?
            };
            let Some(prep) = prep else {
                continue;
            };
            match prep {
                PreparedNoteLink::Draft { now_path, before_text, after_text, links, check } => {
                    current_affected.push(AffectedNote {
                        path: note.clone(),
                        name: file_label(&note),
                        links,
                    });
                    current_checks.push(check);
                    let now_key = path_key(&now_path.to_string_lossy());
                    if let Some((_, _, cur_text)) = draft_map.get_mut(&now_key) {
                        let orig_str = note.to_string_lossy();
                        let now_str = now_path.to_string_lossy();
                        let res = rewrite_links(
                            cur_text,
                            &now_str,
                            &orig_str,
                            &moves_str,
                            &twins,
                            &plan.anchors,
                        );
                        if res.count > 0 {
                            *cur_text = res.text;
                        }
                    } else {
                        draft_map.insert(now_key, (now_path, before_text, after_text));
                    }
                }
                PreparedNoteLink::Disk {
                    orig_path,
                    now_path,
                    before_bytes,
                    after_bytes,
                    links,
                    check,
                    read,
                } => {
                    after_read_hook(&orig_path);
                    current_affected.push(AffectedNote {
                        path: note.clone(),
                        name: file_label(&note),
                        links,
                    });
                    current_checks.push(check);
                    if let Some(existing) = disk_writes
                        .iter_mut()
                        .find(|w| same_entry(&mut folders, &w.orig_path, &orig_path))
                    {
                        if same_entry(&mut folders, &orig_path, &plan.source)
                            && let Some(src_id) = &plan.source_id
                            && existing.expected_id.as_ref() != Some(src_id)
                        {
                            return Err(t("源文件已被修改或替换，请重试").into());
                        }
                        match library::decode_note_str(&existing.after_bytes) {
                            Ok(raw_text) => {
                                let orig_str = orig_path.to_string_lossy();
                                let now_str = now_path.to_string_lossy();
                                let res = rewrite_links(
                                    raw_text,
                                    &now_str,
                                    &orig_str,
                                    &moves_str,
                                    &twins,
                                    &plan.anchors,
                                );
                                if res.count > 0 {
                                    existing.after_bytes = res.text.into_bytes();
                                }
                            }
                            Err(_) => push_unchecked(&mut unchecked, &orig_path),
                        }
                        existing.counts_as_link_rewrite = true;
                    } else {
                        // Carry the identity and, for the first chunk, keep
                        // the read's handle open until the write.
                        let Some((read_id, held)) = read else {
                            return Err(t("关联文件刚被修改，请重试").into());
                        };
                        let expected_id = if same_entry(&mut folders, &orig_path, &plan.source)
                            && plan.source_id.is_some()
                        {
                            if Some(&read_id) != plan.source_id.as_ref() {
                                return Err(t("源文件已被修改或替换，请重试").into());
                            }
                            plan.source_id.clone()
                        } else {
                            Some(read_id)
                        };
                        let held = held_for_batch(&disk_writes, &orig_path, &now_path, held);
                        disk_writes.push(PreparedDiskWrite {
                            orig_path: orig_path.clone(),
                            now_path,
                            expected_id,
                            held,
                            before_bytes,
                            after_bytes,
                            counts_as_link_rewrite: true,
                        });
                    }
                }
            }
        }
        current_affected.sort_by(|a, b| library::name_order(&a.name, &b.name));
        current_checks.sort_by(|a, b| {
            path_key(&a.path.to_string_lossy()).cmp(&path_key(&b.path.to_string_lossy()))
        });
    }

    if update_links && check_plan_links && current_checks != plan.planned_links {
        let mut fresh = plan.clone();
        fresh.affected = current_affected;
        fresh.planned_links = current_checks;
        // A new link question never authorizes a replacement of the source.
        return Ok(CommitRenameOutcome::LinksChanged(fresh));
    }

    let mut draft_patches = finalize_draft_patches(draft_map);
    if !is_own_index && let Some(key) = &own_index_key {
        for patch in &mut draft_patches {
            if path_key(&patch.path.to_string_lossy()) == *key {
                patch.counts_as_link_rewrite &= index_draft_links;
            }
        }
    }

    let unchecked = unchecked_names(root.unwrap_or(folder), &unchecked);
    if !moved
        && plan.entry_title.is_none()
        && disk_writes.is_empty()
        && draft_patches.is_empty()
    {
        return Ok(CommitRenameOutcome::Committed(OpOutcome {
            rename: Some(build_effect(heading_effect, index_effect, path_identity(&plan.target))),
            target_path: plan.source.clone(),
            case_twins: twins,
            moves: Vec::new(),
            rewritten_paths: Vec::new(),
            rewritten_count: 0,
            draft_patches: Vec::new(),
            disk_rewrites: Vec::new(),
            undo: None,
            notices: Vec::new(),
            failed: Vec::new(),
            unchecked,
        }));
    }

    validate_rewrites(&disk_writes, &draft_patches)?;
    prepare_backups(backups)?;

    let moves = if moved {
        vec![(plan.source.clone(), plan.target.clone())]
    } else {
        Vec::new()
    };

    let mut draft_undos = draft_undos_in(&mut folders, root, &draft_patches, &moves, backups)?;
    let (planned_backups, pre_writes) = prepare_backups_for_writes(&disk_writes, backups);

    let pre_undo = (!moves.is_empty() || !pre_writes.is_empty() || !draft_undos.is_empty())
        .then(|| {
            let step = UndoBatch {
                kind: UndoKind::Rename {
                    name: plan.old_name.clone(),
                    to: plan.new_name.clone(),
                },
                moves: moves.clone(),
                move_ids: vec![plan.source_id.clone(); moves.len()],
                writes: pre_writes,
                draft_undos: draft_undos.clone(),
                links: update_links,
                anchors: plan.anchors.clone(),
            };
            match continue_undo {
                Some(prev) => prev.merge_continuation(step),
                None => step,
            }
        });
    let prev_last_move = UndoBatch::save_ahead(last_move_path, pre_undo.as_ref())?;

    after_backups_hook();
    let source_drifted = !moved
        && plan
            .source_id
            .as_ref()
            .is_some_and(|exp| path_identity(&plan.source).as_ref() != Some(exp));
    // Asked anew: this looks for what changed since the first listing.
    let mut now = Listings::default();
    let own_index_drifted = |now: &mut Listings| {
        !is_own_index
            && index_path_for_rename(now, folder, plan.origin.as_ref(), drafts).is_some_and(|idx_path| {
                let idx_str = idx_path.to_string_lossy().into_owned();
                let idx_key = path_key(&idx_str);
                !drafts.contains_key(&idx_key)
                    && !disk_writes.iter().any(|w| same_path_ci(&w.orig_path, &idx_path))
                    && fs::read(&idx_path).ok().is_some_and(|b| {
                        library::decode_note_str(&b)
                            .ok()
                            .is_some_and(|raw| transform_own_index(&idx_str, raw, None).is_some())
                    })
            })
    };
    let links_drifted = |now: &mut Listings| {
        if !update_links || (moves_str.is_empty() && plan.anchors.is_empty()) {
            return false;
        }
        let skip_idx = (!is_own_index).then_some(own_index_key.as_deref()).flatten();
        let (_, rechecked) = compute_affected_notes(
            &scope.notes(),
            &moves_str,
            &CaseTwins::present(now, moves_str.iter().map(|(from, _)| from)),
            &plan.anchors,
            skip_idx,
            drafts,
        );
        rechecked != current_checks
    };
    if source_drifted
        || disk_writes_have_drift(&disk_writes)
        || own_index_drifted(&mut now)
        || links_drifted(&mut now)
    {
        if let Some(lmp) = last_move_path.filter(|_| pre_undo.is_some()) {
            restore_previous_last_move(lmp, prev_last_move)?;
        }
        return Err(t("关联文件刚被修改，请重试").into());
    }

    if moved {
        if let Err(e) = relocate_path_checked(&plan.source, &plan.target, plan.source_id.as_ref()) {
            if let Some(lmp) = last_move_path {
                restore_previous_last_move(lmp, prev_last_move)?;
            }
            return Err(e.into());
        }
    }

    let mut writes: Vec<FileRewriteRecord> = Vec::new();
    let mut written_entries: Vec<(&PreparedDiskWrite, FileRewriteRecord)> = Vec::new();
    let mut rewritten_paths = Vec::new();
    let mut rewritten_count = 0usize;
    let mut disk_rewrites: Vec<(PathBuf, String, String)> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let labels = BatchLabels::new(root, disk_writes.iter().map(|w| w.now_path.as_path()));

    for (w, result) in write_prepared_disk_chunks(&disk_writes, planned_backups, before_write_hook) {
        if let Err(ReplaceCheckedError::Drifted(_)) = &result {
            let mut drift = roll_back_writes(labels.label(&w.now_path), None, &written_entries, &labels);
            let remaining = if moved {
                roll_back_moves(&moves, std::slice::from_ref(&plan.source_id), &mut drift)
            } else {
                (Vec::new(), Vec::new())
            };
            return Err(drift_error(drift, remaining, last_move_path, prev_last_move, |moves, move_ids, writes| {
                let step = UndoBatch {
                    kind: UndoKind::Rename {
                        name: plan.old_name.clone(),
                        to: plan.new_name.clone(),
                    },
                    moves,
                    move_ids,
                    writes,
                    // Draft patches are applied only once the operation succeeds.
                    draft_undos: Vec::new(),
                    links: update_links,
                    anchors: plan.anchors.clone(),
                };
                match continue_undo {
                    Some(prev) => prev.merge_continuation(step),
                    None => step,
                }
            }));
        }
        let rec_res = result.map(Some).map_err(ReplaceCheckedError::into_message);
        if let Some(rec) = kept_named(&mut failed, labels.label(&w.now_path), rec_res) {
            if w.counts_as_link_rewrite {
                rewritten_paths.push(rec.path.clone());
                rewritten_count += 1;
            }
            if let (Ok(bs), Ok(as_)) = (
                library::decode_note_bytes(w.before_bytes.clone()),
                library::decode_note_bytes(w.after_bytes.clone()),
            ) {
                if w.now_path == plan.target
                    && let Some(want) = wanted_heading
                    && has_requested_heading(&as_, want)
                {
                    heading_effect = RenameWrite::Done;
                }
                if own_index_write.as_ref() == Some(&w.now_path) {
                    let ok = match &index_expected {
                        Some((expected_text, _)) => &as_ == expected_text,
                        None => entry_in_place(&as_),
                    };
                    if ok {
                        index_effect = RenameWrite::Done;
                    }
                }
                disk_rewrites.push((w.now_path.clone(), bs, as_));
            }
            written_entries.push((w, rec.clone()));
            writes.push(rec);
        }
    }

    refresh_draft_undo_ids(&mut draft_undos);
    let move_ids: Vec<Option<FileIdentity>> = moves.iter().map(|(_, to)| path_identity(to)).collect();
    let target_id = move_ids
        .first()
        .and_then(Clone::clone)
        .or_else(|| path_identity(&plan.target));
    let undo = (!moves.is_empty() || !writes.is_empty() || !draft_undos.is_empty()).then(|| {
        let step = UndoBatch {
            kind: UndoKind::Rename {
                name: plan.old_name.clone(),
                to: plan.new_name.clone(),
            },
            moves: moves.clone(),
            move_ids,
            writes,
            draft_undos,
            links: update_links,
            anchors: plan.anchors.clone(),
        };
        match continue_undo {
            Some(prev) => prev.merge_continuation(step),
            None => step,
        }
    });
    let notices = keep_last_move(last_move_path, pre_undo.is_some(), undo.as_ref(), prev_last_move);

    Ok(CommitRenameOutcome::Committed(OpOutcome {
        rename: Some(build_effect(heading_effect, index_effect, target_id)),
        target_path: plan.target.clone(),
        case_twins: twins,
        moves,
        rewritten_paths,
        rewritten_count,
        draft_patches,
        disk_rewrites,
        undo,
        notices,
        failed,
        unchecked,
    }))
}
