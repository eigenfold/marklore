//! On-demand font cache and downloader (`fonts\` beside settings): streams
//! each file to `<file>.part`, verifies size and SHA-256 against the built-in
//! catalog and release manifest, renames into place, and records verified files
//! in `verified.json` so they are not re-hashed at startup.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use crate::backups::Sha256Hasher;
use crate::font_catalog::{
    FONT_FILES, FONT_PACKS, FontFileSpec, FontPackSpec, JsonValue, MANIFEST_NAME, ManifestEntry,
    expected_entry, parse_json, parse_manifest,
};
use crate::font_sfnt::prepare_downloaded_font;
use crate::http::{self, HttpError};
use crate::i18n::t;

const RECORD_FILE: &str = "verified.json";
const PART_SUFFIX: &str = ".part";
const PREPARED_DIR: &str = "prepared";

pub const MSG_OFFLINE: &str = "无法连接字体服务器，正文暂用系统字体"; // i18n-key
pub const MSG_MISMATCH: &str = "下载的字体校验不符，已删除"; // i18n-key
pub const MSG_SERVER: &str = "字体服务器没有提供这个文件"; // i18n-key
pub const MSG_SIZE: &str = "下载的字体大小不符，已删除"; // i18n-key
pub const MSG_UNKNOWN: &str = "未知字体"; // i18n-key

#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedRecord {
    pub sha256: String,
    pub size: u64,
    pub mtime_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadError {
    Canceled,
    Offline(String),
    Failed(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("canceled"),
            Self::Offline(msg) | Self::Failed(msg) => f.write_str(msg),
        }
    }
}

fn file_mtime_ms(meta: &fs::Metadata) -> Option<f64> {
    let dur = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_secs_f64() * 1000.0)
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn read_record(dir: &Path) -> BTreeMap<String, VerifiedRecord> {
    let Ok(text) = fs::read_to_string(dir.join(RECORD_FILE)) else {
        return BTreeMap::new();
    };
    let Ok(JsonValue::Object(map)) = parse_json(&text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (file, val) in map {
        let JsonValue::Object(entry) = val else { continue };
        let Some(JsonValue::String(sha256)) = entry.get("sha256") else { continue };
        let Some(JsonValue::Number(size)) = entry.get("size") else { continue };
        let Some(JsonValue::Number(mtime_ms)) = entry.get("mtimeMs") else { continue };
        if *size > 0.0 && size.fract() == 0.0 && mtime_ms.is_finite() {
            out.insert(
                file,
                VerifiedRecord {
                    sha256: sha256.clone(),
                    size: *size as u64,
                    mtime_ms: *mtime_ms,
                },
            );
        }
    }
    out
}

fn save_record(dir: &Path, record: &BTreeMap<String, VerifiedRecord>) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut json = String::from("{\n");
    for (idx, (file, rec)) in record.iter().enumerate() {
        if idx > 0 {
            json.push_str(",\n");
        }
        use std::fmt::Write as _;
        let _ = write!(
            json,
            " {}: {{\"sha256\": {}, \"size\": {}, \"mtimeMs\": {:.3}}}",
            escape_json_str(file),
            escape_json_str(&rec.sha256),
            rec.size,
            rec.mtime_ms,
        );
    }
    json.push_str("\n}\n");
    let tmp = dir.join(format!("{RECORD_FILE}.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dir.join(RECORD_FILE))
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res.map_err(|e| e.to_string())
}

/// Loads `verified.json`, marks files whose size and mtime match as ready
/// without re-hashing, and deletes any leftover `.part` files.
pub fn load_ready(
    dir: &Path,
    files: &[FontFileSpec],
) -> (BTreeMap<String, VerifiedRecord>, BTreeSet<String>) {
    let record = read_record(dir);
    let mut ready = BTreeSet::new();
    for f in files {
        let target = dir.join(f.file);
        if let Some(seen) = record.get(f.file)
            && seen.sha256 == f.sha256
            && let Ok(meta) = fs::metadata(&target)
            && meta.len() == f.size
            && let Some(mtime_ms) = file_mtime_ms(&meta)
            && (mtime_ms - seen.mtime_ms).abs() < 2.0
        {
            ready.insert(f.id.to_string());
        }
        let _ = fs::remove_file(dir.join(format!("{}{PART_SUFFIX}", f.file)));
    }
    (record, ready)
}

fn map_http_error(err: HttpError) -> DownloadError {
    match err {
        HttpError::Offline(_) => DownloadError::Offline(t(MSG_OFFLINE).into()),
        HttpError::Status(_) => DownloadError::Failed(t(MSG_SERVER).into()),
        HttpError::InvalidUrl | HttpError::Io(_) => DownloadError::Failed(t(MSG_SERVER).into()),
    }
}

fn fetch_manifest(feed_base: &str) -> Result<BTreeMap<String, ManifestEntry>, DownloadError> {
    let url = format!("{feed_base}{MANIFEST_NAME}");
    let mut resp = http::get(&url, "Marklore/1", None).map_err(map_http_error)?;
    let mut text = String::new();
    resp.read_to_string(&mut text)
        .map_err(|e| DownloadError::Failed(e.to_string()))?;
    parse_manifest(&text).map_err(DownloadError::Failed)
}

fn download_file(
    dir: &Path,
    feed_base: &str,
    file: &FontFileSpec,
    entry: &ManifestEntry,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(&str, u64),
) -> Result<VerifiedRecord, DownloadError> {
    let target = dir.join(file.file);
    let part = dir.join(format!("{}{PART_SUFFIX}", file.file));
    let _ = fs::remove_file(&part);
    if cancel.load(Ordering::Acquire) {
        return Err(DownloadError::Canceled);
    }

    let url = format!("{feed_base}{}", entry.file);
    let mut resp = http::get(&url, "Marklore/1", None).map_err(map_http_error)?;
    if cancel.load(Ordering::Acquire) {
        return Err(DownloadError::Canceled);
    }

    let mut out = File::create(&part).map_err(|e| DownloadError::Failed(e.to_string()))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut received: u64 = 0;

    let stream_res = loop {
        if cancel.load(Ordering::Acquire) {
            break Err(DownloadError::Canceled);
        }
        match resp.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                received = received.saturating_add(n as u64);
                if received > entry.size {
                    break Err(DownloadError::Failed(t(MSG_SIZE).into()));
                }
                hasher.update(&buf[..n]);
                if let Err(e) = out.write_all(&buf[..n]) {
                    break Err(DownloadError::Failed(e.to_string()));
                }
                on_progress(file.id, received);
            }
            Err(e) => {
                break Err(DownloadError::Failed(e.to_string()));
            }
        }
    };

    if let Err(err) = stream_res {
        drop(out);
        let _ = fs::remove_file(&part);
        return Err(err);
    }

    if let Err(e) = out.sync_all() {
        drop(out);
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Failed(e.to_string()));
    }
    drop(out);

    let digest = hasher.finish_hex();
    if received != entry.size {
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Failed(t(MSG_SIZE).into()));
    }
    if digest != entry.sha256 {
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Failed(t(MSG_MISMATCH).into()));
    }

    let _ = fs::remove_file(&target);
    if let Err(e) = fs::rename(&part, &target) {
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Failed(e.to_string()));
    }
    let meta = fs::metadata(&target).map_err(|e| DownloadError::Failed(e.to_string()))?;
    let mtime_ms = file_mtime_ms(&meta).unwrap_or(0.0);
    Ok(VerifiedRecord {
        sha256: digest,
        size: meta.len(),
        mtime_ms,
    })
}

/// Downloads and verifies all missing files of `pack_id` into `dir`.
pub fn download_pack(
    dir: &Path,
    feed: &str,
    pack_id: &str,
    cancel: &AtomicBool,
    on_progress: impl FnMut(&str, u64),
) -> Result<Vec<(String, PathBuf)>, DownloadError> {
    download_pack_with(dir, feed, pack_id, FONT_FILES, FONT_PACKS, cancel, on_progress)
}

pub fn download_pack_with(
    dir: &Path,
    feed: &str,
    pack_id: &str,
    files: &[FontFileSpec],
    packs: &[FontPackSpec],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, u64),
) -> Result<Vec<(String, PathBuf)>, DownloadError> {
    let pack = packs
        .iter()
        .find(|p| p.id == pack_id)
        .ok_or_else(|| DownloadError::Failed(t(MSG_UNKNOWN).into()))?;
    let base = if feed.ends_with('/') { feed.to_string() } else { format!("{feed}/") };
    let (mut record, ready) = load_ready(dir, files);
    let todo: Vec<&FontFileSpec> = pack
        .files
        .iter()
        .filter_map(|fid| files.iter().find(|f| f.id == *fid))
        .filter(|f| !ready.contains(f.id))
        .collect();

    if todo.is_empty() {
        return Ok(pack
            .files
            .iter()
            .filter_map(|fid| files.iter().find(|f| f.id == *fid))
            .map(|f| (f.id.to_string(), dir.join(f.file)))
            .collect());
    }

    fs::create_dir_all(dir).map_err(|e| DownloadError::Failed(e.to_string()))?;
    if cancel.load(Ordering::Acquire) {
        return Err(DownloadError::Canceled);
    }
    let manifest = fetch_manifest(&base)?;
    for f in &todo {
        let entry = expected_entry(&manifest, f).map_err(DownloadError::Failed)?;
        let rec = download_file(dir, &base, f, entry, cancel, &mut on_progress)?;
        record.insert(f.file.to_string(), rec);
        save_record(dir, &record).map_err(DownloadError::Failed)?;
    }

    Ok(pack
        .files
        .iter()
        .filter_map(|fid| files.iter().find(|f| f.id == *fid))
        .map(|f| (f.id.to_string(), dir.join(f.file)))
        .collect())
}

/// Returns the deterministic cache path for a DirectWrite-prepared font file.
pub fn prepared_font_path(dir: &Path, spec: &FontFileSpec) -> PathBuf {
    let hash_prefix = &spec.sha256[..spec.sha256.len().min(12)];
    dir.join(PREPARED_DIR)
        .join(format!("{}-{hash_prefix}.ttf", spec.id))
}

/// Ensures the prepared (renamed / variable-expanded) `.ttf` exists on disk so
/// GPUI/DirectWrite can memory-map it from a file instead of pinning raw bytes in heap.
pub fn ensure_prepared_font(dir: &Path, spec: &FontFileSpec) -> Result<PathBuf, String> {
    let target = prepared_font_path(dir, spec);
    if fs::metadata(&target).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Ok(target);
    }
    let raw = fs::read(dir.join(spec.file)).map_err(|e| format!("{}: {e}", spec.file))?;
    let prepared = prepare_downloaded_font(spec.id, &raw);
    let prep_dir = dir.join(PREPARED_DIR);
    fs::create_dir_all(&prep_dir).map_err(|e| format!("{PREPARED_DIR}: {e}"))?;
    let tmp = prep_dir.join(format!("{}.tmp.{}", spec.id, std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&prepared)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &target)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res.map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(target)
}

/// Removes obsolete prepared font files (e.g. old SHA prefixes or orphaned `.tmp`s).
pub fn prune_stale_prepared_fonts(dir: &Path, files: &[FontFileSpec]) {
    let prep_dir = dir.join(PREPARED_DIR);
    let Ok(entries) = fs::read_dir(&prep_dir) else {
        return;
    };
    let expected: BTreeSet<String> = files
        .iter()
        .filter_map(|f| {
            prepared_font_path(dir, f)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned)
        })
        .collect();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().is_none_or(|s| !expected.contains(s)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Deletes the downloaded files of `pack_id` and updates `verified.json`.
pub fn remove_pack(dir: &Path, pack_id: &str) -> Result<(), String> {
    remove_pack_with(dir, pack_id, FONT_FILES, FONT_PACKS)
}

pub fn remove_pack_with(
    dir: &Path,
    pack_id: &str,
    files: &[FontFileSpec],
    packs: &[FontPackSpec],
) -> Result<(), String> {
    let pack = packs
        .iter()
        .find(|p| p.id == pack_id)
        .ok_or_else(|| t(MSG_UNKNOWN).to_string())?;
    let mut record = read_record(dir);
    for fid in pack.files {
        if let Some(f) = files.iter().find(|x| x.id == *fid) {
            let _ = fs::remove_file(dir.join(f.file));
            let _ = fs::remove_file(dir.join(format!("{}{PART_SUFFIX}", f.file)));
            let _ = fs::remove_file(prepared_font_path(dir, f));
            record.remove(f.file);
        }
    }
    if dir.exists() {
        save_record(dir, &record)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backups::sha256_hex;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("marklore-fontcache-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn leaked_str(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    fn make_catalog(name: &str, file: &str, bytes: &[u8]) -> (Vec<FontFileSpec>, Vec<FontPackSpec>, String) {
        let hash = sha256_hex(bytes);
        let id = leaked_str(name.to_string());
        let fname = leaked_str(file.to_string());
        let sha = leaked_str(hash.clone());
        let spec = FontFileSpec {
            id,
            family: "Test Family",
            file: fname,
            size: bytes.len() as u64,
            sha256: sha,
            weight: "400",
            italic: false,
            variable: false,
        };
        let pack = FontPackSpec {
            id,
            files: Box::leak(vec![id].into_boxed_slice()),
        };
        let manifest = format!(
            r#"{{"schema":1,"fonts":[{{"id":"{name}","file":"{file}","size":{},"sha256":"{hash}"}}]}}"#,
            bytes.len()
        );
        (vec![spec], vec![pack], manifest)
    }

    /// Ends a response the way a real server does: FIN first, then read until
    /// the client closes. A socket dropped without this can reach a Windows
    /// client as a reset, which it reads as Offline (#T458).
    fn finish(stream: &std::net::TcpStream, reader: &mut BufReader<std::net::TcpStream>) {
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = reader.get_ref().set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut sink = [0u8; 256];
        while matches!(std::io::Read::read(reader, &mut sink), Ok(n) if n > 0) {}
    }

    fn spawn_server(
        routes: BTreeMap<String, (u16, Vec<u8>)>,
        delay_mid_chunk: Option<Arc<AtomicBool>>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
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
                if let Some((status, body)) = routes.get(path) {
                    if let Some(flag) = &delay_mid_chunk
                        && path.ends_with(".ttf")
                    {
                        let header = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let half = body.len() / 2;
                        let _ = stream.write_all(&body[..half]);
                        let _ = stream.flush();
                        flag.store(true, Ordering::Release);
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        let _ = stream.write_all(&body[half..]);
                        finish(&stream, &mut reader);
                        continue;
                    }
                    let header = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                finish(&stream, &mut reader);
            }
        });
        (format!("http://127.0.0.1:{}/", addr.port()), handle)
    }

    #[test]
    fn download_record_reload_tamper_and_remove() {
        let dir = temp_dir("ok");
        let payload = b"TTF-TEST-PAYLOAD-0123456789".repeat(32);
        let (files, packs, manifest) = make_catalog("test-font", "TestFont.ttf", &payload);
        let mut routes = BTreeMap::new();
        routes.insert("/fonts.json".into(), (200, manifest.into_bytes()));
        routes.insert("/TestFont.ttf".into(), (200, payload.clone()));
        let (feed, _srv) = spawn_server(routes, None);

        let cancel = AtomicBool::new(false);
        let mut progress_seen = Vec::new();
        let out = download_pack_with(&dir, &feed, "test-font", &files, &packs, &cancel, |id, got| {
            assert_eq!(id, "test-font");
            progress_seen.push(got);
        })
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(fs::read(dir.join("TestFont.ttf")).unwrap(), payload);
        assert!(!dir.join("TestFont.ttf.part").exists());
        assert!(dir.join("verified.json").exists());
        assert!(!progress_seen.is_empty());

        // Reload marks file ready without re-hashing or hitting the network.
        let (_, ready) = load_ready(&dir, &files);
        assert!(ready.contains("test-font"));

        // Re-calling download with an unreachable feed succeeds because file is already verified.
        let out2 = download_pack_with(&dir, "http://127.0.0.1:1/", "test-font", &files, &packs, &cancel, |_, _| {}).unwrap();
        assert_eq!(out2, out);

        // Tampering size invalidates verified status.
        fs::write(dir.join("TestFont.ttf"), b"short").unwrap();
        let (_, ready_after_tamper) = load_ready(&dir, &files);
        assert!(!ready_after_tamper.contains("test-font"));

        // Remove deletes file and updates verified.json.
        fs::write(dir.join("TestFont.ttf"), &payload).unwrap();
        remove_pack_with(&dir, "test-font", &files, &packs).unwrap();
        assert!(!dir.join("TestFont.ttf").exists());
        let (_, ready_after_rm) = load_ready(&dir, &files);
        assert!(!ready_after_rm.contains("test-font"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_oversized_missing_manifest_mismatch_cancel_and_offline() {
        let payload = b"GOOD-FONT-BYTES-1234567890".repeat(16);
        let (files, packs, manifest) = make_catalog("test-font", "TestFont.ttf", &payload);

        // 1. Corrupted byte -> checksum mismatch, .part deleted, no target.
        {
            let dir = temp_dir("corrupt");
            let mut bad = payload.clone();
            bad[5] ^= 0xff;
            let mut routes = BTreeMap::new();
            routes.insert("/fonts.json".into(), (200, manifest.as_bytes().to_vec()));
            routes.insert("/TestFont.ttf".into(), (200, bad));
            let (feed, _srv) = spawn_server(routes, None);
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &AtomicBool::new(false), |_, _| {})
                .unwrap_err();
            assert_eq!(err, DownloadError::Failed(MSG_MISMATCH.into()));
            assert!(!dir.join("TestFont.ttf").exists());
            assert!(!dir.join("TestFont.ttf.part").exists());
            let _ = fs::remove_dir_all(&dir);
        }

        // 2. Oversized -> size error, .part deleted.
        {
            let dir = temp_dir("oversize");
            let mut big = payload.clone();
            big.push(b'X');
            let mut routes = BTreeMap::new();
            routes.insert("/fonts.json".into(), (200, manifest.as_bytes().to_vec()));
            routes.insert("/TestFont.ttf".into(), (200, big));
            let (feed, _srv) = spawn_server(routes, None);
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &AtomicBool::new(false), |_, _| {})
                .unwrap_err();
            assert_eq!(err, DownloadError::Failed(MSG_SIZE.into()));
            assert!(!dir.join("TestFont.ttf.part").exists());
            let _ = fs::remove_dir_all(&dir);
        }

        // 3. Missing file (404) -> server error.
        {
            let dir = temp_dir("404");
            let mut routes = BTreeMap::new();
            routes.insert("/fonts.json".into(), (200, manifest.as_bytes().to_vec()));
            let (feed, _srv) = spawn_server(routes, None);
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &AtomicBool::new(false), |_, _| {})
                .unwrap_err();
            assert_eq!(err, DownloadError::Failed(MSG_SERVER.into()));
            let _ = fs::remove_dir_all(&dir);
        }

        // 4. Manifest hash differs from catalog -> refused.
        {
            let dir = temp_dir("badmanifest");
            let bad_manifest = manifest.replace(files[0].sha256, &"f".repeat(64));
            let mut routes = BTreeMap::new();
            routes.insert("/fonts.json".into(), (200, bad_manifest.into_bytes()));
            let (feed, _srv) = spawn_server(routes, None);
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &AtomicBool::new(false), |_, _| {})
                .unwrap_err();
            assert!(matches!(err, DownloadError::Failed(msg) if msg.contains("differs from the built-in record")));
            let _ = fs::remove_dir_all(&dir);
        }

        // 5. Cancel mid-stream -> Canceled, .part deleted.
        {
            let dir = temp_dir("cancel");
            let started = Arc::new(AtomicBool::new(false));
            let mut routes = BTreeMap::new();
            routes.insert("/fonts.json".into(), (200, manifest.as_bytes().to_vec()));
            routes.insert("/TestFont.ttf".into(), (200, payload.clone()));
            let (feed, _srv) = spawn_server(routes, Some(started.clone()));
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel2 = cancel.clone();
            std::thread::spawn(move || {
                while !started.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                cancel2.store(true, Ordering::Release);
            });
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &cancel, |_, _| {})
                .unwrap_err();
            assert_eq!(err, DownloadError::Canceled);
            assert!(!dir.join("TestFont.ttf").exists());
            assert!(!dir.join("TestFont.ttf.part").exists());
            let _ = fs::remove_dir_all(&dir);
        }

        // 6. Offline (closed port) -> Offline error.
        {
            let dir = temp_dir("offline");
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);
            let feed = format!("http://127.0.0.1:{port}/");
            let err = download_pack_with(&dir, &feed, "test-font", &files, &packs, &AtomicBool::new(false), |_, _| {})
                .unwrap_err();
        assert_eq!(err, DownloadError::Offline(MSG_OFFLINE.into()));
        let _ = fs::remove_dir_all(&dir);
    }
}

    #[test]
    fn prepared_font_is_created_reused_and_pruned() {
        let dir = temp_dir("prepared");
        fs::create_dir_all(&dir).unwrap();
        let payload = b"TTF-RAW-BYTES-FOR-PREPARE-TEST";
        let (mut files, packs, _) = make_catalog("custom-test", "Custom.ttf", payload);
        files[0].id = "custom-test";
        let expected_path = prepared_font_path(&dir, &files[0]);
        fs::write(dir.join(files[0].file), payload).unwrap();

        let p1 = ensure_prepared_font(&dir, &files[0]).unwrap();
        assert_eq!(p1, expected_path);
        assert!(p1.exists());
        assert_eq!(fs::read(&p1).unwrap(), payload);

        // Overwrite prepared file with sentinel; second call must reuse without re-reading raw.
        fs::write(&p1, b"SENTINEL-REUSED").unwrap();
        let _ = fs::remove_file(dir.join(files[0].file));
        let p2 = ensure_prepared_font(&dir, &files[0]).unwrap();
        assert_eq!(p2, expected_path);
        assert_eq!(fs::read(&p2).unwrap(), b"SENTINEL-REUSED");

        // Stale file in prepared dir is pruned while current file stays.
        let stale = dir.join(PREPARED_DIR).join("old-deadbeef.ttf");
        fs::write(&stale, b"stale").unwrap();
        prune_stale_prepared_fonts(&dir, &files);
        assert!(!stale.exists());
        assert!(p1.exists());

        // Removing pack removes prepared file too.
        fs::write(dir.join(files[0].file), payload).unwrap();
        remove_pack_with(&dir, "custom-test", &files, &packs).unwrap();
        assert!(!p1.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
