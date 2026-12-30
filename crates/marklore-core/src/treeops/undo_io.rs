use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use crate::backlinks::same_path as same_path_ci;
use crate::backups;
use crate::i18n::{t, tf};

use super::{
    AnchorMove, AppliedDraftPatch, DraftPatch, DraftUndoRecord, FileIdentity, FileRewriteRecord,
    TextPatchEdit, UndoBatch, UndoKind, apply_draft_patch_preserving_edits,
    compute_inverse_edits, file_label, lock_tree_writes, path_identity, write_bytes_atomic,
};

const UNDO_HEADER_V1: &str = "marklore-last-move 1";
const UNDO_HEADER: &str = "marklore-last-move 2";

struct UndoSave {
    path: PathBuf,
    digest: String,
    previous_stale_mark: Option<String>,
}

thread_local! {
    // Cleared by the tree write guard. One save supplies the digest for
    // invalidation and the old mark for rollback of that same operation.
    static LAST_UNDO_SAVE: RefCell<Option<UndoSave>> = const { RefCell::new(None) };
}

pub(super) fn clear_last_undo_save() {
    LAST_UNDO_SAVE.with_borrow_mut(|saved| *saved = None);
}

pub(super) fn undo_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn undo_unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match it.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

fn format_opt_identity(id: Option<&FileIdentity>) -> String {
    let Some(id) = id else {
        return "-".to_string();
    };
    let (secs, nanos) = match id.modified {
        Some(t) => match t.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (d.as_secs().to_string(), d.subsec_nanos().to_string()),
            Err(_) => ("-".to_string(), "-".to_string()),
        },
        None => ("-".to_string(), "-".to_string()),
    };
    format!("{}:{}:{}:{secs}:{nanos}", id.volume_or_dev, id.file_id, id.size)
}

fn parse_identity_parts(
    vol: &str,
    fid: &str,
    sz: &str,
    secs: &str,
    nanos: &str,
) -> Option<FileIdentity> {
    let volume_or_dev = vol.parse::<u64>().ok()?;
    let file_id = fid.parse::<u64>().ok()?;
    let size = sz.parse::<u64>().ok()?;
    let modified = if secs == "-" && nanos == "-" {
        None
    } else {
        let sec = secs.parse::<u64>().ok()?;
        let ns = nanos.parse::<u32>().ok()?;
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(sec, ns))
    };
    Some(FileIdentity { volume_or_dev, file_id, size, modified, born: None })
}

fn parse_opt_identity(s: &str) -> Option<Option<FileIdentity>> {
    if s == "-" {
        return Some(None);
    }
    let mut parts = s.split(':');
    let vol = parts.next()?;
    let fid = parts.next()?;
    let sz = parts.next()?;
    let secs = parts.next()?;
    let nanos = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Some(parse_identity_parts(vol, fid, sz, secs, nanos)?))
}

fn backup_file_name(path: &Path) -> Option<&str> {
    let s = path.to_str()?;
    s.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
}

fn is_plain_relative_name(path: &Path) -> bool {
    let s = path.to_string_lossy();
    !s.is_empty() && !s.contains(['\\', '/']) && !s.contains(':')
}

fn resolve_backup_path(path: &Path, backups_dir: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if is_plain_relative_name(path) {
        return backups_dir.join(path);
    }
    if let Some(name) = backup_file_name(path) {
        let candidate = backups_dir.join(name);
        if candidate.is_file() || !path.is_file() {
            return candidate;
        }
    }
    path.to_path_buf()
}

impl UndoBatch {
    /// One field per tab-separated cell, one record per line.
    pub fn serialize(&self) -> String {
        let row = |cells: &[&str]| {
            cells.iter().map(|c| undo_escape(c)).collect::<Vec<_>>().join("\t") + "\n"
        };
        let p = |x: &Path| x.to_string_lossy().into_owned();
        let (kind, name, to) = match &self.kind {
            UndoKind::Rename { name, to } => ("rename", name.as_str(), to.as_str()),
            UndoKind::Move { name, to } => ("move", name.as_str(), to.as_str()),
            UndoKind::Repair { name, to } => ("repair", name.as_str(), to.as_str()),
            UndoKind::RepairCreate { name, to, .. } => ("repair", name.as_str(), to.as_str()),
            UndoKind::Unify { name } => ("unify", name.as_str(), ""),
        };
        let mut out = format!("{UNDO_HEADER}\n");
        out += &row(&["kind", kind, name, to]);
        out += &row(&["links", if self.links { "1" } else { "0" }]);
        if let UndoKind::RepairCreate { path, after, created_id, .. } = &self.kind {
            let cid = format_opt_identity(created_id.as_ref());
            out += &row(&["create", &p(path), after, &cid]);
        }
        for (idx, (from, to)) in self.moves.iter().enumerate() {
            let mid = format_opt_identity(self.move_ids.get(idx).and_then(Option::as_ref));
            out += &row(&["move", &p(from), &p(to), &mid]);
        }
        let write_edits = |out: &mut String, edits: &[TextPatchEdit]| {
            for e in edits {
                *out += &row(&["edit", &e.start.to_string(), &e.end.to_string(), &e.old, &e.new]);
            }
        };
        for w in &self.writes {
            let ab = w.after_backup.as_deref().map(p).unwrap_or_default();
            let aid = format_opt_identity(w.after_id.as_ref());
            out += &row(&["write", &p(&w.path), &w.before, &w.after, &p(&w.backup), &ab, &aid]);
            write_edits(&mut out, &w.inverse_edits);
        }
        for d in &self.draft_undos {
            let ab = d.after_backup.as_deref().map(p).unwrap_or_default();
            let did = format_opt_identity(d.saved_id.as_ref());
            let fid = format_opt_identity(d.file_id.as_ref());
            out += &row(&["draft", &p(&d.path), &d.before, &d.after, &p(&d.backup), &ab, &did, &fid]);
            write_edits(&mut out, &d.inverse_edits);
        }
        for a in &self.anchors {
            out += &row(&["anchor", &a.file, &a.from, &a.to]);
        }
        out
    }

    pub fn parse(text: &str) -> Option<Self> {
        enum EditOwner {
            Write(usize),
            Draft(usize),
        }
        let mut lines = text.lines();
        let is_v1 = match lines.next()? {
            UNDO_HEADER => false,
            UNDO_HEADER_V1 => true,
            _ => return None,
        };
        let mut kind = None;
        let mut created: Option<(PathBuf, String, Option<FileIdentity>)> = None;
        let mut v1_created_id: Option<FileIdentity> = None;
        let mut links = true;
        let (mut moves, mut move_ids, mut writes, mut draft_undos, mut anchors) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut parsed_move_ids: Vec<(usize, FileIdentity)> = Vec::new();
        let (mut parsed_afters, mut parsed_edits, mut parsed_draft_ids) =
            (Vec::new(), Vec::new(), Vec::new());
        let mut edit_owner: Option<EditOwner> = None;

        for line in lines {
            let cells = line.split('\t').map(undo_unescape).collect::<Option<Vec<_>>>()?;
            match cells.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["kind", "rename", name, to] => {
                    kind = Some(UndoKind::Rename { name: name.to_string(), to: to.to_string() })
                }
                ["kind", "move", name, to] => {
                    kind = Some(UndoKind::Move { name: name.to_string(), to: to.to_string() })
                }
                ["kind", "repair", name, to] => {
                    kind = Some(UndoKind::Repair { name: name.to_string(), to: to.to_string() })
                }
                ["kind", "unify", name, _] => {
                    kind = Some(UndoKind::Unify { name: name.to_string() })
                }
                ["links", v] => links = *v == "1",
                ["move", from, to, mid] if !is_v1 => {
                    moves.push((PathBuf::from(from), PathBuf::from(to)));
                    move_ids.push(parse_opt_identity(mid)?);
                }
                ["move", from, to] if is_v1 => moves.push((PathBuf::from(from), PathBuf::from(to))),
                ["move_id", idx, vol, fid, sz, secs, nanos] if is_v1 => {
                    let idx = idx.parse::<usize>().ok()?;
                    parsed_move_ids.push((idx, parse_identity_parts(vol, fid, sz, secs, nanos)?));
                }
                ["create", path, after, cid] if !is_v1 && created.is_none() => {
                    created = Some((PathBuf::from(path), after.to_string(), parse_opt_identity(cid)?));
                }
                ["create", path, after] if is_v1 && created.is_none() => {
                    created = Some((PathBuf::from(path), after.to_string(), None));
                }
                ["create_id", vol, fid, sz, secs, nanos] if is_v1 => {
                    v1_created_id = Some(parse_identity_parts(vol, fid, sz, secs, nanos)?);
                }
                ["write", path, before, after, backup, ab, aid] if !is_v1 => {
                    let idx = writes.len();
                    writes.push(FileRewriteRecord {
                        path: PathBuf::from(path),
                        before: before.to_string(),
                        after: after.to_string(),
                        backup: PathBuf::from(backup),
                        after_backup: (!ab.is_empty()).then(|| PathBuf::from(ab)),
                        inverse_edits: Vec::new(),
                        after_id: parse_opt_identity(aid)?,
                    });
                    edit_owner = Some(EditOwner::Write(idx));
                }
                ["write", path, before, after, backup] if is_v1 => {
                    writes.push(FileRewriteRecord {
                        path: PathBuf::from(path),
                        before: before.to_string(),
                        after: after.to_string(),
                        backup: PathBuf::from(backup),
                        after_backup: None,
                        inverse_edits: Vec::new(),
                        after_id: None,
                    });
                }
                ["draft", path, before, after, backup, ab, did] if !is_v1 => {
                    let idx = draft_undos.len();
                    draft_undos.push(DraftUndoRecord {
                        path: PathBuf::from(path),
                        before: before.to_string(),
                        after: after.to_string(),
                        backup: PathBuf::from(backup),
                        after_backup: (!ab.is_empty()).then(|| PathBuf::from(ab)),
                        inverse_edits: Vec::new(),
                        saved_id: parse_opt_identity(did)?,
                        file_id: None,
                    });
                    edit_owner = Some(EditOwner::Draft(idx));
                }
                ["draft", path, before, after, backup, ab, did, fid] if !is_v1 => {
                    let idx = draft_undos.len();
                    draft_undos.push(DraftUndoRecord {
                        path: PathBuf::from(path),
                        before: before.to_string(),
                        after: after.to_string(),
                        backup: PathBuf::from(backup),
                        after_backup: (!ab.is_empty()).then(|| PathBuf::from(ab)),
                        inverse_edits: Vec::new(),
                        saved_id: parse_opt_identity(did)?,
                        file_id: parse_opt_identity(fid)?,
                    });
                    edit_owner = Some(EditOwner::Draft(idx));
                }
                ["draft", path, before, after, backup] if is_v1 => {
                    draft_undos.push(DraftUndoRecord {
                        path: PathBuf::from(path),
                        before: before.to_string(),
                        after: after.to_string(),
                        backup: PathBuf::from(backup),
                        after_backup: None,
                        inverse_edits: Vec::new(),
                        saved_id: None,
                        file_id: None,
                    });
                }
                ["edit", start, end, old, new] if !is_v1 => {
                    let edit = TextPatchEdit {
                        start: start.parse::<usize>().ok()?,
                        end: end.parse::<usize>().ok()?,
                        old: old.to_string(),
                        new: new.to_string(),
                    };
                    match edit_owner {
                        Some(EditOwner::Write(i)) => writes[i].inverse_edits.push(edit),
                        Some(EditOwner::Draft(i)) => draft_undos[i].inverse_edits.push(edit),
                        None => return None,
                    }
                }
                [tag @ ("write_after" | "draft_after"), idx, path] if is_v1 => {
                    parsed_afters.push((
                        *tag == "write_after",
                        idx.parse::<usize>().ok()?,
                        PathBuf::from(path),
                    ));
                }
                [tag @ ("write_edit" | "draft_edit"), idx, start, end, old, new] if is_v1 => {
                    parsed_edits.push((
                        *tag == "write_edit",
                        idx.parse::<usize>().ok()?,
                        TextPatchEdit {
                            start: start.parse::<usize>().ok()?,
                            end: end.parse::<usize>().ok()?,
                            old: old.to_string(),
                            new: new.to_string(),
                        },
                    ));
                }
                ["draft_id", idx, vol, fid, sz, secs, nanos] if is_v1 => {
                    let idx = idx.parse::<usize>().ok()?;
                    parsed_draft_ids.push((idx, parse_identity_parts(vol, fid, sz, secs, nanos)?));
                }
                ["anchor", file, from, to] => anchors.push(AnchorMove {
                    file: file.to_string(),
                    from: from.to_string(),
                    to: to.to_string(),
                }),
                _ => return None,
            }
        }

        if is_v1 {
            move_ids.resize(moves.len(), None);
            for (idx, id) in parsed_move_ids {
                if let Some(slot) = move_ids.get_mut(idx) {
                    *slot = Some(id);
                }
            }
            for (is_write, idx, ab) in parsed_afters {
                let slot = if is_write {
                    writes.get_mut(idx).map(|r| &mut r.after_backup)
                } else {
                    draft_undos.get_mut(idx).map(|r| &mut r.after_backup)
                };
                if let Some(s) = slot {
                    *s = Some(ab);
                }
            }
            for (is_write, idx, edit) in parsed_edits {
                let slot = if is_write {
                    writes.get_mut(idx).map(|r| &mut r.inverse_edits)
                } else {
                    draft_undos.get_mut(idx).map(|r| &mut r.inverse_edits)
                };
                if let Some(s) = slot {
                    s.push(edit);
                }
            }
            for (idx, id) in parsed_draft_ids {
                if let Some(rec) = draft_undos.get_mut(idx) {
                    rec.saved_id = Some(id);
                }
            }
            if let Some((_, _, cid)) = &mut created {
                *cid = v1_created_id;
            }
        }

        let kind = match (kind?, created) {
            (UndoKind::Repair { name, to }, Some((path, after, created_id))) => {
                UndoKind::RepairCreate { name, to, path, after, created_id }
            }
            (kind, None) => kind,
            _ => return None,
        };
        Some(UndoBatch { kind, moves, move_ids, writes, draft_undos, links, anchors })
    }

    pub fn detail(&self) -> String {
        match &self.kind {
            UndoKind::Rename { name, to } => tf!("“{name}”改名为“{to}”", name => name, to => to),
            UndoKind::Move { name, to } => tf!("“{name}”移到“{to}”", name => name, to => to),
            UndoKind::Repair { name, to } | UndoKind::RepairCreate { name, to, .. } => {
                tf!("修复了“{name}”中指向“{to}”的链接", name => name, to => to)
            }
            UndoKind::Unify { name } => tf!("统一了“{name}”中的名字", name => name),
        }
    }

    fn update_draft_undo_record(
        rec: &mut DraftUndoRecord,
        live_before: &str,
        applied: &AppliedDraftPatch,
        backups: &Path,
    ) -> Result<(), String> {
        let before_bytes = live_before.as_bytes();
        let before_hash = backups::sha256_hex(before_bytes);
        if before_hash != rec.before {
            rec.backup = backups::backup(backups, &rec.path, before_bytes)
                .map_err(|e| tf!("无法备份“{name}”：{e}", name => file_label(&rec.path), e => e))?;
            rec.before = before_hash;
        }
        let after_bytes = applied.text.as_bytes();
        let after_bk = backups::backup(backups, &rec.path, after_bytes)
            .map_err(|e| tf!("无法备份“{name}”：{e}", name => file_label(&rec.path), e => e))?;
        rec.after = backups::sha256_hex(after_bytes);
        rec.after_backup = Some(after_bk);
        rec.inverse_edits = compute_inverse_edits(&applied.applied_edits);
        rec.saved_id = None;
        Ok(())
    }

    /// Merges a retry's undo batch (`next`) into the original operation's batch
    /// (`self`) so a single undo reverts the file move, heading, index entry,
    /// and backlinks together.
    pub fn merge_continuation(&self, next: Self) -> Self {
        let kind = match (&self.kind, &next.kind) {
            (UndoKind::Rename { name, .. }, UndoKind::Rename { to, .. }) => {
                UndoKind::Rename { name: name.clone(), to: to.clone() }
            }
            _ => self.kind.clone(),
        };
        let remap_path = |p: &Path| {
            for (from, to) in &next.moves {
                if same_path_ci(p, from) {
                    return to.clone();
                }
            }
            p.to_path_buf()
        };
        let mut moves = self.moves.clone();
        let mut move_ids = self.move_ids.clone();
        if move_ids.len() < moves.len() {
            move_ids.resize(moves.len(), None);
        }
        for (idx, (from, to)) in next.moves.iter().cloned().enumerate() {
            let next_id = next.move_ids.get(idx).cloned().flatten();
            if let Some(pos) = moves.iter().position(|(_, prev_to)| same_path_ci(prev_to, &from)) {
                if moves[pos].0 == to {
                    moves.remove(pos);
                    move_ids.remove(pos);
                } else {
                    moves[pos].1 = to;
                    move_ids[pos] = next_id;
                }
            } else {
                moves.push((from, to));
                move_ids.push(next_id);
            }
        }
        let mut writes: Vec<FileRewriteRecord> = self
            .writes
            .iter()
            .cloned()
            .map(|mut w| {
                w.path = remap_path(&w.path);
                w
            })
            .collect();
        for sw in next.writes {
            for (idx, (_, to)) in moves.iter().enumerate() {
                if same_path_ci(&sw.path, to) && sw.after_id.is_some() {
                    move_ids[idx] = sw.after_id.clone();
                }
            }
            if let Some(existing) = writes.iter_mut().find(|w| same_path_ci(&w.path, &sw.path)) {
                existing.after = sw.after;
                existing.after_backup = sw.after_backup;
                existing.after_id = sw.after_id;
                existing.inverse_edits.clear();
            } else {
                writes.push(sw);
            }
        }
        let mut draft_undos: Vec<DraftUndoRecord> = self
            .draft_undos
            .iter()
            .cloned()
            .map(|mut d| {
                d.path = remap_path(&d.path);
                d
            })
            .collect();
        for sd in next.draft_undos {
            if let Some(existing) = draft_undos.iter_mut().find(|d| same_path_ci(&d.path, &sd.path)) {
                existing.after = sd.after;
                existing.after_backup = sd.after_backup;
                existing.saved_id = sd.saved_id;
                if sd.file_id.is_some() {
                    existing.file_id = sd.file_id;
                }
                existing.inverse_edits.clear();
            } else {
                draft_undos.push(sd);
            }
        }
        let mut anchors = self.anchors.clone();
        anchors.extend(next.anchors);
        UndoBatch {
            kind,
            moves,
            move_ids,
            writes,
            draft_undos,
            links: self.links || next.links,
            anchors,
        }
    }

    pub fn has_draft_undo_for(&self, path: &Path) -> bool {
        self.draft_undos.iter().any(|d| same_path_ci(&d.path, path))
    }

    /// Updates a `DraftUndoRecord` after applying `DraftPatch` to an open tab
    /// that may have had intervening typing preserved by the merge.
    pub fn record_applied_draft_patch(
        &mut self,
        path: &Path,
        live_before: &str,
        applied: &AppliedDraftPatch,
        backups: &Path,
    ) -> Result<bool, String> {
        let _lock = lock_tree_writes();
        self.record_applied_draft_patch_locked(path, live_before, applied, backups)
    }

    fn record_applied_draft_patch_locked(
        &mut self,
        path: &Path,
        live_before: &str,
        applied: &AppliedDraftPatch,
        backups: &Path,
    ) -> Result<bool, String> {
        let mut changed = false;
        let mut found = false;
        for rec in &mut self.draft_undos {
            if !same_path_ci(&rec.path, path) {
                continue;
            }
            found = true;
            if applied.applied_edits.is_empty() {
                let h = backups::sha256_hex(live_before.as_bytes());
                rec.before = h.clone();
                rec.after = h;
                rec.after_backup = None;
                rec.inverse_edits.clear();
                rec.saved_id = None;
                changed = true;
                continue;
            }
            Self::update_draft_undo_record(rec, live_before, applied, backups)?;
            changed = true;
        }
        if !found && !applied.applied_edits.is_empty() {
            let after_hash = backups::sha256_hex(applied.text.as_bytes());
            if let Some(w) = self
                .writes
                .iter_mut()
                .find(|w| same_path_ci(&w.path, path) && w.after == after_hash)
            {
                w.after_backup = Some(
                    backups::backup(backups, &w.path, applied.text.as_bytes())
                        .map_err(|e| tf!("无法备份“{name}”：{e}", name => file_label(&w.path), e => e))?,
                );
                w.inverse_edits = compute_inverse_edits(&applied.applied_edits);
                return Ok(true);
            }
            let file_id = self
                .writes
                .iter()
                .find(|w| same_path_ci(&w.path, path))
                .and_then(|w| w.after_id.clone())
                .or_else(|| path_identity(path));
            let mut rec = DraftUndoRecord {
                path: path.to_path_buf(),
                before: String::new(),
                after: String::new(),
                backup: PathBuf::new(),
                after_backup: None,
                inverse_edits: Vec::new(),
                saved_id: None,
                file_id,
            };
            Self::update_draft_undo_record(&mut rec, live_before, applied, backups)?;
            self.draft_undos.push(rec);
            changed = true;
        }
        Ok(changed)
    }

    /// Records the exact `FileIdentity` produced by Marklore's own save of a
    /// patched draft so undo only accepts that identity (or updates records when
    /// unrelated post-rename typing was saved alongside the patched links).
    pub fn record_saved_draft(
        &mut self,
        path: &Path,
        saved_bytes: &[u8],
        id: Option<FileIdentity>,
        backups: &Path,
    ) -> bool {
        let hash = backups::sha256_hex(saved_bytes);
        let mut changed = false;
        for rec in &mut self.draft_undos {
            if !same_path_ci(&rec.path, path) {
                continue;
            }
            if hash == rec.after {
                if rec.saved_id != id {
                    rec.saved_id = id.clone();
                    changed = true;
                }
                continue;
            }
            if let Some(ab_raw) = &rec.after_backup
                && !rec.inverse_edits.is_empty()
                && let Ok(after_base) = crate::library::read_text_capped(&resolve_backup_path(ab_raw, backups))
                && let Ok(saved_str) = crate::library::decode_note_str(saved_bytes)
            {
                let inv_patch = DraftPatch::from_edits(
                    rec.path.clone(),
                    after_base,
                    String::new(),
                    rec.inverse_edits.clone(),
                );
                let applied = apply_draft_patch_preserving_edits(saved_str, &inv_patch);
                if applied.skipped_conflicts == 0
                    && !applied.applied_edits.is_empty()
                    && let Ok(before_bk) = backups::backup(backups, &rec.path, applied.text.as_bytes())
                    && let Ok(after_bk) = backups::backup(backups, &rec.path, saved_bytes)
                {
                    rec.backup = before_bk;
                    rec.before = backups::sha256_hex(applied.text.as_bytes());
                    rec.after_backup = Some(after_bk);
                    rec.after = hash.clone();
                    rec.inverse_edits = applied.applied_edits;
                    rec.saved_id = id.clone();
                    changed = true;
                    continue;
                }
            }
            if rec.saved_id.is_some() {
                rec.saved_id = None;
                changed = true;
            }
        }
        changed
    }

    pub fn apply_draft_updates_and_save(
        &mut self,
        updates: &[(PathBuf, String, AppliedDraftPatch)],
        backups: &Path,
        last_move_path: &Path,
    ) -> Result<(), String> {
        let _lock = lock_tree_writes();
        for (path, live_before, applied) in updates {
            let _ = self.record_applied_draft_patch_locked(path, live_before, applied, backups);
        }
        self.save_final_locked(last_move_path)
    }

    pub fn record_saved_draft_and_save(
        &mut self,
        path: &Path,
        saved_bytes: &[u8],
        id: Option<FileIdentity>,
        backups: &Path,
        last_move_path: &Path,
    ) -> std::io::Result<bool> {
        let _lock = lock_tree_writes();
        if !self.record_saved_draft(path, saved_bytes, id, backups) {
            return Ok(false);
        }
        self.save_locked(last_move_path)?;
        Ok(true)
    }

    /// Take the rollback snapshot before replacing the record, even if it is marked stale.
    pub(super) fn save_ahead(file: Option<&Path>, batch: Option<&Self>) -> Result<Option<Vec<u8>>, String> {
        let (Some(file), Some(batch)) = (file, batch) else { return Ok(None) };
        let previous = match fs::read(file) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(tf!("无法读取之前的撤销记录，未改动任何文件：{e}", e => e)),
        };
        batch.save_locked(file)
            .map_err(|e| tf!("无法保存撤销记录，未改动任何文件：{e}", e => e))?;
        Ok(previous)
    }

    pub(super) fn save_final_locked(&self, file: &Path) -> Result<(), String> {
        self.save_locked(file)
            .map_err(|e| Self::invalidate_preflight(file, tf!("撤销记录未能保存：{e}", e => e)))
    }

    pub(super) fn invalidate_preflight(file: &Path, msg: String) -> String {
        match Self::invalidate_locked(file) {
            Ok(()) => msg,
            Err(e) => msg + t("；") + &tf!("之前的撤销记录也未能作废（{e}），请勿用它撤销", e => e),
        }
    }

    /// Kept at `file`, written whole beside it via an exclusive unique temp and renamed over it.
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let _lock = lock_tree_writes();
        self.save_locked(file)
    }

    pub(crate) fn save_locked(&self, file: &Path) -> std::io::Result<()> {
        let mark = stale_mark(file);
        // Rollback can restore raw record bytes. Read the marker while it
        // still describes the record this preflight could replace.
        let previous_stale_mark = match fs::read_to_string(&mark) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = self.serialize();
        write_bytes_atomic(file, "last-move", text.as_bytes())?;
        LAST_UNDO_SAVE.with_borrow_mut(|saved| {
            *saved = Some(UndoSave {
                path: file.to_path_buf(),
                digest: backups::sha256_hex(text.as_bytes()),
                previous_stale_mark,
            });
        });
        let _ = fs::remove_file(mark);
        Ok(())
    }

    /// One note's links repaired (Electron's `noteMoves.record`): its
    /// rewrite, as the batch undo takes back. `target`: the missing note
    /// its links led to (Electron's label names it).
    pub fn repair(note: &Path, target: &Path, write: FileRewriteRecord) -> Self {
        UndoBatch {
            kind: UndoKind::Repair { name: file_label(note), to: file_label(target) },
            moves: Vec::new(),
            move_ids: Vec::new(),
            writes: vec![write],
            draft_undos: Vec::new(),
            links: true,
            anchors: Vec::new(),
        }
    }

    /// Rebase all backup paths onto `backups_dir` so undo keeps working after a portable switch.
    pub fn rebase_backups(&mut self, backups_dir: &Path) {
        for w in &mut self.writes {
            w.backup = resolve_backup_path(&w.backup, backups_dir);
            w.after_backup = w
                .after_backup
                .as_deref()
                .map(|p| resolve_backup_path(p, backups_dir));
        }
        for d in &mut self.draft_undos {
            d.backup = resolve_backup_path(&d.backup, backups_dir);
            d.after_backup = d
                .after_backup
                .as_deref()
                .map(|p| resolve_backup_path(p, backups_dir));
        }
    }

    /// The batch kept at `file`, with backup paths rebased onto `backups_dir`.
    pub fn load_with_backups(file: &Path, backups_dir: &Path) -> Option<Self> {
        let mut batch = Self::load(file)?;
        batch.rebase_backups(backups_dir);
        Some(batch)
    }

    /// The batch kept at `file`, or None (none kept, unreadable, or marked
    /// stale by `invalidate_locked`).
    pub fn load(file: &Path) -> Option<Self> {
        let bytes = Self::read_unmarked_bytes(file)?;
        Self::parse(std::str::from_utf8(&bytes).ok()?)
    }

    pub(super) fn read_unmarked_bytes(file: &Path) -> Option<Vec<u8>> {
        let bytes = fs::read(file).ok()?;
        (!is_marked_stale(file, &bytes)).then_some(bytes)
    }

    /// Check the mark the preflight save removed before restoring a raw snapshot.
    pub(super) fn snapshot_was_stale(file: &Path, bytes: &[u8]) -> bool {
        is_marked_stale(file, bytes)
            || LAST_UNDO_SAVE.with_borrow(|last| {
                last.as_ref()
                    .filter(|saved| saved.path == file)
                    .and_then(|saved| saved.previous_stale_mark.as_deref())
                    .is_some_and(|mark| mark.trim() == backups::sha256_hex(bytes))
            })
    }

    /// Nothing left to undo: remove the record or invalidate it if locked.
    pub fn forget(file: &Path) -> std::io::Result<()> {
        let _lock = lock_tree_writes();
        Self::invalidate_locked(file)
    }

    pub(crate) fn forget_locked(file: &Path) -> std::io::Result<()> {
        match fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => {
                let _ = fs::remove_file(stale_mark(file));
                Ok(())
            }
        }
    }

    /// The batch kept at `file` made unusable, as one that must never be
    /// undone: removed, else emptied, else (a sharing lock keeps it as it
    /// is) marked stale by its bytes beside it, so `load` never returns it,
    /// after a restart too. Err when none of these could be done.
    pub(crate) fn invalidate_locked(file: &Path) -> std::io::Result<()> {
        Self::invalidate_locked_with(file, |file| {
            Self::forget_locked(file)
                .or_else(|_| fs::OpenOptions::new().write(true).truncate(true).open(file).map(drop))
        })
    }

    /// `invalidate_locked` that removes or empties the record with `clear`.
    pub(super) fn invalidate_locked_with(
        file: &Path,
        clear: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if clear(file).is_ok() {
            return Ok(());
        }
        // A Windows sharing lock can deny reads as well as writes and
        // deletes. Use the digest of the bytes we actually saved.
        let digest = LAST_UNDO_SAVE.with_borrow(|last| {
            last.as_ref()
                .filter(|saved| saved.path == file)
                .map(|saved| saved.digest.clone())
        });
        let digest = match digest {
            Some(digest) => digest,
            None => backups::sha256_hex(&fs::read(file)?),
        };
        write_bytes_atomic(&stale_mark(file), "stale", digest.as_bytes())
    }
}

fn is_marked_stale(file: &Path, bytes: &[u8]) -> bool {
    match fs::read_to_string(stale_mark(file)) {
        Ok(mark) => mark.trim() == backups::sha256_hex(bytes),
        // An unreadable marker cannot clear the record for undo.
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Beside the record at `file`: the hash of a record that must never be
/// undone (`UndoBatch::invalidate_locked`).
fn stale_mark(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".stale");
    file.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::treeops::{
        CommitRenameOutcome, LinkScope, execute_library_rename, plan_library_rename,
        undo_last_move_recoverable,
    };

    #[test]
    fn undo_batch_rebases_backups_after_portable_switch() {
        let base = std::env::temp_dir().join(format!("marklore-undo-rebase-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("lib");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Target.md"), "# Target\n\nBody.\n").unwrap();
        fs::write(root.join("Ref.md"), "# Ref\n\nSee [t](Target.md).\n").unwrap();
        let root = root.canonicalize().unwrap();

        let old_data = base.join("old-data");
        let old_backups = old_data.join("marklore-gate-backups");
        let new_data = base.join("new-data");
        let new_backups = new_data.join("marklore-gate-backups");
        fs::create_dir_all(&new_backups).unwrap();

        let drafts = HashMap::new();
        let roots = [root.clone()];
        let scope = LinkScope { roots: &roots, excluded: &[] };
        let plan = plan_library_rename(&root, &root, "Target.md", "Renamed", &drafts, scope).unwrap();
        let CommitRenameOutcome::Committed(out) =
            execute_library_rename(&root, scope, &plan, true, &drafts, &old_backups, None).unwrap()
        else {
            panic!("expected committed rename");
        };
        let batch = out.undo.expect("undo batch");
        assert!(batch.writes.iter().all(|w| w.backup.starts_with(&old_backups)));
        let new_last_move = new_data.join("marklore-gate.last-move");
        batch.save(&new_last_move).unwrap();

        // Simulate portable switch copying backups and last-move to new_data, then retiring old_data.
        for entry in fs::read_dir(&old_backups).unwrap().flatten() {
            fs::copy(entry.path(), new_backups.join(entry.file_name())).unwrap();
        }
        fs::remove_dir_all(&old_data).unwrap();

        // Without rebasing, backup paths still point into deleted old_data and undo skips them.
        let mut stale = UndoBatch::load(&new_last_move).unwrap();
        assert!(stale.writes.iter().all(|w| w.backup.starts_with(&old_backups)));

        // Rebased on load: backup paths point into new_backups and undo restores both notes byte-for-byte.
        let mut rebased = UndoBatch::load_with_backups(&new_last_move, &new_backups).unwrap();
        assert!(rebased.writes.iter().all(|w| w.backup.starts_with(&new_backups)));
        let (undone, skipped) = undo_last_move_recoverable(&mut rebased, &drafts, &new_backups).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(undone.moves.len(), 1);
        assert_eq!(fs::read_to_string(root.join("Target.md")).unwrap(), "# Target\n\nBody.\n");
        assert_eq!(fs::read_to_string(root.join("Ref.md")).unwrap(), "# Ref\n\nSee [t](Target.md).\n");

        // Relative backup names and Windows-style paths also rebase onto new_backups.
        stale.writes[0].backup = PathBuf::from("rel-copy.bak");
        stale.draft_undos.push(DraftUndoRecord {
            path: root.join("Target.md"),
            before: "b".into(),
            after: "a".into(),
            backup: PathBuf::from(r"C:\old\marklore-gate-backups\win.bak"),
            after_backup: Some(PathBuf::from("win-after.bak")),
            inverse_edits: Vec::new(),
            saved_id: None,
            file_id: None,
        });
        stale.rebase_backups(&new_backups);
        assert_eq!(stale.writes[0].backup, new_backups.join("rel-copy.bak"));
        assert_eq!(stale.draft_undos[0].backup, new_backups.join("win.bak"));
        assert_eq!(stale.draft_undos[0].after_backup, Some(new_backups.join("win-after.bak")));

        let _ = fs::remove_dir_all(&base);
    }
}
