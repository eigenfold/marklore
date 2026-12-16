//! Read-only Chromium `Local Storage/leveldb` reader for `marklore.startFolds`
//! -> `marklore-gate.start-folds`. Never creates, locks, or modifies files in
//! the Electron profile folder.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use marklore_core::excluded::is_absolute_path;

use marklore_core::paths::strip_verbatim_prefix;
use serde_json::Value;

const TARGET_KEY: &str = "marklore.startFolds";
const LEVELDB_BLOCK_SIZE: usize = 32 * 1024;
const SST_FOOTER_LEN: usize = 48;
const SST_MAGIC: u64 = 0xdb47_7524_8b80_fb57;

#[derive(Default)]
pub struct StartFoldsImport {
    pub folds: BTreeMap<String, bool>,
    pub dropped_paths: Vec<String>,
    pub skipped_ephemeral: usize,
    pub corrupt_files: Vec<String>,
}

impl StartFoldsImport {
    pub fn encode_json(&self) -> Option<String> {
        if self.folds.is_empty() {
            return None;
        }
        serde_json::to_string(&self.folds).ok()
    }
}

pub fn import_start_folds(from: &Path) -> StartFoldsImport {
    let mut out = StartFoldsImport::default();
    let db_dir = from.join("Local Storage").join("leveldb");
    if !db_dir.is_dir() {
        return out;
    }

    let raw = match read_latest_localstorage_value(&db_dir, TARGET_KEY, &mut out.corrupt_files) {
        Some(v) => v,
        None => return out,
    };

    let text = match decode_chromium_value(&raw) {
        Some(t) => t,
        None => {
            out.corrupt_files
                .push("Local Storage/leveldb (invalid marklore.startFolds encoding)".into());
            return out;
        }
    };

    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        out.corrupt_files
            .push("Local Storage/leveldb (invalid marklore.startFolds JSON)".into());
        return out;
    };

    for (key, val) in map {
        let Some(closed) = val.as_bool() else {
            continue;
        };
        if let Some(raw_path) = key.strip_prefix("folder:") {
            let plain = strip_verbatim_prefix(raw_path.trim());
            if plain.is_empty() || !is_absolute_path(&plain) {
                out.skipped_ephemeral += 1;
                continue;
            }
            if Path::new(&plain).is_dir() {
                let norm = plain.replace('\\', "/").to_lowercase();
                out.folds.insert(format!("folder:{norm}"), closed);
            } else {
                out.dropped_paths.push(format!("start-fold folder: {plain}"));
            }
        } else if let Some(raw_path) = key.strip_prefix("deep::") {
            let plain = strip_verbatim_prefix(raw_path.trim());
            if plain.is_empty() || !is_absolute_path(&plain) {
                out.skipped_ephemeral += 1;
                continue;
            }
            if Path::new(&plain).is_file() {
                let norm = plain.replace('\\', "/").to_lowercase();
                out.folds.insert(format!("note:{norm}"), closed);
            } else {
                out.dropped_paths.push(format!("start-fold note: {plain}"));
            }
        } else {
            out.skipped_ephemeral += 1;
        }
    }

    out
}

#[derive(Clone)]
struct RecordMatch {
    seq: u64,
    value: Option<Vec<u8>>,
}

struct LiveSet {
    live_tables: BTreeSet<u64>,
    min_log_number: u64,
}

fn read_latest_localstorage_value(
    db_dir: &Path,
    target_key: &str,
    corrupt: &mut Vec<String>,
) -> Option<Vec<u8>> {
    let live = read_manifest_live_set(db_dir);
    let mut entries: Vec<_> = fs::read_dir(db_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    entries.sort();

    let mut best_by_origin: BTreeMap<String, RecordMatch> = BTreeMap::new();
    let mut consider = |origin: String, seq: u64, value: Option<Vec<u8>>| {
        let replace = match best_by_origin.get(&origin) {
            None => true,
            Some(prev) => seq > prev.seq || (seq == prev.seq && value.is_some() && prev.value.is_none()),
        };
        if replace {
            best_by_origin.insert(origin, RecordMatch { seq, value });
        }
    };

    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".ldb") || lower.ends_with(".sst") {
            if let Some(ls) = &live
                && let Some(num) = parse_file_number(name)
                && !ls.live_tables.is_empty()
                && !ls.live_tables.contains(&num)
            {
                continue;
            }
            match fs::read(&path) {
                Ok(bytes) => {
                    if let Err(e) = scan_sstable(&bytes, target_key, &mut consider) {
                        corrupt.push(format!("leveldb/{name} ({e})"));
                    }
                }
                Err(e) => corrupt.push(format!("leveldb/{name} ({e})")),
            }
        } else if lower.ends_with(".log") {
            if let Some(ls) = &live
                && let Some(num) = parse_file_number(name)
                && num < ls.min_log_number
            {
                continue;
            }
            match fs::read(&path) {
                Ok(bytes) => scan_wal_log(&bytes, |key, seq, val| {
                    if let Some(origin) = match_localstorage_key(key, target_key) {
                        consider(origin, seq, val);
                    }
                }),
                Err(e) => corrupt.push(format!("leveldb/{name} ({e})")),
            }
        }
    }

    // Prefer `folio://app` if multiple origins exist; otherwise highest-seq live value.
    if let Some(m) = best_by_origin.get("folio://app") {
        return m.value.clone();
    }
    best_by_origin
        .into_values()
        .filter_map(|m| m.value.map(|v| (m.seq, v)))
        .max_by_key(|(seq, _)| *seq)
        .map(|(_, v)| v)
}

fn parse_file_number(name: &str) -> Option<u64> {
    let stem = name.split('.').next()?;
    stem.parse::<u64>().ok()
}

fn read_manifest_live_set(db_dir: &Path) -> Option<LiveSet> {
    let current = fs::read_to_string(db_dir.join("CURRENT")).ok()?;
    let manifest_name = current.trim();
    if manifest_name.is_empty() || manifest_name.contains(['/', '\\']) {
        return None;
    }
    let bytes = fs::read(db_dir.join(manifest_name)).ok()?;
    let mut live_tables = BTreeSet::new();
    let mut min_log_number = 0u64;
    let mut any_record = false;
    for rec in read_wal_records(&bytes) {
        any_record = true;
        parse_version_edit(&rec, &mut live_tables, &mut min_log_number);
    }
    any_record.then_some(LiveSet {
        live_tables,
        min_log_number,
    })
}

fn parse_version_edit(mut data: &[u8], live_tables: &mut BTreeSet<u64>, min_log_number: &mut u64) {
    while let Some((tag, rest)) = read_varint32(data) {
        data = rest;
        match tag {
            // 1: comparator (slice), 2: log_number, 3: next_file_number, 4: last_seq, 9: prev_log_number
            1 => {
                let Some((_, r)) = read_len_slice(data) else { return };
                data = r;
            }
            2 => {
                let Some((n, r)) = read_varint64(data) else { return };
                *min_log_number = n;
                data = r;
            }
            3 | 4 | 9 => {
                let Some((_, r)) = read_varint64(data) else { return };
                data = r;
            }
            // 5: compact_pointer (level, internal_key)
            5 => {
                let Some((_, r)) = read_varint32(data) else { return };
                let Some((_, r)) = read_len_slice(r) else { return };
                data = r;
            }
            // 6: deleted_file (level, file_number)
            6 => {
                let Some((_, r)) = read_varint32(data) else { return };
                let Some((num, r)) = read_varint64(r) else { return };
                live_tables.remove(&num);
                data = r;
            }
            // 7: new_file (level, file_number, file_size, smallest_key, largest_key)
            7 => {
                let Some((_, r)) = read_varint32(data) else { return };
                let Some((num, r)) = read_varint64(r) else { return };
                let Some((_, r)) = read_varint64(r) else { return };
                let Some((_, r)) = read_len_slice(r) else { return };
                let Some((_, r)) = read_len_slice(r) else { return };
                live_tables.insert(num);
                data = r;
            }
            _ => return,
        }
    }
}

fn read_wal_records(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut records = Vec::new();
    let mut fragment = Vec::new();
    let mut in_frag = false;

    let mut offset = 0usize;
    while offset < bytes.len() {
        let block_end = (offset + LEVELDB_BLOCK_SIZE).min(bytes.len());
        let mut pos = offset;
        while pos + 7 <= block_end {
            let len = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
            let rec_type = bytes[pos + 6];
            pos += 7;
            if rec_type == 0 && len == 0 {
                break;
            }
            if pos + len > block_end {
                in_frag = false;
                fragment.clear();
                break;
            }
            let payload = &bytes[pos..pos + len];
            pos += len;
            match rec_type {
                1 => {
                    // FULL
                    fragment.clear();
                    in_frag = false;
                    records.push(payload.to_vec());
                }
                2 => {
                    // FIRST
                    fragment.clear();
                    fragment.extend_from_slice(payload);
                    in_frag = true;
                }
                3 => {
                    // MIDDLE
                    if in_frag {
                        fragment.extend_from_slice(payload);
                    }
                }
                4 => {
                    // LAST
                    if in_frag {
                        fragment.extend_from_slice(payload);
                        records.push(std::mem::take(&mut fragment));
                        in_frag = false;
                    }
                }
                _ => {
                    in_frag = false;
                    fragment.clear();
                }
            }
        }
        offset += LEVELDB_BLOCK_SIZE;
    }
    records
}

fn scan_wal_log(bytes: &[u8], mut on_entry: impl FnMut(&[u8], u64, Option<Vec<u8>>)) {
    for batch in read_wal_records(bytes) {
        if batch.len() < 12 {
            continue;
        }
        let seq = u64::from_le_bytes(batch[0..8].try_into().unwrap());
        let count = u32::from_le_bytes(batch[8..12].try_into().unwrap());
        let mut cur = &batch[12..];
        for i in 0..count {
            let Some(&tag) = cur.first() else { break };
            cur = &cur[1..];
            let Some((key, rest)) = read_len_slice(cur) else {
                break;
            };
            cur = rest;
            let entry_seq = seq.saturating_add(u64::from(i));
            match tag {
                1 => {
                    let Some((val, rest)) = read_len_slice(cur) else {
                        break;
                    };
                    cur = rest;
                    on_entry(key, entry_seq, Some(val.to_vec()));
                }
                0 => {
                    on_entry(key, entry_seq, None);
                }
                _ => break,
            }
        }
    }
}

fn scan_sstable(
    bytes: &[u8],
    target_key: &str,
    on_match: &mut impl FnMut(String, u64, Option<Vec<u8>>),
) -> Result<(), String> {
    if bytes.len() < SST_FOOTER_LEN {
        return Err("truncated sstable".into());
    }
    let footer = &bytes[bytes.len() - SST_FOOTER_LEN..];
    let magic = u64::from_le_bytes(footer[40..48].try_into().unwrap());
    if magic != SST_MAGIC {
        return Err("bad sstable magic".into());
    }
    let (_, rest) = read_varint64(footer).ok_or("bad metaindex handle")?;
    let (idx_off, rest) = read_varint64(rest).ok_or("bad index offset")?;
    let (idx_size, _) = read_varint64(rest).ok_or("bad index size")?;

    let index_block = read_block(bytes, idx_off as usize, idx_size as usize)?;
    let mut handles = Vec::new();
    iter_block(&index_block, |_key, val| {
        if let Some((off, rest)) = read_varint64(val)
            && let Some((sz, _)) = read_varint64(rest)
        {
            handles.push((off as usize, sz as usize));
        }
    });

    for (off, sz) in handles {
        let block = read_block(bytes, off, sz)?;
        iter_block(&block, |internal_key, val| {
            if internal_key.len() < 8 {
                return;
            }
            let (user_key, trailer_bytes) = internal_key.split_at(internal_key.len() - 8);
            let trailer = u64::from_le_bytes(trailer_bytes.try_into().unwrap());
            let seq = trailer >> 8;
            let kind = trailer & 0xff;
            if let Some(origin) = match_localstorage_key(user_key, target_key) {
                let value = if kind == 1 { Some(val.to_vec()) } else { None };
                on_match(origin, seq, value);
            }
        });
    }
    Ok(())
}

fn read_block(file: &[u8], off: usize, size: usize) -> Result<Vec<u8>, String> {
    let end = off.checked_add(size).ok_or("block offset overflow")?;
    if end + 1 > file.len() {
        return Err("block out of bounds".into());
    }
    let raw = &file[off..end];
    match file[end] {
        0 => Ok(raw.to_vec()),
        1 => snappy_decompress(raw),
        other => Err(format!("unsupported block compression {other}")),
    }
}

fn iter_block(block: &[u8], mut f: impl FnMut(&[u8], &[u8])) {
    if block.len() < 4 {
        return;
    }
    let num_restarts = u32::from_le_bytes(block[block.len() - 4..].try_into().unwrap()) as usize;
    let restarts_bytes = num_restarts.saturating_mul(4);
    if 4 + restarts_bytes > block.len() {
        return;
    }
    let limit = block.len() - 4 - restarts_bytes;
    let mut cur = &block[..limit];
    let mut key_buf: Vec<u8> = Vec::new();
    while !cur.is_empty() {
        let Some((shared, r)) = read_varint32(cur) else { break };
        let Some((non_shared, r)) = read_varint32(r) else { break };
        let Some((val_len, r)) = read_varint32(r) else { break };
        let (shared, non_shared, val_len) =
            (shared as usize, non_shared as usize, val_len as usize);
        if shared > key_buf.len() || non_shared + val_len > r.len() {
            break;
        }
        key_buf.truncate(shared);
        key_buf.extend_from_slice(&r[..non_shared]);
        let val = &r[non_shared..non_shared + val_len];
        cur = &r[non_shared + val_len..];
        f(&key_buf, val);
    }
}

/// Chromium LocalStorage key format: `_<origin>\0<0x01 Latin-1 | 0x00 UTF-16LE><key>`
pub fn match_localstorage_key(key: &[u8], target: &str) -> Option<String> {
    let rest = key.strip_prefix(b"_")?;
    let sep = rest.iter().position(|&b| b == 0)?;
    let origin = std::str::from_utf8(&rest[..sep]).ok()?.to_string();
    let tail = rest.get(sep + 1..)?;
    let (&enc, key_bytes) = tail.split_first()?;
    let decoded = match enc {
        1 => decode_latin1(key_bytes),
        0 => decode_utf16_le(key_bytes)?,
        _ => return None,
    };
    (decoded == target).then_some(origin)
}

pub fn decode_chromium_value(raw: &[u8]) -> Option<String> {
    let (&enc, payload) = raw.split_first()?;
    match enc {
        1 => Some(decode_latin1(payload)),
        0 => decode_utf16_le(payload),
        _ => None,
    }
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

fn decode_utf16_le(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn read_varint32(data: &[u8]) -> Option<(u32, &[u8])> {
    let mut val = 0u32;
    let mut shift = 0u32;
    for (i, &b) in data.iter().enumerate().take(5) {
        val |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((val, &data[i + 1..]));
        }
        shift += 7;
    }
    None
}

fn read_varint64(data: &[u8]) -> Option<(u64, &[u8])> {
    let mut val = 0u64;
    let mut shift = 0u32;
    for (i, &b) in data.iter().enumerate().take(10) {
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some((val, &data[i + 1..]));
        }
        shift += 7;
    }
    None
}

fn read_len_slice(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = read_varint32(data)?;
    let len = len as usize;
    if len > rest.len() {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

/// Pure-Rust Snappy raw block decoder (used by LevelDB SSTable data/index blocks).
pub fn snappy_decompress(input: &[u8]) -> Result<Vec<u8>, String> {
    let (expected_len, mut cur) =
        read_varint32(input).ok_or_else(|| "snappy: missing length".to_string())?;
    let expected_len = expected_len as usize;
    if expected_len > 64 * 1024 * 1024 {
        return Err("snappy: block exceeds 64 MiB limit".into());
    }
    let mut out = Vec::with_capacity(expected_len);
    while !cur.is_empty() {
        let tag = cur[0];
        cur = &cur[1..];
        match tag & 0x03 {
            0 => {
                let n = (tag >> 2) as usize;
                let lit_len = if n < 60 {
                    n + 1
                } else {
                    let extra = n - 59;
                    if cur.len() < extra {
                        return Err("snappy: truncated literal length".into());
                    }
                    let mut len_m1 = 0usize;
                    for (i, &b) in cur[..extra].iter().enumerate() {
                        len_m1 |= (b as usize) << (i * 8);
                    }
                    cur = &cur[extra..];
                    len_m1 + 1
                };
                if cur.len() < lit_len {
                    return Err("snappy: truncated literal".into());
                }
                out.extend_from_slice(&cur[..lit_len]);
                cur = &cur[lit_len..];
            }
            1 => {
                if cur.is_empty() {
                    return Err("snappy: truncated 1-byte copy".into());
                }
                let len = (((tag >> 2) & 0x07) as usize) + 4;
                let offset = ((((tag >> 5) as usize) << 8) | (cur[0] as usize)) as usize;
                cur = &cur[1..];
                copy_back(&mut out, offset, len)?;
            }
            2 => {
                if cur.len() < 2 {
                    return Err("snappy: truncated 2-byte copy".into());
                }
                let len = ((tag >> 2) as usize) + 1;
                let offset = u16::from_le_bytes([cur[0], cur[1]]) as usize;
                cur = &cur[2..];
                copy_back(&mut out, offset, len)?;
            }
            3 => {
                if cur.len() < 4 {
                    return Err("snappy: truncated 4-byte copy".into());
                }
                let len = ((tag >> 2) as usize) + 1;
                let offset = u32::from_le_bytes([cur[0], cur[1], cur[2], cur[3]]) as usize;
                cur = &cur[4..];
                copy_back(&mut out, offset, len)?;
            }
            _ => unreachable!(),
        }
    }
    if out.len() != expected_len {
        return Err(format!(
            "snappy: length mismatch (got {}, expected {expected_len})",
            out.len()
        ));
    }
    Ok(out)
}

fn copy_back(out: &mut Vec<u8>, offset: usize, len: usize) -> Result<(), String> {
    if offset == 0 || offset > out.len() {
        return Err("snappy: invalid back-reference offset".into());
    }
    for _ in 0..len {
        let b = out[out.len() - offset];
        out.push(b);
    }
    Ok(())
}
