use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use crate::backlinks::same_path as same_path_ci;
use crate::backups;
use crate::i18n::{t, tf};
use crate::library;
use crate::index_list::{self, FolderNames, IndexScan};
use crate::backlinks::split_str_path;
use super::fs_io::{
    open_rewrite_file_with, read_open_file_held, replace_tree_file_checked_with,
};
use super::*;

pub(super) fn finalize_draft_patches(
    draft_map: HashMap<String, (PathBuf, String, String)>,
) -> Vec<DraftPatch> {
    let mut draft_patches: Vec<DraftPatch> = draft_map
        .into_values()
        .filter(|(_, before, after)| before != after)
        .map(|(path, before, after)| DraftPatch::from_texts(path, before, after))
        .collect();
    draft_patches.sort_by(|a, b| {
        path_key(&a.path.to_string_lossy()).cmp(&path_key(&b.path.to_string_lossy()))
    });
    draft_patches
}

/// `prepare_link_rewrites` for an operation without a listing of its own.
pub(super) fn prepare_move_link_rewrites(
    all_notes: Vec<PathBuf>,
    moves_str: &[(String, String)],
    twins: &CaseTwins,
    drafts: &HashMap<String, String>,
    draft_map: &mut HashMap<String, (PathBuf, String, String)>,
    disk_writes: &mut Vec<PreparedDiskWrite>,
    unchecked: &mut Vec<PathBuf>,
) -> Result<HashSet<String>, String> {
    prepare_link_rewrites(&mut Listings::default(), all_notes, moves_str, twins, drafts, draft_map, disk_writes, unchecked)
}

/// Plans the new links of `all_notes` after `moves_str`: of a draft in
/// `draft_map`, of a saved note in `disk_writes`. Gives the drafts changed.
fn prepare_link_rewrites(
    folders: &mut Listings,
    all_notes: Vec<PathBuf>,
    moves_str: &[(String, String)],
    twins: &CaseTwins,
    drafts: &HashMap<String, String>,
    draft_map: &mut HashMap<String, (PathBuf, String, String)>,
    disk_writes: &mut Vec<PreparedDiskWrite>,
    unchecked: &mut Vec<PathBuf>,
) -> Result<HashSet<String>, String> {
    let mut rewritten_drafts = HashSet::new();
    for note in all_notes {
        let orig_str = note.to_string_lossy().into_owned();
        let now_str = twins.moved_path(&orig_str, moves_str);
        let now_path = PathBuf::from(&now_str);
        let orig_key = path_key(&orig_str);
        if let Some(dtext) = drafts.get(&orig_key) {
            let now_key = path_key(&now_str);
            let base = draft_map
                .get(&now_key)
                .map(|(_, _, cur)| cur.as_str())
                .unwrap_or(dtext.as_str());
            let res = rewrite_links(base, &now_str, &orig_str, moves_str, twins, &[]);
            if res.count > 0 {
                rewritten_drafts.insert(now_key.clone());
                if let Some((_, _, cur)) = draft_map.get_mut(&now_key) {
                    *cur = res.text;
                } else {
                    draft_map.insert(now_key, (now_path, dtext.clone(), res.text));
                }
            }
        } else {
            upsert_disk_write(folders, disk_writes, &note, now_path, None, true, unchecked, |t| {
                let res = rewrite_links(t, &now_str, &orig_str, moves_str, twins, &[]);
                (res.count > 0).then_some(res.text)
            })?;
        }
    }
    Ok(rewritten_drafts)
}

/// Makes the moves in order. When one fails, those before it are moved back;
/// one that cannot go back stays in the undo record (`batch_error`).
pub(super) fn relocate_batch_or_rollback(
    planned_moves: &[(PathBuf, PathBuf)],
    pre_move_ids: &[Option<FileIdentity>],
    last_move_path: Option<&Path>,
    prev_last_move: Option<Vec<u8>>,
    partial_undo: impl FnOnce(Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>, Vec<FileRewriteRecord>) -> UndoBatch,
    mut before_move: impl FnMut(usize),
) -> Result<(), BatchError> {
    for (i, ((src, dst), exp_id)) in planned_moves.iter().zip(pre_move_ids).enumerate() {
        before_move(i);
        if let Err(e) = relocate_path_checked(src, dst, exp_id.as_ref()) {
            let mut stopped = WriteDrift {
                file: file_label(src),
                reason: None,
                report: RollbackReport::default(),
                rolled_back_ids: Vec::new(),
                remaining_writes: Vec::new(),
            };
            let remaining = roll_back_moves(&planned_moves[..i], &pre_move_ids[..i], &mut stopped);
            return Err(batch_error(stopped, &e, &e, remaining, last_move_path, prev_last_move, partial_undo));
        }
    }
    Ok(())
}

pub(super) struct AppliedDiskWrites {
    pub(super) writes: Vec<FileRewriteRecord>,
    pub(super) rewritten_paths: Vec<PathBuf>,
    pub(super) link_count: usize,
    pub(super) other_count: usize,
    pub(super) disk_rewrites: Vec<(PathBuf, String, String)>,
    pub(super) failed: Vec<String>,
}

/// Backups cover the whole operation before any writes. Beyond the first
/// chunk, the preparation reads are previews: verify their identity and
/// bytes against a fresh read and keep that handle through the write.
pub(super) fn write_prepared_disk_chunks<'a>(
    disk_writes: &'a [PreparedDiskWrite],
    planned_backups: Vec<Result<(PathBuf, FileRewriteRecord), String>>,
    before_write: impl FnMut(usize, &Path) + 'a,
) -> impl Iterator<Item = (&'a PreparedDiskWrite, Result<FileRewriteRecord, ReplaceCheckedError>)> + 'a {
    write_prepared_disk_chunks_with(
        disk_writes,
        planned_backups,
        before_write,
        replace_file_atomic_checked_detailed,
    )
}

pub(super) fn write_prepared_disk_chunks_with<'a>(
    disk_writes: &'a [PreparedDiskWrite],
    planned_backups: Vec<Result<(PathBuf, FileRewriteRecord), String>>,
    mut before_write: impl FnMut(usize, &Path) + 'a,
    mut replacer: impl FnMut(&Path, &[u8], Option<&FileIdentity>, Option<&HeldFile>, &[u8]) -> Result<Option<FileIdentity>, ReplaceCheckedError> + 'a,
) -> impl Iterator<Item = (&'a PreparedDiskWrite, Result<FileRewriteRecord, ReplaceCheckedError>)> + 'a {
    let mut backups = planned_backups.into_iter();
    disk_writes
        .chunks(HELD_FILES_MAX)
        .enumerate()
        .flat_map(move |(chunk_index, chunk)| {
            chunk
                .iter()
                .zip(backups.by_ref())
                .map(|(w, planned)| {
                    let ready = planned.map_err(ReplaceCheckedError::Io).and_then(|(_, record)| {
                        let held = if chunk_index == 0 {
                            w.held.clone()
                        } else {
                            let (bytes, id, held) = read_file_held(&w.now_path)
                                .map_err(ReplaceCheckedError::Drifted)?;
                            if w.expected_id.as_ref() != Some(&id) || bytes != w.before_bytes {
                                return Err(ReplaceCheckedError::Drifted(
                                    t("关联文件刚被修改，请重试").to_string(),
                                ));
                            }
                            held_for_write(&w.orig_path, &w.now_path, held)
                        };
                        Ok((record, held))
                    });
                    (w, ready)
                })
                .collect::<Vec<_>>()
        })
        .enumerate()
        .map(move |(index, (w, ready))| {
            before_write(index, &w.now_path);
            let result = ready.and_then(|(mut record, held)| {
                record.after_id = replacer(
                    &w.now_path,
                    &w.before_bytes,
                    w.expected_id.as_ref(),
                    held.as_ref(),
                    &w.after_bytes,
                )?;
                Ok(record)
            });
            if let Some(held) = &w.held {
                held.release();
            }
            (w, result)
        })
}

/// A write that found its file changed by another program: the writes made
/// before it are put back (`roll_back_writes`), the rest never made, and the
/// caller puts back its moves (`roll_back_moves`).
pub(super) struct WriteDrift {
    /// The file where writing stopped.
    pub(super) file: String,
    /// Non-drift write error message, or `None` when another program changed the file.
    pub(super) reason: Option<String>,
    pub(super) report: RollbackReport,
    /// The identities the files put back took.
    pub(super) rolled_back_ids: Vec<(PathBuf, Option<FileIdentity>)>,
    /// Writes that could not be put back, for a partial undo record.
    pub(super) remaining_writes: Vec<FileRewriteRecord>,
}

/// Puts back the writes in `written` (latest first) after `file` failed:
/// one already changed again by another program is left as it is.
pub(super) fn roll_back_writes(
    file: String,
    reason: Option<String>,
    written: &[(&PreparedDiskWrite, FileRewriteRecord)],
    labels: &BatchLabels,
) -> WriteDrift {
    let mut drift = WriteDrift {
        file,
        reason,
        report: RollbackReport::default(),
        rolled_back_ids: Vec::new(),
        remaining_writes: Vec::new(),
    };
    for (w, rec) in written.iter().rev() {
        let label = labels.label(&w.now_path);
        let Some(expected_after_id) = rec.after_id.as_ref() else {
            drift.report.failed_files.push(label);
            drift.remaining_writes.push(rec.clone());
            continue;
        };
        let result = restore_written(&w.now_path, expected_after_id, &w.after_bytes, &w.before_bytes);
        if result.is_err() {
            drift.report.unrestored_ids.insert(w.now_path.clone(), expected_after_id.clone());
        }
        match result {
            Ok(restored) => {
                drift.rolled_back_ids.push((w.now_path.clone(), restored.id));
                drift.report.kept_asides.extend(restored.kept_aside);
            }
            Err(RestoreWrittenError::Changed) => {
                drift.report.skipped_modified.push(label);
            }
            Err(RestoreWrittenError::Failed(e)) => {
                drift.report.failed_files.push(format!("{label}: {e}"));
                drift.remaining_writes.push(rec.clone());
            }
            Err(RestoreWrittenError::KeptAside(aside, e)) => {
                drift.report.failed_files.push(format!("{label}: {e}"));
                drift.report.kept_asides.push(aside);
                drift.remaining_writes.push(rec.clone());
            }
        }
    }
    drift
}

/// Moves back, latest first, the moves made before `drift`. A moved file
/// whose write was put back is expected with the identity that took.
/// Returns the moves that stay made, in their order, with their identities.
pub(super) fn roll_back_moves(
    moves: &[(PathBuf, PathBuf)],
    move_ids: &[Option<FileIdentity>],
    drift: &mut WriteDrift,
) -> (Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>) {
    let (mut remaining_moves, mut remaining_ids) = (Vec::new(), Vec::new());
    for ((src, dst), id) in moves.iter().zip(move_ids.iter()).rev() {
        let expected = drift
            .rolled_back_ids
            .iter()
            .find(|(p, _)| same_path_ci(p, dst))
            .map(|(_, id)| id.as_ref())
            .unwrap_or(id.as_ref());
        if relocate_path_checked(dst, src, expected).is_err() {
            drift.report.failed_move(src, dst, expected);
            remaining_moves.push((src.clone(), dst.clone()));
            remaining_ids.push(expected.cloned());
        } else {
            drift.report.follow_move(dst, src);
            // A write left in place moved back with it: the record of what
            // stays applied names it where it is now.
            for rec in &mut drift.remaining_writes {
                if let Ok(rest) = rec.path.strip_prefix(dst) {
                    rec.path = if rest.as_os_str().is_empty() { src.clone() } else { src.join(rest) };
                }
            }
        }
    }
    remaining_moves.reverse();
    remaining_ids.reverse();
    (remaining_moves, remaining_ids)
}

/// Only an incomplete rollback supersedes the previous in-memory undo on error.
#[derive(Debug)]
pub enum BatchError {
    Failed(String),
    Incomplete {
        message: String,
        undo: Option<Box<UndoBatch>>,
        /// Confirmed at their destinations even if the undo record could not be saved.
        moves: Vec<(PathBuf, PathBuf)>,
        case_twins: CaseTwins,
    },
}

impl From<String> for BatchError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for BatchError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(message) | Self::Incomplete { message, .. } => f.write_str(message),
        }
    }
}

/// `batch_error` after a file was found changed by another program or a
/// coupled write failed.
pub(super) fn drift_error(
    mut drift: WriteDrift,
    remaining: (Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>),
    last_move_path: Option<&Path>,
    prev_last_move: Option<Vec<u8>>,
    partial_undo: impl FnOnce(Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>, Vec<FileRewriteRecord>) -> UndoBatch,
) -> BatchError {
    let err = drift.reason.take();
    let undone_io;
    let (reason, undone) = match err.as_deref() {
        Some(msg) => {
            undone_io = format!("{}: {msg}", drift.file);
            (msg, undone_io.as_str())
        }
        None => (t("文件在写入前变化"), t("关联文件刚被修改，请重试")),
    };
    batch_error(drift, reason, undone, remaining, last_move_path, prev_last_move, partial_undo)
}

/// The error a batch ends with after its rollback: `undone` when nothing of
/// the batch is left, and the undo record from before it returns, also where
/// a file keeps what another program saved. Else what stays applied is kept
/// as the undo record (`partial_undo` gets the moves, their identities and
/// the writes that stay), and the error names `drift.file` with `reason`.
fn batch_error(
    drift: WriteDrift,
    reason: &str,
    undone: &str,
    remaining: (Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>),
    last_move_path: Option<&Path>,
    prev_last_move: Option<Vec<u8>>,
    partial_undo: impl FnOnce(Vec<(PathBuf, PathBuf)>, Vec<Option<FileIdentity>>, Vec<FileRewriteRecord>) -> UndoBatch,
) -> BatchError {
    // Each failure of the rollback leaves its move or write in the record.
    if drift.report.failed_files.is_empty() && drift.report.failed_moves.is_empty() {
        let mut parts = vec![undone.to_string()];
        if !drift.report.is_clean() {
            parts.push(drift.report.details());
        }
        if let Some(lmp) = last_move_path {
            parts.extend(restore_previous_last_move(lmp, prev_last_move).err());
        }
        return parts.join(t("；")).into();
    }
    let (moves, move_ids) = remaining;
    let batch = partial_undo(moves, move_ids, drift.remaining_writes);
    if let Some(lmp) = last_move_path
        && let Err(e) = batch.save_locked(lmp)
    {
        let msg = drift.report.format_unsaved_error(&drift.file, reason, &e.to_string());
        return drift.report.incomplete(UndoBatch::invalidate_preflight(lmp, msg), None);
    }
    let message = drift.report.format_kept_error(&drift.file, reason);
    drift.report.incomplete(message, Some(Box::new(batch)))
}

/// Writes `disk_writes` in order. A file found changed by another program
/// stops the batch: the writes before it are put back and returned as a
/// `WriteDrift` for the caller to finish the rollback. Of the first `together`
/// writes, which hand text from one file to another, any failure does.
pub(super) fn apply_prepared_disk_writes(
    root: Option<&Path>,
    disk_writes: &[PreparedDiskWrite],
    planned_backups: Vec<Result<(PathBuf, FileRewriteRecord), String>>,
    all_rewritten_paths: bool,
    together: usize,
    before_write: impl FnMut(usize, &Path),
) -> Result<AppliedDiskWrites, WriteDrift> {
    apply_prepared_disk_writes_with(
        root,
        disk_writes,
        planned_backups,
        all_rewritten_paths,
        together,
        before_write,
        replace_file_atomic_checked_detailed,
    )
}

pub(super) fn apply_prepared_disk_writes_with(
    root: Option<&Path>,
    disk_writes: &[PreparedDiskWrite],
    planned_backups: Vec<Result<(PathBuf, FileRewriteRecord), String>>,
    all_rewritten_paths: bool,
    together: usize,
    before_write: impl FnMut(usize, &Path),
    replacer: impl FnMut(&Path, &[u8], Option<&FileIdentity>, Option<&HeldFile>, &[u8]) -> Result<Option<FileIdentity>, ReplaceCheckedError>,
) -> Result<AppliedDiskWrites, WriteDrift> {
    let labels = BatchLabels::new(root, disk_writes.iter().map(|w| w.now_path.as_path()));
    let mut out = AppliedDiskWrites {
        writes: Vec::new(),
        rewritten_paths: Vec::new(),
        link_count: 0,
        other_count: 0,
        disk_rewrites: Vec::new(),
        failed: Vec::new(),
    };
    let mut written: Vec<(&PreparedDiskWrite, FileRewriteRecord)> = Vec::new();
    for (ix, (w, result)) in write_prepared_disk_chunks_with(disk_writes, planned_backups, before_write, replacer).enumerate() {
        let label = labels.label(&w.now_path);
        let rec_res = match result {
            Err(ReplaceCheckedError::Drifted(_)) => {
                return Err(roll_back_writes(label, None, &written, &labels));
            }
            Err(ReplaceCheckedError::Io(msg)) if ix < together => {
                return Err(roll_back_writes(label, Some(msg), &written, &labels));
            }
            other => other.map(Some).map_err(ReplaceCheckedError::into_message),
        };
        if let Some(rec) = kept_named(&mut out.failed, label, rec_res) {
            written.push((w, rec.clone()));
            if w.counts_as_link_rewrite {
                out.link_count += 1;
            } else {
                out.other_count += 1;
            }
            if all_rewritten_paths || w.counts_as_link_rewrite {
                out.rewritten_paths.push(rec.path.clone());
            }
            if let (Ok(bs), Ok(as_)) = (
                library::decode_note_bytes(w.before_bytes.clone()),
                library::decode_note_bytes(w.after_bytes.clone()),
            ) {
                out.disk_rewrites.push((rec.path.clone(), bs, as_));
            }
            out.writes.push(rec);
        }
    }
    Ok(out)
}

/// `draft_undos_in` for an operation without a listing of its own.
pub(super) fn build_draft_undos(
    root: Option<&Path>,
    draft_patches: &[DraftPatch],
    moves: &[(PathBuf, PathBuf)],
    backups: &Path,
) -> Result<Vec<DraftUndoRecord>, String> {
    draft_undos_in(&mut Listings::default(), root, draft_patches, moves, backups)
}

/// The undo records of the changes to unsaved notes. `folders` is the
/// operation's listing, made before it moves anything.
pub(super) fn draft_undos_in(
    folders: &mut Listings,
    root: Option<&Path>,
    draft_patches: &[DraftPatch],
    moves: &[(PathBuf, PathBuf)],
    backups: &Path,
) -> Result<Vec<DraftUndoRecord>, String> {
    let labels = BatchLabels::new(root, draft_patches.iter().map(|p| p.path.as_path()));
    let back_str: Vec<(String, String)> = moves
        .iter()
        .rev()
        .map(|(f, t)| (t.to_string_lossy().into_owned(), f.to_string_lossy().into_owned()))
        .collect();
    // Nothing has moved yet: what stands at a new place now is another file.
    let twins = CaseTwins::listed(folders, back_str.iter().map(|(to, _)| to));
    let mut out = Vec::with_capacity(draft_patches.len());
    for patch in draft_patches {
        let name = labels.label(&patch.path);
        let before_bytes = patch.base_text.as_bytes();
        let backup = backups::backup(backups, &patch.path, before_bytes)
            .map_err(|e| tf!("无法备份“{name}”，未改动：{e}", name => name, e => e))?;
        let after_bytes = patch.text.as_bytes();
        let after_backup = backups::backup(backups, &patch.path, after_bytes)
            .map_err(|e| tf!("无法备份“{name}”，未改动：{e}", name => name, e => e))?;
        let orig_path = PathBuf::from(twins.moved_path(&patch.path.to_string_lossy(), &back_str));
        out.push(DraftUndoRecord {
            path: patch.path.clone(),
            before: backups::sha256_hex(before_bytes),
            after: backups::sha256_hex(after_bytes),
            backup,
            after_backup: Some(after_backup),
            inverse_edits: compute_inverse_edits(&patch.edits),
            saved_id: None,
            file_id: path_identity(&orig_path),
        });
    }
    Ok(out)
}

pub(super) fn refresh_draft_undo_ids(draft_undos: &mut [DraftUndoRecord]) {
    for d in draft_undos {
        d.file_id = path_identity(&d.path).or_else(|| d.file_id.take());
    }
}

pub(super) fn restore_previous_last_move(lmp: &Path, prev: Option<Vec<u8>>) -> Result<(), String> {
    match prev {
        Some(bytes) if !UndoBatch::snapshot_was_stale(lmp, &bytes) => {
            write_bytes_atomic(lmp, "rb", &bytes)
        }
        _ => UndoBatch::forget_locked(lmp),
    }
    .map_err(|e| UndoBatch::invalidate_preflight(lmp, tf!("未改动任何文件，但之前的撤销记录无法恢复：{e}", e => e)))
}

/// Keeps the undo record a batch ends with. A batch that changed nothing has
/// none: the record from before it takes the place of the one saved ahead
/// (`saved_ahead`), which lists writes never made.
pub(super) fn keep_last_move(
    file: Option<&Path>,
    saved_ahead: bool,
    undo: Option<&UndoBatch>,
    prev: Option<Vec<u8>>,
) -> Vec<String> {
    let Some(lmp) = file else { return Vec::new() };
    let result = match undo {
        Some(batch) => batch.save_final_locked(lmp),
        None if saved_ahead => restore_previous_last_move(lmp, prev),
        None => Ok(()),
    };
    result.err().into_iter().collect()
}

#[derive(Debug, Clone)]
pub struct MovePlan {
    pub(super) root: PathBuf,
    pub source: PathBuf,
    pub from_dir: PathBuf,
    pub to_dir: PathBuf,
    pub name: String,
    pub directory: bool,
    source_page: Option<(IndexScan, Vec<DestMatch>)>,
    pub moving_alone: Vec<SubtreeItem>,
    pub moving_with: Option<Vec<SubtreeItem>>,
    pub children: Vec<String>,
    pub children_error: Option<String>,
    pub affected_alone: Vec<AffectedNote>,
    pub affected_with: Option<Vec<AffectedNote>>,
}

pub(super) fn check_move_targets(
    to_dir: &Path,
    items: &[SubtreeItem],
) -> Result<(), String> {
    for item in items {
        let dest = to_dir.join(&item.name);
        match fs::symlink_metadata(&dest) {
            Ok(_) => return Err(tf!("目标文件夹中已有“{}”", item.name)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

pub fn plan_library_move(
    root: &Path,
    source_path: &Path,
    dest_dir: &Path,
    drafts: &HashMap<String, String>,
    scope: LinkScope<'_>,
) -> Result<MovePlan, String> {
    plan_move_inner(&mut Listings::default(), root, source_path, dest_dir, drafts, Some(scope))
}

fn plan_move_inner(
    folders: &mut Listings,
    root: &Path,
    source_path: &Path,
    dest_dir: &Path,
    drafts: &HashMap<String, String>,
    scope: Option<LinkScope<'_>>,
) -> Result<MovePlan, String> {
    let root_canon = root.canonicalize().map_err(|e| e.to_string())?;
    let source = ensure_inside_root(&root_canon, source_path)?;
    let to_dir = ensure_inside_root(&root_canon, dest_dir)?;
    if !to_dir.is_dir() {
        return Err(t("未授权的文件夹").to_string());
    }
    let name = source
        .file_name()
        .ok_or_else(|| t("无效路径"))?
        .to_string_lossy()
        .into_owned();
    if same_path_ci(&source, &root_canon) || is_index_name(&name) {
        return Err(t("未授权的文件").to_string());
    }
    let from_dir = source.parent().ok_or_else(|| t("无效路径"))?.to_path_buf();
    if same_path_ci(&from_dir, &to_dir) {
        return Err(t("已在这个文件夹中").to_string());
    }
    let directory = source.is_dir();
    if directory && is_under(&to_dir.to_string_lossy(), &source.to_string_lossy()) {
        return Err(t("不能把文件夹移到它自己里面").to_string());
    }

    let from_index = find_index_in(folders, &from_dir);
    let index_text = from_index.as_ref().and_then(|p| {
        let key = path_key(&p.to_string_lossy());
        drafts.get(&key).cloned().or_else(|| library::read_text_capped(&p).ok())
    });
    let source_page = index_text.as_deref().map(|text| {
        let mut parsed = index_list::parse_page(text, true, true);
        let destinations = std::mem::take(&mut parsed.destinations);
        (index_list::from_parse(text, parsed), destinations)
    });
    let from_names = folders.folder_names(&from_dir, Some(&root_canon))?;
    let tree = source_page
        .as_ref()
        .map(|(scan, _)| index_text::subtree_in(scan, &from_names, &name))
        .unwrap_or_default();

    let mut pages = Vec::new();
    for item in tree.iter().skip(1) {
        let p = from_dir.join(&item.name);
        if fs::symlink_metadata(p).is_ok_and(|meta| meta.is_file() && !library::link(&meta))
            && is_markdown_path(&item.name) && !is_index_name(&item.name) {
            pages.push(item.clone());
        }
    }

    let root_item = SubtreeItem {
        name: name.clone(),
        title: tree.first().map(|t| t.title.clone()).unwrap_or_default(),
        parent: None,
    };
    let moving_alone = vec![root_item.clone()];
    check_move_targets(&to_dir, &moving_alone)?;

    let mut children_error = None;
    let mut moving_with = None;
    let mut children = Vec::new();
    if !pages.is_empty() {
        let mut with_list = vec![root_item];
        with_list.extend(pages.iter().cloned());
        match check_move_targets(&to_dir, &with_list) {
            Ok(()) => {
                children = pages.iter().map(|p| p.name.clone()).collect();
                moving_with = Some(with_list);
            }
            Err(e) => {
                children_error = Some(e);
            }
        }
    }

    let build_moves = |items: &[SubtreeItem]| -> Vec<(String, String)> {
        items
            .iter()
            .map(|it| {
                (
                    from_dir.join(&it.name).to_string_lossy().into_owned(),
                    to_dir.join(&it.name).to_string_lossy().into_owned(),
                )
            })
            .collect()
    };

    let skip_from = from_index.map(|p| path_key(&p.to_string_lossy()));
    let skip_to = find_index_in(folders, &to_dir).map(|p| path_key(&p.to_string_lossy()));
    let notes = scope.map_or_else(Vec::new, LinkScope::notes);
    let mut filter_affected = |moves: Vec<(String, String)>| -> Vec<AffectedNote> {
        let twins = CaseTwins::present(folders, moves.iter().map(|(from, _)| from));
        compute_affected_notes(&notes, &moves, &twins, &[], None, drafts)
            .0
            .into_iter()
            .filter(|n| {
                let k = path_key(&n.path.to_string_lossy());
                skip_from.as_deref() != Some(k.as_str())
                    && skip_to.as_deref() != Some(k.as_str())
            })
            .collect()
    };

    let affected_alone = filter_affected(build_moves(&moving_alone));
    let affected_with = moving_with.as_ref().map(|w| filter_affected(build_moves(w)));

    Ok(MovePlan {
        root: root_canon,
        source,
        from_dir,
        to_dir,
        name,
        directory,
        source_page,
        moving_alone,
        moving_with,
        children,
        children_error,
        affected_alone,
        affected_with,
    })
}

pub fn execute_library_move_with_undo(
    scope: LinkScope<'_>,
    plan: &MovePlan,
    with_children: bool,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
) -> Result<OpOutcome, BatchError> {
    let _lock = lock_tree_writes();
    execute_library_move_inner(
        scope,
        plan,
        with_children,
        update_links,
        drafts,
        backups,
        last_move_path,
        |_, _| {},
    )
}

/// `upsert_disk_write` for an operation without a listing of its own.
pub(super) fn upsert_prepared_disk_write(
    disk_writes: &mut Vec<PreparedDiskWrite>,
    orig_path: &Path,
    now_path: PathBuf,
    required_id: Option<&FileIdentity>,
    counts_as_link_rewrite: bool,
    unchecked: &mut Vec<PathBuf>,
    transform: impl FnOnce(&str) -> Option<String>,
) -> Result<(), String> {
    let folders = &mut Listings::default();
    upsert_disk_write(folders, disk_writes, orig_path, now_path, required_id, counts_as_link_rewrite, unchecked, transform)
}

/// Plans the write of `orig_path` that `transform` makes, on top of the one
/// already planned for it. `transform` gets the text with its own line ends:
/// one that does not keep them itself goes through `change_lines`. `folders`
/// is the operation's listing, made before it moves anything.
pub(super) fn upsert_disk_write(
    folders: &mut Listings,
    disk_writes: &mut Vec<PreparedDiskWrite>,
    orig_path: &Path,
    now_path: PathBuf,
    required_id: Option<&FileIdentity>,
    counts_as_link_rewrite: bool,
    unchecked: &mut Vec<PathBuf>,
    transform: impl FnOnce(&str) -> Option<String>,
) -> Result<(), String> {
    if let Some(existing) = disk_writes
        .iter_mut()
        .find(|w| same_entry(folders, &w.orig_path, orig_path))
    {
        if let Some(req) = required_id
            && existing.expected_id.as_ref() != Some(req)
        {
            return Err(t("源文件已被修改或替换，请重试").to_string());
        }
        match library::decode_note_str(&existing.after_bytes) {
            Ok(raw_text) => {
                if let Some(final_text) = transform(raw_text).filter(|updated| updated != raw_text) {
                    existing.after_bytes = final_text.into_bytes();
                    existing.counts_as_link_rewrite |= counts_as_link_rewrite;
                }
            }
            Err(_) => push_unchecked(unchecked, orig_path),
        }
        existing.now_path = now_path;
        if !may_hold_through_batch(&existing.orig_path, &existing.now_path)
            && let Some(h) = existing.held.take()
        {
            h.release();
        }
        return Ok(());
    }
    let (before_bytes, actual_id, held) = match read_file_held(orig_path) {
        Ok(read) => read,
        Err(e) => {
            if required_id.is_some() {
                return Err(e);
            }
            // An index that cannot be read as the regular file found (one
            // swapped for a link, say) stops the batch rather than losing
            // its edit; one that is gone has nothing to edit.
            if is_index_path(orig_path) {
                match fs::symlink_metadata(orig_path) {
                    Ok(_) => return Err(t("关联文件刚被修改，请重试").to_string()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
            } else if !matches!(fs::symlink_metadata(orig_path), Err(me) if me.kind() == std::io::ErrorKind::NotFound) {
                push_unchecked(unchecked, orig_path);
            }
            return Ok(());
        }
    };
    if let Some(req) = required_id
        && &actual_id != req
    {
        return Err(t("源文件已被修改或替换，请重试").to_string());
    }
    let Ok(raw_text) = library::decode_note_str(&before_bytes) else {
        push_unchecked(unchecked, orig_path);
        return Ok(());
    };
    if let Some(final_text) = transform(raw_text) {
        let after_bytes = final_text.into_bytes();
        if after_bytes != before_bytes {
            let held = held_for_batch(disk_writes, orig_path, &now_path, held);
            disk_writes.push(PreparedDiskWrite {
                orig_path: orig_path.to_path_buf(),
                now_path,
                expected_id: Some(required_id.cloned().unwrap_or(actual_id)),
                held,
                before_bytes,
                after_bytes,
                counts_as_link_rewrite,
            });
        }
    }
    Ok(())
}

/// Validate the whole batch, including drafts, before making any backup.
pub(super) fn validate_rewrites(writes: &[PreparedDiskWrite], drafts: &[DraftPatch]) -> Result<(), String> {
    let disk = writes.iter().map(|w| w.after_bytes.as_slice());
    for bytes in disk.chain(drafts.iter().map(|d| d.text.as_bytes())) {
        library::decode_note_str(bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn prepare_backups_for_writes(
    disk_writes: &[PreparedDiskWrite],
    backups: &Path,
) -> (Vec<Result<(PathBuf, FileRewriteRecord), String>>, Vec<FileRewriteRecord>) {
    let mut planned = Vec::with_capacity(disk_writes.len());
    let mut pre_writes = Vec::with_capacity(disk_writes.len());
    for w in disk_writes {
        match backups::backup(backups, &w.now_path, &w.before_bytes) {
            Ok(backup) => {
                let rec = FileRewriteRecord {
                    path: w.now_path.clone(),
                    before: backups::sha256_hex(&w.before_bytes),
                    after: backups::sha256_hex(&w.after_bytes),
                    backup: backup.clone(),
                    after_backup: None,
                    inverse_edits: Vec::new(),
                    after_id: None,
                };
                pre_writes.push(rec.clone());
                planned.push(Ok((backup, rec)));
            }
            Err(e) => planned.push(Err(e.to_string())),
        }
    }
    (planned, pre_writes)
}

pub(super) fn execute_library_move_inner(
    scope: LinkScope<'_>,
    plan: &MovePlan,
    with_children: bool,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
    before_write: impl FnMut(usize, &Path),
) -> Result<OpOutcome, BatchError> {
    execute_library_move_with_io(
        Listings::default(),
        scope,
        plan,
        with_children,
        update_links,
        drafts,
        backups,
        last_move_path,
        before_write,
        replace_file_atomic_checked_detailed,
    )
}

pub(super) fn execute_library_move_with_io(
    mut folders: Listings,
    scope: LinkScope<'_>,
    plan: &MovePlan,
    with_children: bool,
    update_links: bool,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
    before_write: impl FnMut(usize, &Path),
    replacer: impl FnMut(&Path, &[u8], Option<&FileIdentity>, Option<&HeldFile>, &[u8]) -> Result<Option<FileIdentity>, ReplaceCheckedError>,
) -> Result<OpOutcome, BatchError> {
    let latest = plan_move_inner(&mut folders, &plan.root, &plan.source, &plan.to_dir, drafts, None)?;
    if with_children && (latest.children != plan.children || latest.children_error.is_some()) {
        return Err(t("子页刚被修改，请重试").into());
    }
    let plan = &latest;
    let items = if with_children {
        plan.moving_with.as_ref().unwrap_or(&plan.moving_alone)
    } else {
        &plan.moving_alone
    };
    check_move_targets(&plan.to_dir, items)?;
    let moves: Vec<(PathBuf, PathBuf)> = items
        .iter()
        .map(|it| (plan.from_dir.join(&it.name), plan.to_dir.join(&it.name)))
        .collect();
    let moves_str: Vec<(String, String)> = moves
        .iter()
        .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
        .collect();
    let twins = CaseTwins::present(&mut folders, moves.iter().map(|(from, _)| from));

    let all_notes = if update_links {
        scope.notes()
    } else {
        Vec::new()
    };

    // Prepare all draft patches and persist draft undo backups BEFORE moving anything.
    let mut draft_map: HashMap<String, (PathBuf, String, String)> = HashMap::new();
    let from_idx_opt = find_index_in(&mut folders, &plan.from_dir);
    let to_idx_opt = find_index_in(&mut folders, &plan.to_dir);
    let from_names = folders.folder_names(&plan.from_dir, Some(&plan.root))?;
    let to_dir_names: Vec<String> = folders
        .read_names(&plan.to_dir)
        .map_err(|e| folder_read_error(&plan.to_dir, Some(&plan.root), &e))?
        .into_iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    let mut disk_writes: Vec<PreparedDiskWrite> = Vec::new();
    let mut unchecked = Vec::new();
    let mut prepare_index = |path: &Path, transform: &mut dyn FnMut(&str) -> Option<String>| -> Result<(), String> {
        let key = path_key(&path.to_string_lossy());
        if let Some(text) = drafts.get(&key) {
            if let Some(next) = transform(text) {
                draft_map.insert(key, (path.to_owned(), text.clone(), next));
            }
            Ok(())
        } else {
            upsert_disk_write(
                &mut folders, &mut disk_writes, path, path.to_owned(), None, false,
                &mut unchecked, transform,
            )
        }
    };
    // Both index changes are part of the same undo batch. If the receiving
    // page cannot accept an item, its listing stays with its original body.
    let source = plan.source_page.as_ref().zip(from_idx_opt.as_ref())
        .and_then(|((scan, dests), path)| {
            Some((scan, dests, path, from_names.entry_of(&scan.entries, &plan.name)?))
        });
    let moving: HashMap<usize, &str> = items
        .iter()
        .filter_map(|i| Some((from_names.find(&i.name)?, i.name.as_str())))
        .collect();
    let paths: Vec<_> = moves_str.iter()
        .map(|(a, b)| (split_str_path(a), split_str_path(b))).collect();
    let mut cut = None;
    if let Some(to) = &to_idx_opt {
        let dest_names = FolderNames::new(
            to_dir_names.iter().map(String::as_str).chain(items.iter().map(|i| i.name.as_str())),
        );
        prepare_index(to, &mut |text| {
            let Some((scan, dests, from, root)) = source else {
                return insert_entry_in(text, &dest_names, &plan.name, plan.directory, None, None);
            };
            let old = split_str_path(&from.to_string_lossy());
            let old_dir = dir_of(&from.to_string_lossy());
            let new_dir = dir_of(&to.to_string_lossy());
            let key = path_key(&to.to_string_lossy());
            let (left, right) = index_list::transfer_entry(
                scan, &index_list::scan_index(text), root, &from_names, &moving, &dest_names, dests,
                |raw, kind| link_rewrite::rewrite_destination(
                    raw, kind, &old, &old_dir, Some(&new_dir), &paths, &twins, &key, None,
                ),
            )?;
            cut = Some(left);
            Some(right)
        })?;
    }
    if let Some((scan, _, from, _)) = source {
        // A listing left behind must point to the new path. Ordinary links
        // are handled by the optional reference update below. Only entries
        // whose pre-move `FolderNames` resolution uniquely identifies a moved
        // file are rewritten; ambiguous or unreadable spellings stay untouched.
        let retained;
        let page = match cut.as_deref() {
            Some(text) => {
                retained = index_list::scan_index(text);
                &retained
            }
            None => scan,
        };
        let old = split_str_path(&from.to_string_lossy());
        let old_dir = dir_of(&from.to_string_lossy());
        let key = path_key(&from.to_string_lossy());
        let edits: Vec<_> = page.entries.iter().filter_map(|e| {
            let name = e.name.as_deref()?;
            let src_id = from_names.find(name)?;
            if !moving.contains_key(&src_id) {
                return None;
            }
            let start = page.lines[e.line].start;
            let a = start + e.address.from;
            let b = start + e.address.to;
            let value = link_rewrite::rewrite_destination(
                &page.source[a..b], DestKind::Inline, &old, &old_dir, None, &paths, &twins, &key, None,
            )?;
            Some((a, b, value))
        }).collect();
        if !edits.is_empty() {
            cut = index_text::splice_byte_edits(&page.source, edits);
        }
        if let Some(left) = cut {
            let mut matched = false;
            prepare_index(from, &mut |text| {
                matched = text == scan.source.as_str();
                matched.then(|| left.clone())
            })?;
            if !matched {
                return Err(t("关联文件刚被修改，请重试").into());
            }
        }
    }

    let index_writes = disk_writes.len();
    let rewritten_drafts = prepare_link_rewrites(
        &mut folders, all_notes, &moves_str, &twins, drafts, &mut draft_map, &mut disk_writes, &mut unchecked,
    )?;
    let unchecked = unchecked_names(&plan.root, &unchecked);
    let mut draft_patches = finalize_draft_patches(draft_map);
    for patch in &mut draft_patches {
        // Adding or removing an index entry also changes destinations, but rewrites no reference.
        patch.counts_as_link_rewrite &= rewritten_drafts.contains(&path_key(&patch.path.to_string_lossy()));
    }

    let to_label = plan
        .to_dir
        .file_name()
        .unwrap_or(plan.to_dir.as_os_str())
        .to_string_lossy()
        .into_owned();
    validate_rewrites(&disk_writes, &draft_patches)?;
    prepare_backups(backups)?;
    let mut draft_undos = draft_undos_in(&mut folders, Some(&plan.root), &draft_patches, &moves, backups)?;
    let (planned_backups, pre_writes) = prepare_backups_for_writes(&disk_writes, backups);
    let pre_move_ids: Vec<Option<FileIdentity>> = moves.iter().map(|(s, _)| path_identity(s)).collect();
    let pre_undo = UndoBatch {
        kind: UndoKind::Move { name: plan.name.clone(), to: to_label.clone() },
        moves: moves.clone(),
        move_ids: pre_move_ids.clone(),
        writes: pre_writes,
        draft_undos: draft_undos.clone(),
        links: update_links,
        anchors: Vec::new(),
        earlier: None,
    };
    let prev_last_move = UndoBatch::save_ahead(last_move_path, Some(&pre_undo))?;

    let partial_undo = |moves, move_ids, writes| UndoBatch {
        kind: UndoKind::Move { name: plan.name.clone(), to: to_label.clone() },
        moves,
        move_ids,
        writes,
        // Draft patches are applied only once the operation succeeds.
        draft_undos: Vec::new(),
        links: update_links,
        anchors: Vec::new(),
        earlier: None,
    };
    relocate_batch_or_rollback(&moves, &pre_move_ids, last_move_path, prev_last_move.clone(), partial_undo, |_| {})?;

    let applied = match apply_prepared_disk_writes_with(Some(&plan.root), &disk_writes, planned_backups, false, index_writes, before_write, replacer) {
        Ok(applied) => applied,
        Err(mut drift) => {
            let remaining = roll_back_moves(&moves, &pre_move_ids, &mut drift);
            return Err(drift_error(drift, remaining, last_move_path, prev_last_move, partial_undo));
        }
    };

    refresh_draft_undo_ids(&mut draft_undos);
    let move_ids = moves.iter().map(|(_, to)| path_identity(to)).collect();
    let undo = Some(UndoBatch {
        kind: UndoKind::Move { name: plan.name.clone(), to: to_label },
        moves: moves.clone(),
        move_ids,
        writes: applied.writes,
        draft_undos,
        links: update_links,
        anchors: Vec::new(),
        earlier: None,
    });
    let notices = keep_last_move(last_move_path, true, undo.as_ref(), prev_last_move);

    Ok(OpOutcome {
        rename: None,
        target_path: plan.to_dir.join(&plan.name),
        case_twins: twins,
        moves,
        rewritten_paths: applied.rewritten_paths,
        rewritten_count: applied.link_count,
        draft_patches,
        disk_rewrites: applied.disk_rewrites,
        undo,
        notices,
        failed: applied.failed,
        unchecked,
    })
}

pub(super) enum PlannedDraftUndo {
    Draft(DraftPatch),
    Disk {
        now_path: PathBuf,
        current_bytes: Vec<u8>,
        expected_id: Option<FileIdentity>,
        before_bytes: Vec<u8>,
    },
    AlreadyReverted,
}

pub(super) enum RestoreFileResult {
    Restored {
        before_undo: Vec<u8>,
        undo_output_bytes: Vec<u8>,
        undo_output_id: Option<FileIdentity>,
    },
    AlreadyReverted,
    SkippedModified,
    Failed(String),
}

pub(super) struct RestoredDiskEntry {
    path: PathBuf,
    pre_undo_bytes: Vec<u8>,
    undo_output_bytes: Vec<u8>,
    undo_output_id: Option<FileIdentity>,
}

pub(super) struct DoneMoveEntry {
    from: PathBuf,
    to: PathBuf,
    moved_id: Option<FileIdentity>,
}

#[derive(Default)]
pub(super) struct RollbackReport {
    pub(super) skipped_modified: Vec<String>,
    pub(super) failed_files: Vec<String>,
    pub(super) failed_moves: Vec<String>,
    /// An atomic rewrite replaced the moved file and could not be put back.
    pub(super) unrestored_ids: HashMap<PathBuf, FileIdentity>,
    pub(super) stayed_moved: Vec<(PathBuf, PathBuf)>,
    /// Full paths of files moved aside that could not go back, where they
    /// are now: a folder moved back takes them along.
    pub(super) kept_asides: Vec<PathBuf>,
}

impl RollbackReport {
    fn failed_move(&mut self, from: &Path, to: &Path, expected: Option<&FileIdentity>) {
        self.failed_moves.push(file_label(to));
        // An in-place edit can prevent a move back. A missing or replaced
        // destination can too, but only the edited file is still ours.
        let expected = self.unrestored_ids.get(to).or(expected);
        if let Some(actual) = path_identity(to)
            && expected.is_some_and(|id| id.same_entry(&actual))
        {
            self.stayed_moved.push((from.to_owned(), to.to_owned()));
        }
    }

    fn incomplete(mut self, message: String, undo: Option<Box<UndoBatch>>) -> BatchError {
        self.stayed_moved.reverse();
        BatchError::Incomplete {
            message,
            undo,
            case_twins: CaseTwins::read(self.stayed_moved.iter().map(|(from, _)| from)),
            moves: self.stayed_moved,
        }
    }

    pub(super) fn is_clean(&self) -> bool {
        self.skipped_modified.is_empty()
            && self.failed_files.is_empty()
            && self.failed_moves.is_empty()
            && self.kept_asides.is_empty()
    }

    /// `from` was moved back to `to`: a file kept aside inside it moved too.
    pub(super) fn follow_move(&mut self, from: &Path, to: &Path) {
        for aside in &mut self.kept_asides {
            if let Ok(rest) = aside.strip_prefix(from)
                && !rest.as_os_str().is_empty()
            {
                *aside = to.join(rest);
            }
        }
    }

    fn undo_error(self, failed_name: &str, err: &str) -> BatchError {
        let message = self.format_undo_error(failed_name, err);
        if self.is_clean() {
            BatchError::Failed(message)
        } else {
            // The caller already owns the batch to retry.
            self.incomplete(message, None)
        }
    }

    pub(super) fn format_undo_error(&self, failed_name: &str, err: &str) -> String {
        if self.is_clean() {
            return tf!(
                "无法撤销：还原“{failed_name}”失败（{err}），已回滚，请重试",
                failed_name => failed_name,
                err => err,
            );
        }
        tf!(
            "无法撤销：还原“{failed_name}”失败（{err}）；回滚未完成（{details}），已保留撤销记录",
            failed_name => failed_name,
            err => err,
            details => self.details(),
        )
    }

    /// A batch stopped at `failed_name` whose rollback left something applied.
    fn format_kept_error(&self, failed_name: &str, err: &str) -> String {
        tf!(
            "操作在“{failed_name}”处失败（{err}）；回滚未完成（{details}），已保留撤销记录",
            failed_name => failed_name,
            err => err,
            details => self.details(),
        )
    }

    /// `format_kept_error` where the record of what stays applied could not
    /// be saved (`save_err`): nothing is left to undo it with.
    pub(super) fn format_unsaved_error(&self, failed_name: &str, err: &str, save_err: &str) -> String {
        tf!(
            "操作在“{failed_name}”处失败（{err}）；回滚未完成（{details}），撤销记录未能保存（{save_err}），这次操作无法撤销",
            failed_name => failed_name,
            err => err,
            details => self.details(),
            save_err => save_err,
        )
    }

    fn details(&self) -> String {
        let mut details = Vec::new();
        if !self.skipped_modified.is_empty() {
            details.push(tf!(
                "{} 个文件已有新内容未覆盖（{}）",
                self.skipped_modified.len(),
                self.skipped_modified.join(", ")
            ));
        }
        if !self.failed_files.is_empty() {
            details.push(tf!(
                "{} 个文件回滚失败（{}）",
                self.failed_files.len(),
                self.failed_files.join(", ")
            ));
        }
        if !self.failed_moves.is_empty() {
            details.push(tf!(
                "{} 个移动回滚失败（{}）",
                self.failed_moves.len(),
                self.failed_moves.join(", ")
            ));
        }
        if !self.kept_asides.is_empty() {
            let paths: Vec<String> = self
                .kept_asides
                .iter()
                .map(|p| crate::paths::display_path(p))
                .collect();
            details.push(tf!(
                "{} 个文件的内容另存在（{}）",
                self.kept_asides.len(),
                paths.join(", ")
            ));
        }
        details.join(t("；"))
    }
}

pub(super) fn rollback_undo(
    done_moves: &[DoneMoveEntry],
    restored_disk: &[RestoredDiskEntry],
    back_str: &[(String, String)],
    twins: &CaseTwins,
    batch: &mut UndoBatch,
    labels: &BatchLabels,
) -> RollbackReport {
    let mut report = RollbackReport::default();
    let mut rolled_back_ids: Vec<(PathBuf, Option<FileIdentity>)> = Vec::new();
    for entry in restored_disk.iter().rev() {
        let label = labels.label(&entry.path);
        let Some(expected_id) = entry.undo_output_id.as_ref() else {
            report.failed_files.push(label);
            continue;
        };
        let result = restore_written(&entry.path, expected_id, &entry.undo_output_bytes, &entry.pre_undo_bytes);
        if result.is_err() {
            report.unrestored_ids.insert(entry.path.clone(), expected_id.clone());
        }
        match result {
            Ok(restored) => {
                rolled_back_ids.push((entry.path.clone(), restored.id));
                report.kept_asides.extend(restored.kept_aside);
            }
            Err(RestoreWrittenError::Changed) => report.skipped_modified.push(label),
            Err(RestoreWrittenError::Failed(e)) => {
                report.failed_files.push(format!("{label}: {e}"));
            }
            Err(RestoreWrittenError::KeptAside(aside, e)) => {
                report.failed_files.push(format!("{label}: {e}"));
                report.kept_asides.push(aside);
            }
        }
    }
    for mv in done_moves.iter().rev() {
        let expected_mv_id = rolled_back_ids
            .iter()
            .find(|(p, _)| same_path_ci(p, &mv.to))
            .map(|(_, id)| id.as_ref())
            .unwrap_or(mv.moved_id.as_ref());
        if relocate_path_checked(&mv.to, &mv.from, expected_mv_id).is_err() {
            report.failed_move(&mv.from, &mv.to, expected_mv_id);
        } else {
            report.follow_move(&mv.to, &mv.from);
        }
        // The note undo moved, wherever it ended up; never whatever holds its name now.
        if let Some(i) = batch.moves.iter().position(|(_, to)| same_path_ci(to, &mv.from))
            && let (Some(slot), Some(id)) = (batch.move_ids.get_mut(i), expected_mv_id)
        {
            *slot = Some(id.clone());
        }
    }
    for rec in &mut batch.draft_undos {
        let now_str = twins.moved_path(&rec.path.to_string_lossy(), back_str);
        let now_path = Path::new(&now_str);
        if let Some((_, new_id)) = rolled_back_ids.iter().find(|(p, _)| same_path_ci(p, now_path)) {
            rec.saved_id = new_id.clone();
        }
    }
    for rec in &mut batch.writes {
        let now_str = twins.moved_path(&rec.path.to_string_lossy(), back_str);
        let now_path = Path::new(&now_str);
        if let Some((_, new_id)) = rolled_back_ids.iter().find(|(p, _)| same_path_ci(p, now_path)) {
            rec.after_id = new_id.clone();
        }
    }
    report
}

pub fn undo_last_move_recoverable(
    batch: &mut UndoBatch,
    drafts: &HashMap<String, String>,
    backups: &Path,
) -> Result<(OpOutcome, Vec<String>), BatchError> {
    let _lock = lock_tree_writes();
    undo_last_move_with_replacer(
        batch, drafts, backups,
        |p, before, exp, after| replace_file_atomic_checked(p, before, exp, None, after),
        FileIdentity::try_from_file,
    )
}

/// Undoes the steps of `batch`, the last one first. When an earlier step fails, what was undone
/// stays undone: the outcome's `undo` then holds the steps left, and a notice says why.
pub(super) fn undo_last_move_with_replacer(
    batch: &mut UndoBatch,
    drafts: &HashMap<String, String>,
    backups: &Path,
    mut write_disk_draft: impl FnMut(&Path, &[u8], Option<&FileIdentity>, &[u8]) -> Result<Option<FileIdentity>, String>,
    lookup_rewrite_identity: impl Fn(&File) -> std::io::Result<Option<FileIdentity>>,
) -> Result<(OpOutcome, Vec<String>), BatchError> {
    let (mut all, mut skipped, mut restored) =
        undo_step(batch, drafts, backups, &mut write_disk_draft, &lookup_rewrite_identity)?;
    let mut rest = batch.earlier.take();
    if rest.is_none() {
        return Ok((all, skipped));
    }
    let mut drafts = drafts.clone();
    let (mut moves, mut twins) = (all.moves.clone(), all.case_twins.clone());
    let mut patches = all.draft_patches.clone();
    while let Some(mut step) = rest {
        for entry in &restored {
            step.record_saved(
                &entry.path,
                Some(&entry.pre_undo_bytes),
                &entry.undo_output_bytes,
                entry.undo_output_id.clone(),
                backups,
            );
        }
        let moved: Vec<(String, String)> = moves
            .iter()
            .map(|(from, to)| (path_key(&from.to_string_lossy()), path_key(&to.to_string_lossy())))
            .collect();
        drafts = drafts.into_iter().map(|(key, text)| (path_key(&twins.moved_path(&key, &moved)), text)).collect();
        for patch in patches {
            drafts.insert(path_key(&patch.path.to_string_lossy()), patch.text);
        }
        match undo_step(&mut step, &drafts, backups, &mut write_disk_draft, &lookup_rewrite_identity) {
            Ok((outcome, names, now_restored)) => {
                (moves, twins) = (outcome.moves.clone(), outcome.case_twins.clone());
                patches = outcome.draft_patches.clone();
                restored = now_restored;
                rest = step.earlier.take();
                join_undone(&mut all, outcome);
                for name in names {
                    if !skipped.contains(&name) {
                        skipped.push(name);
                    }
                }
            }
            Err(e) => {
                all.notices.push(e.to_string());
                if let BatchError::Incomplete { moves, case_twins, .. } = e {
                    join_moves(&mut all, moves, &case_twins);
                }
                all.undo = Some(*step);
                break;
            }
        }
    }
    Ok((all, skipped))
}

/// `moves`, done after those of `all`, joined so that each entry goes once from where it was
/// before the first to where it is after the last. `twins`: read after `moves`.
fn join_moves(all: &mut OpOutcome, moves: Vec<(PathBuf, PathBuf)>, twins: &CaseTwins) {
    let strings = |moves: &[(PathBuf, PathBuf)]| -> Vec<(String, String)> {
        moves.iter().map(|(from, to)| (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned())).collect()
    };
    let later = strings(&moves);
    let follow = |path: &mut PathBuf| *path = PathBuf::from(twins.moved_path(&path.to_string_lossy(), &later));
    let earlier_back: Vec<(String, String)> = strings(&all.moves).into_iter().rev().map(|(from, to)| (to, from)).collect();
    let mut joined = std::mem::take(&mut all.moves);
    let went_on: Vec<PathBuf> = joined.iter().map(|(_, to)| to.clone()).collect();
    joined.iter_mut().for_each(|(_, to)| follow(to));
    for (from, to) in moves {
        if !went_on.contains(&from) {
            let first = PathBuf::from(all.case_twins.moved_path(&from.to_string_lossy(), &earlier_back));
            joined.push((first, to));
        }
    }
    joined.retain(|(from, to)| from != to);
    all.case_twins = CaseTwins::read(joined.iter().map(|(from, _)| from));
    all.moves = joined;
    follow(&mut all.target_path);
    all.rewritten_paths.iter_mut().for_each(&follow);
    all.draft_patches.iter_mut().for_each(|patch| follow(&mut patch.path));
    all.disk_rewrites.iter_mut().for_each(|(path, _, _)| follow(path));
}

/// `next`, undone right after what `all` holds, joined to it: one patch and one rewrite a file,
/// from its text before the first to its text after the last.
fn join_undone(all: &mut OpOutcome, next: OpOutcome) {
    join_moves(all, next.moves, &next.case_twins);
    if !next.target_path.as_os_str().is_empty() {
        all.target_path = next.target_path;
    }
    for path in next.rewritten_paths {
        if !all.rewritten_paths.contains(&path) {
            all.rewritten_paths.push(path);
        }
    }
    for patch in next.draft_patches {
        match all.draft_patches.iter_mut().find(|p| p.path == patch.path) {
            Some(first) => {
                let base = std::mem::take(&mut first.base_text);
                *first = DraftPatch::from_texts(patch.path, base, patch.text);
            }
            None => all.draft_patches.push(patch),
        }
    }
    for (path, before, after) in next.disk_rewrites {
        match all.disk_rewrites.iter_mut().find(|(p, _, _)| *p == path) {
            Some(first) => first.2 = after,
            None => all.disk_rewrites.push((path, before, after)),
        }
    }
    all.notices.extend(next.notices);
}

fn undo_step(
    batch: &mut UndoBatch,
    drafts: &HashMap<String, String>,
    backups: &Path,
    write_disk_draft: &mut impl FnMut(&Path, &[u8], Option<&FileIdentity>, &[u8]) -> Result<Option<FileIdentity>, String>,
    lookup_rewrite_identity: &impl Fn(&File) -> std::io::Result<Option<FileIdentity>>,
) -> Result<(OpOutcome, Vec<String>, Vec<RestoredDiskEntry>), BatchError> {
    if !batch.writes.is_empty() || !batch.draft_undos.is_empty() {
        prepare_backups(backups)?;
    }

    // Track which moves actually need reversing (handles pre_undo partial-crash recovery).
    let mut move_steps: Vec<(PathBuf, PathBuf, Option<FileIdentity>, bool)> =
        Vec::with_capacity(batch.moves.len());
    for (idx, (from, to)) in batch.moves.iter().enumerate() {
        let expected = batch.move_ids.get(idx).and_then(Option::as_ref);
        let there = fs::symlink_metadata(to).is_ok();
        let same_ci = same_path_ci(from, to);
        let free = same_ci || fs::symlink_metadata(from).is_err();
        if !there && !same_ci && fs::symlink_metadata(from).is_ok() {
            let actual_from = path_identity(from);
            if expected.is_none_or(|exp| actual_from.as_ref() == Some(exp)) {
                move_steps.push((to.clone(), from.clone(), actual_from, false));
                continue;
            }
            let name = from.file_name().unwrap_or_default().to_string_lossy();
            return Err(tf!("无法撤销：“{name}”已被修改或替换", name => name).into());
        }
        if !there || !free {
            let which = if there { from } else { to };
            let name = which.file_name().unwrap_or_default().to_string_lossy();
            return Err(tf!("无法撤销：“{name}”已被移动、改名或占用", name => name).into());
        }
        if let Some(exp) = expected {
            let actual = path_identity(to);
            if actual.as_ref() != Some(exp) {
                let marklore_saved_draft = actual.as_ref().is_some_and(|act| {
                    batch.draft_undos.iter().any(|d| {
                        same_path_ci(&d.path, to)
                            && d.saved_id.as_ref() == Some(act)
                            && fs::read(to)
                                .ok()
                                .is_some_and(|b| backups::sha256_hex(&b) == d.after)
                    })
                });
                let marklore_pre_undo_rewrite = actual.as_ref().is_some_and(|act| {
                    batch.writes.iter().any(|w| {
                        same_path_ci(&w.path, to)
                            && w.after_id.is_none()
                            && read_file_with_identity(to)
                                .ok()
                                .is_some_and(|(b, id)| &id == act && backups::sha256_hex(&b) == w.after)
                    })
                });
                if !marklore_saved_draft && !marklore_pre_undo_rewrite {
                    let name = to.file_name().unwrap_or_default().to_string_lossy();
                    return Err(tf!("无法撤销：“{name}”已被修改或替换", name => name).into());
                }
                move_steps.push((to.clone(), from.clone(), actual, true));
            } else {
                move_steps.push((to.clone(), from.clone(), Some(exp.clone()), true));
            }
        } else {
            move_steps.push((to.clone(), from.clone(), path_identity(to), true));
        }
    }

    let back: Vec<(PathBuf, PathBuf)> = move_steps
        .iter()
        .rev()
        .filter(|(_, _, _, active)| *active)
        .map(|(t, f, _, _)| (t.clone(), f.clone()))
        .collect();
    let all_back_str: Vec<(String, String)> = batch
        .moves
        .iter()
        .rev()
        .map(|(f, t)| (t.to_string_lossy().into_owned(), f.to_string_lossy().into_owned()))
        .collect();
    let twins = CaseTwins::read_present(all_back_str.iter().map(|(from, _)| from));
    let label_paths: Vec<PathBuf> = batch
        .draft_undos
        .iter()
        .map(|r| PathBuf::from(twins.moved_path(&r.path.to_string_lossy(), &all_back_str)))
        .chain(
            batch
                .writes
                .iter()
                .map(|r| PathBuf::from(twins.moved_path(&r.path.to_string_lossy(), &all_back_str))),
        )
        .chain(move_steps.iter().map(|(_, to, _, _)| to.clone()))
        .collect();
    let labels = BatchLabels::new(None, label_paths.iter().map(PathBuf::as_path));

    let inactive_back: Vec<(String, String)> = move_steps
        .iter()
        .rev()
        .filter(|(_, _, _, active)| !*active)
        .map(|(t, f, _, _)| (t.to_string_lossy().into_owned(), f.to_string_lossy().into_owned()))
        .collect();
    let mut skipped_names = Vec::new();
    let mut planned_draft_undos = Vec::with_capacity(batch.draft_undos.len());
    for rec in &batch.draft_undos {
        if rec.before == rec.after && rec.inverse_edits.is_empty() {
            planned_draft_undos.push(PlannedDraftUndo::AlreadyReverted);
            continue;
        }
        let name = file_label(&rec.path);
        let saved_bytes = fs::read(&rec.backup)
            .map_err(|_| tf!("无法撤销：“{name}”的备份已丢失，未改动任何文件", name => name))?;
        if backups::sha256_hex(&saved_bytes) != rec.before {
            return Err(tf!("无法撤销：“{name}”的备份内容不一致，未改动任何文件", name => name).into());
        }
        let now_str = twins.moved_path(&rec.path.to_string_lossy(), &all_back_str);
        let now_path = PathBuf::from(&now_str);
        let draft_match = drafts
            .get(&path_key(&rec.path.to_string_lossy()))
            .or_else(|| drafts.get(&path_key(&now_str)));
        if let Some(dtext) = draft_match {
            let cur_disk_path = PathBuf::from(twins.moved_path(&rec.path.to_string_lossy(), &inactive_back));
            let expected_id = rec.saved_id.as_ref().or(rec.file_id.as_ref());
            if expected_id.is_none() || path_identity(&cur_disk_path).as_ref() != expected_id {
                let label = file_label(&now_path);
                if !skipped_names.iter().any(|s| s == &label) {
                    skipped_names.push(label);
                }
                planned_draft_undos.push(PlannedDraftUndo::AlreadyReverted);
                continue;
            }
            let before_text = library::decode_note_bytes(saved_bytes)
                .map_err(|_| tf!("无法撤销：“{name}”的内容无法还原", name => name))?;
            if backups::sha256_hex(dtext.as_bytes()) == rec.after {
                let patch = if !rec.inverse_edits.is_empty() {
                    DraftPatch::from_edits(
                        now_path,
                        dtext.clone(),
                        before_text,
                        rec.inverse_edits.clone(),
                    )
                } else {
                    DraftPatch::from_texts(now_path, dtext.clone(), before_text)
                };
                planned_draft_undos.push(PlannedDraftUndo::Draft(patch));
            } else if let Some(patch) = rec
                .after_backup
                .as_deref()
                .and_then(|kept| library::read_text_capped(kept).ok())
                .and_then(|after| plan_inverse_draft_patch(&now_path, dtext, after, &rec.backup, &rec.inverse_edits))
            {
                planned_draft_undos.push(PlannedDraftUndo::Draft(patch));
            } else {
                return Err(tf!("无法撤销：“{name}”在改名后又有修改，未改动任何文件", name => name).into());
            }
        } else {
            let current_bytes = fs::read(&rec.path)
                .map_err(|_| tf!("无法撤销：“{name}”已不在磁盘上，未改动任何文件", name => name))?;
            let actual_id = path_identity(&rec.path);
            let cur_hash = backups::sha256_hex(&current_bytes);
            if cur_hash == rec.after {
                if rec.saved_id.is_none() || actual_id != rec.saved_id {
                    return Err(tf!("无法撤销：“{name}”已被修改或替换，未改动任何文件", name => name).into());
                }
                planned_draft_undos.push(PlannedDraftUndo::Disk {
                    now_path,
                    current_bytes,
                    expected_id: actual_id,
                    before_bytes: saved_bytes,
                });
            } else if cur_hash == rec.before
                || batch.writes.iter().any(|w| {
                    same_path_ci(&w.path, &rec.path)
                        && (cur_hash == w.after || cur_hash == w.before)
                })
            {
                planned_draft_undos.push(PlannedDraftUndo::AlreadyReverted);
            } else {
                return Err(tf!("无法撤销：“{name}”在改名后又有修改，未改动任何文件", name => name).into());
            }
        }
    }

    let mut done: Vec<DoneMoveEntry> = Vec::new();
    for (from, to, exp_id, active) in move_steps.iter().rev() {
        if !*active {
            continue;
        }
        if let Err(e) = relocate_path_checked(from, to, exp_id.as_ref()) {
            let rb = rollback_undo(&done, &[], &all_back_str, &twins, batch, &labels);
            return Err(if rb.is_clean() { e.into() } else { rb.undo_error(&labels.label(from), &e) });
        }
        done.push(DoneMoveEntry {
            from: from.clone(),
            to: to.clone(),
            moved_id: exp_id.clone(),
        });
    }

    let mut draft_undo_draft_keys = HashSet::new();
    let mut draft_undo_disk_keys = HashSet::new();
    for action in &planned_draft_undos {
        match action {
            PlannedDraftUndo::Draft(p) => {
                draft_undo_draft_keys.insert(path_key(&p.path.to_string_lossy()));
            }
            PlannedDraftUndo::Disk { now_path, .. } => {
                draft_undo_disk_keys.insert(path_key(&now_path.to_string_lossy()));
            }
            PlannedDraftUndo::AlreadyReverted => {}
        }
    }

    let mut restored_paths = Vec::new();
    let mut restored_disk: Vec<RestoredDiskEntry> = Vec::new();
    let mut disk_rewrites: Vec<(PathBuf, String, String)> = Vec::new();
    let mut notices = Vec::new();
    for rec in batch.writes.iter().rev() {
        let now_str = twins.moved_path(&rec.path.to_string_lossy(), &all_back_str);
        let now_path = PathBuf::from(&now_str);
        let now_key = path_key(&now_str);
        if draft_undo_disk_keys.contains(&now_key) {
            continue;
        }
        let draft_match = drafts
            .get(&path_key(&rec.path.to_string_lossy()))
            .or_else(|| drafts.get(&now_key));
        let candidate_patch = if let Some(dtext) = draft_match {
            if draft_undo_draft_keys.contains(&now_key) {
                None
            } else if rec.after_id.is_none() {
                let label = file_label(&now_path);
                if !skipped_names.iter().any(|s| s == &label) {
                    skipped_names.push(label);
                }
                continue;
            } else {
                let on_disk = read_file_with_identity(&now_path).ok();
                let still_there = on_disk.as_ref().is_some_and(|(bytes, _)| backups::sha256_hex(bytes) == rec.after);
                let after = match rec.after_backup.as_deref() {
                    Some(kept) => library::read_text_capped(kept).ok(),
                    None => on_disk.as_ref().filter(|_| still_there).and_then(|(bytes, _)| library::decode_note_bytes(bytes.clone()).ok()),
                };
                let Some(patch) = after
                    .and_then(|after| plan_inverse_draft_patch(&now_path, dtext, after, &rec.backup, &rec.inverse_edits))
                else {
                    let label = file_label(&now_path);
                    if !skipped_names.iter().any(|s| s == &label) {
                        skipped_names.push(label);
                    }
                    continue;
                };
                if !still_there && on_disk.is_some_and(|(_, id)| Some(&id) == rec.after_id.as_ref()) {
                    // Saved from the open draft on top of a later step: that draft alone takes
                    // this step back, and its next save brings it to the disk.
                    draft_undo_draft_keys.insert(now_key);
                    planned_draft_undos.push(PlannedDraftUndo::Draft(patch));
                    continue;
                }
                Some(patch)
            }
        } else {
            None
        };
        let restored = if rec.after_id.is_none() {
            restore_file_legacy(&now_path, rec, backups, lookup_rewrite_identity)
        } else {
            let opened = open_rewrite_file_with(&now_path, lookup_rewrite_identity);
            restore_file_checked(&now_path, rec, backups, opened)
        };
        match restored {
            RestoreFileResult::Restored {
                before_undo,
                undo_output_bytes,
                undo_output_id,
            } => {
                if let Some(patch) = candidate_patch {
                    draft_undo_draft_keys.insert(now_key);
                    planned_draft_undos.push(PlannedDraftUndo::Draft(patch));
                }
                if let (Ok(bs), Ok(after_b)) = (
                    library::decode_note_bytes(before_undo.clone()),
                    library::decode_note_bytes(undo_output_bytes.clone()),
                ) {
                    disk_rewrites.push((now_path.clone(), bs, after_b));
                }
                restored_disk.push(RestoredDiskEntry {
                    path: now_path.clone(),
                    pre_undo_bytes: before_undo,
                    undo_output_bytes,
                    undo_output_id,
                });
                restored_paths.push(now_path);
            }
            RestoreFileResult::AlreadyReverted => {}
            RestoreFileResult::SkippedModified => {
                let label = file_label(&now_path);
                if !skipped_names.iter().any(|s| s == &label) {
                    skipped_names.push(label);
                }
            }
            RestoreFileResult::Failed(err) => {
                let rb = rollback_undo(&done, &restored_disk, &all_back_str, &twins, batch, &labels);
                return Err(rb.undo_error(&labels.label(&now_path), &err));
            }
        }
    }
    let mut draft_patches = Vec::new();
    for action in planned_draft_undos {
        match action {
            PlannedDraftUndo::Draft(patch) => {
                draft_patches.push(patch);
            }
            PlannedDraftUndo::Disk {
                now_path,
                current_bytes,
                expected_id,
                before_bytes,
            } => {
                let bk_res = backups::backup(backups, &now_path, &current_bytes)
                    .map_err(|e| e.to_string())
                    .and_then(|_| {
                        write_disk_draft(
                            &now_path,
                            &current_bytes,
                            expected_id.as_ref(),
                            &before_bytes,
                        )
                    });
                match bk_res {
                    Ok(undo_output_id) => {
                        if let (Ok(bs), Ok(as_)) = (
                            library::decode_note_bytes(current_bytes.clone()),
                            library::decode_note_bytes(before_bytes.clone()),
                        ) {
                            disk_rewrites.push((now_path.clone(), bs, as_));
                        }
                        restored_disk.push(RestoredDiskEntry {
                            path: now_path.clone(),
                            pre_undo_bytes: current_bytes,
                            undo_output_bytes: before_bytes,
                            undo_output_id,
                        });
                        restored_paths.push(now_path);
                    }
                    Err(err) => {
                        let rb = rollback_undo(&done, &restored_disk, &all_back_str, &twins, batch, &labels);
                        return Err(rb.undo_error(&labels.label(&now_path), &err));
                    }
                }
            }
            PlannedDraftUndo::AlreadyReverted => {}
        }
    }
    if let UndoKind::RepairCreate { path, after, created_id, .. } = &batch.kind
        && let Ok(meta) = fs::symlink_metadata(path)
    {
        let matching_bytes = (!library::link(&meta)
            && meta.is_file()
            && !drafts.contains_key(&path_key(&path.to_string_lossy())))
        .then(|| fs::read(path).ok())
        .flatten()
        .filter(|bytes| backups::sha256_hex(bytes) == *after);
        match matching_bytes {
            Some(bytes) => match created_id {
                Some(expected_id) => {
                    match recycle_file_matching_identity_inner(None, path, expected_id, &bytes) {
                        Ok(()) => restored_paths.push(path.clone()),
                        Err(RecycleCheckedError::Changed) => {
                            skipped_names.push(file_label(path));
                        }
                        Err(RecycleCheckedError::Unsupported(msg))
                        | Err(RecycleCheckedError::Failed(msg)) => {
                            notices.push(msg);
                        }
                    }
                }
                None => {
                    notices.push(tf!(
                        "无法确认“{}”的文件对象身份，已保留在原位置",
                        file_label(path)
                    ));
                }
            },
            None => skipped_names.push(file_label(path)),
        }
    }

    Ok((
        OpOutcome {
            rename: None,
            target_path: back
                .first()
                .map(|(_, t)| t.clone())
                .unwrap_or_default(),
            case_twins: CaseTwins::read(back.iter().map(|(from, _)| from)),
            moves: back,
            rewritten_paths: restored_paths,
            rewritten_count: 0,
            draft_patches,
            disk_rewrites,
            undo: None,
            notices,
            failed: Vec::new(),
            unchecked: Vec::new(),
        },
        skipped_names,
        restored_disk,
    ))
}

/// What takes a step back in the text it left, `after`: its recorded edits, or, for a file written
/// as a whole, what tells that text from the backup.
pub(super) fn reverse_patch(
    path: &Path,
    after: String,
    before_backup: &Path,
    inverse_edits: &[TextPatchEdit],
) -> Option<DraftPatch> {
    if inverse_edits.is_empty() {
        let before = library::read_text_capped(before_backup).ok()?;
        return Some(DraftPatch::from_texts(path.to_path_buf(), after, before));
    }
    let mut before = after.clone();
    for e in inverse_edits.iter().rev() {
        if before.get(e.start..e.end) != Some(e.old.as_str()) {
            return None;
        }
        before.replace_range(e.start..e.end, &e.new);
    }
    Some(DraftPatch::from_edits(path.to_path_buf(), after, before, inverse_edits.to_vec()))
}

pub(super) fn plan_inverse_draft_patch(
    now_path: &Path,
    dtext: &str,
    after: String,
    before_backup: &Path,
    inverse_edits: &[TextPatchEdit],
) -> Option<DraftPatch> {
    let inv_patch = reverse_patch(now_path, after, before_backup, inverse_edits)?;
    let applied = apply_draft_patch_preserving_edits(dtext, &inv_patch);
    (applied.skipped.is_empty() && !applied.applied_edits.is_empty()).then(|| {
        DraftPatch::from_edits(
            now_path.to_path_buf(),
            dtext.to_string(),
            applied.text,
            applied.applied_edits,
        )
    })
}

/// Use the original hash-based undo for a rewrite with no recorded identity.
/// A missing or edited note at first read is skipped. Publication errors
/// abort the undo so the caller can roll back and keep the record.
pub(super) fn restore_file_legacy(
    file: &Path,
    rec: &FileRewriteRecord,
    backups: &Path,
    lookup_identity: impl Fn(&File) -> std::io::Result<Option<FileIdentity>>,
) -> RestoreFileResult {
    let Ok(current) = fs::read(file) else {
        return RestoreFileResult::SkippedModified;
    };
    restore_file_bytes(file, rec, backups, current, None, |current, saved| {
        replace_tree_file_checked_with(
            file,
            current,
            None,
            None,
            saved,
            |path| File::open(path),
            |from, to| fs::rename(from, to),
            std::thread::sleep,
            lookup_identity,
        )
    })
}

/// A rewrite with a recorded identity also keeps the checked file open
/// when needed to guard against replacement (`restore_file_held`).
pub(super) fn restore_file_checked(
    file: &Path,
    rec: &FileRewriteRecord,
    backups: &Path,
    opened: Result<(File, Option<FileIdentity>), String>,
) -> RestoreFileResult {
    let Ok((current, id)) = opened else {
        return RestoreFileResult::SkippedModified;
    };
    let Some(id) = id else {
        return RestoreFileResult::Failed(tf!("无法确认“{}”的文件对象身份，未改写", file_label(file)));
    };
    // A different identity can only be recognized as already reverted.
    // Avoid reading it if it cannot have the backup's original bytes.
    if rec.after_id.as_ref().is_some_and(|expected| expected != &id)
        && !fs::metadata(&rec.backup).is_ok_and(|backup| backup.len() == id.size)
    {
        return RestoreFileResult::SkippedModified;
    }
    match read_open_file_held(file, current, id) {
        Ok(read) => restore_file_held(file, rec, backups, read),
        Err(_) => RestoreFileResult::SkippedModified,
    }
}

/// `restore_file_checked` once `file` was read (`read_open_file_held`): its
/// bytes, their identity, and the file kept open. Only that file is
/// replaced, and only while it is still on disk.
pub(super) fn restore_file_held(
    file: &Path,
    rec: &FileRewriteRecord,
    backups: &Path,
    (current, id, held): (Vec<u8>, FileIdentity, HeldFile),
) -> RestoreFileResult {
    let held = held_for_write(file, file, held);
    restore_file_bytes(file, rec, backups, current, Some(&id), |current, saved| {
        replace_file_atomic_checked_detailed(file, current, Some(&id), held.as_ref(), saved)
    })
}

fn restore_file_bytes(
    file: &Path,
    rec: &FileRewriteRecord,
    backups: &Path,
    current: Vec<u8>,
    id: Option<&FileIdentity>,
    publish: impl FnOnce(&[u8], &[u8]) -> Result<Option<FileIdentity>, ReplaceCheckedError>,
) -> RestoreFileResult {
    let Ok(saved) = fs::read(&rec.backup) else {
        return RestoreFileResult::SkippedModified;
    };
    if backups::sha256_hex(&saved) != rec.before {
        return RestoreFileResult::SkippedModified;
    }
    let cur_hash = backups::sha256_hex(&current);
    if cur_hash == rec.before {
        return RestoreFileResult::AlreadyReverted;
    }
    if cur_hash != rec.after {
        return RestoreFileResult::SkippedModified;
    }
    if rec.after_id.as_ref().is_some_and(|expected| Some(expected) != id) {
        return RestoreFileResult::SkippedModified;
    }
    let name = file_label(file);
    if let Err(e) = backups::backup(backups, file, &current) {
        return RestoreFileResult::Failed(tf!("无法备份“{name}”，未改写：{e}", name => name, e => e));
    }
    match publish(&current, &saved) {
        Ok(undo_output_id) => RestoreFileResult::Restored {
            before_undo: current,
            undo_output_bytes: saved,
            undo_output_id,
        },
        Err(err) => RestoreFileResult::Failed(err.into_message()),
    }
}

#[cfg(windows)]
pub(super) fn send_to_recycle_bin(path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    const FO_DELETE: u32 = 3;
    const FOF_SILENT: u16 = 0x0004;
    const FOF_NOCONFIRMATION: u16 = 0x0010;
    const FOF_ALLOWUNDO: u16 = 0x0040;
    const FOF_NOERRORUI: u16 = 0x0400;

    #[repr(C)]
    #[expect(non_snake_case, reason = "the field names of `SHFILEOPSTRUCTW` in the Windows headers")]
    struct SHFILEOPSTRUCTW {
        hwnd: *mut c_void,
        wFunc: u32,
        pFrom: *const u16,
        pTo: *const u16,
        fFlags: u16,
        fAnyOperationsAborted: i32,
        hNameMappings: *mut c_void,
        lpszProgressTitle: *const u16,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHFileOperationW(lpFileOp: *mut SHFILEOPSTRUCTW) -> i32;
    }

    let clean = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    let mut from_utf16: Vec<u16> = clean.encode_utf16().collect();
    from_utf16.push(0);
    from_utf16.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from_utf16.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `from_utf16` is double-NUL-terminated UTF-16 outliving the call; `op` matches
    // 64-bit Windows `SHFILEOPSTRUCTW` (assumes 64-bit MSVC layout; 32-bit x86 uses 1-byte packing).
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 || op.fAnyOperationsAborted != 0 {
        Err(tf!("无法移到回收站 (code={rc})", rc => rc))
    } else {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub(super) fn trash_item_macos(path: &Path) -> Result<Option<PathBuf>, String> {
    use objc2_foundation::{NSFileManager, NSURL};

    let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    let url = if is_dir {
        NSURL::from_directory_path(path)
    } else {
        NSURL::from_file_path(path)
    }
    .ok_or_else(|| t("无效路径").to_string())?;
    let fm = NSFileManager::defaultManager();
    let mut resulting = None;
    fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut resulting))
        .map_err(|err| {
            let desc = err.localizedDescription().to_string();
            tf!("无法移到废纸篓（{err}）", err => desc)
        })?;
    Ok(resulting.and_then(|u| u.to_file_path()))
}

#[cfg(target_os = "macos")]
pub(super) fn send_to_recycle_bin(path: &Path) -> Result<(), String> {
    trash_item_macos(path).map(|_| ())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn send_to_recycle_bin(_path: &Path) -> Result<(), String> {
    Err(t("当前平台不支持移到回收站").to_string())
}

/// Moves `target` inside `root` to the OS Recycle Bin and unlists it from the
/// parent folder's index file if present. Never deletes permanently.
pub fn trash_entry(
    root: &Path,
    target: &Path,
    drafts: &HashMap<String, String>,
    backups: &Path,
) -> Result<ParentIndexChange, String> {
    let _lock = lock_tree_writes();
    trash_entry_in(root, target, drafts, backups, send_to_recycle_bin, find_index_for_rewrite)
}

/// `trash_entry` with the Recycle Bin step and the index lookup passed in.
pub(super) fn trash_entry_in(
    root: &Path,
    target: &Path,
    drafts: &HashMap<String, String>,
    backups: &Path,
    recycle: impl FnOnce(&Path) -> Result<(), String>,
    find_index: impl FnOnce(&Path) -> Option<SelectedIndex>,
) -> Result<ParentIndexChange, String> {
    let canon = ensure_inside_root(root, target)?;
    let root_canon = root.canonicalize().map_err(|e| e.to_string())?;
    if same_path_ci(&canon, &root_canon) {
        return Err(t("不能删除笔记库根目录").to_string());
    }
    let name = canon
        .file_name()
        .ok_or_else(|| t("无效路径"))?
        .to_string_lossy()
        .into_owned();
    let parent = canon.parent().ok_or_else(|| t("无效路径"))?.to_path_buf();

    let pre_names = if !is_index_name(&name) {
        Some(Listings::default().folder_names(&parent, Some(&root_canon))?)
    } else {
        None
    };

    recycle(&canon)?;

    if !is_index_name(&name) {
        if let Some(index) = find_index(&parent) {
            let names = pre_names.as_ref().expect("pre_names read when !is_index_name");
            let idx_key = path_key(&index.path.to_string_lossy());
            if let Some(dtext) = drafts.get(&idx_key) {
                if let Some(next) = remove_entry_in(dtext, &names, &name) {
                    let draft = DraftPatch::from_texts(index.path, dtext.clone(), next);
                    return Ok(ParentIndexChange { draft: Some(draft), ..Default::default() });
                }
            } else if let Ok(Some(rewritten)) =
                rewrite_selected_index(index, backups, |t| remove_entry_in(t, &names, &name))
            {
                return Ok(rewritten);
            }
        }
    }
    Ok(ParentIndexChange::default())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecycleCheckedError {
    Changed,
    Unsupported(String),
    Failed(String),
}

/// Verifies that `target` matches `expected_id` and `expected_bytes`. Because
/// neither Windows Shell (`SHFileOperationW`/`IFileOperation`, which operate on
/// pathnames/Shell items and require `DELETE` access without an exclusive lock)
/// nor non-Windows platforms provide an identity-bound Recycle Bin primitive,
/// this fails safely by leaving the file in place rather than recycling a path
/// that could be replaced between check and delete.
pub fn recycle_file_matching_identity(
    root: Option<&Path>,
    target: &Path,
    expected_id: &FileIdentity,
    expected_bytes: &[u8],
) -> Result<(), RecycleCheckedError> {
    let _lock = lock_tree_writes();
    recycle_file_matching_identity_inner(root, target, expected_id, expected_bytes)
}

pub(super) fn recycle_file_matching_identity_inner(
    root: Option<&Path>,
    target: &Path,
    expected_id: &FileIdentity,
    expected_bytes: &[u8],
) -> Result<(), RecycleCheckedError> {
    let canon = if let Some(r) = root {
        let c = ensure_inside_root(r, target).map_err(RecycleCheckedError::Failed)?;
        let r_canon = r.canonicalize().map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
        if same_path_ci(&c, &r_canon) {
            return Err(RecycleCheckedError::Failed(t("不能删除笔记库根目录").to_string()));
        }
        c
    } else {
        let meta = fs::symlink_metadata(target).map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
        if library::link(&meta) || !meta.is_file() {
            return Err(RecycleCheckedError::Failed(t("未授权的文件").to_string()));
        }
        target.canonicalize().map_err(|e| RecycleCheckedError::Failed(e.to_string()))?
    };

    if file_identity(&canon).as_ref() != Some(expected_id)
        || fs::read(&canon).ok().as_deref() != Some(expected_bytes)
    {
        return Err(RecycleCheckedError::Changed);
    }

    Err(RecycleCheckedError::Unsupported(crate::i18n::tf!(
        "系统不支持按文件对象安全移入回收站，“{name}”已保留在原位置，如需移除请手动删除",
        name => file_label(&canon)
    )))
}

/// Verifies that `folder` still contains only the untouched starter index file
/// matching `expected_index_id` and `expected_index_bytes`. Fails safe like
/// `recycle_file_matching_identity`: returns `Changed` if any file was added,
/// removed, modified, or replaced, and `Unsupported` when untouched so an
/// identity-unbound path-based Recycle Bin call is never issued.
pub fn recycle_folder_with_index_matching_identity(
    root: Option<&Path>,
    folder: &Path,
    index_name: &str,
    expected_index_id: &FileIdentity,
    expected_index_bytes: &[u8],
) -> Result<(), RecycleCheckedError> {
    let _lock = lock_tree_writes();
    let canon = if let Some(r) = root {
        let c = ensure_inside_root(r, folder).map_err(RecycleCheckedError::Failed)?;
        let r_canon = r
            .canonicalize()
            .map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
        if same_path_ci(&c, &r_canon) {
            return Err(RecycleCheckedError::Failed(
                crate::i18n::t("不能删除笔记库根目录").to_string(),
            ));
        }
        c
    } else {
        let meta =
            fs::symlink_metadata(folder).map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
        if library::link(&meta) || !meta.is_dir() {
            return Err(RecycleCheckedError::Failed(
                crate::i18n::t("未授权的文件夹").to_string(),
            ));
        }
        folder
            .canonicalize()
            .map_err(|e| RecycleCheckedError::Failed(e.to_string()))?
    };

    let dir_meta =
        fs::symlink_metadata(&canon).map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
    if library::link(&dir_meta) || !dir_meta.is_dir() {
        return Err(RecycleCheckedError::Changed);
    }

    let entries: Vec<fs::DirEntry> = fs::read_dir(&canon)
        .map_err(|e| RecycleCheckedError::Failed(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| RecycleCheckedError::Failed(e.to_string()))?;
    if entries.len() != 1 {
        return Err(RecycleCheckedError::Changed);
    }
    let only = &entries[0];
    let only_name = only.file_name();
    let name_matches = only_name.to_str().is_some_and(|n| {
        #[cfg(windows)]
        {
            n.eq_ignore_ascii_case(index_name)
        }
        #[cfg(not(windows))]
        {
            n == index_name
        }
    });
    if !name_matches {
        return Err(RecycleCheckedError::Changed);
    }
    let idx_path = only.path();
    let idx_meta =
        fs::symlink_metadata(&idx_path).map_err(|_| RecycleCheckedError::Changed)?;
    if library::link(&idx_meta) || !idx_meta.is_file() {
        return Err(RecycleCheckedError::Changed);
    }
    if file_identity(&idx_path).as_ref() != Some(expected_index_id)
        || fs::read(&idx_path).ok().as_deref() != Some(expected_index_bytes)
    {
        return Err(RecycleCheckedError::Changed);
    }

    Err(RecycleCheckedError::Unsupported(crate::i18n::tf!(
        "系统不支持按文件对象安全移入回收站，“{name}”已保留在原位置，如需移除请手动删除",
        name => file_label(&canon)
    )))
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn safe_open_arg(path: &Path) -> std::ffi::OsString {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        let mut prefixed = std::ffi::OsString::from("./");
        prefixed.push(path.as_os_str());
        prefixed
    } else {
        path.as_os_str().to_os_string()
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
pub(super) fn reveal_in_finder_with(open_bin: &Path, path: &Path) -> Result<(), String> {
    let out = std::process::Command::new(open_bin)
        .arg("-R")
        .arg(safe_open_arg(path))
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
            Err(format!("open -R exited with {}", out.status))
        }
    }
}

pub fn reveal_in_explorer(path: &Path, is_dir: bool, script_mode: bool) -> Result<(), String> {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if script_mode {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let clean = crate::paths::strip_verbatim_prefix(&resolved.to_string_lossy());
        let mut cmd = std::process::Command::new("explorer.exe");
        if is_dir {
            cmd.arg(&clean);
        } else {
            cmd.arg(format!("/select,{clean}"));
        }
        cmd.spawn().map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let _ = is_dir;
        reveal_in_finder_with(Path::new("/usr/bin/open"), &resolved)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (resolved, is_dir);
        Err(t("当前平台暂不支持在文件管理器中显示").to_string())
    }
}

/// Formats `[label](file:///...)` matching `src/link-here.js::copyNote`.
pub fn copy_note_link(path: &Path) -> (String, String) {
    let clean = crate::paths::strip_verbatim_prefix(&path.to_string_lossy());
    let file_name = clean
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let label = base_name(file_name).replace(['[', ']'], "");
    let slash_path = clean.replace('\\', "/");
    let trimmed = slash_path.trim_start_matches('/');
    let raw_url = format!("file:///{trimmed}");
    let mut encoded = String::with_capacity(raw_url.len());
    for c in raw_url.chars() {
        // encodeURI + escaping `(` and `)`
        let keep = c.is_ascii_alphanumeric()
            || matches!(
                c,
                ';' | ',' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | '-' | '_' | '.' | '!'
                    | '~' | '*' | '\'' | '#'
            );
        if keep {
            encoded.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).as_bytes() {
                encoded.push_str(&format!("%{b:02X}"));
            }
        }
    }
    (format!("[{label}]({encoded})"), label)
}
