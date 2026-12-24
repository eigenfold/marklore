//! The files of a program update (the gate's `desktop_update.rs`; Electron's
//! `desktop/updater.mjs`): a checked download is put in place of the program,
//! and the folder it went through is cleared after the next start. Windows
//! lets a running program be renamed but not replaced under its only name.
//! Swap the companion first, then the running app (`swap`).
//! No network here: the caller downloads and checks the bytes.
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::Crc;
use flate2::read::DeflateDecoder;

use crate::backlinks::is_reparse_or_symlink;
use crate::backups::sha256_hex;
use crate::export_multi::export_zip::{
    CENTRAL_DIR_HEADER_SIG, EOCD_SIG, LOCAL_FILE_HEADER_SIG, METHOD_DEFLATE, METHOD_STORE,
};

const NEW: &str = "new.exe";
const NEW_MCP: &str = "new-mcp.exe";
const PENDING: &str = "pending";
const NEXT_PENDING: &str = "pending.next";
/// The names of the files updates made in the staging folder, one a line, for the next start and
/// the uninstaller (`un.UpdateFiles`). Any other file there is somebody else's.
const OWNED: &str = "marklore-update-files.txt";

/// Executable entry inside the portable Windows release archive.
pub const PROGRAM_ENTRY: &str = "Marklore.exe";
/// Companion headless MCP executable inside the portable archive and install folder.
pub const MCP_EXE_NAME: &str = "marklore-mcp.exe";
/// Hard cap on the uncompressed size of an extracted archive entry (256 MiB).
pub const MAX_ARCHIVE_ENTRY_BYTES: usize = 256 * 1024 * 1024;

const EOCD_MIN_LEN: usize = 22;
const CENTRAL_HEADER_LEN: usize = 46;
const LOCAL_HEADER_LEN: usize = 30;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const ZIP64_VERSION_MIN: u16 = 45;
const ENCRYPTED_FLAG_MASK: u16 = (1 << 0) | (1 << 6) | (1 << 13);
const DATA_DESCRIPTOR_FLAG: u16 = 1 << 3;

/// Expected GitHub release asset filenames for the native Windows build of
/// `version`: the portable `.zip` archive holding `Marklore.exe`, plus sums.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAssets {
    pub archive: String,
    pub sums: String,
}

pub fn release_assets(version: &str) -> ReleaseAssets {
    let version = version.strip_prefix('v').unwrap_or(version);
    ReleaseAssets {
        archive: format!("Marklore-v{version}-win-x64-portable.zip"),
        sums: format!("SHA256SUMS-v{version}.txt"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZipError {
    InvalidArchive(&'static str),
    Zip64,
    Encrypted,
    UnsupportedMethod(u16),
    MissingEntry(String),
    TooLarge { size: u64, limit: usize },
    SizeMismatch,
    BadCrc,
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArchive(why) => write!(f, "invalid zip archive: {why}"),
            Self::Zip64 => f.write_str("ZIP64 archives are not supported"),
            Self::Encrypted => f.write_str("encrypted zip entries are not supported"),
            Self::UnsupportedMethod(m) => write!(f, "unsupported zip compression method {m}"),
            Self::MissingEntry(name) => write!(f, "missing zip entry {name}"),
            Self::TooLarge { size, limit } => {
                write!(f, "zip entry uncompressed size {size} exceeds limit {limit}")
            }
            Self::SizeMismatch => f.write_str("zip entry size mismatch"),
            Self::BadCrc => f.write_str("zip entry CRC-32 mismatch"),
        }
    }
}

impl std::error::Error for ZipError {}

fn read_u16_le(buf: &[u8], at: usize) -> Option<u16> {
    let b = buf.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], at: usize) -> Option<u32> {
    let b = buf.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn has_zip64_extra(extra: &[u8]) -> bool {
    let mut i = 0usize;
    while let Some(id) = read_u16_le(extra, i)
        && let Some(len) = read_u16_le(extra, i + 2)
    {
        if id == ZIP64_EXTRA_ID {
            return true;
        }
        let Some(next) = (i + 4).checked_add(len as usize) else {
            break;
        };
        if next > extra.len() {
            break;
        }
        i = next;
    }
    false
}

fn find_eocd(zip: &[u8]) -> Result<usize, ZipError> {
    if zip.len() < EOCD_MIN_LEN {
        return Err(ZipError::InvalidArchive("truncated before EOCD"));
    }
    let min_pos = zip.len().saturating_sub(EOCD_MIN_LEN + u16::MAX as usize);
    let mut pos = zip.len() - EOCD_MIN_LEN;
    loop {
        if read_u32_le(zip, pos) == Some(EOCD_SIG)
            && let Some(comment_len) = read_u16_le(zip, pos + 20)
            && pos + EOCD_MIN_LEN + comment_len as usize == zip.len()
        {
            return Ok(pos);
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    Err(ZipError::InvalidArchive("missing EOCD"))
}

/// Extracts one named entry from verified ZIP bytes, accepting only Stored (0)
/// or Deflate (8) entries within `max_uncompressed` bytes and refusing ZIP64,
/// encryption, bad CRC-32, or size mismatches against the central directory.
pub fn read_zip_entry(
    zip: &[u8],
    entry_name: &str,
    max_uncompressed: usize,
) -> Result<Vec<u8>, ZipError> {
    struct MatchedEntry {
        flags: u16,
        method: u16,
        crc32: u32,
        comp_size: u32,
        uncomp_size: u32,
        local_offset: usize,
    }

    let eocd_pos = find_eocd(zip)?;
    if eocd_pos >= 20 && read_u32_le(zip, eocd_pos - 20) == Some(ZIP64_EOCD_LOCATOR_SIG) {
        return Err(ZipError::Zip64);
    }
    let disk_num = read_u16_le(zip, eocd_pos + 4).unwrap();
    let cd_disk = read_u16_le(zip, eocd_pos + 6).unwrap();
    let disk_entries = read_u16_le(zip, eocd_pos + 8).unwrap();
    let total_entries = read_u16_le(zip, eocd_pos + 10).unwrap();
    let cd_size = read_u32_le(zip, eocd_pos + 12).unwrap();
    let cd_offset = read_u32_le(zip, eocd_pos + 16).unwrap();

    if disk_num == u16::MAX
        || cd_disk == u16::MAX
        || disk_entries == u16::MAX
        || total_entries == u16::MAX
        || cd_size == u32::MAX
        || cd_offset == u32::MAX
    {
        return Err(ZipError::Zip64);
    }
    if disk_num != 0 || cd_disk != 0 || disk_entries != total_entries {
        return Err(ZipError::InvalidArchive("multi-disk zip not supported"));
    }
    let cd_offset_usize = usize::try_from(cd_offset)
        .map_err(|_| ZipError::InvalidArchive("central directory offset overflow"))?;
    let cd_size_usize = usize::try_from(cd_size)
        .map_err(|_| ZipError::InvalidArchive("central directory size overflow"))?;
    let cd_end = cd_offset_usize
        .checked_add(cd_size_usize)
        .ok_or(ZipError::InvalidArchive("central directory overflow"))?;
    if cd_end > eocd_pos {
        return Err(ZipError::InvalidArchive("central directory out of bounds"));
    }
    if cd_end != eocd_pos {
        if read_u32_le(zip, cd_end) == Some(ZIP64_EOCD_SIG) {
            return Err(ZipError::Zip64);
        }
        return Err(ZipError::InvalidArchive("unexpected gap before EOCD"));
    }

    let mut p = cd_offset_usize;
    let mut matched: Option<MatchedEntry> = None;
    for _ in 0..(total_entries as usize) {
        let header_end = p
            .checked_add(CENTRAL_HEADER_LEN)
            .filter(|&end| end <= eocd_pos)
            .ok_or(ZipError::InvalidArchive("truncated central directory header"))?;
        if read_u32_le(zip, p) != Some(CENTRAL_DIR_HEADER_SIG) {
            return Err(ZipError::InvalidArchive("bad central directory signature"));
        }
        let ver_needed = read_u16_le(zip, p + 6).unwrap();
        let flags = read_u16_le(zip, p + 8).unwrap();
        let method = read_u16_le(zip, p + 10).unwrap();
        let crc32 = read_u32_le(zip, p + 16).unwrap();
        let comp_size = read_u32_le(zip, p + 20).unwrap();
        let uncomp_size = read_u32_le(zip, p + 24).unwrap();
        let name_len = read_u16_le(zip, p + 28).unwrap() as usize;
        let extra_len = read_u16_le(zip, p + 30).unwrap() as usize;
        let comment_len = read_u16_le(zip, p + 32).unwrap() as usize;
        let disk_start = read_u16_le(zip, p + 34).unwrap();
        let local_offset = read_u32_le(zip, p + 42).unwrap();

        let name_end = header_end
            .checked_add(name_len)
            .ok_or(ZipError::InvalidArchive("central directory name overflow"))?;
        let extra_end = name_end
            .checked_add(extra_len)
            .ok_or(ZipError::InvalidArchive("central directory extra overflow"))?;
        let record_end = extra_end
            .checked_add(comment_len)
            .filter(|&end| end <= eocd_pos)
            .ok_or(ZipError::InvalidArchive("truncated central directory entry"))?;

        let name_bytes = &zip[header_end..name_end];
        let extra_bytes = &zip[name_end..extra_end];
        p = record_end;

        if ver_needed >= ZIP64_VERSION_MIN
            || comp_size == u32::MAX
            || uncomp_size == u32::MAX
            || local_offset == u32::MAX
            || disk_start == u16::MAX
            || has_zip64_extra(extra_bytes)
        {
            return Err(ZipError::Zip64);
        }
        if disk_start != 0 {
            return Err(ZipError::InvalidArchive("multi-disk entry not supported"));
        }
        if name_bytes == entry_name.as_bytes() {
            if matched.is_some() {
                return Err(ZipError::InvalidArchive("duplicate entry in central directory"));
            }
            let local_offset = usize::try_from(local_offset)
                .map_err(|_| ZipError::InvalidArchive("local offset overflow"))?;
            matched = Some(MatchedEntry {
                flags,
                method,
                crc32,
                comp_size,
                uncomp_size,
                local_offset,
            });
        }
    }
    if p != eocd_pos {
        return Err(ZipError::InvalidArchive("central directory size mismatch"));
    }

    let Some(entry) = matched else {
        return Err(ZipError::MissingEntry(entry_name.to_string()));
    };
    if (entry.flags & ENCRYPTED_FLAG_MASK) != 0 {
        return Err(ZipError::Encrypted);
    }
    if entry.method != METHOD_STORE && entry.method != METHOD_DEFLATE {
        return Err(ZipError::UnsupportedMethod(entry.method));
    }
    let uncomp_len = usize::try_from(entry.uncomp_size).map_err(|_| ZipError::TooLarge {
        size: u64::from(entry.uncomp_size),
        limit: max_uncompressed,
    })?;
    if uncomp_len > max_uncompressed {
        return Err(ZipError::TooLarge {
            size: u64::from(entry.uncomp_size),
            limit: max_uncompressed,
        });
    }
    let comp_len = usize::try_from(entry.comp_size)
        .map_err(|_| ZipError::InvalidArchive("compressed size overflow"))?;
    if entry.method == METHOD_STORE && comp_len != uncomp_len {
        return Err(ZipError::SizeMismatch);
    }

    let local_header_end = entry
        .local_offset
        .checked_add(LOCAL_HEADER_LEN)
        .filter(|&end| end <= cd_offset_usize)
        .ok_or(ZipError::InvalidArchive("local header out of bounds"))?;
    if read_u32_le(zip, entry.local_offset) != Some(LOCAL_FILE_HEADER_SIG) {
        return Err(ZipError::InvalidArchive("bad local file header signature"));
    }
    let local_ver = read_u16_le(zip, entry.local_offset + 4).unwrap();
    let local_flags = read_u16_le(zip, entry.local_offset + 6).unwrap();
    let local_method = read_u16_le(zip, entry.local_offset + 8).unwrap();
    let local_crc = read_u32_le(zip, entry.local_offset + 14).unwrap();
    let local_comp = read_u32_le(zip, entry.local_offset + 18).unwrap();
    let local_uncomp = read_u32_le(zip, entry.local_offset + 22).unwrap();
    let local_name_len = read_u16_le(zip, entry.local_offset + 26).unwrap() as usize;
    let local_extra_len = read_u16_le(zip, entry.local_offset + 28).unwrap() as usize;

    if (local_flags & ENCRYPTED_FLAG_MASK) != 0 {
        return Err(ZipError::Encrypted);
    }
    let local_name_end = local_header_end
        .checked_add(local_name_len)
        .ok_or(ZipError::InvalidArchive("local header name overflow"))?;
    let data_start = local_name_end
        .checked_add(local_extra_len)
        .ok_or(ZipError::InvalidArchive("local header extra overflow"))?;
    let data_end = data_start
        .checked_add(comp_len)
        .filter(|&end| end <= cd_offset_usize)
        .ok_or(ZipError::InvalidArchive("entry payload out of bounds"))?;

    if local_ver >= ZIP64_VERSION_MIN
        || has_zip64_extra(&zip[local_name_end..data_start])
    {
        return Err(ZipError::Zip64);
    }
    if &zip[local_header_end..local_name_end] != entry_name.as_bytes() {
        return Err(ZipError::InvalidArchive("local header name mismatch"));
    }
    if local_method != entry.method {
        return Err(ZipError::InvalidArchive("local header method mismatch"));
    }
    if (local_flags & DATA_DESCRIPTOR_FLAG) == 0 {
        if local_comp == u32::MAX || local_uncomp == u32::MAX {
            return Err(ZipError::Zip64);
        }
        if local_comp != entry.comp_size || local_uncomp != entry.uncomp_size {
            return Err(ZipError::SizeMismatch);
        }
        if local_crc != entry.crc32 {
            return Err(ZipError::BadCrc);
        }
    }

    let payload = &zip[data_start..data_end];
    let out = if entry.method == METHOD_STORE {
        payload.to_vec()
    } else {
        let mut out = Vec::with_capacity(uncomp_len.min(8 * 1024 * 1024));
        let cap = (uncomp_len as u64).saturating_add(1);
        DeflateDecoder::new(payload)
            .take(cap)
            .read_to_end(&mut out)
            .map_err(|_| ZipError::InvalidArchive("corrupt deflate stream"))?;
        if out.len() != uncomp_len {
            return Err(ZipError::SizeMismatch);
        }
        out
    };

    let mut crc = Crc::new();
    crc.update(&out);
    if crc.sum() != entry.crc32 {
        return Err(ZipError::BadCrc);
    }
    Ok(out)
}

/// After `install`: the version it put in place and whether the running
/// program is that file (the update landed).
#[derive(Debug, PartialEq, Eq)]
pub struct Settled {
    pub version: String,
    pub updated: bool,
}

/// Whether `dir` allows creating and removing a file (e.g. an in-place update),
/// leaving existing files untouched.
pub fn dir_writable(dir: &Path) -> bool {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let probe = dir.join(format!(
        ".marklore-update-probe-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn plain_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_reparse_or_symlink(&meta) => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            crate::tf!("{name}：不是普通文件", name => path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn write_staged(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut out = fs::File::create_new(path)?;
    let result = out.write_all(bytes).and_then(|_| out.sync_all());
    if result.is_err() {
        drop(out);
        let _ = remove_plain(path);
    }
    result
}

const APP_PREFIX: &str = "previous-";
const MCP_PREFIX: &str = "previous-mcp-";

fn previous_path(dir: &Path, prefix: &str) -> io::Result<PathBuf> {
    let pid = std::process::id();
    for n in 0u32.. {
        let suffix = if n == 0 { String::new() } else { format!("-{n}") };
        let path = dir.join(format!("{prefix}{pid}{suffix}.exe"));
        if !plain_file(&path)? {
            return Ok(path);
        }
    }
    unreachable!("exhausted u32 backup suffixes")
}

// Only a generated leaf name may be taken from pending or the directory.
fn backup_name(name: &str, prefix: &str) -> bool {
    let Some(id) = name.strip_prefix(prefix).and_then(|s| s.strip_suffix(".exe")) else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    id.split_once('-').map_or_else(|| digits(id), |(pid, n)| digits(pid) && digits(n))
}

fn remove_plain(path: &Path) -> io::Result<()> {
    if plain_file(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn restore(
    backup: &Path,
    target: &Path,
    rename: &impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    if !plain_file(backup)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    plain_file(target)?;
    rename(backup, target)
}

// Publish a complete record, including the owner, before the first rename.
// If staging a replacement fails the previous record still owns its backups.
fn publish_pending(dir: &Path, record: &str) -> io::Result<()> {
    let next = dir.join(NEXT_PENDING);
    remove_plain(&next)?;
    write_staged(&next, record.as_bytes())?;
    let pending = dir.join(PENDING);
    plain_file(&pending)?;
    fs::rename(next, pending)
}

/// The names in the list. A last line without its end was cut short, before its file was made.
/// Any other line that no update writes: the list is not ours.
fn owned(dir: &Path) -> io::Result<BTreeSet<String>> {
    let list = dir.join(OWNED);
    if !plain_file(&list)? {
        return Ok(BTreeSet::new());
    }
    let text = String::from_utf8_lossy(&fs::read(&list)?).into_owned();
    let whole = text.rfind('\n').map_or("", |end| &text[..end]);
    whole
        .lines()
        .map(|name| {
            if matches!(name, NEW | NEW_MCP | NEXT_PENDING)
                || backup_name(name, APP_PREFIX)
                || backup_name(name, MCP_PREFIX)
            {
                Ok(name.to_string())
            } else {
                Err(io::Error::new(io::ErrorKind::InvalidData, list.display().to_string()))
            }
        })
        .collect()
}

/// Lists names before their files are made, so that no stop leaves a file unlisted.
fn own<'a>(dir: &Path, names: impl IntoIterator<Item = &'a str>) -> io::Result<()> {
    let known = owned(dir)?;
    let mut lines = String::new();
    for name in names {
        if !known.contains(name) {
            lines.push_str(name);
            lines.push('\n');
        }
    }
    if lines.is_empty() {
        return Ok(());
    }
    let mut file = fs::OpenOptions::new()
        .read(true).write(true).create(true).truncate(false).open(dir.join(OWNED))?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    let whole = text.iter().rposition(|&b| b == b'\n').map_or(0, |at| at as u64 + 1);
    file.set_len(whole)?;
    file.seek(SeekFrom::Start(whole))?;
    file.write_all(lines.as_bytes())?;
    file.sync_all()
}

/// A record, or the start of one that a stop cut short.
fn record_text(text: &str) -> bool {
    let text = text.trim_end_matches('\0');
    let mut lines = text.lines();
    let version = lines.next().unwrap_or_default();
    let sum = lines.next().unwrap_or_default();
    let whole_sum = text.matches('\n').count() > 1;
    text.is_empty()
        || (version.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())
            && version.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
            && (sum.len() == 64 || (sum.len() < 64 && !whole_sum))
            && sum.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The files updates made in the folder: the listed ones, and those known by the record or as
/// one, as versions without the list left them.
fn update_files(dir: &Path, record: Option<&str>) -> io::Result<BTreeSet<String>> {
    let mut names = owned(dir)?;
    let next = dir.join(NEXT_PENDING);
    if plain_file(&next).unwrap_or(false) && fs::read_to_string(&next).is_ok_and(|text| record_text(&text)) {
        names.insert(NEXT_PENDING.into());
    }
    let mut lines = record.unwrap_or_default().lines().skip(1);
    let Some(app_sum) = lines.next() else { return Ok(names) };
    let mcp_sum = lines.next().filter(|sum| !sum.is_empty());
    let mut found = vec![backup_for(dir, lines.next(), APP_PREFIX)];
    if matches_sum(&dir.join(NEW), app_sum).unwrap_or(false) {
        names.insert(NEW.into());
    }
    if let Some(mcp_sum) = mcp_sum {
        found.push(backup_for(dir, lines.next(), MCP_PREFIX));
        if matches_sum(&dir.join(NEW_MCP), mcp_sum).unwrap_or(false) {
            names.insert(NEW_MCP.into());
        }
    }
    for path in found.into_iter().filter_map(|found| found.ok().flatten()) {
        names.extend(path.file_name().map(|name| name.to_string_lossy().into_owned()));
    }
    Ok(names)
}

/// Removes the update's files; `app` and `mcp` say whether that program's backups may go. What
/// stays, such as a backup that still runs, stays listed for the next start.
fn clear_staging(dir: &Path, names: BTreeSet<String>, app: bool, mcp: bool) {
    let mut left = BTreeSet::new();
    for name in names {
        let path = dir.join(&name);
        let kept = (!app && backup_name(&name, APP_PREFIX)) || (!mcp && backup_name(&name, MCP_PREFIX));
        match plain_file(&path) {
            Ok(false) => {}
            // A folder or a link took the name since.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
            Ok(true) if !kept && fs::remove_file(&path).is_ok() => {}
            _ => {
                left.insert(name);
            }
        }
    }
    let _ = if left.is_empty() { remove_plain(&dir.join(OWNED)) } else { list_only(dir, &left) };
}

/// Makes the list name these files alone. Whole or not at all: a file missing from the list would
/// stay for good, and so the staged list is listed as well until it takes the list's place.
fn list_only(dir: &Path, names: &BTreeSet<String>) -> io::Result<()> {
    let next = dir.join(NEXT_PENDING);
    if owned(dir)? == *names || plain_file(&next)? {
        return Ok(());
    }
    own(dir, [NEXT_PENDING])?;
    let text: String = names.iter().map(|name| format!("{name}\n")).collect();
    write_staged(&next, text.as_bytes())?;
    let result = fs::rename(&next, dir.join(OWNED));
    if result.is_err() {
        let _ = remove_plain(&next);
    }
    result
}

// The lock lives in the shared staging directory, independent of the data
// directory and the app name. A waiter may have opened a retiring lock file,
// so check the name again after taking the lock.
struct UpdateLock {
    file: Option<fs::File>,
    path: PathBuf,
}

impl UpdateLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        use crate::treeops::{file_identity_from_file, path_identity, try_lock_exclusive};

        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = dir.join("update.lock");
        plain_file(&path)?;
        let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        if !try_lock_exclusive(&file)
            || !file_identity_from_file(&file).is_some_and(|id| path_identity(&path) == Some(id))
        {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(Self { file: Some(file), path })
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        // Unlink while still locked. No staging operations after this point.
        // The lock is an empty file; one with contents is somebody else's.
        if self.file.as_ref().is_some_and(|file| file.metadata().is_ok_and(|meta| meta.len() == 0)) {
            let _ = fs::remove_file(&self.path);
        }
        drop(self.file.take());
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}

fn app_name(exe: &Path) -> io::Result<&str> {
    exe.file_name().and_then(|name| name.to_str())
        .filter(|name| !name.contains(['\r', '\n']))
        .ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

// The same name, or on Windows another spelling of it. A folder there can
// tell case apart and hold both, so the spellings must name one file.
fn same_app(recorded: &str, exe: &Path) -> io::Result<bool> {
    use crate::treeops::path_identity;

    let current = app_name(exe)?;
    Ok(recorded == current
        || (cfg!(windows)
            && recorded.eq_ignore_ascii_case(current)
            && path_identity(exe)
                .is_some_and(|id| path_identity(&exe.with_file_name(recorded)) == Some(id))))
}

// The staging directory fixes the parent. Compare the leaf only. Older
// records have no sixth line.
fn pending_for(dir: &Path, exe: &Path) -> io::Result<Option<String>> {
    if dir.parent() != exe.parent() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = dir.join(PENDING);
    if !plain_file(&path)? {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    if let Some(name) = text.lines().nth(5)
        && !same_app(name, exe)?
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            crate::tf!("此文件夹有未完成的更新，请先启动 {name} 或安装到其他文件夹", name => name),
        ));
    }
    Ok(Some(text))
}

/// Check before downloading. Installation checks again under the lock.
pub fn check_update_target(dir: &Path, exe: &Path) -> io::Result<()> {
    if dir.try_exists()? {
        let _lock = UpdateLock::acquire(dir)?;
        let _ = pending_for(dir, exe)?;
    }
    Ok(())
}

/// Puts `program` (and optional `mcp` companion executable for release
/// `version`, already checked against its published sum) in place of `exe`
/// (and `MCP_EXE_NAME` beside it), through `dir` beside it. Any program that
/// was running stays in `dir` until `settle` after the next start.
pub fn install(
    dir: &Path,
    exe: &Path,
    program: &[u8],
    mcp: Option<&[u8]>,
    version: &str,
) -> io::Result<()> {
    install_with(dir, exe, program, mcp, version, |from, to| fs::hard_link(from, to), |from, to| fs::rename(from, to))
}

// When overwriting a blocked companion rollback, keep the rollback target
// paired with the old app on disk instead of the unpaired file left half way.
fn carried_mcp_backup<'a>(
    dir: &Path,
    exe: &Path,
    mcp_exe: &Path,
    mcp_existed: bool,
    record: &'a str,
) -> io::Result<Option<&'a str>> {
    let mut lines = record.lines();
    let (_, Some(prev_app_sum), Some(prev_mcp_sum), _, Some(prev_backup)) = (
        lines.next(),
        lines.next(),
        lines.next().filter(|s| !s.is_empty()),
        lines.next(),
        lines.next(),
    ) else {
        return Ok(None);
    };
    let app_is_prev = matches_sum(exe, prev_app_sum)?;
    let mcp_is_prev = mcp_existed && matches_sum(mcp_exe, prev_mcp_sum)?;
    if prev_backup == "added" {
        if !app_is_prev && (!mcp_existed || mcp_is_prev) {
            return Ok(Some("added"));
        }
    } else if backup_name(prev_backup, MCP_PREFIX)
        && plain_file(&dir.join(prev_backup))?
        && ((!app_is_prev && mcp_is_prev) || !mcp_existed)
    {
        return Ok(Some(prev_backup));
    }
    Ok(None)
}

/// Puts `staged` at `target` and keeps the old file as `backup`. A second name for the old file
/// lets one replacing rename do it, so the path is never empty. Where the disk has no links or
/// Windows refuses the replace, the old file moves aside first; a stop between those two renames
/// leaves the path empty until `settle`. `moved` says whether the backup has to come back.
fn swap(
    staged: &Path,
    target: &Path,
    backup: &Path,
    prefix: &str,
    link: &impl Fn(&Path, &Path) -> io::Result<()>,
    rename: &impl Fn(&Path, &Path) -> io::Result<()>,
    moved: &mut bool,
) -> io::Result<()> {
    let mut aside = backup.to_path_buf();
    if link(target, backup).is_ok() {
        if rename(staged, target).is_ok() {
            *moved = true;
            return Ok(());
        }
        // A rename onto another name of the same file may do nothing.
        let dir = backup.parent().unwrap();
        aside = previous_path(dir, prefix)?;
        own(dir, aside.file_name().and_then(|name| name.to_str()))?;
    }
    rename(target, &aside)?;
    *moved = true;
    rename(staged, target)
}

fn install_with(
    dir: &Path,
    exe: &Path,
    program: &[u8],
    mcp: Option<&[u8]>,
    version: &str,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = app_name(exe)?;
    let mcp_exe = exe.with_file_name(MCP_EXE_NAME);
    fs::create_dir_all(dir)?;
    let _lock = UpdateLock::acquire(dir)?;
    let mcp_existed = plain_file(&mcp_exe)?;
    if !plain_file(exe)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    // Old installers leave an uninstaller that removes only the main app.
    // Only full setup may introduce a companion in an installed copy.
    let mcp = if !mcp_existed && plain_file(&exe.with_file_name(crate::data_dir::UNINSTALLER))? {
        None
    } else {
        mcp
    };
    let previous = pending_for(dir, exe)?;
    let new = dir.join(NEW);
    let mcp_new = dir.join(NEW_MCP);
    if let Some(record) = &previous {
        // Only a replacement pair can supersede a blocked companion rollback.
        // Leave unnamed records to the legacy startup repair.
        if record.lines().nth(5).is_none()
            || (mcp.is_none() && record.lines().nth(2).is_some_and(|sum| !sum.is_empty()))
        {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    let mut files = update_files(dir, previous.as_deref())?;
    for name in [NEW, NEW_MCP, NEXT_PENDING] {
        let path = dir.join(name);
        if plain_file(&path)? && !files.contains(name) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, path.display().to_string()));
        }
        remove_plain(&path)?;
        files.insert(name.into());
    }
    let old = previous_path(dir, APP_PREFIX)?;
    let mcp_old = if mcp.is_some() && mcp_existed {
        Some(previous_path(dir, MCP_PREFIX)?)
    } else {
        None
    };
    let carried_backup = match (&previous, mcp) {
        (Some(record), Some(_)) => carried_mcp_backup(dir, exe, &mcp_exe, mcp_existed, record)?,
        _ => None,
    };
    // Keep the original fields in order for older versions.
    let mcp_backup = match (carried_backup, &mcp_old) {
        (Some(name), _) => name.into(),
        (None, Some(path)) => path.file_name().unwrap().to_string_lossy(),
        (None, None) if mcp.is_some() => "added".into(),
        (None, None) => "unchanged".into(),
    };
    let app_sum = sha256_hex(program);
    let mcp_sum = mcp.map(sha256_hex).unwrap_or_default();
    // A retry may replace the original companion, never a different install.
    let old_mcp_sum = if mcp_old.is_some() {
        sha256_hex(&fs::read(&mcp_exe)?)
    } else {
        String::new()
    };
    let old_app_sum = if mcp_old.is_some() { sha256_hex(&fs::read(exe)?) } else { String::new() };
    let pending = format!(
        "{version}\n{app_sum}\n{mcp_sum}\n{}\n{mcp_backup}\n{name}\n{old_mcp_sum}\n{old_app_sum}\n",
        old.file_name().unwrap().to_string_lossy(),
    );
    files.extend(
        [Some(&old), mcp_old.as_ref()].into_iter().flatten()
            .filter_map(|path| Some(path.file_name()?.to_str()?.to_string())),
    );
    let mut recorded = false;
    let mut app_moved = false;
    let mut mcp_moved = false;
    let mut mcp_added = false;
    let result = (|| {
        own(dir, files.iter().map(String::as_str))?;
        write_staged(&new, program)?;
        if let Some(bytes) = mcp {
            write_staged(&mcp_new, bytes)?;
        }
        publish_pending(dir, &pending)?;
        recorded = true;
        // Recheck after the potentially long writes, before moving either file.
        if plain_file(&mcp_exe)? != mcp_existed || plain_file(&old)? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if mcp.is_some() {
            if let Some(backup) = &mcp_old {
                if plain_file(backup)? {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                swap(&mcp_new, &mcp_exe, backup, MCP_PREFIX, &link, &rename, &mut mcp_moved)?;
            } else {
                rename(&mcp_new, &mcp_exe)?;
                mcp_added = true;
            }
        }
        if !plain_file(exe)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        swap(&new, exe, &old, APP_PREFIX, &link, &rename, &mut app_moved)
    })();
    let Err(error) = result else { return Ok(()) };

    // Two releases can have the same app bytes. Keep a verified companion
    // in place, or leave its staged file for startup if it was busy.
    // A file that cannot be read must not keep the old pair from going back.
    let holds = |path: &Path, sum: &str| matches_sum(path, sum).unwrap_or(false);
    if recorded && mcp.is_some() && holds(exe, &app_sum) {
        if holds(&mcp_exe, &mcp_sum) {
            return Ok(());
        }
        if holds(&mcp_new, &mcp_sum) {
            return Err(error);
        }
    }

    // Put the app back first. Attempt both repairs even if the first fails.
    let mut notes = Vec::new();
    if app_moved && let Err(back) = restore(&old, exe, &rename) {
        notes.push(format!("{back}: {}", old.display()));
    }
    if mcp_moved && let Some(backup) = &mcp_old
        && let Err(back) = restore(backup, &mcp_exe, &rename)
    {
        notes.push(format!("{back}: {}", backup.display()));
    }
    if mcp_added && let Err(back) = remove_plain(&mcp_exe) {
        notes.push(format!("{back}: {}", mcp_exe.display()));
    }
    if !notes.is_empty() {
        return Err(io::Error::new(error.kind(), format!("{error}; {}", notes.join("; "))));
    }
    if recorded {
        if let Some(record) = &previous {
            publish_pending(dir, record)?;
        } else {
            remove_plain(&dir.join(PENDING))?;
        }
    }
    // Second names of programs that are at their paths again.
    let _ = remove_plain(&old);
    if let Some(backup) = &mcp_old {
        let _ = remove_plain(backup);
    }
    // The earlier record still needs its backups.
    let done = previous.is_none();
    if let Ok(names) = owned(dir) {
        clear_staging(dir, names, done, done && plain_file(&mcp_exe).unwrap_or(false));
    }
    Err(error)
}

// Older records lack names. Never guess between multiple leftover backups.
fn backup_for(dir: &Path, name: Option<&str>, prefix: &str) -> io::Result<Option<PathBuf>> {
    if let Some(name) = name {
        if !backup_name(name, prefix) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let path = dir.join(name);
        return Ok(plain_file(&path)?.then_some(path));
    }
    let mut found = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if backup_name(&entry.file_name().to_string_lossy(), prefix) && plain_file(&entry.path())? {
            if found.is_some() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            found = Some(entry.path());
        }
    }
    Ok(found)
}

fn matches_sum(path: &Path, sum: &str) -> io::Result<bool> {
    Ok(plain_file(path)? && sha256_hex(&fs::read(path)?) == sum)
}

/// A program at its path, compared with the sums in the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    New,
    /// The one the update found there.
    Old,
    Other,
    Missing,
}

/// The companion's way back named by the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backup {
    /// There was no companion: the way back is to remove it.
    Added,
    Differs,
    /// Same bytes as the companion at its path.
    InPlace,
    Gone,
    /// Several candidates, a name no update makes, or a companion that cannot be read.
    Unclear,
}

/// What a start finds of the update in the record.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// At its path, or in its backup when the path is empty; `Missing` in neither.
    app: Program,
    app_moved: bool,
    /// Whether the update brought a companion.
    mcp_expected: bool,
    mcp: Program,
    /// The whole new companion still waits in the staging folder.
    mcp_staged: bool,
    mcp_backup: Backup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpStep {
    Keep,
    Finish,
    PutBack,
    Remove,
    /// Not to be told now: the record stays for a later start.
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Repair {
    app_back: bool,
    mcp: McpStep,
}

/// How to end with two programs of one version. The app decides: the new one
/// gets its companion, any other gets the old companion back. `None` when there
/// is no app to start with.
fn repair_for(seen: &Seen) -> Option<Repair> {
    if seen.app == Program::Missing {
        return None;
    }
    let app_new = seen.app == Program::New;
    // This update's companion, or the one it found: an earlier update that was not
    // undone left that one when the backup is the earlier update's. It is undone only
    // beside the app this update found: a full setup of the earlier version since then
    // brings the same companion with its own app. Any other program at this path was
    // put there since then and stays.
    let ours = !app_new
        && (seen.mcp == Program::New || (seen.mcp == Program::Old && seen.app == Program::Old));
    let missing = seen.mcp == Program::Missing;
    let mcp = if !seen.mcp_expected {
        McpStep::Keep
    } else if app_new && seen.mcp_staged {
        // Only finish over the old companion, never a later replacement.
        if missing || seen.mcp == Program::Old { McpStep::Finish } else { McpStep::Keep }
    } else {
        match seen.mcp_backup {
            Backup::Added if ours => McpStep::Remove,
            Backup::Differs if missing || ours => McpStep::PutBack,
            Backup::Unclear if missing || ours => McpStep::Wait,
            _ => McpStep::Keep,
        }
    };
    Some(Repair { app_back: seen.app_moved, mcp })
}

fn program_at(path: &Path, new_sum: &str, old_sum: Option<&str>) -> io::Result<Program> {
    if !plain_file(path)? {
        return Ok(Program::Missing);
    }
    let sum = sha256_hex(&fs::read(path)?);
    Ok(if sum == new_sum {
        Program::New
    } else if old_sum == Some(sum.as_str()) {
        Program::Old
    } else {
        Program::Other
    })
}

/// At start, repair an interrupted swap before discarding its record.
/// A failed repair leaves pending and the remaining backups for a retry.
pub fn settle(dir: &Path, exe: &Path) -> Option<Settled> {
    settle_with(dir, exe, |from, to| fs::rename(from, to))
}

fn settle_with(
    dir: &Path,
    exe: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Option<Settled> {
    let _lock = UpdateLock::acquire(dir).ok()?;
    let mcp = exe.with_file_name(MCP_EXE_NAME);
    let pending = dir.join(PENDING);
    let clear = |names: io::Result<BTreeSet<String>>, added: bool| {
        if let Ok(names) = names {
            clear_staging(
                dir,
                names,
                plain_file(exe).unwrap_or(false),
                plain_file(&mcp).unwrap_or(false) || added,
            );
        }
    };
    let Some(text) = pending_for(dir, exe).ok()? else {
        clear(update_files(dir, None), false);
        return None;
    };
    if !record_text(&text) {
        return None;
    }
    let mut lines = text.lines();
    let (Some(version), Some(sum)) = (lines.next(), lines.next().filter(|sum| sum.len() == 64)) else {
        // Cut off while the record was written, so before the first rename.
        fs::remove_file(&pending).ok()?;
        clear(update_files(dir, None), false);
        return None;
    };
    let mcp_sum = lines.next().filter(|line| !line.is_empty());
    let app_backup = lines.next();
    let mcp_backup = lines.next();
    let named = lines.next().is_some();
    let old_mcp_sum = lines.next().filter(|sum| !sum.is_empty());
    let old_app_sum = lines.next().filter(|sum| !sum.is_empty());

    let files = update_files(dir, Some(&text));
    let app_moved = !plain_file(exe).ok()?;
    let app_old = if app_moved { backup_for(dir, app_backup, APP_PREFIX).ok()? } else { None };
    let app = program_at(app_old.as_deref().unwrap_or(exe), sum, old_app_sum).ok()?;
    let staged = dir.join(NEW_MCP);
    let mut mcp_old = None;
    let companion = |expected: &str| -> io::Result<(Program, bool, Backup)> {
        let at_path = program_at(&mcp, expected, old_mcp_sum)?;
        let waiting = named && matches_sum(&staged, expected)?;
        if mcp_backup == Some("added") {
            return Ok((at_path, waiting, Backup::Added));
        }
        mcp_old = match backup_for(dir, mcp_backup, MCP_PREFIX) {
            Ok(old) => old,
            Err(_) => return Ok((at_path, waiting, Backup::Unclear)),
        };
        let backup = match &mcp_old {
            None => Backup::Gone,
            Some(old) if app != Program::New && at_path != Program::Missing
                && matches_sum(&mcp, &sha256_hex(&fs::read(old)?))? => Backup::InPlace,
            Some(_) => Backup::Differs,
        };
        Ok((at_path, waiting, backup))
    };
    let (at_path, mcp_staged, mcp_backup_state) = match mcp_sum.map(companion) {
        Some(Ok(state)) => state,
        Some(Err(_)) => (Program::Missing, false, Backup::Unclear),
        None => (Program::Missing, false, Backup::Gone),
    };
    let repair = repair_for(&Seen {
        app,
        app_moved,
        mcp_expected: mcp_sum.is_some(),
        mcp: at_path,
        mcp_staged,
        mcp_backup: mcp_backup_state,
    })?;
    if repair.app_back {
        restore(&app_old?, exe, &rename).ok()?;
    }
    match repair.mcp {
        McpStep::Keep => {}
        McpStep::Finish => restore(&staged, &mcp, &rename).ok()?,
        McpStep::PutBack => restore(&mcp_old?, &mcp, &rename).ok()?,
        McpStep::Remove => remove_plain(&mcp).ok()?,
        McpStep::Wait => return None,
    }
    let mcp_ok = match mcp_sum {
        Some(expected) => matches_sum(&mcp, expected).ok()?,
        None => true,
    };
    // First the files, whose names an older version left in the record alone.
    clear(files, mcp_backup == Some("added"));
    fs::remove_file(pending).ok()?;
    Some(Settled { version: version.to_string(), updated: app == Program::New && mcp_ok })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let name = format!("selfupdate-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("app.exe"), b"old program").unwrap();
            Self(path)
        }
        fn exe(&self) -> PathBuf {
            self.0.join("app.exe")
        }
        fn mcp(&self) -> PathBuf {
            self.0.join(MCP_EXE_NAME)
        }
        fn dir(&self) -> PathBuf {
            self.0.join("app-update")
        }
        /// Names in the staging folder.
        fn left(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.dir()).unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn no_link(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[test]
    fn install_swaps_and_the_next_start_reports_and_clears() {
        let f = Fixture::new();
        install(&f.dir(), &f.exe(), b"new program", None, "1.2.3").unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
        let kept = fs::read_dir(f.dir()).unwrap().filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with("previous-")).unwrap();
        assert_eq!(fs::read(kept.path()).unwrap(), b"old program");
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
        assert!(!f.dir().exists());
        assert_eq!(settle(&f.dir(), &f.exe()), None);
    }

    #[test]
    fn settle_says_when_another_program_is_running() {
        let f = Fixture::new();
        install(&f.dir(), &f.exe(), b"new program", None, "1.2.3").unwrap();
        fs::write(f.exe(), b"something else").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: false }));
        // A folder without a pending update (cut short) is cleared silently.
        fs::create_dir_all(f.dir()).unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!f.dir().exists());
    }

    #[test]
    fn a_failed_swap_puts_the_program_back() {
        let f = Fixture::new();
        // The new program cannot take the name: the running one goes back.
        let calls = std::cell::Cell::new(0);
        let second_fails = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 { Err(io::Error::other("in use")) } else { fs::rename(from, to) }
        };
        assert!(install_with(&f.dir(), &f.exe(), b"new program", None, "1.2.3", no_link, second_fails).is_err());
        assert_eq!(calls.get(), 3);
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
        assert!(!f.dir().exists());
        // The program missing from its path: nothing is moved, the folder goes.
        assert!(install(&f.dir(), &f.0.join("missing.exe"), b"new program", None, "1.2.3").is_err());
        assert!(!f.dir().exists());
        // Neither step can be undone: the error says where the program is.
        let only_first = |from: &Path, to: &Path| {
            if from == f.exe() { fs::rename(from, to) } else { Err(io::Error::other("in use")) }
        };
        let error = install_with(&f.dir(), &f.exe(), b"new program", None, "1.2.3", no_link, only_first).unwrap_err();
        assert!(error.to_string().contains("previous-"));
        assert!(f.dir().exists());
    }

    #[test]
    fn install_swaps_both_programs_and_settle_checks_both() {
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3").unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        let pid = std::process::id();
        assert_eq!(fs::read(f.dir().join(format!("previous-{pid}.exe"))).unwrap(), b"old program");
        assert_eq!(fs::read(f.dir().join(format!("previous-mcp-{pid}.exe"))).unwrap(), b"old mcp");
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
        assert!(!f.dir().exists());
        assert_eq!(settle(&f.dir(), &f.exe()), None);

        // Only marklore-mcp.exe differs -> not landed.
        install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp 2"), "1.2.4").unwrap();
        fs::write(f.mcp(), b"stale mcp").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.4".into(), updated: false }));
        assert!(!f.dir().exists());

        // marklore-mcp.exe missing -> not landed.
        install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp 3"), "1.2.5").unwrap();
        fs::remove_file(f.mcp()).unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.5".into(), updated: false }));
        assert!(!f.dir().exists());
        assert_eq!(fs::read(f.mcp()).unwrap(), b"stale mcp");

        // Only the app differs -> not landed.
        install(&f.dir(), &f.exe(), b"new program 4", Some(b"new mcp 4"), "1.2.6").unwrap();
        fs::write(f.exe(), b"stale app").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.6".into(), updated: false }));
        assert_eq!(fs::read(f.mcp()).unwrap(), b"stale mcp");
        assert!(!f.dir().exists());
    }

    #[test]
    fn only_full_setup_can_add_the_companion_beside_an_uninstaller() {
        let f = Fixture::new();
        fs::write(f.0.join(crate::data_dir::UNINSTALLER), b"uninstaller").unwrap();
        for version in ["1.2.3", "1.2.4"] {
            install(&f.dir(), &f.exe(), version.as_bytes(), Some(b"new mcp"), version).unwrap();
            assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
            assert_eq!(fs::read(f.exe()).unwrap(), version.as_bytes());
            assert!(!f.mcp().exists());
        }
        fs::write(f.mcp(), b"installed mcp").unwrap();
        install(&f.dir(), &f.exe(), b"next", Some(b"next mcp"), "1.2.5").unwrap();
        assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"next mcp");
    }

    #[test]
    fn install_adds_missing_mcp_and_leaves_existing_mcp_when_absent_from_update() {
        let f = Fixture::new();
        assert!(!f.mcp().exists());
        install(&f.dir(), &f.exe(), b"new program", Some(b"added mcp"), "1.2.3").unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"added mcp");
        let names: Vec<_> = fs::read_dir(f.dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n.starts_with("previous-") && !n.starts_with("previous-mcp-")));
        assert!(!names.iter().any(|n| n.starts_with("previous-mcp-")));
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));

        // Updating without marklore-mcp.exe leaves the existing one alone.
        install(&f.dir(), &f.exe(), b"newer program", None, "1.2.4").unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"newer program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"added mcp");
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.4".into(), updated: true }));
    }

    #[test]
    fn each_failed_rename_restores_both_programs_or_names_stranded_backups() {
        // Both exist: each of the 4 renames failing restores both and clears dir.
        for fail_at in 1..=4 {
            let f = Fixture::new();
            fs::write(f.mcp(), b"old mcp").unwrap();
            let calls = std::cell::Cell::new(0);
            let fail_step = |from: &Path, to: &Path| {
                calls.set(calls.get() + 1);
                if calls.get() == fail_at {
                    Err(io::Error::other("in use"))
                } else {
                    fs::rename(from, to)
                }
            };
            assert!(
                install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", no_link, fail_step).is_err(),
                "expected failure at rename {fail_at}"
            );
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program", "app at fail_at={fail_at}");
            assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp", "mcp at fail_at={fail_at}");
            assert!(!f.dir().exists(), "dir kept at fail_at={fail_at}");
        }

        // Companion absent (being added): each of the 3 renames failing restores app and leaves companion absent.
        for fail_at in 1..=3 {
            let f = Fixture::new();
            let calls = std::cell::Cell::new(0);
            let fail_step = |from: &Path, to: &Path| {
                calls.set(calls.get() + 1);
                if calls.get() == fail_at {
                    Err(io::Error::other("in use"))
                } else {
                    fs::rename(from, to)
                }
            };
            assert!(
                install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", no_link, fail_step).is_err(),
                "expected failure at add rename {fail_at}"
            );
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program", "app at add fail_at={fail_at}");
            assert!(!f.mcp().exists(), "mcp created at add fail_at={fail_at}");
            assert!(!f.dir().exists(), "dir kept at add fail_at={fail_at}");
        }

        // Companion cannot roll back: app is restored, error names previous-mcp-, dir is kept.
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        let calls = std::cell::Cell::new(0);
        let strand_mcp = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            let is_mcp_restore = from
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("previous-mcp-"));
            if calls.get() == 4 || is_mcp_restore {
                Err(io::Error::other("in use"))
            } else {
                fs::rename(from, to)
            }
        };
        let err = install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", no_link, strand_mcp).unwrap_err();
        assert!(err.to_string().contains("previous-mcp-"), "{err}");
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
        assert!(f.dir().exists());
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        assert!(!settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");

        // Neither can roll back: error names both backups and dir is kept.
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        let calls = std::cell::Cell::new(0);
        let strand_both = |from: &Path, to: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() >= 4 {
                Err(io::Error::other("in use"))
            } else {
                fs::rename(from, to)
            }
        };
        let err = install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", no_link, strand_both).unwrap_err();
        let msg = err.to_string();
        assert!(!f.exe().exists());
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        assert!(msg.contains(&format!("previous-{}.exe", std::process::id())), "{msg}");
        assert!(msg.contains(&format!("previous-mcp-{}.exe", std::process::id())), "{msg}");
        assert!(f.dir().exists());
        assert!(!settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
        assert!(!f.dir().exists());
    }

    // Unwind immediately after the rename so install_with cannot run rollback.
    fn stop_after(f: &Fixture, step: usize) {
        let stopped = std::panic::catch_unwind(|| {
            let calls = std::cell::Cell::new(0);
            install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", no_link, |from, to| {
                fs::rename(from, to)?;
                calls.set(calls.get() + 1);
                if calls.get() == step {
                    panic!("process exit");
                }
                Ok(())
            })
        });
        assert!(stopped.is_err(), "did not reach rename {step}");
    }

    #[test]
    fn each_interrupted_swap_recovers_the_pair_on_start() {
        for existed in [true, false] {
            let last = if existed { 4 } else { 3 };
            for step in 1..=last {
                let f = Fixture::new();
                if existed {
                    fs::write(f.mcp(), b"old mcp").unwrap();
                }
                stop_after(&f, step);
                if step < last - 1 {
                    assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
                } else if step == last - 1 {
                    assert!(!f.exe().exists());
                    // Start the previous app from its backup under its original name.
                    let old = f.dir().join(format!("previous-{}.exe", std::process::id()));
                    fs::rename(old, f.exe()).unwrap();
                }
                if existed && step == 1 {
                    assert!(!f.mcp().exists());
                } else {
                    assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
                }
                assert_eq!(settle(&f.dir(), &f.exe()).unwrap().updated, step == last);
                if step == last {
                    assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
                    assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
                } else {
                    assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
                    if existed {
                        assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
                    } else {
                        assert!(!f.mcp().exists());
                    }
                }
                assert!(!f.dir().exists());
            }
        }
    }

    #[test]
    fn with_links_no_stop_leaves_a_path_empty() {
        for existed in [true, false] {
            // Link and rename for each program, a missing companion is only renamed in.
            let last = if existed { 4 } else { 3 };
            for step in 1..=last {
                let f = Fixture::new();
                if existed {
                    fs::write(f.mcp(), b"old mcp").unwrap();
                }
                let empty = AtomicU32::new(0);
                let stopped = std::panic::catch_unwind(|| {
                    let calls = std::cell::Cell::new(0);
                    let done = || {
                        if !f.exe().is_file() || (existed && !f.mcp().is_file()) {
                            empty.fetch_add(1, Ordering::Relaxed);
                        }
                        calls.set(calls.get() + 1);
                        if calls.get() == step {
                            panic!("process exit");
                        }
                    };
                    install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", |from, to| {
                        fs::hard_link(from, to)?;
                        done();
                        Ok(())
                    }, |from, to| {
                        fs::rename(from, to)?;
                        done();
                        Ok(())
                    })
                });
                assert!(stopped.is_err(), "did not reach step {step}");
                assert_eq!(empty.load(Ordering::Relaxed), 0, "empty path up to step {step}");
                let landed = step == last;
                let app: &[u8] = if landed { b"new program" } else { b"old program" };
                assert_eq!(fs::read(f.exe()).unwrap(), app, "step {step}");
                assert_eq!(settle(&f.dir(), &f.exe()).unwrap().updated, landed);
                assert_eq!(fs::read(f.exe()).unwrap(), app, "step {step}");
                let mcp = if landed { Some(b"new mcp".to_vec()) } else { existed.then(|| b"old mcp".to_vec()) };
                assert_eq!(fs::read(f.mcp()).ok(), mcp, "step {step}");
                assert!(!f.dir().exists(), "step {step}");
            }
        }
    }

    #[test]
    fn a_refused_replace_moves_the_old_program_aside() {
        for lands in [true, false] {
            let f = Fixture::new();
            fs::write(f.mcp(), b"old mcp").unwrap();
            let refuse = |from: &Path, to: &Path| {
                let new_app = from.file_name().is_some_and(|name| name == NEW);
                if (from.starts_with(f.dir()) && to.exists() && from.file_name().is_some_and(|name| name == NEW || name == NEW_MCP))
                    || (new_app && !lands)
                {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    fs::rename(from, to)
                }
            };
            let result = install_with(
                &f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3",
                |from, to| fs::hard_link(from, to), refuse,
            );
            assert_eq!(result.is_ok(), lands);
            let expected: [&[u8]; 2] = if lands { [b"new program", b"new mcp"] } else { [b"old program", b"old mcp"] };
            assert_eq!([fs::read(f.exe()).unwrap(), fs::read(f.mcp()).unwrap()], expected);
            assert_eq!(settle(&f.dir(), &f.exe()).is_some_and(|settled| settled.updated), lands);
            assert_eq!([fs::read(f.exe()).unwrap(), fs::read(f.mcp()).unwrap()], expected);
            assert!(!f.dir().exists());
        }
    }

    #[test]
    fn every_stop_point_has_its_repair() {
        use super::Backup::{Added, Differs, Gone, InPlace, Unclear};
        use super::McpStep::{Finish, Keep, PutBack, Remove, Wait};
        use super::Program::{Missing, New, Old, Other};

        // App, whether its path is empty, companion, staged companion, its backup.
        let cases = [
            ("record written", Old, false, Old, true, Gone, Keep),
            ("companion linked", Old, false, Old, true, InPlace, Keep),
            ("companion moved aside", Old, false, Missing, true, Differs, PutBack),
            ("companion replaced", Old, false, New, false, Differs, PutBack),
            ("app moved aside", Old, true, New, false, Differs, PutBack),
            ("app replaced", New, false, New, false, Differs, Keep),
            ("companion to add, record written", Other, false, Missing, true, Added, Keep),
            ("companion added", Other, false, New, false, Added, Remove),
            ("companion added, app moved aside", Other, true, New, false, Added, Remove),
            ("companion added, app replaced", New, false, New, false, Added, Keep),
            ("same app, companion was busy", New, false, Old, true, Gone, Finish),
            ("same app, companion moved aside", New, false, Missing, true, Differs, Finish),
            ("new app, companion lost", New, false, Missing, false, Differs, PutBack),
            ("new app, another companion since", New, false, Other, true, Differs, Keep),
            ("another pair since", Other, false, Other, false, Differs, Keep),
            ("earlier update's companion beside another app", Other, false, Old, false, Differs, Keep),
            ("earlier update's companion, second update stopped", Old, false, Old, true, Differs, PutBack),
            ("companion to undo, backup unclear", Old, false, New, false, Unclear, Wait),
            ("app moved aside, backup unclear", Old, true, New, false, Unclear, Wait),
            ("nothing to undo, backup unclear", Other, false, Other, false, Unclear, Keep),
        ];
        for (stop, app, app_moved, mcp, mcp_staged, mcp_backup, step) in cases {
            let seen = Seen { app, app_moved, mcp_expected: true, mcp, mcp_staged, mcp_backup };
            assert_eq!(repair_for(&seen), Some(Repair { app_back: app_moved, mcp: step }), "{stop}");
            // No program at the path or in its backup: nothing may be decided.
            assert_eq!(repair_for(&Seen { app: Missing, ..seen }), None, "{stop}");
        }
        // An update without a companion leaves the one that is there.
        for (app, app_moved) in [(Other, false), (Other, true), (New, false)] {
            let seen = Seen { app, app_moved, mcp_expected: false, mcp: Missing, mcp_staged: false, mcp_backup: Gone };
            assert_eq!(repair_for(&seen), Some(Repair { app_back: app_moved, mcp: Keep }));
        }
    }

    #[cfg(windows)]
    const WAITING_PROGRAM: &str = "MARKLORE_TEST_WAITING_PROGRAM";

    // Started from a copy of this test program, it runs until its input closes.
    #[cfg(windows)]
    #[test]
    fn waiting_program() {
        if std::env::var_os(WAITING_PROGRAM).is_some() {
            println!("waiting");
            let _ = io::stdin().read_to_end(&mut Vec::new());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_running_pair_is_replaced_without_an_empty_path() {
        use std::process::{Command, Stdio};

        let f = Fixture::new();
        let this = std::env::current_exe().unwrap();
        let mut running = Vec::new();
        for exe in [f.exe(), f.mcp()] {
            fs::copy(&this, &exe).unwrap();
            let mut child = Command::new(&exe)
                .args(["--exact", "selfupdate::tests::waiting_program", "--nocapture"])
                .env(WAITING_PROGRAM, "1")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            // Its first output: the program is loaded and runs.
            child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
            running.push(child);
        }
        let empty = std::cell::Cell::new(false);
        let note = || empty.set(empty.get() || !f.exe().is_file() || !f.mcp().is_file());
        install_with(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3", |from, to| {
            let done = fs::hard_link(from, to);
            note();
            done
        }, |from, to| {
            let done = fs::rename(from, to);
            note();
            done
        }).unwrap();
        assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        for child in &mut running {
            assert!(child.try_wait().unwrap().is_none(), "the old programs still run");
        }
        for mut child in running {
            drop(child.stdin.take());
            child.wait().unwrap();
        }
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
        assert!(!f.dir().exists());
        assert!(!empty.get(), "Windows refused the replace, so a path was empty for a moment");
    }

    #[test]
    fn unnamed_five_line_record_still_selects_its_own_backup() {
        let f = Fixture::new();
        fs::create_dir(f.dir()).unwrap();
        fs::write(f.mcp(), b"new mcp").unwrap();
        fs::write(f.dir().join("previous-mcp-1.exe"), b"earlier").unwrap();
        fs::write(f.dir().join("previous-mcp-2.exe"), b"old mcp").unwrap();
        fs::write(f.dir().join(PENDING), format!(
            "1.2.3\n{}\n{}\nprevious-2.exe\nprevious-mcp-2.exe\n",
            sha256_hex(b"new program"), sha256_hex(b"new mcp")
        )).unwrap();
        assert!(!settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
        assert_eq!(f.left(), ["previous-mcp-1.exe"]);
    }

    #[test]
    fn a_matching_app_finishes_the_verified_companion_on_retry() {
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        stop_after(&f, 1);
        fs::rename(f.dir().join(NEW), f.exe()).unwrap();
        assert_eq!(settle_with(&f.dir(), &f.exe(), |_, _| Err(io::Error::other("busy"))), None);
        assert!(f.dir().join(PENDING).exists());
        assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        assert!(!f.dir().exists());
    }

    #[test]
    fn a_busy_original_companion_is_retried_only_while_it_is_still_ours() {
        for replaced in [false, true] {
            let f = Fixture::new();
            fs::write(f.mcp(), b"old mcp").unwrap();
            let busy = |_: &Path, _: &Path| Err(io::Error::other("busy"));
            assert!(install_with(&f.dir(), &f.exe(), b"old program", Some(b"new mcp"), "1.2.3", no_link, busy).is_err());
            assert_eq!(settle_with(&f.dir(), &f.exe(), busy), None);
            assert!(f.dir().join(PENDING).exists());
            if replaced {
                fs::write(f.mcp(), b"other install").unwrap();
            }
            assert_eq!(settle(&f.dir(), &f.exe()).unwrap().updated, !replaced);
            let expected: &[u8] = if replaced { b"other install" } else { b"new mcp" };
            assert_eq!(fs::read(f.mcp()).unwrap(), expected);
            assert!(!f.dir().exists());
        }
    }

    #[test]
    fn another_pair_can_replace_a_blocked_rollback() {
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        stop_after(&f, 2);
        let busy = |_: &Path, _: &Path| Err(io::Error::other("busy"));
        assert_eq!(settle_with(&f.dir(), &f.exe(), busy), None);
        let record = fs::read(f.dir().join(PENDING)).unwrap();
        assert!(install_with(&f.dir(), &f.exe(), b"next", Some(b"next mcp"), "1.2.4", no_link, busy).is_err());
        assert_eq!(fs::read(f.dir().join(PENDING)).unwrap(), record);
        install(&f.dir(), &f.exe(), b"next", Some(b"next mcp"), "1.2.4").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.4".into(), updated: true }));
        assert_eq!(fs::read(f.exe()).unwrap(), b"next");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"next mcp");
        assert!(!f.dir().exists());
    }

    #[test]
    fn only_the_named_app_can_settle_or_replace_its_update() {
        for existed in [false, true] {
            let f = Fixture::new();
            let other = f.0.join("other.exe");
            fs::write(&other, b"other").unwrap();
            if existed {
                fs::write(f.mcp(), b"old mcp").unwrap();
            }
            install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3").unwrap();
            let snapshot = || {
                fs::read_dir(f.dir()).unwrap().map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), fs::read(entry.path()).unwrap())
                }).collect::<std::collections::BTreeMap<_, _>>()
            };
            let before = snapshot();
            let elsewhere = Fixture::new();
            assert_eq!(settle(&f.dir(), &elsewhere.exe()), None);
            assert!(check_update_target(&f.dir(), &other).is_err());
            assert_eq!(settle(&f.dir(), &other), None);
            assert!(install(&f.dir(), &other, b"next", Some(b"next mcp"), "1.2.4").is_err());
            assert_eq!(snapshot(), before);
            assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
            assert_eq!(fs::read(&other).unwrap(), b"other");
            assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
        }
    }

    #[test]
    fn pending_owner_case_matches_only_on_windows() {
        let f = Fixture::new();
        let upper = f.0.join("APP.exe");
        install(&f.dir(), &f.exe(), b"new program", None, "1.2.3").unwrap();
        if cfg!(windows) {
            assert!(check_update_target(&f.dir(), &upper).is_ok());
            assert_eq!(settle(&f.dir(), &upper), Some(Settled { version: "1.2.3".into(), updated: true }));
            assert!(!f.dir().exists());
        } else {
            assert_eq!(
                check_update_target(&f.dir(), &upper).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(settle(&f.dir(), &upper), None);
            assert!(f.dir().join(PENDING).exists());
            assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
            assert!(!f.dir().exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_that_tells_case_apart_keeps_two_apps_apart() {
        let f = Fixture::new();
        let dir = f.0.join("cased");
        fs::create_dir(&dir).unwrap();
        let set = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"]).arg(&dir).arg("enable").output();
        let (lower, upper) = (dir.join("app.exe"), dir.join("APP.exe"));
        fs::write(&lower, b"old program").unwrap();
        fs::write(&upper, b"another program").unwrap();
        if fs::read(&lower).unwrap() == b"another program" {
            eprintln!("skipped: no case-sensitive folders here ({set:?})");
            return;
        }
        let update = dir.join("app-update");
        install(&update, &lower, b"new program", None, "1.2.3").unwrap();
        assert!(check_update_target(&update, &upper).is_err());
        assert_eq!(settle(&update, &upper), None);
        assert!(update.join(PENDING).exists());
        assert!(settle(&update, &lower).unwrap().updated);
        assert_eq!(fs::read(&upper).unwrap(), b"another program");
    }

    #[test]
    fn settle_clears_leftover_app_backup_without_companion() {
        let f = Fixture::new();
        assert!(!f.mcp().exists());

        fs::create_dir_all(f.dir()).unwrap();
        let app_backup = f.dir().join("previous-7.exe");
        fs::write(&app_backup, b"old program").unwrap();
        own(&f.dir(), ["previous-7.exe"]).unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!app_backup.exists());
        assert!(!f.dir().exists());

        fs::create_dir_all(f.dir()).unwrap();
        own(&f.dir(), ["previous-7.exe", "previous-mcp-7.exe"]).unwrap();
        let mcp_backup = f.dir().join("previous-mcp-7.exe");
        fs::write(&app_backup, b"old program").unwrap();
        fs::write(&mcp_backup, b"old mcp").unwrap();
        fs::write(f.dir().join(PENDING), "1.2.3\n").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!app_backup.exists());
        assert!(!f.dir().join(PENDING).exists());
        assert_eq!(fs::read(&mcp_backup).unwrap(), b"old mcp");
    }

    #[test]
    fn replacing_a_blocked_rollback_keeps_the_original_companion_backup() {
        // The second update ends before its first, second or third rename.
        for (existed, renames) in [(true, 0), (true, 1), (true, 2), (false, 0), (false, 1), (false, 2)] {
            let f = Fixture::new();
            if existed {
                fs::write(f.mcp(), b"old mcp").unwrap();
            }
            stop_after(&f, if existed { 2 } else { 1 });
            let stopped = std::panic::catch_unwind(|| {
                let calls = std::cell::Cell::new(0);
                install_with(&f.dir(), &f.exe(), b"next app", Some(b"next mcp"), "1.2.4", no_link, |from, to| {
                    if calls.get() == renames {
                        panic!("process exit");
                    }
                    calls.set(calls.get() + 1);
                    fs::rename(from, to)
                })
            });
            assert!(stopped.is_err(), "ended before rename {renames}");
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
            let left = [Some(b"new mcp".to_vec()), None, Some(b"next mcp".to_vec())];
            assert_eq!(fs::read(f.mcp()).ok(), left[renames]);
            assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.4".into(), updated: false }));
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
            if existed {
                assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
            } else {
                assert!(!f.mcp().exists());
            }
            assert!(!f.dir().exists());
        }
    }

    #[test]
    fn a_full_setup_after_an_interrupted_second_update_stays() {
        for existed in [true, false] {
            let f = Fixture::new();
            if existed {
                fs::write(f.mcp(), b"old mcp").unwrap();
            }
            stop_after(&f, if existed { 2 } else { 1 });
            let stopped = std::panic::catch_unwind(|| {
                install_with(&f.dir(), &f.exe(), b"next app", Some(b"next mcp"), "1.2.4", no_link, |_, _| {
                    panic!("process exit")
                })
            });
            assert!(stopped.is_err());
            // The first update's version, installed in full.
            fs::write(f.exe(), b"new program").unwrap();
            fs::write(f.mcp(), b"new mcp").unwrap();
            assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.4".into(), updated: false }));
            assert_eq!(fs::read(f.exe()).unwrap(), b"new program");
            assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
            assert!(!f.dir().exists());
        }
    }

    #[test]
    fn names_without_a_readable_identity_are_not_one_app() {
        let f = Fixture::new();
        let missing = f.0.join("Missing.exe");
        assert!(same_app("Missing.exe", &missing).unwrap());
        assert!(!same_app("MISSING.exe", &missing).unwrap());
    }

    #[test]
    fn install_and_recovery_take_the_same_lock() {
        let f = Fixture::new();
        fs::create_dir(f.dir()).unwrap();
        let lock = UpdateLock::acquire(&f.dir()).unwrap();
        assert!(install(&f.dir(), &f.exe(), b"new", None, "1.2.3").is_err());
        own(&f.dir(), [NEW]).unwrap();
        fs::write(f.dir().join(NEW), b"writing").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert_eq!(fs::read(f.dir().join(NEW)).unwrap(), b"writing");
        drop(lock);
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!f.dir().exists());
    }

    #[test]
    fn failed_restore_keeps_the_correct_backup_and_retries() {
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        fs::create_dir(f.dir()).unwrap();
        let first = f.dir().join(format!("previous-mcp-{}.exe", std::process::id()));
        fs::write(&first, b"earlier mcp").unwrap();
        stop_after(&f, 2);
        let pending = f.dir().join(PENDING);
        let record = fs::read(&pending).unwrap();
        assert_eq!(settle_with(&f.dir(), &f.exe(), |_, _| Err(io::Error::other("busy"))), None);
        assert_eq!(fs::read(&pending).unwrap(), record);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"new mcp");
        assert!(install(&f.dir(), &f.exe(), b"other", None, "1.2.4").is_err());
        assert_eq!(fs::read(first).unwrap(), b"earlier mcp");
        assert!(!settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
        // Nothing told that the earlier file came from an update.
        assert_eq!(f.left(), [format!("previous-mcp-{}.exe", std::process::id())]);
    }

    #[test]
    fn update_never_moves_a_user_folder_or_clears_it_as_a_backup() {
        let f = Fixture::new();
        fs::create_dir(f.mcp()).unwrap();
        let note = f.mcp().join("keep.md");
        fs::write(&note, b"keep").unwrap();
        assert!(install_with(&f.dir(), &f.exe(), b"new", Some(b"mcp"), "1.2.3", no_link, |_, _| {
            panic!("unexpected rename")
        }).is_err());
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
        assert_eq!(fs::read(note).unwrap(), b"keep");
        assert!(!f.dir().exists());

        let f = Fixture::new();
        let backup = f.dir().join("previous-mcp-7.exe");
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("keep.md"), b"keep").unwrap();
        let old = f.dir().join("previous-mcp-8.exe");
        fs::write(&old, b"old mcp").unwrap();
        own(&f.dir(), ["previous-mcp-7.exe", "previous-mcp-8.exe"]).unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert_eq!(fs::read(&old).unwrap(), b"old mcp");
        fs::write(f.mcp(), b"mcp").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!old.exists());
        assert_eq!(fs::read(backup.join("keep.md")).unwrap(), b"keep");
    }

    #[test]
    fn files_of_others_in_the_folder_stay() {
        let f = Fixture::new();
        fs::write(f.mcp(), b"old mcp").unwrap();
        fs::create_dir(f.dir()).unwrap();
        let theirs = [NEW, NEW_MCP, NEXT_PENDING, "previous-3.exe", "previous-mcp-4.exe", "update.lock"];
        for name in theirs {
            fs::write(f.dir().join(name), format!("their {name}")).unwrap();
        }
        let check = |names: &[&str]| {
            for name in names {
                assert_eq!(fs::read_to_string(f.dir().join(name)).unwrap(), format!("their {name}"));
            }
            assert_eq!(f.left().len(), names.len(), "{:?}", f.left());
        };
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        check(&theirs);
        // A name the update needs is taken: it does not start.
        for name in &theirs[..3] {
            let error = install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
            assert_eq!(fs::read(f.mcp()).unwrap(), b"old mcp");
            check(&theirs[theirs.iter().position(|n| n == name).unwrap()..]);
            fs::remove_file(f.dir().join(name)).unwrap();
        }
        install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3").unwrap();
        assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
        check(&theirs[3..]);

        for name in [PENDING, OWNED] {
            let f = Fixture::new();
            fs::create_dir(f.dir()).unwrap();
            fs::write(f.dir().join(name), "my notes\nabout updates\n").unwrap();
            assert_eq!(settle(&f.dir(), &f.exe()), None);
            assert!(install(&f.dir(), &f.exe(), b"new program", None, "1.2.3").is_err());
            assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
            assert_eq!(fs::read(f.dir().join(name)).unwrap(), b"my notes\nabout updates\n");
            assert_eq!(f.left(), [name]);
        }
    }

    #[test]
    fn the_list_of_files_survives_a_cut_off_line() {
        let f = Fixture::new();
        fs::create_dir(f.dir()).unwrap();
        let list = f.dir().join(OWNED);
        own(&f.dir(), [NEW, "previous-1.exe"]).unwrap();
        assert_eq!(fs::read(&list).unwrap(), b"new.exe\nprevious-1.exe\n");
        fs::write(&list, "new.exe\nprevious-1.exe\nprevious-2.e").unwrap();
        assert_eq!(owned(&f.dir()).unwrap(), BTreeSet::from([NEW.to_string(), "previous-1.exe".to_string()]));
        own(&f.dir(), [NEW, "previous-3.exe"]).unwrap();
        assert_eq!(fs::read(&list).unwrap(), b"new.exe\nprevious-1.exe\nprevious-3.exe\n");
    }

    #[test]
    fn a_stop_while_the_list_is_replaced_leaves_nothing_unlisted() {
        let f = Fixture::new();
        fs::create_dir(f.dir()).unwrap();
        let backup = "previous-7.exe";
        let next = f.dir().join(NEXT_PENDING);
        let names = BTreeSet::from([NEW.to_string(), backup.to_string()]);
        fs::write(f.dir().join(backup), b"still running").unwrap();
        own(&f.dir(), [NEW, backup]).unwrap();

        // Somebody else's file of the staged name is neither replaced nor listed.
        fs::write(&next, b"theirs").unwrap();
        clear_staging(&f.dir(), names.clone(), false, false);
        assert_eq!(fs::read(&next).unwrap(), b"theirs");
        assert_eq!(owned(&f.dir()).unwrap(), names);
        fs::remove_file(&next).unwrap();

        for _ in 0..2 {
            clear_staging(&f.dir(), names.clone(), false, false);
            assert_eq!(fs::read_to_string(f.dir().join(OWNED)).unwrap(), "previous-7.exe\n");
            assert_eq!(f.left(), [OWNED, backup]);
        }

        // Stopped before the staged list took the list's place.
        own(&f.dir(), [NEXT_PENDING]).unwrap();
        fs::write(&next, "previous-7.exe\n").unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert!(!f.dir().exists());
    }

    #[test]
    fn only_records_and_their_beginnings_are_records() {
        let sum = sha256_hex(b"new program");
        for text in ["", "\0\0", "0.7", "0.7.0-preview.2\n", "v1.2.3\r\n", "1.2.3\nab12", &format!("1.2.3\n{sum}\nx\n")] {
            assert!(record_text(text), "{text:?}");
        }
        for text in ["\n", "my notes", "2 notes\n", "1.2.3\nnotes\n", "1.2.3\nab12\n", "1.2.3\n\nnotes\n", &format!("1.2.3\n{sum}0\n")] {
            assert!(!record_text(text), "{text:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_backup_in_use_is_cleared_at_a_later_start() {
        use std::os::windows::fs::OpenOptionsExt;

        let f = Fixture::new();
        install(&f.dir(), &f.exe(), b"new program", None, "1.2.3").unwrap();
        let backup = format!("previous-{}.exe", std::process::id());
        // Shared for reading only, as a running program is.
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(f.dir().join(&backup)).unwrap();
        assert!(settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(f.left(), [OWNED.to_string(), backup.clone()]);
        assert_eq!(fs::read_to_string(f.dir().join(OWNED)).unwrap(), format!("{backup}\n"));
        // A name no longer listed may be used by somebody else.
        fs::write(f.dir().join(NEW), b"theirs").unwrap();
        drop(held);
        assert_eq!(settle(&f.dir(), &f.exe()), None);
        assert_eq!(f.left(), [NEW]);
    }

    #[test]
    fn a_cut_off_record_is_dropped_and_programs_installed_since_stay() {
        let f = Fixture::new();
        for record in ["", "1.2.3", "1.2.3\n", "1.2.3\nab12"] {
            fs::create_dir_all(f.dir()).unwrap();
            own(&f.dir(), [NEW]).unwrap();
            fs::write(f.dir().join(NEW), b"part").unwrap();
            fs::write(f.dir().join(PENDING), record).unwrap();
            assert_eq!(settle(&f.dir(), &f.exe()), None, "{record:?}");
            assert!(!f.dir().exists(), "{record:?}");
        }

        fs::write(f.mcp(), b"old mcp").unwrap();
        install(&f.dir(), &f.exe(), b"new program", Some(b"new mcp"), "1.2.3").unwrap();
        fs::write(f.exe(), b"installed program").unwrap();
        fs::write(f.mcp(), b"installed mcp").unwrap();
        assert!(!settle(&f.dir(), &f.exe()).unwrap().updated);
        assert_eq!(fs::read(f.exe()).unwrap(), b"installed program");
        assert_eq!(fs::read(f.mcp()).unwrap(), b"installed mcp");
        assert!(!f.dir().exists());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_companion_link_stops_install() {
        let f = Fixture::new();
        std::os::unix::fs::symlink(f.0.join("absent"), f.mcp()).unwrap();
        assert!(install(&f.dir(), &f.exe(), b"new", Some(b"mcp"), "1.2.3").is_err());
        assert!(f.mcp().is_symlink());
        assert_eq!(fs::read(f.exe()).unwrap(), b"old program");
    }

    #[test]
    fn settle_reads_legacy_three_line_pending_file() {
        let f = Fixture::new();
        for updated in [false, true] {
            fs::create_dir(f.dir()).unwrap();
            fs::write(f.dir().join("previous-mcp-7.exe"), b"old mcp").unwrap();
            fs::write(f.dir().join(PENDING), format!(
                "1.2.3\n{}\n{}\n", sha256_hex(b"new program"), sha256_hex(b"new mcp")
            )).unwrap();
            if updated {
                fs::write(f.exe(), b"new program").unwrap();
                fs::write(f.mcp(), b"new mcp").unwrap();
            }
            assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated }));
            assert_eq!(fs::read(f.mcp()).unwrap(), if updated { b"new mcp" } else { b"old mcp" });
            assert!(!f.dir().exists());
        }
    }

    #[test]
    fn settle_reads_legacy_two_line_pending_file() {
        let f = Fixture::new();
        fs::create_dir_all(f.dir()).unwrap();
        fs::write(f.exe(), b"new program").unwrap();
        fs::write(f.mcp(), b"different mcp").unwrap();
        fs::write(
            f.dir().join(PENDING),
            format!("1.2.3\n{}\n", sha256_hex(b"new program")),
        )
        .unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: true }));
        assert!(!f.dir().exists());

        fs::create_dir_all(f.dir()).unwrap();
        fs::write(f.exe(), b"old program").unwrap();
        fs::write(
            f.dir().join(PENDING),
            format!("1.2.3\n{}\n", sha256_hex(b"new program")),
        )
        .unwrap();
        assert_eq!(settle(&f.dir(), &f.exe()), Some(Settled { version: "1.2.3".into(), updated: false }));
        assert!(!f.dir().exists());
    }

    #[test]
    fn previous_path_skips_occupied_backup_name() {
        let f = Fixture::new();
        fs::create_dir_all(f.dir()).unwrap();
        let pid = std::process::id();
        let first = f.dir().join(format!("previous-mcp-{pid}.exe"));
        fs::write(&first, b"still running").unwrap();
        assert_eq!(previous_path(&f.dir(), MCP_PREFIX).unwrap(), f.dir().join(format!("previous-mcp-{pid}-1.exe")));
    }

    #[test]
    fn dir_writable_probes_without_leaving_files() {
        let f = Fixture::new();
        assert!(dir_writable(&f.0));
        let probes: Vec<_> = fs::read_dir(&f.0)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|n| n.starts_with(".marklore-update-probe-"))
            .collect();
        assert!(probes.is_empty(), "leftover probes: {probes:?}");
        assert!(!dir_writable(&f.0.join("missing-dir")));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            struct ModeGuard<'a>(&'a Path);
            impl Drop for ModeGuard<'_> {
                fn drop(&mut self) {
                    let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
                }
            }
            let ro = f.0.join("ro");
            fs::create_dir_all(&ro).unwrap();
            let _guard = ModeGuard(&ro);
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            assert!(!dir_writable(&ro));
        }
    }

    #[test]
    fn release_assets_match_portable_zip_and_sums() {
        assert_eq!(PROGRAM_ENTRY, "Marklore.exe");
        assert_eq!(MCP_EXE_NAME, "marklore-mcp.exe");
        assert_eq!(MAX_ARCHIVE_ENTRY_BYTES, 256 * 1024 * 1024);

        let plain = release_assets("0.7.0");
        assert_eq!(plain.archive, "Marklore-v0.7.0-win-x64-portable.zip");
        assert_eq!(plain.sums, "SHA256SUMS-v0.7.0.txt");
        assert!(!plain.archive.contains("-gate-"));

        let pre = release_assets("0.7.0-preview.1");
        assert_eq!(pre.archive, "Marklore-v0.7.0-preview.1-win-x64-portable.zip");
        assert_eq!(pre.sums, "SHA256SUMS-v0.7.0-preview.1.txt");

        let with_v = release_assets("v0.7.0-preview.2");
        assert_eq!(with_v.archive, "Marklore-v0.7.0-preview.2-win-x64-portable.zip");
        assert_eq!(with_v.sums, "SHA256SUMS-v0.7.0-preview.2.txt");
    }

    fn build_raw_zip(
        name: &str,
        raw: &[u8],
        method: u16,
        flags: u16,
        ver_needed: u16,
        extra: &[u8],
        file_comment: &[u8],
        archive_comment: &[u8],
    ) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;

        let mut crc_hasher = Crc::new();
        crc_hasher.update(raw);
        let crc32 = crc_hasher.sum();

        let payload: Vec<u8> = if method == METHOD_DEFLATE {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        } else {
            raw.to_vec()
        };

        let name_b = name.as_bytes();
        let comp_size = payload.len() as u32;
        let uncomp_size = raw.len() as u32;
        let use_dd = (flags & DATA_DESCRIPTOR_FLAG) != 0;

        let mut out = Vec::new();
        out.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&ver_needed.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x5421u16.to_le_bytes());
        out.extend_from_slice(&(if use_dd { 0 } else { crc32 }).to_le_bytes());
        out.extend_from_slice(&(if use_dd { 0 } else { comp_size }).to_le_bytes());
        out.extend_from_slice(&(if use_dd { 0 } else { uncomp_size }).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(extra);
        out.extend_from_slice(&payload);
        if use_dd {
            out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
            out.extend_from_slice(&crc32.to_le_bytes());
            out.extend_from_slice(&comp_size.to_le_bytes());
            out.extend_from_slice(&uncomp_size.to_le_bytes());
        }

        let cd_offset = out.len() as u32;
        out.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        out.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
        out.extend_from_slice(&ver_needed.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x5421u16.to_le_bytes());
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&comp_size.to_le_bytes());
        out.extend_from_slice(&uncomp_size.to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&(file_comment.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(extra);
        out.extend_from_slice(file_comment);

        let cd_size = out.len() as u32 - cd_offset;
        out.extend_from_slice(&EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&(archive_comment.len() as u16).to_le_bytes());
        out.extend_from_slice(archive_comment);
        out
    }

    #[test]
    fn read_zip_entry_reads_export_zip_writer_and_hand_built_deflate() {
        use crate::export_multi::export_zip::ZipWriter;

        let exe_bytes = b"MZ-FAKE-PE-BINARY-0123456789ABCDEF".repeat(128);
        let tiny_stored = [0x9a, 0x3b, 0x11, 0xfe, 0x01, 0x77, 0xc4, 0x20];

        let mut archive = Vec::new();
        {
            let mut zw = ZipWriter::new(&mut archive);
            zw.add_file("LICENSE", b"MIT License\n").unwrap();
            zw.add_file(PROGRAM_ENTRY, &exe_bytes).unwrap();
            zw.add_file("README.txt", &tiny_stored).unwrap();
            zw.add_file("THIRD-PARTY-NOTICES.txt", b"Notices\n".repeat(32).as_slice()).unwrap();
            zw.finish().unwrap();
        }

        assert_eq!(
            read_zip_entry(&archive, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES).unwrap(),
            exe_bytes
        );
        assert_eq!(
            read_zip_entry(&archive, "README.txt", MAX_ARCHIVE_ENTRY_BYTES).unwrap(),
            tiny_stored
        );
        assert_eq!(
            read_zip_entry(&archive, "Missing.exe", MAX_ARCHIVE_ENTRY_BYTES),
            Err(ZipError::MissingEntry("Missing.exe".into()))
        );

        // Hand-built deflate-9 zip with non-empty extra field, file comment, and EOCD comment.
        let ut_extra = [0x55, 0x54, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];
        let hand_deflate = build_raw_zip(
            PROGRAM_ENTRY,
            &exe_bytes,
            METHOD_DEFLATE,
            0x0002,
            20,
            &ut_extra,
            b"entry comment",
            b"portable release archive",
        );
        assert_eq!(
            read_zip_entry(&hand_deflate, PROGRAM_ENTRY, exe_bytes.len()).unwrap(),
            exe_bytes
        );

        // Streaming deflate zip with data descriptor flag (bit 3).
        let streamed = build_raw_zip(
            PROGRAM_ENTRY,
            &exe_bytes,
            METHOD_DEFLATE,
            DATA_DESCRIPTOR_FLAG,
            20,
            &[],
            &[],
            &[],
        );
        assert_eq!(
            read_zip_entry(&streamed, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES).unwrap(),
            exe_bytes
        );
    }

    #[test]
    fn read_zip_entry_refuses_bad_crc_truncation_oversize_zip64_and_encryption() {
        let exe_bytes = b"MZ-MARKLORE-PORTABLE-TEST-PAYLOAD-".repeat(64);
        let valid_deflate = build_raw_zip(PROGRAM_ENTRY, &exe_bytes, METHOD_DEFLATE, 0, 20, &[], &[], &[]);

        // Size over the limit.
        assert_eq!(
            read_zip_entry(&valid_deflate, PROGRAM_ENTRY, exe_bytes.len() - 1),
            Err(ZipError::TooLarge {
                size: exe_bytes.len() as u64,
                limit: exe_bytes.len() - 1,
            })
        );

        // Lying uncompressed size (stream inflates past declared central-directory size).
        let mut lying_size = valid_deflate.clone();
        let small_len = 16u32.to_le_bytes();
        lying_size[22..26].copy_from_slice(&small_len);
        let eocd_pos = find_eocd(&lying_size).unwrap();
        let cd_pos = read_u32_le(&lying_size, eocd_pos + 16).unwrap() as usize;
        lying_size[cd_pos + 24..cd_pos + 28].copy_from_slice(&small_len);
        assert_eq!(read_zip_entry(&lying_size, PROGRAM_ENTRY, 1024), Err(ZipError::SizeMismatch));

        // Bad CRC-32 (stored payload byte flipped, and deflated payload with tampered CRC).
        let mut bad_stored = build_raw_zip(PROGRAM_ENTRY, b"stored executable bytes", METHOD_STORE, 0, 10, &[], &[], &[]);
        bad_stored[LOCAL_HEADER_LEN + PROGRAM_ENTRY.len()] ^= 0xff;
        assert_eq!(
            read_zip_entry(&bad_stored, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES),
            Err(ZipError::BadCrc)
        );
        let mut bad_deflate_crc = valid_deflate.clone();
        bad_deflate_crc[14] ^= 0x01;
        bad_deflate_crc[cd_pos + 16] ^= 0x01;
        assert_eq!(
            read_zip_entry(&bad_deflate_crc, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES),
            Err(ZipError::BadCrc)
        );

        // Truncated archives.
        for cut in [0, 10, 21, valid_deflate.len() - 25, valid_deflate.len() - 1] {
            assert!(
                matches!(
                    read_zip_entry(&valid_deflate[..cut], PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES),
                    Err(ZipError::InvalidArchive(_))
                ),
                "expected InvalidArchive at cut={cut}"
            );
        }

        // ZIP64 refused (version 4.5, ZIP64 extra field, 0xFFFF_FFFF size, EOCD sentinel, locator).
        let zip64_ver = build_raw_zip(PROGRAM_ENTRY, &exe_bytes, METHOD_DEFLATE, 0, 45, &[], &[], &[]);
        assert_eq!(read_zip_entry(&zip64_ver, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Zip64));

        let zip64_extra_field = [0x01, 0x00, 0x08, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
        let zip64_extra = build_raw_zip(PROGRAM_ENTRY, &exe_bytes, METHOD_DEFLATE, 0, 20, &zip64_extra_field, &[], &[]);
        assert_eq!(read_zip_entry(&zip64_extra, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Zip64));

        let mut zip64_size = valid_deflate.clone();
        zip64_size[cd_pos + 24..cd_pos + 28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read_zip_entry(&zip64_size, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Zip64));

        let mut zip64_eocd = valid_deflate.clone();
        zip64_eocd[eocd_pos + 10..eocd_pos + 12].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(read_zip_entry(&zip64_eocd, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Zip64));

        let mut zip64_loc = valid_deflate[..eocd_pos].to_vec();
        zip64_loc.extend_from_slice(&ZIP64_EOCD_LOCATOR_SIG.to_le_bytes());
        zip64_loc.extend_from_slice(&[0u8; 16]);
        zip64_loc.extend_from_slice(&valid_deflate[eocd_pos..]);
        assert_eq!(read_zip_entry(&zip64_loc, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Zip64));

        // Encrypted flags refused (traditional bit 0, strong encryption bit 6, local-only bit 0).
        for enc_flag in [0x0001u16, 0x0040u16] {
            let enc = build_raw_zip(PROGRAM_ENTRY, &exe_bytes, METHOD_DEFLATE, enc_flag, 20, &[], &[], &[]);
            assert_eq!(read_zip_entry(&enc, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Encrypted));
        }
        let mut local_enc = valid_deflate.clone();
        local_enc[6] |= 0x01;
        assert_eq!(read_zip_entry(&local_enc, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES), Err(ZipError::Encrypted));

        // Unsupported compression method refused.
        let bzip2 = build_raw_zip(PROGRAM_ENTRY, &exe_bytes, 12, 0, 20, &[], &[], &[]);
        assert_eq!(
            read_zip_entry(&bzip2, PROGRAM_ENTRY, MAX_ARCHIVE_ENTRY_BYTES),
            Err(ZipError::UnsupportedMethod(12))
        );
    }

    #[test]
    fn install_and_settle_preserve_prerelease_version_for_marklore_exe() {
        let f = Fixture::new();
        let exe = f.0.join("Marklore.exe");
        fs::write(&exe, b"old program").unwrap();
        install(&f.dir(), &exe, b"new program", None, "0.7.0-preview.2").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new program");
        assert_eq!(
            settle(&f.dir(), &exe),
            Some(Settled { version: "0.7.0-preview.2".into(), updated: true })
        );
    }
}
