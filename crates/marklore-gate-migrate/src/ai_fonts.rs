//! Electron `ai/` -> `marklore-gate.ai/` and `fonts/` -> `fonts/` migration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use marklore_ai::store::{is_lapsed, now};
use marklore_core::excluded::{excluded_key, normalize_excluded};
use marklore_core::paths::strip_verbatim_prefix;
use marklore_core::font_catalog::{FONT_FILES, FontFileSpec};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{WriteOutcome, backup_path, read_optional_json, write_atomic_raw, write_atomic_with_backup};

#[derive(Default)]
pub struct AiImport {
    pub ai_libraries: Vec<String>,
    pub excluded: Vec<String>,
    pub proposals: BTreeMap<String, Vec<u8>>,
    pub marks: BTreeMap<String, Vec<u8>>,
    pub access_bytes: Vec<u8>,
    pub has_ai_data: bool,
    pub mark_count: usize,
    pub mark_reply_count: usize,
    pub skipped_proposals: usize,
    pub dropped_paths: Vec<String>,
    pub corrupt_files: Vec<String>,
    pub unmapped_notes: Vec<String>,
}

pub fn collect_ai(
    from: &Path,
    settings_ai_libs: &[String],
    settings_exclude: &[String],
) -> AiImport {
    let mut out = AiImport::default();
    let ai_dir = from.join("ai");

    if ai_dir.join("context.json").is_file() {
        out.unmapped_notes.push("ai/context.json (ephemeral active-note context)".into());
    }
    if ai_dir.join("runs").is_dir() && has_json_files(&ai_dir.join("runs")) {
        out.unmapped_notes.push("ai/runs/ (transient background run logs)".into());
    }
    if ai_dir.join("sessions").is_dir() && has_json_files(&ai_dir.join("sessions")) {
        out.unmapped_notes.push("ai/sessions/ (live Electron MCP session records)".into());
    }

    // 1. access.json merged with session.json settings.
    let access_val = read_optional_json(&ai_dir.join("access.json"), "ai/access.json", &mut out.corrupt_files);
    if access_val.is_some() {
        out.has_ai_data = true;
    }

    let mut lib_entries: Vec<Value> = Vec::new();
    let mut lib_keys: BTreeSet<String> = BTreeSet::new();
    if let Some(arr) = access_val
        .as_ref()
        .and_then(|v| v.get("libraries"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let raw_path = item
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| item.as_str());
            let Some(raw) = raw_path else { continue };
            let plain = strip_verbatim_prefix(raw.trim());
            if plain.is_empty() {
                continue;
            }
            let key = excluded_key(&plain);
            if !lib_keys.insert(key) {
                continue;
            }
            if Path::new(&plain).is_dir() {
                out.ai_libraries.push(plain.clone());
                if let Some(obj) = item.as_object() {
                    let mut cloned = obj.clone();
                    cloned.insert("path".into(), json!(plain));
                    lib_entries.push(Value::Object(cloned));
                } else {
                    lib_entries.push(json!({ "path": plain }));
                }
            } else {
                out.dropped_paths.push(format!("ai library: {plain}"));
            }
        }
    }
    for p in settings_ai_libs {
        let plain = strip_verbatim_prefix(p.trim());
        if plain.is_empty() {
            continue;
        }
        let key = excluded_key(&plain);
        if lib_keys.insert(key) && Path::new(&plain).is_dir() {
            out.ai_libraries.push(plain.clone());
            lib_entries.push(json!({ "path": plain }));
        }
    }

    let mut raw_excluded: Vec<String> = settings_exclude.to_vec();
    if let Some(arr) = access_val
        .as_ref()
        .and_then(|v| v.get("excluded"))
        .and_then(Value::as_array)
    {
        for v in arr {
            if let Some(s) = v.as_str() {
                raw_excluded.push(s.to_owned());
            }
        }
    }
    for p in normalize_excluded(&raw_excluded) {
        if Path::new(&p).is_dir() {
            out.excluded.push(p);
        } else {
            out.dropped_paths.push(format!("ai excluded: {p}"));
        }
    }
    if !lib_entries.is_empty() || !out.excluded.is_empty() {
        out.has_ai_data = true;
    }
    let access_json = json!({
        "libraries": lib_entries,
        "excluded": out.excluded,
    });
    out.access_bytes = serde_json::to_vec_pretty(&access_json).unwrap_or_default();

    // 2. Unreviewed (pending, non-lapsed) proposals.
    let now_ms = now();
    let prop_dir = ai_dir.join("proposals");
    if let Ok(entries) = fs::read_dir(&prop_dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".json"))
                    .is_some_and(valid_id)
            })
            .collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let Some(val) = read_optional_json(&path, &format!("ai/proposals/{name}"), &mut out.corrupt_files)
            else {
                continue;
            };
            if val["status"] != "pending" || is_lapsed(&val, now_ms) {
                out.skipped_proposals += 1;
                continue;
            }
            let Some(raw_file) = val["file"].as_str() else {
                out.corrupt_files.push(format!("ai/proposals/{name} (missing file)"));
                continue;
            };
            let plain_file = strip_verbatim_prefix(raw_file.trim());
            let target_ok = if val["kind"] == "note" {
                Path::new(&plain_file)
                    .parent()
                    .is_some_and(Path::is_dir)
            } else {
                Path::new(&plain_file).is_file()
            };
            if !target_ok {
                out.dropped_paths.push(format!("proposal {name}: {plain_file}"));
                continue;
            }
            if let Ok(bytes) = serde_json::to_vec_pretty(&val) {
                out.proposals.insert(name, bytes);
                out.has_ai_data = true;
            }
        }
    }

    // 3. Marks (plus legacy open owner comments if not yet carried).
    let mut marks_by_file: BTreeMap<String, (String, Vec<Value>)> = BTreeMap::new();
    let marks_dir = ai_dir.join("marks");
    if let Ok(entries) = fs::read_dir(&marks_dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".json"))
                    .is_some_and(is_16_hex)
            })
            .collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let Some(val) = read_optional_json(&path, &format!("ai/marks/{name}"), &mut out.corrupt_files)
            else {
                continue;
            };
            let Some(raw_file) = val["file"].as_str() else {
                out.corrupt_files.push(format!("ai/marks/{name} (missing file)"));
                continue;
            };
            let Some(arr) = val["marks"].as_array() else {
                continue;
            };
            if arr.is_empty() {
                continue;
            }
            let plain_file = strip_verbatim_prefix(raw_file.trim());
            if !Path::new(&plain_file).is_file() {
                out.dropped_paths.push(format!("marks {name}: {plain_file}"));
                continue;
            }
            let hash_name = marks_hash_filename(Path::new(&plain_file));
            let entry = marks_by_file
                .entry(hash_name)
                .or_insert_with(|| (plain_file, Vec::new()));
            for m in arr {
                if let Some(id) = m["id"].as_str()
                    && !entry.1.iter().any(|x| x["id"] == id)
                {
                    entry.1.push(m.clone());
                } else if m["id"].is_null() {
                    entry.1.push(m.clone());
                }
            }
        }
    }

    if !marks_dir.join("from-comments").exists()
        && let Ok(entries) = fs::read_dir(ai_dir.join("comments"))
    {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".json"))
                    .is_some_and(is_16_hex)
            })
            .collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let Some(val) = read_optional_json(&path, &format!("ai/comments/{name}"), &mut out.corrupt_files)
            else {
                continue;
            };
            let (Some(raw_file), Some(threads)) = (val["file"].as_str(), val["threads"].as_array())
            else {
                continue;
            };
            let plain_file = strip_verbatim_prefix(raw_file.trim());
            if !Path::new(&plain_file).is_file() {
                out.dropped_paths.push(format!("comments {name}: {plain_file}"));
                continue;
            }
            let hash_name = marks_hash_filename(Path::new(&plain_file));
            for t in threads {
                let Some(messages) = t["messages"].as_array() else {
                    continue;
                };
                if t["by"] != "owner" || t["resolved"] == true || !t["quote"].is_string() {
                    continue;
                }
                let entry = marks_by_file
                    .entry(hash_name.clone())
                    .or_insert_with(|| (plain_file.clone(), Vec::new()));
                if entry.1.iter().any(|m| m["id"] == t["id"]) {
                    continue;
                }
                let body = messages
                    .iter()
                    .filter(|m| m["by"] == "owner")
                    .filter_map(|m| m["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let text = String::from_utf16_lossy(
                    &body.encode_utf16().take(5000).collect::<Vec<_>>(),
                );
                let mut mark = json!({
                    "id": t["id"],
                    "quote": t["quote"],
                    "prefix": t["prefix"].as_str().unwrap_or_default(),
                    "suffix": t["suffix"].as_str().unwrap_or_default(),
                    "text": text,
                });
                if let Some(created) = t.get("created") {
                    mark["created"] = created.clone();
                }
                entry.1.push(mark);
            }
        }
    }

    for (hash_name, (file_path, marks)) in marks_by_file {
        if marks.is_empty() {
            continue;
        }
        out.mark_count += marks.len();
        out.mark_reply_count += marks
            .iter()
            .filter(|m| m["answer"]["text"].as_str().is_some_and(|s| !s.is_empty()))
            .count();
        let doc = json!({ "file": file_path, "marks": marks });
        if let Ok(bytes) = serde_json::to_vec_pretty(&doc) {
            out.marks.insert(hash_name, bytes);
            out.has_ai_data = true;
        }
    }

    out
}

pub fn write_ai(to: &Path, ai: &AiImport) -> Result<(bool, bool), String> {
    if !ai.has_ai_data {
        return Ok((false, false));
    }
    let dst_ai = to.join("marklore-gate.ai");
    let mut desired: Vec<(PathBuf, &[u8])> = Vec::new();
    desired.push((dst_ai.join("access.json"), &ai.access_bytes));
    for (name, bytes) in &ai.proposals {
        desired.push((dst_ai.join("proposals").join(name), bytes));
    }
    for (name, bytes) in &ai.marks {
        desired.push((dst_ai.join("marks").join(name), bytes));
    }

    let any_diff = desired
        .iter()
        .any(|(p, bytes)| fs::read(p).ok().as_deref() != Some(*bytes));
    if !any_diff {
        return Ok((false, false));
    }

    let mut backed_up = false;
    if dst_ai.is_dir() {
        let bak = backup_path(&dst_ai);
        if !bak.exists() {
            copy_dir_atomic(&dst_ai, &bak)
                .map_err(|e| format!("Failed backing up {}: {e}", dst_ai.display()))?;
            backed_up = true;
        }
    }

    for (path, bytes) in desired {
        if fs::read(&path).ok().as_deref() != Some(bytes) {
            write_atomic_raw(&path, bytes)
                .map_err(|e| format!("Failed writing {}: {e}", path.display()))?;
        }
    }
    Ok((true, backed_up))
}

fn copy_dir_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("ai.bak");
    let staging = parent.join(format!("{name}.tmp.{}", std::process::id()));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    copy_dir_recursive(src, &staging)?;
    if let Err(e) = fs::rename(&staging, dst) {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ft.is_file() {
            let bytes = fs::read(entry.path())?;
            write_atomic_raw(&target, &bytes)?;
        }
    }
    Ok(())
}

fn has_json_files(dir: &Path) -> bool {
    fs::read_dir(dir).ok().is_some_and(|entries| {
        entries.flatten().any(|e| {
            e.path()
                .extension()
                .and_then(|ext| ext.to_str())
                == Some("json")
        })
    })
}

fn is_16_hex(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_id(id: &str) -> bool {
    id.split_once('-').is_some_and(|(prefix, suffix)| {
        (6..=20).contains(&prefix.len())
            && prefix
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
            && suffix.len() == 6
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn marks_hash_filename(file: &Path) -> String {
    let abs = clean_absolute(file);
    let lower = abs.to_string_lossy().to_lowercase();
    let digest = format!("{:x}", Sha256::digest(lower.as_bytes()));
    format!("{}.json", &digest[..16])
}

fn clean_absolute(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut clean = PathBuf::new();
    for component in abs.components() {
        match component {
            std::path::Component::ParentDir if clean.file_name().is_some() => {
                clean.pop();
            }
            std::path::Component::ParentDir | std::path::Component::CurDir => {}
            other => clean.push(other),
        }
    }
    clean
}

#[derive(Default)]
pub struct FontsImport {
    pub valid_files: Vec<(String, String, u64)>, // (file_name, sha256, size)
    pub corrupt_files: Vec<String>,
}

pub fn scan_fonts(from: &Path) -> FontsImport {
    scan_fonts_with_catalog(from, FONT_FILES)
}

pub fn scan_fonts_with_catalog(from: &Path, catalog: &[FontFileSpec]) -> FontsImport {
    let mut out = FontsImport::default();
    let src_dir = from.join("fonts");
    if !src_dir.is_dir() {
        return out;
    }
    for spec in catalog {
        let p = src_dir.join(spec.file);
        if !p.is_file() {
            continue;
        }
        match verify_font_file(&p, spec) {
            Ok(true) => out
                .valid_files
                .push((spec.file.to_string(), spec.sha256.to_string(), spec.size)),
            Ok(false) => out
                .corrupt_files
                .push(format!("fonts/{} (size/sha256 mismatch)", spec.file)),
            Err(e) => out.corrupt_files.push(format!("fonts/{} ({e})", spec.file)),
        }
    }
    out
}

pub fn write_fonts(
    from: &Path,
    to: &Path,
    fonts: &FontsImport,
) -> Result<(Vec<String>, Vec<String>), String> {
    if fonts.valid_files.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let src_dir = from.join("fonts");
    let dst_dir = to.join("fonts");
    fs::create_dir_all(&dst_dir)
        .map_err(|e| format!("Failed creating {}: {e}", dst_dir.display()))?;

    let mut written = Vec::new();
    let mut backed_up = Vec::new();
    let mut records = read_existing_verified(&dst_dir.join("verified.json"));
    let mut records_changed = false;

    for (file_name, sha256, size) in &fonts.valid_files {
        let src_path = src_dir.join(file_name);
        let dst_path = dst_dir.join(file_name);
        let already_matches = fs::metadata(&dst_path).is_ok_and(|m| m.len() == *size)
            && file_sha256(&dst_path).ok().as_deref() == Some(sha256.as_str());
        if !already_matches {
            let bytes = fs::read(&src_path)
                .map_err(|e| format!("Failed reading {}: {e}", src_path.display()))?;
            let outcome = write_atomic_with_backup(&dst_path, &bytes)
                .map_err(|e| format!("Failed writing {}: {e}", dst_path.display()))?;
            if let WriteOutcome::Written { backed_up: bak } = outcome {
                let rel = format!("fonts/{file_name}");
                written.push(rel.clone());
                if bak {
                    backed_up.push(rel);
                }
            }
        }

        let meta = fs::metadata(&dst_path)
            .map_err(|e| format!("Failed stating {}: {e}", dst_path.display()))?;
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let prev = records.get(file_name);
        let needs_record = prev.is_none_or(|p| {
            p.0 != *sha256 || p.1 != *size || (p.2 - mtime_ms).abs() >= 0.5
        });
        if needs_record {
            records.insert(file_name.clone(), (sha256.clone(), *size, mtime_ms));
            records_changed = true;
        }
    }

    let verified_path = dst_dir.join("verified.json");
    if records_changed || !verified_path.is_file() {
        let encoded = format_verified_json(&records);
        let outcome = write_atomic_with_backup(&verified_path, encoded.as_bytes())
            .map_err(|e| format!("Failed writing {}: {e}", verified_path.display()))?;
        if let WriteOutcome::Written { backed_up: bak } = outcome {
            written.push("fonts/verified.json".into());
            if bak {
                backed_up.push("fonts/verified.json".into());
            }
        }
    }

    Ok((written, backed_up))
}

fn verify_font_file(path: &Path, spec: &FontFileSpec) -> std::io::Result<bool> {
    let meta = fs::metadata(path)?;
    if meta.len() != spec.size {
        return Ok(false);
    }
    Ok(file_sha256(path)? == spec.sha256)
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn read_existing_verified(path: &Path) -> BTreeMap<String, (String, u64, f64)> {
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (file, val) in map {
        let Some(entry) = val.as_object() else { continue };
        let Some(sha256) = entry.get("sha256").and_then(Value::as_str) else { continue };
        let Some(size) = entry.get("size").and_then(Value::as_u64) else { continue };
        let Some(mtime_ms) = entry.get("mtimeMs").and_then(Value::as_f64) else { continue };
        if size > 0 && mtime_ms.is_finite() {
            out.insert(file, (sha256.to_string(), size, mtime_ms));
        }
    }
    out
}

fn format_verified_json(records: &BTreeMap<String, (String, u64, f64)>) -> String {
    let mut json = String::from("{\n");
    for (idx, (file, (sha256, size, mtime_ms))) in records.iter().enumerate() {
        if idx > 0 {
            json.push_str(",\n");
        }
        use std::fmt::Write as _;
        let _ = write!(
            json,
            " {}: {{\"sha256\": {}, \"size\": {}, \"mtimeMs\": {:.3}}}",
            serde_json::json!(file),
            serde_json::json!(sha256),
            size,
            mtime_ms,
        );
    }
    json.push_str("\n}\n");
    json
}
