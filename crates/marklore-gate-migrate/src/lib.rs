//! Read-only importer from an Electron Marklore profile folder into a native
//! gate data folder.

pub mod ai_fonts;
#[allow(unsafe_code)]
pub mod guard;
pub mod leveldb;
pub mod session;
pub mod settings;

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use marklore_core::font_catalog::{FONT_FILES, FontFileSpec};
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct MigrationReport {
    pub dry_run: bool,
    pub from: String,
    pub to: String,
    pub settings_mapped: usize,
    pub unknown_settings: Vec<String>,
    pub library_count: usize,
    pub tab_count: usize,
    pub tab_group_count: usize,
    pub draft_count: usize,
    pub recent_count: usize,
    pub image_dir_count: usize,
    pub start_fold_count: usize,
    pub skipped_ephemeral_folds: usize,
    pub ai_library_count: usize,
    pub proposal_count: usize,
    pub skipped_proposals: usize,
    pub mark_count: usize,
    pub mark_reply_count: usize,
    pub font_count: usize,
    pub backups_dir: Option<String>,
    pub backups_file_count: usize,
    pub dropped_paths: Vec<String>,
    pub corrupt_files: Vec<String>,
    pub unmapped_notes: Vec<String>,
    pub written_files: Vec<String>,
    pub backed_up_files: Vec<String>,
}

impl MigrationReport {
    pub fn format_summary(&self) -> String {
        let mode = if self.dry_run { "DRY RUN (no files written)" } else { "IMPORT COMPLETE" };
        let mut lines = vec![format!("{mode}: {} -> {}", self.from, self.to)];
        let found = [
            format!("settings={}", self.settings_mapped),
            format!("libraries={}", self.library_count),
            format!("tabs={} (groups={}, drafts={})", self.tab_count, self.tab_group_count, self.draft_count),
            format!("recent={}, image-dirs={}", self.recent_count, self.image_dir_count),
            format!("start-folds={}", self.start_fold_count),
            format!("ai-libraries={}, pending-proposals={}", self.ai_library_count, self.proposal_count),
            format!("marks={} (with replies={})", self.mark_count, self.mark_reply_count),
            format!("downloaded-fonts={}", self.font_count),
        ];
        push_list(&mut lines, "Found:", &found);

        if !self.written_files.is_empty() {
            push_list(&mut lines, "Written to gate folder:", &self.written_files);
        }
        if !self.backed_up_files.is_empty() {
            push_list(&mut lines, "Previous gate files kept as *.before-import:", &self.backed_up_files);
        }
        if let Some(dir) = &self.backups_dir {
            lines.push(format!(
                "Not moved (backups left in place): {dir} ({} files)",
                self.backups_file_count
            ));
        }
        if !self.unknown_settings.is_empty() {
            push_list(&mut lines, "Unknown Electron settings keys skipped:", &self.unknown_settings);
        }
        if !self.unmapped_notes.is_empty() {
            push_list(&mut lines, "Not imported (no gate equivalent / ephemeral):", &self.unmapped_notes);
        }
        if self.skipped_ephemeral_folds > 0 {
            lines.push(format!(
                "Skipped ephemeral start-page fold keys (not folder/deep): {}",
                self.skipped_ephemeral_folds
            ));
        }
        if self.skipped_proposals > 0 {
            lines.push(format!(
                "Skipped non-pending or lapsed proposals: {}",
                self.skipped_proposals
            ));
        }
        if !self.dropped_paths.is_empty() {
            let head = format!("Dropped non-existent paths ({}):", self.dropped_paths.len());
            push_list(&mut lines, &head, &self.dropped_paths);
        }
        if !self.corrupt_files.is_empty() {
            let head = format!("Skipped missing/corrupt files ({}):", self.corrupt_files.len());
            push_list(&mut lines, &head, &self.corrupt_files);
        }

        lines.push(
            "Reminder: if an AI assistant still points at the Electron app, open Settings -> AI 助手 in Marklore and press its reconnect button (this tool never edits assistant configs)."
                .into(),
        );
        lines.join("\n")
    }
}

/// A heading line, then one indented line per item.
fn push_list(lines: &mut Vec<String>, head: &str, items: &[String]) {
    lines.push(head.to_string());
    lines.extend(items.iter().map(|item| format!("  - {item}")));
}

pub fn migrate(from: &Path, to: &Path, dry_run: bool) -> Result<MigrationReport, String> {
    migrate_with_font_catalog(from, to, dry_run, FONT_FILES)
}

pub fn migrate_with_font_catalog(
    from: &Path,
    to: &Path,
    dry_run: bool,
    font_catalog: &[FontFileSpec],
) -> Result<MigrationReport, String> {
    guard::check_folders_idle(from, to)?;

    let mut corrupt_files = Vec::new();
    let session_val = read_optional_json(&from.join("session.json"), "session.json", &mut corrupt_files);
    let recent_val = read_optional_json(&from.join("recent.json"), "recent.json", &mut corrupt_files);
    let desktop_val = read_optional_json(
        &from.join("desktop-settings.json"),
        "desktop-settings.json",
        &mut corrupt_files,
    );
    let text_rendering_val = read_optional_json(
        &from.join("text-rendering.json"),
        "text-rendering.json",
        &mut corrupt_files,
    );

    let session_imp = session::import_session(session_val.as_ref());
    let recent_imp = session::import_recent(recent_val.as_ref());
    let mut settings_imp = settings::import_settings(
        session_val.as_ref(),
        desktop_val.as_ref(),
        text_rendering_val.as_ref(),
        &session_imp.roots,
    );
    let folds_imp = leveldb::import_start_folds(from);
    let ai_imp = ai_fonts::collect_ai(
        from,
        &settings_imp.settings.ai_libraries,
        &settings_imp.settings.search_exclude,
    );
    let fonts_imp = ai_fonts::scan_fonts_with_catalog(from, font_catalog);

    // Keep settings' ai_libraries/search_exclude consistent with access.json.
    settings_imp.settings.ai_libraries = ai_imp.ai_libraries.clone();
    settings_imp.settings.search_exclude = ai_imp.excluded.clone();

    let mut dropped = BTreeSet::new();
    for p in session_imp
        .dropped_paths
        .iter()
        .chain(&recent_imp.dropped_paths)
        .chain(&settings_imp.dropped_paths)
        .chain(&folds_imp.dropped_paths)
        .chain(&ai_imp.dropped_paths)
    {
        dropped.insert(p.clone());
    }

    corrupt_files.extend(folds_imp.corrupt_files.iter().cloned());
    corrupt_files.extend(ai_imp.corrupt_files.iter().cloned());
    corrupt_files.extend(fonts_imp.corrupt_files.iter().cloned());

    let mut unmapped_notes = settings_imp.unmapped_notes.clone();
    if from.join("last-move.json").is_file() {
        unmapped_notes.push("last-move.json (undo move history kept separate)".into());
    }
    if session_val
        .as_ref()
        .and_then(|v| v.get("tabs"))
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|t| t.get("pane").is_some_and(|p| !p.is_null()))
        })
    {
        unmapped_notes.push("tab.pane (transient split pane focus)".into());
    }
    if session_imp.skipped_tabs > 0 {
        unmapped_notes.push(format!("{} extra tabs beyond 100-tab cap", session_imp.skipped_tabs));
    }
    unmapped_notes.extend(ai_imp.unmapped_notes.iter().cloned());

    let (backups_dir, backups_file_count) = count_backups(&from.join("backups"));

    let mut report = MigrationReport {
        dry_run,
        from: from.display().to_string(),
        to: to.display().to_string(),
        settings_mapped: settings_imp.mapped_count,
        unknown_settings: settings_imp.unknown_keys.clone(),
        library_count: session_imp.roots.len(),
        tab_count: session_imp.tabs.len(),
        tab_group_count: session_imp.groups.len(),
        draft_count: session_imp.draft_count,
        recent_count: recent_imp.count,
        image_dir_count: session_imp.image_dirs.len(),
        start_fold_count: folds_imp.folds.len(),
        skipped_ephemeral_folds: folds_imp.skipped_ephemeral,
        ai_library_count: ai_imp.ai_libraries.len(),
        proposal_count: ai_imp.proposals.len(),
        skipped_proposals: ai_imp.skipped_proposals,
        mark_count: ai_imp.mark_count,
        mark_reply_count: ai_imp.mark_reply_count,
        font_count: fonts_imp.valid_files.len(),
        backups_dir,
        backups_file_count,
        dropped_paths: dropped.into_iter().collect(),
        corrupt_files,
        unmapped_notes,
        written_files: Vec::new(),
        backed_up_files: Vec::new(),
    };

    if !dry_run {
        fs::create_dir_all(to)
            .map_err(|e| format!("Could not create destination folder {}: {e}", to.display()))?;

        if settings_imp.any_source || !session_imp.roots.is_empty() || !ai_imp.ai_libraries.is_empty() {
            let dst = to.join("marklore-gate.settings");
            let encoded = settings_imp.settings.serialize();
            let outcome = write_atomic_with_backup(&dst, encoded.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            record_write(&mut report, "marklore-gate.settings", outcome);
        }

        if let Some(encoded) = session_imp.encode_session() {
            let dst = to.join("marklore-gate.session");
            let outcome = write_atomic_with_backup(&dst, encoded.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            record_write(&mut report, "marklore-gate.session", outcome);
        }

        if let Some(encoded) = recent_imp.encoded {
            let dst = to.join("marklore-gate.recent");
            let outcome = write_atomic_with_backup(&dst, encoded.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            record_write(&mut report, "marklore-gate.recent", outcome);
        }

        if let Some(encoded) = session_imp.encode_image_dirs() {
            let dst = to.join("marklore-gate.image-dirs");
            let outcome = write_atomic_with_backup(&dst, encoded.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            record_write(&mut report, "marklore-gate.image-dirs", outcome);
        }

        if let Some(encoded) = folds_imp.encode_json() {
            let dst = to.join("marklore-gate.start-folds");
            let outcome = write_atomic_with_backup(&dst, encoded.as_bytes())
                .map_err(|e| format!("Failed writing {}: {e}", dst.display()))?;
            record_write(&mut report, "marklore-gate.start-folds", outcome);
        }

        let (ai_written, ai_backed_up) = ai_fonts::write_ai(to, &ai_imp)?;
        if ai_written {
            report.written_files.push("marklore-gate.ai".into());
        }
        if ai_backed_up {
            report.backed_up_files.push("marklore-gate.ai".into());
        }

        let (font_written, font_backed_up) = ai_fonts::write_fonts(from, to, &fonts_imp)?;
        report.written_files.extend(font_written);
        report.backed_up_files.extend(font_backed_up);
    }

    Ok(report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Unchanged,
    Written { backed_up: bool },
}

fn record_write(report: &mut MigrationReport, rel: &str, outcome: WriteOutcome) {
    match outcome {
        WriteOutcome::Unchanged => {}
        WriteOutcome::Written { backed_up } => {
            report.written_files.push(rel.to_string());
            if backed_up {
                report.backed_up_files.push(rel.to_string());
            }
        }
    }
}

pub fn read_optional_json(path: &Path, label: &str, corrupt: &mut Vec<String>) -> Option<Value> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            corrupt.push(format!("{label} ({e})"));
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_start_matches('\u{feff}');
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) if !v.is_null() => Some(v),
        Ok(_) => {
            corrupt.push(format!("{label} (null JSON)"));
            None
        }
        Err(e) => {
            corrupt.push(format!("{label} ({e})"));
            None
        }
    }
}

pub fn backup_path(target: &Path) -> std::path::PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".before-import");
    std::path::PathBuf::from(name)
}

pub fn write_atomic_with_backup(path: &Path, bytes: &[u8]) -> std::io::Result<WriteOutcome> {
    if let Ok(existing) = fs::read(path) {
        if existing == bytes {
            return Ok(WriteOutcome::Unchanged);
        }
    }
    let mut backed_up = false;
    if path.is_file() {
        let bak = backup_path(path);
        if !bak.exists() {
            let existing = fs::read(path)?;
            write_atomic_raw(&bak, &existing)?;
            backed_up = true;
        }
    }
    write_atomic_raw(path, bytes)?;
    Ok(WriteOutcome::Written { backed_up })
}

pub fn write_atomic_raw(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("migrate");
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!("{name}.tmp.{pid}.{seq}"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut file) => {
                let res = (|| -> std::io::Result<()> {
                    file.write_all(bytes)?;
                    file.flush()?;
                    file.sync_all()?;
                    drop(file);
                    fs::rename(&temp, path)
                })();
                if res.is_err() {
                    let _ = fs::remove_file(&temp);
                }
                return res;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file",
    ))
}

fn count_backups(dir: &Path) -> (Option<String>, usize) {
    if !dir.is_dir() {
        return (None, 0);
    }
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                count += 1;
            }
        }
    }
    (Some(dir.display().to_string()), count)
}

#[cfg(test)]
mod tests;
