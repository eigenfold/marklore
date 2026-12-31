use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::backups;
use crate::i18n::{t, tf};
use crate::library;
use super::*;

// ---- Disk operations, link index, undo, and Recycle Bin ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AffectedNote {
    pub path: PathBuf,
    pub name: String,
    pub links: usize,
}

#[derive(Debug, Clone)]
pub struct FolderOption {
    pub path: PathBuf,
    pub name: String,
    pub rel: String,
}

/// A file Marklore wrote over, as Electron's `replace` reports it: SHA-256
/// hashes of its bytes before and after, and the backup holding the bytes
/// before (`crate::backups`).
#[derive(Debug, Clone, PartialEq)]
pub struct FileRewriteRecord {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
    pub backup: PathBuf,
    pub after_backup: Option<PathBuf>,
    pub inverse_edits: Vec<TextPatchEdit>,
    pub after_id: Option<FileIdentity>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DraftUndoRecord {
    pub path: PathBuf,
    pub before: String,
    pub after: String,
    pub backup: PathBuf,
    pub after_backup: Option<PathBuf>,
    pub inverse_edits: Vec<TextPatchEdit>,
    pub saved_id: Option<FileIdentity>,
    pub file_id: Option<FileIdentity>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UndoKind {
    Rename { name: String, to: String },
    Move { name: String, to: String },
    /// Links in one note repaired (Electron's label `{ kind: "repair" }`):
    /// the note, and the missing note its links led to.
    Repair { name: String, to: String },
    /// A missing note created by an index repair, removable while its bytes match.
    RepairCreate {
        name: String,
        to: String,
        path: PathBuf,
        after: String,
        created_id: Option<FileIdentity>,
    },
    /// Names unified across a folder or note (Electron's `{ kind: "unify" }`).
    Unify { name: String },
}

/// The last rename or move, kept on disk (Electron's `last-move.json`) so
/// that its undo still works after a restart.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoBatch {
    pub kind: UndoKind,
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub move_ids: Vec<Option<FileIdentity>>,
    pub writes: Vec<FileRewriteRecord>,
    pub draft_undos: Vec<DraftUndoRecord>,
    pub links: bool,
    pub anchors: Vec<AnchorMove>,
    /// The step this one was done on top of for the same request (a rename tried again); undone
    /// after this one.
    pub earlier: Option<Box<UndoBatch>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPatchEdit {
    pub start: usize,
    pub end: usize,
    pub old: String,
    pub new: String,
}

/// What a tree create or trash did to its folder's index: a patch for the
/// index's open draft, or the index file rewritten on disk (an open copy's
/// saved identity is then stale) and which open spellings of it are other
/// files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParentIndexChange {
    pub draft: Option<DraftPatch>,
    pub rewritten: Option<(PathBuf, CaseTwins)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftPatch {
    pub path: PathBuf,
    pub base_text: String,
    pub text: String,
    pub edits: Vec<TextPatchEdit>,
    pub(super) counts_as_link_rewrite: bool,
}

impl DraftPatch {
    pub fn from_texts(path: PathBuf, base_text: String, text: String) -> Self {
        let before = find_destinations(&base_text);
        let after = find_destinations(&text);
        let edits = diff_text_edits_with_dests(&base_text, &text, &before, &after);
        let counts_as_link_rewrite = destinations_differ(&base_text, &before, &text, &after);
        Self { path, base_text, text, edits, counts_as_link_rewrite }
    }

    pub fn from_edits(
        path: PathBuf,
        base_text: String,
        text: String,
        edits: Vec<TextPatchEdit>,
    ) -> Self {
        let counts_as_link_rewrite = destinations_differ(&base_text, &find_destinations(&base_text), &text, &find_destinations(&text));
        Self { path, base_text, text, edits, counts_as_link_rewrite }
    }

    /// A rename may have applied the heading but skipped the link edits.
    pub fn applied_links(&self, live_before: &str, applied: &AppliedDraftPatch) -> bool {
        if !self.counts_as_link_rewrite || applied.applied_edits.is_empty() {
            return false;
        }
        if applied.skipped.is_empty() {
            return true;
        }
        if is_index_path(&self.path) {
            return index_text::index_references(live_before) != index_text::index_references(&applied.text);
        }
        destinations_differ(
            live_before, &find_destinations(live_before), &applied.text, &find_destinations(&applied.text),
        )
    }
}

fn destinations_differ(old: &str, before: &[DestMatch], new: &str, after: &[DestMatch]) -> bool {
    before.iter().map(|d| &old[d.from..d.to]).ne(after.iter().map(|d| &new[d.from..d.to]))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDraftPatch {
    pub text: String,
    pub applied_edits: Vec<TextPatchEdit>,
    /// Which of the patch's edits met text typed since, by their place in `DraftPatch::edits`.
    pub skipped: Vec<usize>,
}

pub(super) fn split_line_byte_ranges(s: &str) -> Vec<(usize, usize)> {
    crate::properties::line_ranges(s)
        .filter(|(line, _)| line.start < s.len())
        .map(|(line, next)| (line.start, next))
        .collect()
}

pub(super) fn trim_hunk_edit(
    old_text: &str,
    new_text: &str,
    a_start: usize,
    a_end: usize,
    b_start: usize,
    b_end: usize,
) -> Option<TextPatchEdit> {
    let a = &old_text[a_start..a_end];
    let b = &new_text[b_start..b_end];
    let prefix: usize = a
        .chars()
        .zip(b.chars())
        .take_while(|(ca, cb)| ca == cb)
        .map(|(ca, _)| ca.len_utf8())
        .sum();
    let a_rem = &a[prefix..];
    let b_rem = &b[prefix..];
    let suffix: usize = a_rem
        .chars()
        .rev()
        .zip(b_rem.chars().rev())
        .take_while(|(ca, cb)| ca == cb)
        .map(|(ca, _)| ca.len_utf8())
        .sum();
    let start = a_start + prefix;
    let end = a_end - suffix;
    let rep_start = b_start + prefix;
    let rep_end = b_end - suffix;
    if start == end && rep_start == rep_end {
        return None;
    }
    Some(TextPatchEdit {
        start,
        end,
        old: old_text[start..end].to_string(),
        new: new_text[rep_start..rep_end].to_string(),
    })
}

pub(super) fn tokenize_range_with_dests(
    text: &str,
    start: usize,
    end: usize,
    dests: &[DestMatch],
) -> Vec<(usize, usize)> {
    let mut tokens = Vec::new();
    let mut pos = start;
    let mut di = dests.partition_point(|d| d.to <= start);
    while pos < end {
        while di < dests.len() && dests[di].to <= pos {
            di += 1;
        }
        if di < dests.len() && dests[di].from <= pos {
            let tok_end = dests[di].to.min(end);
            if tok_end > pos {
                tokens.push((pos, tok_end));
                pos = tok_end;
                continue;
            }
        }
        let limit = if di < dests.len() {
            dests[di].from.min(end)
        } else {
            end
        };
        if pos >= limit {
            let ch = text[pos..end].chars().next().unwrap();
            let next = pos + ch.len_utf8();
            tokens.push((pos, next));
            pos = next;
            continue;
        }
        let ch = text[pos..limit].chars().next().unwrap();
        let tok_end = if ch.is_alphanumeric() || ch == '_' {
            let mut p = pos + ch.len_utf8();
            while p < limit {
                let c = text[p..limit].chars().next().unwrap();
                if c.is_alphanumeric() || c == '_' {
                    p += c.len_utf8();
                } else {
                    break;
                }
            }
            p
        } else if ch == ' ' || ch == '\t' {
            let mut p = pos + ch.len_utf8();
            while p < limit {
                let b = text.as_bytes()[p];
                if b == b' ' || b == b'\t' {
                    p += 1;
                } else {
                    break;
                }
            }
            p
        } else {
            pos + ch.len_utf8()
        };
        tokens.push((pos, tok_end));
        pos = tok_end;
    }
    tokens
}

pub(super) fn push_refined_hunk_edits(
    old_text: &str,
    new_text: &str,
    a_start: usize,
    a_end: usize,
    b_start: usize,
    b_end: usize,
    old_dests: &[DestMatch],
    new_dests: &[DestMatch],
    out: &mut Vec<TextPatchEdit>,
) {
    let Some(trimmed) = trim_hunk_edit(old_text, new_text, a_start, a_end, b_start, b_end) else {
        return;
    };
    let mut start = trimmed.start;
    let mut end = trimmed.end;
    let mut rep_start = b_start + (start - a_start);
    let mut rep_end = b_end - (a_end - end);
    loop {
        let mut next_start = start;
        let mut next_end = end;
        for d in old_dests {
            if d.from <= next_end && next_start <= d.to {
                next_start = next_start.min(d.from.max(a_start));
                next_end = next_end.max(d.to.min(a_end));
            }
        }
        for d in new_dests {
            if d.from <= rep_end && rep_start <= d.to {
                let new_rs = rep_start.min(d.from.max(b_start));
                let new_re = rep_end.max(d.to.min(b_end));
                next_start = next_start.min(start - (rep_start - new_rs));
                next_end = next_end.max(end + (new_re - rep_end));
            }
        }
        if next_start == start && next_end == end {
            break;
        }
        rep_start -= start - next_start;
        rep_end += next_end - end;
        start = next_start;
        end = next_end;
    }

    let a_tokens = tokenize_range_with_dests(old_text, start, end, old_dests);
    let b_tokens = tokenize_range_with_dests(new_text, rep_start, rep_end, new_dests);
    let m = a_tokens.len();
    let n = b_tokens.len();
    if m == 0 || n == 0 || m.saturating_mul(n) > 65_536 {
        out.push(TextPatchEdit {
            start,
            end,
            old: old_text[start..end].to_string(),
            new: new_text[rep_start..rep_end].to_string(),
        });
        return;
    }
    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        let a_tok = &old_text[a_tokens[i].0..a_tokens[i].1];
        for j in (0..n).rev() {
            dp[i * stride + j] = if a_tok == &new_text[b_tokens[j].0..b_tokens[j].1] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }
    let mut matches: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_text[a_tokens[i].0..a_tokens[i].1] == new_text[b_tokens[j].0..b_tokens[j].1] {
            matches.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    matches.push((m, n));
    let mut cur_a = 0usize;
    let mut cur_b = 0usize;
    for (ma, mb) in matches {
        if cur_a < ma || cur_b < mb {
            let as_ = if cur_a < m { a_tokens[cur_a].0 } else { end };
            let ae_ = if ma < m { a_tokens[ma].0 } else { end };
            let bs_ = if cur_b < n { b_tokens[cur_b].0 } else { rep_end };
            let be_ = if mb < n { b_tokens[mb].0 } else { rep_end };
            if as_ != ae_ || bs_ != be_ {
                out.push(TextPatchEdit {
                    start: as_,
                    end: ae_,
                    old: old_text[as_..ae_].to_string(),
                    new: new_text[bs_..be_].to_string(),
                });
            }
        }
        cur_a = ma + 1;
        cur_b = mb + 1;
    }
}

pub fn diff_text_edits(old: &str, new: &str) -> Vec<TextPatchEdit> {
    if old == new {
        return Vec::new();
    }
    let old_dests = find_destinations(old);
    let new_dests = find_destinations(new);
    diff_text_edits_with_dests(old, new, &old_dests, &new_dests)
}

pub(super) fn diff_text_edits_with_dests(
    old: &str,
    new: &str,
    old_dests: &[DestMatch],
    new_dests: &[DestMatch],
) -> Vec<TextPatchEdit> {
    if old == new {
        return Vec::new();
    }
    let a_lines = split_line_byte_ranges(old);
    let b_lines = split_line_byte_ranges(new);
    let mut lo = 0usize;
    while lo < a_lines.len()
        && lo < b_lines.len()
        && old[a_lines[lo].0..a_lines[lo].1] == new[b_lines[lo].0..b_lines[lo].1]
    {
        lo += 1;
    }
    let mut a_hi = a_lines.len();
    let mut b_hi = b_lines.len();
    while a_hi > lo
        && b_hi > lo
        && old[a_lines[a_hi - 1].0..a_lines[a_hi - 1].1]
            == new[b_lines[b_hi - 1].0..b_lines[b_hi - 1].1]
    {
        a_hi -= 1;
        b_hi -= 1;
    }

    let a_mid = &a_lines[lo..a_hi];
    let b_mid = &b_lines[lo..b_hi];
    let a_byte_hi = if a_hi < a_lines.len() { a_lines[a_hi].0 } else { old.len() };
    let b_byte_hi = if b_hi < b_lines.len() { b_lines[b_hi].0 } else { new.len() };

    let m = a_mid.len();
    let n = b_mid.len();
    let mut matches = Vec::new();
    if m.saturating_mul(n) > 250_000 {
        // Too large for the table: far apart changes still keep the lines between them.
        let a: Vec<&str> = a_mid.iter().map(|&(start, end)| &old[start..end]).collect();
        let b: Vec<&str> = b_mid.iter().map(|&(start, end)| &new[start..end]).collect();
        for (from, end, to) in crate::merge::alignment(&a, &b, (m + n).min(1500)).unwrap_or_default() {
            matches.extend((from..end).zip(to..));
        }
    } else if m > 0 && n > 0 {
        let stride = n + 1;
        let mut dp = vec![0u32; (m + 1) * stride];
        for i in (0..m).rev() {
            let a_s = &old[a_mid[i].0..a_mid[i].1];
            for j in (0..n).rev() {
                dp[i * stride + j] = if a_s == &new[b_mid[j].0..b_mid[j].1] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }

        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old[a_mid[i].0..a_mid[i].1] == new[b_mid[j].0..b_mid[j].1] {
                matches.push((i, j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    matches.push((m, n));

    let mut edits = Vec::new();
    let mut cur_a = 0usize;
    let mut cur_b = 0usize;
    for (ma, mb) in matches {
        if cur_a < ma || cur_b < mb {
            let as_ = if cur_a < m { a_mid[cur_a].0 } else { a_byte_hi };
            let ae_ = if ma < m { a_mid[ma].0 } else { a_byte_hi };
            let bs_ = if cur_b < n { b_mid[cur_b].0 } else { b_byte_hi };
            let be_ = if mb < n { b_mid[mb].0 } else { b_byte_hi };
            push_refined_hunk_edits(
                old,
                new,
                as_,
                ae_,
                bs_,
                be_,
                old_dests,
                new_dests,
                &mut edits,
            );
        }
        cur_a = ma + 1;
        cur_b = mb + 1;
    }
    edits
}

pub(super) fn edits_conflict(a: &TextPatchEdit, b: &TextPatchEdit) -> bool {
    if a.start == a.end && b.start == b.end {
        a.start == b.start
    } else if a.start == a.end {
        b.start < a.start && a.start < b.end
    } else if b.start == b.end {
        a.start < b.start && b.start < a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

pub(super) fn delta_before(user_edits: &[TextPatchEdit], prefix_deltas: &[isize], pos: usize) -> isize {
    prefix_deltas[user_edits.partition_point(|u| u.end <= pos)]
}

pub(super) fn destinations_unchanged_for_edit(
    edit: &TextPatchEdit,
    user_edits: &[TextPatchEdit],
    user_prefix_deltas: &[isize],
    base_dests: &[DestMatch],
    base_max_to: &[usize],
    live_dest_set: &HashSet<(usize, usize, DestKind)>,
) -> bool {
    let start_ix = base_max_to.partition_point(|&m| m <= edit.start);
    let end_ix = base_dests.partition_point(|bd| bd.from < edit.end);
    if start_ix >= end_ix {
        return true;
    }
    for bd in &base_dests[start_ix..end_ix] {
        if !(bd.from < edit.end && edit.start < bd.to) {
            continue;
        }
        let bd_delta = delta_before(user_edits, user_prefix_deltas, bd.from);
        let Some(mf) = bd.from.checked_add_signed(bd_delta) else {
            return false;
        };
        let Some(mt) = bd.to.checked_add_signed(bd_delta) else {
            return false;
        };
        if !live_dest_set.contains(&(mf, mt, bd.kind)) {
            return false;
        }
    }
    true
}

/// Applies `patch` onto `live_text` as revision-checked edits so intervening
/// edits in other parts of the draft are preserved.
pub fn apply_draft_patch_preserving_edits(live_text: &str, patch: &DraftPatch) -> AppliedDraftPatch {
    if live_text == patch.base_text {
        return AppliedDraftPatch {
            text: patch.text.clone(),
            applied_edits: patch.edits.clone(),
            skipped: Vec::new(),
        };
    }
    let base_dests = find_destinations(&patch.base_text);
    let live_dests = find_destinations(live_text);
    let user_edits = diff_text_edits_with_dests(&patch.base_text, live_text, &base_dests, &live_dests);
    let live_dest_set: HashSet<(usize, usize, DestKind)> = live_dests
        .iter()
        .map(|ld| (ld.from, ld.to, ld.kind))
        .collect();
    let mut base_max_to = Vec::with_capacity(base_dests.len());
    let mut running_max = 0usize;
    for bd in &base_dests {
        running_max = running_max.max(bd.to);
        base_max_to.push(running_max);
    }
    let mut user_prefix_deltas = Vec::with_capacity(user_edits.len() + 1);
    let mut running_delta = 0isize;
    user_prefix_deltas.push(0);
    for u in &user_edits {
        running_delta += u.new.len() as isize - (u.end - u.start) as isize;
        user_prefix_deltas.push(running_delta);
    }
    let mut mapped: Vec<TextPatchEdit> = Vec::with_capacity(patch.edits.len());
    let mut skipped = Vec::new();
    for (ix, edit) in patch.edits.iter().enumerate() {
        if user_edits.iter().any(|u| edits_conflict(u, edit)) {
            skipped.push(ix);
            continue;
        }
        if !destinations_unchanged_for_edit(
            edit,
            &user_edits,
            &user_prefix_deltas,
            &base_dests,
            &base_max_to,
            &live_dest_set,
        ) {
            skipped.push(ix);
            continue;
        }
        let delta = delta_before(&user_edits, &user_prefix_deltas, edit.start);
        let Some(ms) = edit.start.checked_add_signed(delta) else {
            skipped.push(ix);
            continue;
        };
        let Some(me) = edit.end.checked_add_signed(delta) else {
            skipped.push(ix);
            continue;
        };
        if live_text.get(ms..me) != Some(edit.old.as_str()) {
            skipped.push(ix);
            continue;
        }
        mapped.push(TextPatchEdit {
            start: ms,
            end: me,
            old: edit.old.clone(),
            new: edit.new.clone(),
        });
    }
    let mut out = live_text.to_string();
    for m in mapped.iter().rev() {
        out.replace_range(m.start..m.end, &m.new);
    }
    AppliedDraftPatch {
        text: out,
        applied_edits: mapped,
        skipped,
    }
}

pub fn compute_inverse_edits(applied_edits: &[TextPatchEdit]) -> Vec<TextPatchEdit> {
    let mut out = Vec::with_capacity(applied_edits.len());
    let mut delta: isize = 0;
    for m in applied_edits {
        let inv_start = m.start.saturating_add_signed(delta);
        let inv_end = inv_start + m.new.len();
        delta += m.new.len() as isize - (m.end - m.start) as isize;
        out.push(TextPatchEdit {
            start: inv_start,
            end: inv_end,
            old: m.new.clone(),
            new: m.old.clone(),
        });
    }
    out
}

#[derive(Debug, Clone)]
pub struct OpOutcome {
    /// Only a rename requests a name or title, independently of its links.
    pub rename: Option<RenameEffect>,
    pub target_path: PathBuf,
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub rewritten_paths: Vec<PathBuf>,
    /// Files rewritten on disk; open drafts come as `draft_patches` and are not counted here.
    pub rewritten_count: usize,
    pub draft_patches: Vec<DraftPatch>,
    /// Disk files rewritten during this operation: `(now_path, before_text, after_text)`.
    pub disk_rewrites: Vec<(PathBuf, String, String)>,
    pub undo: Option<UndoBatch>,
    /// Informational safety notices (for example, files left in place on undo).
    pub notices: Vec<String>,
    /// Files left as they were (their backup or rewrite failed), by name
    /// (Electron's `failed`).
    pub failed: Vec<String>,
    /// Files whose links could not be checked (unopenable or invalid UTF-8).
    pub unchecked: Vec<String>,
    /// Read right after the moves committed: how their sources match paths
    /// spelled with other letter case (`CaseTwins`).
    pub case_twins: CaseTwins,
}

/// `source`: the entry being renamed, whose own name counts as free, in other letter case too.
pub fn free_name(folder: &Path, wanted: &str, source: Option<&Path>) -> Result<String, String> {
    let mut folders = Listings::default();
    for n in 1..1000 {
        let candidate = if n == 1 {
            wanted.to_string()
        } else {
            numbered_name(wanted, n)
        };
        let p = folder.join(&candidate);
        if fs::symlink_metadata(&p).is_err() || source.is_some_and(|s| same_entry(&mut folders, s, &p)) {
            return Ok(candidate);
        }
    }
    Err(t("已有同名的文件或文件夹").to_string())
}

pub(super) fn ensure_inside_root(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let r_canon = root.canonicalize().map_err(|e| e.to_string())?;
    let p_canon = path.canonicalize().map_err(|e| e.to_string())?;
    if !is_under(&p_canon.to_string_lossy(), &r_canon.to_string_lossy()) {
        return Err(t("文件位于所选文件夹之外").to_string());
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if library::link(&meta) {
            return Err(t("未授权的文件").to_string());
        }
    }
    Ok(p_canon)
}

/// Resolves `folder.join(name)` inside `root`, ensuring `name` is one valid
/// child segment and `folder` is a real directory inside `root`.
pub fn validated_child_path(root: &Path, folder: &Path, name: &str) -> Result<PathBuf, String> {
    validate_single_child_name(name)?;
    let folder_canon = ensure_inside_root(root, folder)?;
    let r_canon = root.canonicalize().map_err(|e| e.to_string())?;
    if let Ok(rel) = folder_canon.strip_prefix(&r_canon) {
        library::resolve(&r_canon, rel).map_err(|e| e.to_string())?;
    } else if let Ok(rel) = folder.strip_prefix(root) {
        library::resolve(root, rel).map_err(|e| e.to_string())?;
    }
    let dest = folder_canon.join(name);
    if dest.parent() != Some(folder_canon.as_path()) {
        return Err(t("无效路径").to_string());
    }
    Ok(dest)
}

#[derive(Clone, Debug)]
pub struct FileIdentity {
    pub volume_or_dev: u64,
    pub file_id: u64,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    /// Creation time, where available, to help distinguish reused file IDs.
    /// Windows tree operations omit it because it is mutable.
    pub born: Option<std::time::SystemTime>,
}

impl FileIdentity {
    /// The same file or folder, whatever was written to it since.
    pub(super) fn same_entry(&self, other: &Self) -> bool {
        (self.volume_or_dev, self.file_id) == (other.volume_or_dev, other.file_id)
            && (self.born.is_none() || other.born.is_none() || self.born == other.born)
    }
}

/// Two identities differ in birth time only when both know it: one kept
/// without it (an undo record saved to disk, which stores none) matches on
/// the rest, as before birth times were compared.
impl PartialEq for FileIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.same_entry(other) && self.size == other.size && self.modified == other.modified
    }
}

impl Eq for FileIdentity {}

#[cfg(windows)]
pub(super) struct WinHandle(pub(super) *mut std::ffi::c_void);

#[cfg(windows)]
impl WinHandle {
    /// The handle, no longer closed on drop.
    pub(super) fn into_raw(self) -> *mut std::ffi::c_void {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

#[cfg(windows)]
impl Drop for WinHandle {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(hObject: *mut std::ffi::c_void) -> i32;
        }
        if !self.0.is_null() && self.0 != (-1isize as *mut std::ffi::c_void) {
            // SAFETY: `self.0` is an owned non-null, non-`INVALID_HANDLE_VALUE` handle not moved out
            // via `into_raw`, so it is closed exactly once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
#[repr(C)]
#[expect(non_snake_case, reason = "the field names of `FILETIME` in the Windows headers")]
pub(super) struct WinFileTime {
    dwLowDateTime: u32,
    dwHighDateTime: u32,
}

#[cfg(windows)]
#[repr(C)]
#[expect(non_snake_case, reason = "the field names of `BY_HANDLE_FILE_INFORMATION` in the Windows headers")]
pub(super) struct WinByHandleFileInfo {
    pub(super) dwFileAttributes: u32,
    ftCreationTime: WinFileTime,
    ftLastAccessTime: WinFileTime,
    ftLastWriteTime: WinFileTime,
    dwVolumeSerialNumber: u32,
    nFileSizeHigh: u32,
    nFileSizeLow: u32,
    nNumberOfLinks: u32,
    nFileIndexHigh: u32,
    nFileIndexLow: u32,
}

#[cfg(windows)]
pub(super) fn win_filetime_to_system_time(ft: WinFileTime) -> Option<std::time::SystemTime> {
    const WINDOWS_TO_UNIX_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    let unix_ticks = ticks.checked_sub(WINDOWS_TO_UNIX_TICKS)?;
    let secs = unix_ticks / 10_000_000;
    let nanos = ((unix_ticks % 10_000_000) * 100) as u32;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

#[cfg(windows)]
pub(super) fn file_identity_from_raw_handle(
    handle: *mut std::ffi::c_void,
    is_dir_hint: Option<bool>,
) -> Option<FileIdentity> {
    try_file_identity_from_raw_handle(handle, is_dir_hint).ok().flatten().map(FileIdentity::for_tree_ops)
}

#[cfg(windows)]
fn try_file_identity_from_raw_handle(
    handle: *mut std::ffi::c_void,
    is_dir_hint: Option<bool>,
) -> std::io::Result<Option<FileIdentity>> {
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(
            hFile: *mut std::ffi::c_void,
            lpFileInformation: *mut WinByHandleFileInfo,
        ) -> i32;
    }
    let mut info = std::mem::MaybeUninit::<WinByHandleFileInfo>::uninit();
    // SAFETY: Caller passes an open Win32 file or directory handle; `info` is a stack
    // `MaybeUninit<WinByHandleFileInfo>` matching `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `GetFileInformationByHandle` returned non-zero and initialized all fields of `info`.
    let info = unsafe { info.assume_init() };
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Ok(None);
    }
    let is_dir = is_dir_hint.unwrap_or((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0);
    let file_id = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let (size, modified) = if is_dir {
        (0, None)
    } else {
        let sz = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
        (sz, win_filetime_to_system_time(info.ftLastWriteTime))
    };
    Ok(Some(FileIdentity {
        volume_or_dev: info.dwVolumeSerialNumber as u64,
        file_id,
        size,
        modified,
        born: win_filetime_to_system_time(info.ftCreationTime),
    }))
}

#[cfg(windows)]
pub(super) fn open_win_path_handle(path: &Path, desired_access: u32) -> std::io::Result<WinHandle> {
    use std::os::windows::{fs::OpenOptionsExt, io::IntoRawHandle};
    const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    // Use the same Windows path conversion as File::open and rename,
    // including the extended-length spelling for a long unprefixed path.
    let file = fs::OpenOptions::new()
        .access_mode(desired_access)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    Ok(WinHandle(file.into_raw_handle()))
}

pub(crate) fn file_identity_from_file(file: &File) -> Option<FileIdentity> {
    FileIdentity::try_from_file(file).ok().flatten().map(FileIdentity::for_tree_ops)
}

pub fn path_identity(path: &Path) -> Option<FileIdentity> {
    FileIdentity::try_from_path(path).ok().flatten().map(FileIdentity::for_tree_ops)
}

impl FileIdentity {
    pub(super) fn for_tree_ops(self) -> Self {
        #[cfg(not(unix))]
        {
            Self { born: None, ..self }
        }
        #[cfg(unix)]
        {
            self
        }
    }

    pub(crate) fn try_from_file(file: &File) -> std::io::Result<Option<Self>> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            try_file_identity_from_raw_handle(file.as_raw_handle(), Some(false))
        }
        #[cfg(not(windows))]
        {
            Ok(Some(Self::from_metadata(&file.metadata()?, false)))
        }
    }

    pub(crate) fn try_from_path(path: &Path) -> std::io::Result<Option<Self>> {
        let meta = fs::symlink_metadata(path)?;
        if library::link(&meta) || (!meta.is_file() && !meta.is_dir()) {
            return Ok(None);
        }
        #[cfg(windows)]
        {
            const FILE_READ_ATTRIBUTES: u32 = 0x0080;
            let handle = open_win_path_handle(path, FILE_READ_ATTRIBUTES)?;
            try_file_identity_from_raw_handle(handle.0, Some(meta.is_dir()))
        }
        #[cfg(not(windows))]
        {
            Ok(Some(Self::from_metadata(&meta, meta.is_dir())))
        }
    }

    #[cfg(not(windows))]
    fn from_metadata(meta: &fs::Metadata, is_dir: bool) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(unix)]
        let (volume_or_dev, file_id) = (meta.dev(), meta.ino());
        #[cfg(not(unix))]
        let (volume_or_dev, file_id) = (0, 0);
        let (size, modified) = if is_dir { (0, None) } else { (meta.len(), meta.modified().ok()) };
        Self { volume_or_dev, file_id, size, modified, born: meta.created().ok() }
    }
}

pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    let meta = fs::symlink_metadata(path).ok()?;
    if library::link(&meta) || !meta.is_file() {
        return None;
    }
    path_identity(path)
}

#[cfg(windows)]
pub(super) const IDENTITY_MISMATCH_ERR: &str = "marklore-identity-mismatch";

#[cfg(windows)]
pub(super) fn move_handle_no_replace(
    from: &Path,
    to: &Path,
    expected_id: Option<&FileIdentity>,
) -> std::io::Result<()> {
    library::retry_on_lock(|| move_handle_no_replace_once(from, to, expected_id))
}

#[cfg(windows)]
fn move_handle_no_replace_once(
    from: &Path,
    to: &Path,
    expected_id: Option<&FileIdentity>,
) -> std::io::Result<()> {
    const DELETE: u32 = 0x0001_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_RENAME_INFO_CLASS: u32 = 3;
    #[repr(C)]
    #[expect(non_snake_case, reason = "the field names of `FILE_RENAME_INFO` in the Windows headers")]
    struct FileRenameInfoHeader {
        ReplaceOrFlags: u32,
        RootDirectory: *mut std::ffi::c_void,
        FileNameLength: u32,
        FileName: [u16; 1],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            hFile: *mut std::ffi::c_void,
            FileInformationClass: u32,
            lpFileInformation: *const std::ffi::c_void,
            dwBufferSize: u32,
        ) -> i32;
    }

    let handle = open_win_path_handle(from, DELETE | FILE_READ_ATTRIBUTES)?;
    let actual_id = file_identity_from_raw_handle(handle.0, None).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, t("未授权的文件"))
    })?;
    if let Some(exp) = expected_id
        && &actual_id != exp
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            IDENTITY_MISMATCH_ERR,
        ));
    }

    let dst_wide = crate::paths::win_extended_wide(to)?;
    if dst_wide.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, t("无效路径")));
    }
    let name_bytes = dst_wide.len().checked_mul(2).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, t("路径过长"))
    })?;
    let header_offset = std::mem::offset_of!(FileRenameInfoHeader, FileName);
    let total_bytes = header_offset + name_bytes + 2;
    // Whole `u64`s, for the alignment the header asks for.
    let mut buf = vec![0u64; total_bytes.div_ceil(std::mem::size_of::<u64>())];
    let byte_len_u32 = u32::try_from(name_bytes).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, t("路径过长"))
    })?;
    // SAFETY: `buf` is 8-byte aligned like `FileRenameInfoHeader` and holds at least
    // `total_bytes` bytes: the header up to its name, `dst_wide`, and the NUL.
    unsafe {
        let hdr = buf.as_mut_ptr() as *mut FileRenameInfoHeader;
        (*hdr).ReplaceOrFlags = 0;
        (*hdr).RootDirectory = std::ptr::null_mut();
        (*hdr).FileNameLength = byte_len_u32;
        let name_ptr = buf.as_mut_ptr().cast::<u8>().add(header_offset) as *mut u16;
        std::ptr::copy_nonoverlapping(dst_wide.as_ptr(), name_ptr, dst_wide.len());
        *name_ptr.add(dst_wide.len()) = 0;
    }
    let buf_size = u32::try_from(total_bytes).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, t("路径过长"))
    })?;
    // SAFETY: `handle.0` is open with `DELETE`; `buf` is an aligned `FILE_RENAME_INFO` with its name
    // and NUL, `buf_size` bytes long.
    if unsafe {
        SetFileInformationByHandle(
            handle.0,
            FILE_RENAME_INFO_CLASS,
            buf.as_ptr() as *const std::ffi::c_void,
            buf_size,
        )
    } == 0
    {
        let err = std::io::Error::last_os_error();
        if super::dir_io::win_rename_error_is_target_exists(&err, to, &actual_id) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn actual_entry_name_matches(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(wanted) = path.file_name() else { return false };
    let Ok(rd) = fs::read_dir(parent) else { return false };
    rd.flatten().any(|entry| entry.file_name() == wanted)
}

#[cfg(not(windows))]
pub(super) fn rename_no_replace_fallback(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            t("当前文件系统不支持无覆盖重命名文件夹"),
        ))
    } else {
        link_then_unlink_source(from, to, |from| {
            #[cfg(test)]
            if let Some(locked) = TEST_LINK_FALLBACK_LOCKED_REMOVALS.get()
                && locked > 0
            {
                TEST_LINK_FALLBACK_LOCKED_REMOVALS.set(Some(locked - 1));
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            fs::remove_file(from)
        })
    }
}

/// The no-replace fallback's two steps: `to` is linked to the file, then
/// `from` is removed (`remove_source`). Once linked, `to` is left alone, as
/// another program may already have saved over it: a locked source is
/// retried on its own (never the link, which would now find `to` taken),
/// while both names still point to the linked file.
#[cfg(not(windows))]
pub(super) fn link_then_unlink_source(
    from: &Path,
    to: &Path,
    mut remove_source: impl FnMut(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let linked_id = library::retry_on_lock(|| {
        let id = link_identity(from)?;
        fs::hard_link(from, to)?;
        Ok(id)
    })?;
    let mut unlink_error_kind = None;
    match library::retry_on_lock(|| {
        if link_identity(from)? != linked_id || link_identity(to).ok() != Some(linked_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                t("源文件已被修改或替换，请重试"),
            ));
        }
        remove_source(from).inspect_err(|e| unlink_error_kind = Some(e.kind()))
    }) {
        Ok(()) => Ok(()),
        // An already removed source completes the move only if its link remains.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if link_identity(to)? == linked_id {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    t("源文件已被修改或替换，请重试"),
                ))
            }
        }
        Err(e) => Err(std::io::Error::new(
            // A changed name stops the retries. Keep the kind of the
            // unlink error that put us into the retry in the first place.
            if e.kind() == std::io::ErrorKind::InvalidData {
                unlink_error_kind.unwrap_or(e.kind())
            } else {
                e.kind()
            },
            tf!(
                "已移到“{to}”，但原来的“{from}”未能删除：{e}",
                to => crate::paths::display_path(to),
                from => crate::paths::display_path(from),
                e => e,
            ),
        )),
    }
}

#[cfg(not(windows))]
fn link_identity(path: &Path) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, not(windows)))]
thread_local! {
    /// Tests on this thread: `rename_no_replace` takes the link fallback,
    /// and its source removal finds the source locked this many times first.
    pub(super) static TEST_LINK_FALLBACK_LOCKED_REMOVALS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Atomically renames `from` to `to` without replacing an existing destination.
pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        move_handle_no_replace(from, to, None)
    }
    #[cfg(not(windows))]
    {
        #[cfg(test)]
        if TEST_LINK_FALLBACK_LOCKED_REMOVALS.get().is_some() {
            return rename_no_replace_fallback(from, to);
        }
        // Only the atomic rename is retried as a whole: the fallback, once it
        // linked `to`, retries what is left of it itself.
        match library::retry_on_lock(|| rename_no_replace_once(from, to))? {
            NoReplaceRename::Done => Ok(()),
            NoReplaceRename::Unsupported => rename_no_replace_fallback(from, to),
        }
    }
}

#[cfg(not(windows))]
enum NoReplaceRename {
    Done,
    /// The system or filesystem has no atomic no-replace rename.
    Unsupported,
}

#[cfg(not(windows))]
fn rename_no_replace_once(from: &Path, to: &Path) -> std::io::Result<NoReplaceRename> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::{CString, c_int, c_long, c_uint};
        use std::os::unix::ffi::OsStrExt;
        #[cfg(target_arch = "x86_64")]
        const SYS_RENAMEAT2: c_long = 316;
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        const SYS_RENAMEAT2: c_long = 276;
        #[cfg(target_arch = "x86")]
        const SYS_RENAMEAT2: c_long = 353;
        #[cfg(target_arch = "arm")]
        const SYS_RENAMEAT2: c_long = 382;
        #[cfg(not(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64",
            target_arch = "x86",
            target_arch = "arm"
        )))]
        {
            let _ = (from, to);
            return Ok(NoReplaceRename::Unsupported);
        }
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64",
            target_arch = "x86",
            target_arch = "arm"
        ))]
        {
            const AT_FDCWD: c_int = -100;
            const RENAME_NOREPLACE: c_uint = 1;
            unsafe extern "C" {
                fn syscall(num: c_long, ...) -> c_long;
            }
            let src = CString::new(from.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL"))?;
            let dst = CString::new(to.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL"))?;
            // SAFETY: `src` and `dst` are NUL-terminated `CString`s outliving the call;
            // argument types match Linux `renameat2` on the gated architectures.
            let rc = unsafe {
                syscall(
                    SYS_RENAMEAT2,
                    AT_FDCWD,
                    src.as_ptr(),
                    AT_FDCWD,
                    dst.as_ptr(),
                    RENAME_NOREPLACE,
                )
            };
            if rc == 0 {
                return Ok(NoReplaceRename::Done);
            }
            let err = std::io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(38 | 22 | 95)) {
                return Ok(NoReplaceRename::Unsupported);
            }
            if matches!(err.raw_os_error(), Some(17 | 39)) {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
            }
            Err(err)
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CString, c_char, c_int, c_uint};
        use std::os::unix::ffi::OsStrExt;
        const RENAME_EXCL: c_uint = 0x0000_0004;
        unsafe extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
        }
        let src = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL"))?;
        let dst = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL"))?;
        // SAFETY: `src` and `dst` are NUL-terminated `CString`s outliving the call.
        let rc = unsafe { renamex_np(src.as_ptr(), dst.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            return Ok(NoReplaceRename::Done);
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(45 | 22)) {
            return Ok(NoReplaceRename::Unsupported);
        }
        if err.raw_os_error() == Some(17) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
        }
        Err(err)
    }
    #[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
    {
        let _ = (from, to);
        Ok(NoReplaceRename::Unsupported)
    }
}

/// Writes `bytes` to a sibling temp file, flushes it, and atomically publishes
/// it to `dest` without replacing an existing file.
pub fn create_file_atomic_no_replace(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    create_file_atomic_no_replace_with_id(dest, bytes).map(|_| ())
}

/// Writes `bytes` to a sibling temp file, flushes it, atomically publishes it
/// to `dest` without replacing an existing file, and returns its identity.
pub fn create_file_atomic_no_replace_with_id(
    dest: &Path,
    bytes: &[u8],
) -> std::io::Result<FileIdentity> {
    let _lock = lock_tree_writes();
    create_file_atomic_no_replace_with_id_locked(dest, bytes)
}

pub(crate) fn create_file_atomic_no_replace_with_id_locked(
    dest: &Path,
    bytes: &[u8],
) -> std::io::Result<FileIdentity> {
    library::decode_note_str(bytes)?;
    dest.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::other("invalid destination parent"))?;
    let (temp, mut file) = create_exclusive_sibling_temp(dest, "new")?;
    let res = (|| -> std::io::Result<FileIdentity> {
        file.write_all(bytes)?;
        file.sync_all()?;
        let id_from_handle = file_identity_from_file(&file);
        drop(file);
        #[cfg(windows)]
        {
            move_handle_no_replace(&temp, dest, None)?;
        }
        #[cfg(not(windows))]
        {
            fs::hard_link(&temp, dest)?;
            let _ = fs::remove_file(&temp);
        }
        id_from_handle
            .ok_or_else(|| std::io::Error::other("missing file identity"))
    })();
    if res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    res
}

#[derive(Debug)]
pub enum FolderCreateError {
    InvalidPath(String),
    AlreadyExists(String),
    Io(std::io::Error),
}

/// Removes an empty folder inside `root`; the caller holds the tree write lock.
pub(super) fn remove_empty_folder(root: &Path, folder: &Path) -> std::io::Result<()> {
    let f_canon = ensure_inside_root(root, folder).map_err(std::io::Error::other)?;
    let r_canon = root.canonicalize()?;
    let rel = f_canon.strip_prefix(&r_canon).map_err(std::io::Error::other)?;
    if rel.as_os_str().is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "cannot remove root"));
    }
    library::resolve(&r_canon, rel).map_err(std::io::Error::other)?;
    let meta = fs::symlink_metadata(&f_canon)?;
    if library::link(&meta) || !meta.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a folder"));
    }
    fs::remove_dir(&f_canon)
}

/// Creates a folder inside `root`, optionally creating an initial file atomically
/// and rolling back a newly created folder if the file creation fails. Waits
/// for the tree write lock like every other tree write.
pub fn create_folder(
    root: &Path,
    folder: &Path,
    name: &str,
    initial_file: Option<(&str, &[u8])>,
) -> Result<PathBuf, FolderCreateError> {
    let _lock = lock_tree_writes();
    create_folder_under_lock(root, folder, name, initial_file)
}

#[derive(Debug, Clone)]
pub struct CreatedFolderWithIndex {
    pub folder_path: PathBuf,
    pub index_path: PathBuf,
    pub index_file_id: FileIdentity,
}

/// Creates a brand-new subfolder and its starter index file atomically, rolling
/// back the folder if the index file cannot be created. Waits for the tree
/// write lock like every other tree write.
pub fn create_folder_with_index(
    root: Option<&Path>,
    parent_folder: &Path,
    folder_name: &str,
    index_name: &str,
    index_bytes: &[u8],
) -> Result<CreatedFolderWithIndex, FolderCreateError> {
    let _lock = lock_tree_writes();
    create_folder_with_index_under_lock(root, parent_folder, folder_name, index_name, index_bytes)
}

pub(super) fn create_folder_with_index_under_lock(
    root: Option<&Path>,
    parent_folder: &Path,
    folder_name: &str,
    index_name: &str,
    index_bytes: &[u8],
) -> Result<CreatedFolderWithIndex, FolderCreateError> {
    let map_err = |e: std::io::Error, label: &str| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            FolderCreateError::AlreadyExists(label.into())
        } else {
            FolderCreateError::Io(e)
        }
    };
    let dest = if let Some(r) = root {
        validated_child_path(r, parent_folder, folder_name).map_err(FolderCreateError::InvalidPath)?
    } else {
        validate_single_child_name(folder_name)
            .map_err(|e| FolderCreateError::InvalidPath(e.to_string()))?;
        let p = parent_folder.join(folder_name);
        if p.parent() != Some(parent_folder) {
            return Err(FolderCreateError::InvalidPath(
                crate::i18n::t("无效路径").to_string(),
            ));
        }
        p
    };
    if library::hidden(folder_name) {
        return Err(FolderCreateError::InvalidPath(crate::i18n::tf!(
            "名称无效：资料库不显示“{name}”",
            name => folder_name
        )));
    }
    if !is_index_name(index_name) {
        return Err(FolderCreateError::InvalidPath(crate::i18n::tf!(
            "无效的目录文件名：{index_name}",
            index_name => index_name
        )));
    }
    fs::create_dir(&dest).map_err(|e| map_err(e, folder_name))?;
    let rollback = || {
        if let Some(r) = root {
            let _ = remove_empty_folder(r, &dest);
        } else {
            let _ = fs::remove_dir(&dest);
        }
    };
    let index_dest = if let Some(r) = root {
        validated_child_path(r, &dest, index_name).map_err(|m| {
            rollback();
            FolderCreateError::InvalidPath(m)
        })?
    } else {
        validate_single_child_name(index_name).map_err(|e| {
            rollback();
            FolderCreateError::InvalidPath(e.to_string())
        })?;
        dest.join(index_name)
    };
    let index_file_id = create_file_atomic_no_replace_with_id_locked(&index_dest, index_bytes)
        .map_err(|e| {
            rollback();
            map_err(e, &format!("{folder_name}/{index_name}"))
        })?;
    Ok(CreatedFolderWithIndex {
        folder_path: dest,
        index_path: index_dest,
        index_file_id,
    })
}

pub(super) fn create_folder_under_lock(root: &Path, folder: &Path, name: &str, initial_file: Option<(&str, &[u8])>) -> Result<PathBuf, FolderCreateError> {
    let map_err = |e: std::io::Error, label: &str| {
        if e.kind() == std::io::ErrorKind::AlreadyExists { FolderCreateError::AlreadyExists(label.into()) } else { FolderCreateError::Io(e) }
    };
    let dest = validated_child_path(root, folder, name).map_err(FolderCreateError::InvalidPath)?;
    if library::hidden(name) {
        return Err(FolderCreateError::InvalidPath(tf!("名称无效：资料库不显示“{name}”", name => name)));
    }
    let Some((file_name, bytes)) = initial_file else {
        fs::create_dir(&dest).map_err(|e| map_err(e, name))?;
        return Ok(dest);
    };
    let created = match fs::symlink_metadata(&dest) {
        Ok(m) if m.is_dir() && !library::link(&m) => false,
        Ok(_) => return Err(FolderCreateError::AlreadyExists(name.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => { fs::create_dir(&dest).map_err(|e| map_err(e, name))?; true }
        Err(e) => return Err(FolderCreateError::Io(e)),
    };
    let rollback = || if created { let _ = remove_empty_folder(root, &dest); };
    let file_dest = validated_child_path(root, &dest, file_name).map_err(|m| { rollback(); FolderCreateError::InvalidPath(m) })?;
    create_file_atomic_no_replace_with_id_locked(&file_dest, bytes).map_err(|e| { rollback(); map_err(e, &format!("{name}/{file_name}")) })?;
    Ok(dest)
}

pub(super) fn collect_all_notes(root: &Path) -> Vec<PathBuf> {
    LinkScope { roots: &[root.to_owned()], excluded: &[] }.notes()
}

#[derive(Clone, Copy)]
pub struct LinkScope<'a> {
    pub roots: &'a [PathBuf],
    pub excluded: &'a [String],
}

impl LinkScope<'_> {
    pub(super) fn notes(self) -> Vec<PathBuf> {
        let excluded = crate::excluded::excluded_keys(self.excluded);
        let mut notes = Vec::new();
        let mut visited = HashSet::new();
        let mut queue: Vec<_> = self.roots.iter().rev().cloned().collect();
        while let Some(dir) = queue.pop() {
            if visited.len() >= 20_000 || notes.len() >= 5_000 {
                break;
            }
            if crate::excluded::is_excluded_by_keys(&excluded, &dir)
                || !visited.insert(dir.clone())
                || fs::symlink_metadata(&dir).is_ok_and(|m| library::link(&m))
            {
                continue;
            }
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if library::hidden(&name) {
                    continue;
                }
                let p = entry.path();
                let Ok(meta) = fs::symlink_metadata(&p) else { continue };
                if library::link(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    queue.push(p);
                } else if meta.is_file() && is_markdown_path(&name) {
                    notes.push(p);
                }
            }
        }
        notes
    }
}

/// The Move to picker walks the library breadth-first, like Electron's
/// libraryFolderList, with each root's name in the displayed path.
pub fn list_library_folders(roots: &[PathBuf], excluded: &[String]) -> Vec<FolderOption> {
    let excluded = crate::excluded::excluded_keys(excluded);
    let mut queue: VecDeque<_> = roots.iter().cloned().map(|root| {
        let name = file_label(&root);
        (root, name, true)
    }).collect();
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    while let Some((dir, rel, is_root)) = queue.pop_front() {
        if out.len() >= 3_000 {
            break;
        }
        if crate::excluded::is_excluded_by_keys(&excluded, &dir)
            || !visited.insert(dir.clone())
            || fs::symlink_metadata(&dir).is_ok_and(|m| library::link(&m))
        {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let entries: Vec<_> = rd.flatten().map(|entry| {
            (entry.file_name().to_string_lossy().into_owned(), entry.path())
        }).collect();
        let names: Vec<_> = entries.iter().map(|(name, _)| name.clone()).collect();
        if !is_root && crate::backlinks::is_environment(&names) {
            continue;
        }
        out.push(FolderOption { name: file_label(&dir), path: dir, rel: rel.clone() });
        let mut children: Vec<_> = entries.into_iter().filter(|(name, path)| {
            !crate::backlinks::skipped_name(name)
                && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !library::link(&m))
        }).collect();
        children.sort_by(|a, b| library::name_order(&a.0, &b.0));
        queue.extend(children.into_iter().map(|(name, path)| (path, format!("{rel}/{name}"), false)));
    }
    out
}

pub(super) fn file_label(file: &Path) -> String {
    file.file_name().unwrap_or(file.as_os_str()).to_string_lossy().into_owned()
}

pub(super) fn tree_write_lock() -> &'static Mutex<()> {
    static TREE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    TREE_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) struct TreeWriteGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Drop for TreeWriteGuard {
    fn drop(&mut self) {
        super::undo_io::clear_last_undo_save();
    }
}

pub(crate) fn lock_tree_writes() -> TreeWriteGuard {
    TreeWriteGuard { _lock: tree_write_lock().lock().unwrap_or_else(|e| e.into_inner()) }
}

pub(super) fn create_exclusive_sibling_temp(file: &Path, prefix: &str) -> std::io::Result<(PathBuf, File)> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    loop {
        let seq = TMP_SEQ.fetch_add(1, Relaxed);
        let temp = file.with_file_name(format!(".marklore-{prefix}-{pid}-{seq}.tmp"));
        match File::create_new(&temp) {
            Ok(f) => return Ok((temp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// The file a tree rewrite read, kept open until the rewrite replaced it.
/// While it is open the filesystem cannot give its number to a file created
/// in its place (ext4 reuses a freed inode at once, and a same-bytes file
/// recreated within one timestamp tick would carry the old identity), and its
/// deletion shows on the handle. Clones share the one handle.
#[derive(Clone, Debug)]
pub struct HeldFile(Arc<Mutex<Option<File>>>);

impl HeldFile {
    fn new(file: File) -> Self {
        Self(Arc::new(Mutex::new(Some(file))))
    }

    /// False once the file held was deleted, whatever its name leads to now;
    /// true after `release` or when the system cannot say.
    pub(super) fn still_linked(&self) -> bool {
        let held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        held.as_ref().is_none_or(handle_still_linked)
    }

    /// Closes the handle for every clone.
    pub(super) fn release(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Whether the handle is still open (not yet released).
    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Whether the file's volume never gives a file's number to another:
    /// NTFS keeps a reuse count in it, so the identity alone tells a
    /// replacement apart and the handle need not stay open.
    fn ids_never_reused(&self) -> bool {
        let held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        if TEST_IDS_NEVER_REUSED.get() {
            return held.is_some();
        }
        held.as_ref().is_some_and(volume_ids_never_reused)
    }
}

#[cfg(test)]
thread_local! {
    /// Tests on this thread treat every volume as NTFS for the hold rules.
    pub(super) static TEST_IDS_NEVER_REUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
fn volume_ids_never_reused(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationByHandleW(
            hFile: *mut std::ffi::c_void,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }
    let mut name = [0u16; 32];
    // SAFETY: `file` stays open for the call; `name` is a 32-element `u16` buffer passed with
    // its exact element count, and all optional output pointers are null.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    ok != 0 && String::from_utf16_lossy(&name[..len]) == "NTFS"
}

#[cfg(not(windows))]
fn volume_ids_never_reused(_file: &File) -> bool {
    false
}

#[cfg(unix)]
fn handle_still_linked(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    !file.metadata().is_ok_and(|m| m.nlink() == 0)
}

#[cfg(windows)]
fn handle_still_linked(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    const FILE_STANDARD_INFO_CLASS: i32 = 1;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            hFile: *mut std::ffi::c_void,
            FileInformationClass: i32,
            lpFileInformation: *mut std::ffi::c_void,
            dwBufferSize: u32,
        ) -> i32;
    }
    let mut info = std::mem::MaybeUninit::<FileStandardInfo>::zeroed();
    // SAFETY: `file` stays open for the call; `info` is a zeroed `MaybeUninit<FileStandardInfo>`
    // matching `FILE_STANDARD_INFO` and passed with its exact byte size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO_CLASS,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FileStandardInfo>() as u32,
        )
    };
    if ok == 0 {
        return true;
    }
    // SAFETY: `info` was zeroed and `GetFileInformationByHandleEx` returned non-zero, populating it.
    let info = unsafe { info.assume_init() };
    info.number_of_links > 0 && info.delete_pending == 0
}

#[cfg(not(any(unix, windows)))]
fn handle_still_linked(_file: &File) -> bool {
    true
}

pub(super) fn read_file_with_identity(file: &Path) -> Result<(Vec<u8>, FileIdentity), String> {
    read_file_held(file).map(|(bytes, id, _)| (bytes, id))
}

/// `read_file_with_identity` that keeps the file open for the rewrite.
pub(super) fn read_file_held(file: &Path) -> Result<(Vec<u8>, FileIdentity, HeldFile), String> {
    let (f, id) = open_rewrite_file(file)?;
    read_open_file_held(file, f, id)
}

/// The regular file `file` names, opened, with its identity: checked as a
/// regular file through the handle that binds it, so a file swapped in after
/// any earlier look at the name is either the one checked or refused.
pub(super) fn open_rewrite_file(file: &Path) -> Result<(File, FileIdentity), String> {
    let (f, id) = open_rewrite_file_with(file, FileIdentity::try_from_file)?;
    let id = id.ok_or_else(|| tf!("无法确认“{}”的文件对象身份，未改写", file_label(file)))?;
    Ok((f, id))
}

fn open_rewrite_target(file: &Path) -> std::io::Result<File> {
    let meta = fs::symlink_metadata(file)?;
    if library::link(&meta) || !meta.is_file() {
        return Err(std::io::Error::other(tf!("“{}”不是普通文件，未改写", file_label(file))));
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::FromRawHandle;
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        // Do not follow a reparse point swapped in after the metadata check.
        let handle = open_win_path_handle(file, GENERIC_READ | FILE_READ_ATTRIBUTES)?;
        // SAFETY: `open_win_path_handle` succeeded and `handle.into_raw()` transfers unique
        // ownership of the open Win32 handle to `File`.
        Ok(unsafe { File::from_raw_handle(handle.into_raw()) })
    }
    #[cfg(not(windows))]
    {
        File::open(file)
    }
}

/// A missing identity here means the identity query explicitly reported it was unsupported.
pub(super) fn open_rewrite_file_with(
    file: &Path,
    lookup: impl FnOnce(&File) -> std::io::Result<Option<FileIdentity>>,
) -> Result<(File, Option<FileIdentity>), String> {
    let f = open_rewrite_target(file).map_err(|e| e.to_string())?;
    let id = match lookup(&f) {
        Ok(Some(id)) => Some(id.for_tree_ops()),
        Err(e) if library::identity_is_unsupported(&e) => None,
        _ => return Err(tf!("无法确认“{}”的文件对象身份，未改写", file_label(file))),
    };
    #[cfg(windows)]
    if id.is_some() && !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err(tf!("“{}”不是普通文件，未改写", file_label(file)));
    }
    #[cfg(not(windows))]
    {
        let meta = fs::symlink_metadata(file).map_err(|e| e.to_string())?;
        if library::link(&meta) || !meta.is_file() {
            return Err(t("源文件已被修改或替换，请重试").to_string());
        }
        #[cfg(unix)]
        if let Some(id) = &id {
            use std::os::unix::fs::MetadataExt;
            if (meta.dev(), meta.ino()) != (id.volume_or_dev, id.file_id) {
                return Err(t("源文件已被修改或替换，请重试").to_string());
            }
        }
    }
    Ok((f, id))
}

pub(super) fn read_bounded(file: &File, expected_size: u64) -> std::io::Result<Vec<u8>> {
    // One extra byte is enough to detect growth past the expected size.
    let limit = expected_size.saturating_add(1);
    let capacity = usize::try_from(limit).map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).map_err(std::io::Error::other)?;
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn read_open_file_held(
    file: &Path,
    f: File,
    id: FileIdentity,
) -> Result<(Vec<u8>, FileIdentity, HeldFile), String> {
    let bytes = read_bounded(&f, id.size).map_err(|e| e.to_string())?;
    if bytes.len() as u64 != id.size || path_identity(file).as_ref() != Some(&id) {
        return Err(t("源文件已被修改或替换，请重试").to_string());
    }
    Ok((bytes, id, HeldFile::new(f)))
}

/// Leave room for other descriptors, including the backup and temporary files.
pub(super) const HELD_FILES_MAX: usize = 128;

/// Whether a batch that moves a file from `orig_path` to `now_path` may keep
/// it open meanwhile: on Windows only when it stays in place (a folder holding
/// an open file cannot be renamed there; NTFS file numbers carry a reuse
/// count, so a moved file keeps an identity no replacement takes over).
pub(super) fn may_hold_through_batch(orig_path: &Path, now_path: &Path) -> bool {
    cfg!(not(windows)) || orig_path == now_path
}

/// What decides whether a prepared write keeps its file open.
#[derive(Clone, Copy, Debug)]
pub(super) struct HoldRules {
    /// The batch may keep the file open (`may_hold_through_batch`).
    pub(super) may_hold: bool,
    /// Its volume never gives its number to another file (NTFS).
    pub(super) ids_never_reused: bool,
}

/// The first chunk can keep its original reads open during preparation.
/// Subsequent chunks open and validate their targets when they reach the writer.
pub(super) fn held_for_batch(
    disk_writes: &[PreparedDiskWrite],
    orig_path: &Path,
    now_path: &Path,
    held: HeldFile,
) -> Option<HeldFile> {
    if disk_writes.len() >= HELD_FILES_MAX {
        held.release();
        return None;
    }
    held_for_write(orig_path, now_path, held)
}

pub(super) fn held_for_write(orig_path: &Path, now_path: &Path, held: HeldFile) -> Option<HeldFile> {
    let rules = HoldRules {
        may_hold: may_hold_through_batch(orig_path, now_path),
        ids_never_reused: held.ids_never_reused(),
    };
    held_for_batch_with(rules, held)
}

/// Where file numbers are never reused the identity alone guards the write
/// and the file is closed at once, so Marklore keeps no folder busy while a
/// batch prepares its backups (Explorer cannot move a folder holding an open
/// file). Elsewhere a file the batch may keep open stays open until written.
pub(super) fn held_for_batch_with(rules: HoldRules, held: HeldFile) -> Option<HeldFile> {
    if rules.ids_never_reused || !rules.may_hold {
        held.release();
        return None;
    }
    Some(held)
}

#[derive(Debug)]
pub(crate) enum IdentityPolicy<'a> {
    /// Ordinary save: matches `(volume_or_dev, file_id, size)` only so a sync
    /// client changing timestamps alone does not block a save, and turns
    /// `check_identity` off when the filesystem reports unsupported.
    SaveObject {
        expected: Option<&'a FileIdentity>,
        check_identity: &'a mut bool,
    },
    /// Tree replace and rollback: compares full `FileIdentity` after
    /// `for_tree_ops`; `expected: None` skips expected-id comparison and falls
    /// back to a regular non-link check when no current identity is available.
    TreeExact { expected: Option<&'a FileIdentity> },
}

#[derive(Debug)]
pub(crate) enum FileCheck {
    Unchanged(File),
    NotFound(std::io::Error),
    BytesChanged,
    Replaced,
    Io(std::io::Error),
}

fn same_file_object(a: &FileIdentity, b: &FileIdentity) -> bool {
    (a.volume_or_dev, a.file_id, a.size) == (b.volume_or_dev, b.file_id, b.size)
}

/// Checks whether `path` is still the file previously read: verifies `held` is
/// still linked, opens `path`, checks handle identity under `policy`, reads
/// bounded bytes from the same handle, and confirms `path` still resolves to
/// that file.
pub(crate) fn check_file_unchanged_with(
    path: &Path,
    expected_bytes: &[u8],
    held: Option<&HeldFile>,
    mut policy: IdentityPolicy<'_>,
    open: impl FnOnce(&Path) -> std::io::Result<File>,
    handle_identity: impl FnOnce(&File) -> std::io::Result<Option<FileIdentity>>,
    path_identity: impl FnOnce(&Path) -> std::io::Result<Option<FileIdentity>>,
) -> FileCheck {
    if held.is_some_and(|h| !h.still_linked()) {
        return FileCheck::Replaced;
    }
    let current = match open(path) {
        Ok(current) => current,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileCheck::NotFound(e),
        Err(e) => return FileCheck::Io(e),
    };
    let current_id = match &mut policy {
        IdentityPolicy::SaveObject { expected, check_identity } => {
            if !**check_identity {
                None
            } else {
                let id = match handle_identity(&current) {
                    Ok(id) => id,
                    Err(e) if library::identity_is_unsupported(&e) => {
                        **check_identity = false;
                        None
                    }
                    Err(e) => return FileCheck::Io(e),
                };
                if **check_identity {
                    match (*expected, &id) {
                        (Some(exp), Some(cur)) if same_file_object(exp, cur) => {}
                        (None, None) => {}
                        _ => return FileCheck::Replaced,
                    }
                }
                id
            }
        }
        IdentityPolicy::TreeExact { expected } => {
            let id = handle_identity(&current).ok().flatten().map(FileIdentity::for_tree_ops);
            if let Some(exp) = *expected
                && id.as_ref() != Some(exp)
            {
                return FileCheck::Replaced;
            }
            id
        }
    };
    let cur_bytes = match read_bounded(&current, expected_bytes.len() as u64) {
        Ok(bytes) => bytes,
        Err(e) => return FileCheck::Io(e),
    };
    if cur_bytes != expected_bytes {
        return FileCheck::BytesChanged;
    }
    let same_target = match policy {
        IdentityPolicy::SaveObject { check_identity, .. } => {
            if !*check_identity {
                true
            } else if let Some(cur) = &current_id {
                match path_identity(path) {
                    Ok(Some(named)) => same_file_object(cur, &named),
                    Ok(None) => false,
                    Err(e) if library::identity_is_unsupported(&e) => {
                        *check_identity = false;
                        true
                    }
                    Err(e) => return FileCheck::Io(e),
                }
            } else {
                true
            }
        }
        IdentityPolicy::TreeExact { .. } => {
            if let Some(cur) = &current_id {
                path_identity(path).ok().flatten().map(FileIdentity::for_tree_ops).as_ref() == Some(cur)
            } else {
                fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !library::link(&meta))
            }
        }
    };
    if !same_target {
        return FileCheck::Replaced;
    }
    FileCheck::Unchanged(current)
}

#[derive(Debug)]
pub(super) enum ReplaceCheckedError {
    Drifted(String),
    Io(String),
}

impl ReplaceCheckedError {
    pub(super) fn into_message(self) -> String {
        match self {
            Self::Drifted(msg) | Self::Io(msg) => msg,
        }
    }
}

/// `held`, the file as it was read when the caller kept it open, must still
/// be on disk: with it open a replacement cannot take over its identity.
pub(super) fn replace_file_atomic_checked(
    file: &Path,
    before: &[u8],
    expected_id: Option<&FileIdentity>,
    held: Option<&HeldFile>,
    after: &[u8],
) -> Result<Option<FileIdentity>, String> {
    replace_file_atomic_checked_detailed(file, before, expected_id, held, after)
        .map_err(ReplaceCheckedError::into_message)
}

pub(super) fn replace_file_atomic_checked_detailed(
    file: &Path,
    before: &[u8],
    expected_id: Option<&FileIdentity>,
    held: Option<&HeldFile>,
    after: &[u8],
) -> Result<Option<FileIdentity>, ReplaceCheckedError> {
    replace_tree_file_checked_with(
        file,
        before,
        expected_id,
        held,
        after,
        |path| File::open(path),
        |from, to| fs::rename(from, to),
        std::thread::sleep,
        FileIdentity::try_from_file,
    )
}

pub(super) fn replace_tree_file_checked_with(
    file: &Path,
    before: &[u8],
    expected_id: Option<&FileIdentity>,
    held: Option<&HeldFile>,
    after: &[u8],
    mut open_current: impl FnMut(&Path) -> std::io::Result<File>,
    rename_op: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    sleep: impl FnMut(std::time::Duration),
    lookup_identity: impl Fn(&File) -> std::io::Result<Option<FileIdentity>>,
) -> Result<Option<FileIdentity>, ReplaceCheckedError> {
    let name = file_label(file);
    // Legacy restores have no expected ID. Identity is best effort for the
    // byte check and for the output used by rollback.
    let identity = |file: &File| lookup_identity(file).ok().flatten().map(FileIdentity::for_tree_ops);
    // The bytes and identity come from one handle. Once it was read the
    // name must still lead to that file, or to a regular file if no ID exists.
    let unchanged = || -> Result<(), ReplaceCheckedError> {
        match check_file_unchanged_with(
            file,
            before,
            held,
            IdentityPolicy::TreeExact { expected: expected_id },
            |p| open_current(p),
            |f| lookup_identity(f),
            FileIdentity::try_from_path,
        ) {
            FileCheck::Unchanged(_) => Ok(()),
            FileCheck::NotFound(_) => Err(ReplaceCheckedError::Drifted(tf!(
                "{name} 刚被移动或删除，请重试",
                name => name
            ))),
            FileCheck::BytesChanged => Err(ReplaceCheckedError::Drifted(tf!(
                "{name} 刚被其他程序修改，请重试",
                name => name
            ))),
            FileCheck::Replaced => Err(ReplaceCheckedError::Drifted(t("源文件已被修改或替换，请重试").to_string())),
            FileCheck::Io(e) => Err(ReplaceCheckedError::Io(e.to_string())),
        }
    };
    replace_file_atomic_checked_detailed_with(
        file, after, None, held, 1, unchanged, rename_op, sleep, identity,
    )
}

impl FileIdentity {
    pub(crate) fn replace_note_checked(
        file: &Path,
        after: &[u8],
        permissions: fs::Permissions,
        mut unchanged: impl FnMut() -> std::io::Result<bool>,
        changed: impl Fn() -> String,
        rename_op: impl FnMut(&Path, &Path) -> std::io::Result<()>,
        sleep: impl FnMut(std::time::Duration),
    ) -> Result<Option<Self>, library::SaveNoteError> {
        replace_file_atomic_checked_detailed_with(
            file, after, Some(permissions), None, library::LOCK_RETRY_TRIES,
            || match unchanged() {
                Ok(true) => Ok(()),
                Ok(false) => Err(ReplaceCheckedError::Drifted(changed())),
                Err(err) => Err(ReplaceCheckedError::Io(err.to_string())),
            },
            rename_op, sleep, file_identity_from_file,
        )
        .map_err(|err| match err {
            ReplaceCheckedError::Drifted(msg) => library::SaveNoteError::ExternalChange(msg),
            ReplaceCheckedError::Io(msg) => library::SaveNoteError::Other(msg),
        })
    }
}

fn replace_file_atomic_checked_detailed_with(
    file: &Path,
    after: &[u8],
    permissions: Option<fs::Permissions>,
    held: Option<&HeldFile>,
    initial_check_tries: usize,
    mut unchanged: impl FnMut() -> Result<(), ReplaceCheckedError>,
    mut rename_op: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut sleep: impl FnMut(std::time::Duration),
    staged_identity: impl FnOnce(&File) -> Option<FileIdentity>,
) -> Result<Option<FileIdentity>, ReplaceCheckedError> {
    let io_error = |e: std::io::Error| ReplaceCheckedError::Io(e.to_string());
    let (temp, mut f) = create_exclusive_sibling_temp(file, "tmp").map_err(io_error)?;
    let written = (|| {
        if let Some(permissions) = permissions {
            f.set_permissions(permissions).map_err(io_error)?;
        }
        f.write_all(after).map_err(io_error)?;
        f.sync_all().map_err(io_error)?;
        let id_from_handle = staged_identity(&f);
        drop(f);

        let mut stopped = None;
        let mut recheck = || match unchanged() {
            Ok(()) => {
                stopped = None;
                Ok(())
            }
            // An unreadable file may be locked. Wait without renaming.
            Err(err) => {
                let retry_error = match &err {
                    ReplaceCheckedError::Io(_) => std::io::ErrorKind::PermissionDenied.into(),
                    ReplaceCheckedError::Drifted(_) => std::io::Error::other("changed before publication"),
                };
                stopped = Some(err);
                Err(retry_error)
            }
        };
        let wait = std::time::Duration::from_millis(library::LOCK_RETRY_BASE_MS);
        let renamed = library::retry_on_lock_with(initial_check_tries, wait, &mut sleep, &mut recheck)
            .and_then(|()| {
                // Windows may refuse to replace a destination still held open.
                if cfg!(windows) && let Some(held) = held {
                    held.release();
                }
                // Reuse the successful first check and recheck before every retry.
                let mut first = true;
                library::retry_on_lock_with(library::LOCK_RETRY_TRIES, wait, &mut sleep, || {
                    if !std::mem::take(&mut first) {
                        recheck()?;
                    }
                    rename_op(&temp, file)
                })
            });
        renamed.map_err(|err| stopped.unwrap_or_else(|| io_error(err)))?;
        Ok(id_from_handle)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Why a written file was not put back (`restore_written`).
#[derive(Debug)]
pub(super) enum RestoreWrittenError {
    /// Another program saved it since: it is left as that program wrote it.
    Changed,
    /// It could not be put back (locked, say); it holds what was written.
    Failed(String),
    /// What it held was moved aside and could not go back: it is kept, never
    /// deleted, at this full path.
    KeptAside(PathBuf, String),
}

/// A written file put back (`restore_written`).
#[derive(Debug)]
pub(super) struct RestoredWritten {
    /// The identity of the file put back.
    pub(super) id: Option<FileIdentity>,
    /// A file another program put at the name the written file was moved
    /// aside to, after it was checked there: kept, never deleted, at this
    /// full path.
    pub(super) kept_aside: Option<PathBuf>,
}

/// Puts `before` back in place of the file an operation wrote as `after`
/// (identity `written_id`), never over a later save: the file is first
/// renamed aside and checked there, so a save that lands at any point
/// before that rename is the file checked, and it goes back untouched if it
/// is not the one written. A save that takes the name once it is free stays
/// too. The file checked is kept open throughout where file numbers can be
/// reused (`held_for_write`), so no file created in its place can pass for
/// it.
pub(super) fn restore_written(
    file: &Path,
    written_id: &FileIdentity,
    after: &[u8],
    before: &[u8],
) -> Result<RestoredWritten, RestoreWrittenError> {
    restore_written_with(file, written_id, after, before, open_rewrite_file(file), |from, to, _| {
        fs::rename(from, to)
    })
}

pub(super) fn restore_written_with(
    file: &Path,
    written_id: &FileIdentity,
    after: &[u8],
    before: &[u8],
    opened: Result<(File, FileIdentity), String>,
    displace: impl FnMut(&Path, &Path, Option<&HeldFile>) -> std::io::Result<()>,
) -> Result<RestoredWritten, RestoreWrittenError> {
    let Ok((current, id)) = opened else {
        return Err(RestoreWrittenError::Changed);
    };
    let FileCheck::Unchanged(current) = check_file_unchanged_with(
        file,
        after,
        None,
        IdentityPolicy::TreeExact { expected: Some(written_id) },
        |_| Ok(current),
        |_| Ok(Some(id)),
        FileIdentity::try_from_path,
    ) else {
        return Err(RestoreWrittenError::Changed);
    };
    let held = held_for_write(file, file, HeldFile::new(current));
    let res = restore_held_with(file, written_id, after, before, held.as_ref(), displace, publish_staged);
    if let Some(h) = held {
        h.release();
    }
    res
}

/// `restore_written_with` once `file` was read as written and, where
/// `held`, kept open: a file at `file` or at the aside name counts as the
/// one written only while the file held is still on disk. `publish` puts
/// the staged old bytes in place (`publish_staged`).
pub(super) fn restore_held_with(
    file: &Path,
    written_id: &FileIdentity,
    after: &[u8],
    before: &[u8],
    held: Option<&HeldFile>,
    mut displace: impl FnMut(&Path, &Path, Option<&HeldFile>) -> std::io::Result<()>,
    publish: impl FnOnce(&Path, &Path, File, &FileIdentity) -> std::io::Result<()>,
) -> Result<RestoredWritten, RestoreWrittenError> {
    let failed = |e: std::io::Error| RestoreWrittenError::Failed(e.to_string());
    // The identity checked and the bytes compared come from one handle, and
    // the name must still lead to that file once it was read.
    let is_written = |path: &Path| {
        matches!(
            check_file_unchanged_with(
                path,
                after,
                held,
                IdentityPolicy::TreeExact { expected: Some(written_id) },
                |p| File::open(p),
                FileIdentity::try_from_file,
                FileIdentity::try_from_path,
            ),
            FileCheck::Unchanged(_)
        )
    };
    if !is_written(file) {
        return Err(RestoreWrittenError::Changed);
    }
    let (temp, mut staged) = create_exclusive_sibling_temp(file, "tmp").map_err(failed)?;
    let staged_id = (|| {
        staged.write_all(before)?;
        staged.sync_all()?;
        file_identity_from_file(&staged).ok_or_else(|| std::io::Error::other(t("源文件已被修改或替换，请重试")))
    })();
    let staged_id = match staged_id {
        Ok(id) => id,
        Err(e) => {
            drop(staged);
            let _ = fs::remove_file(&temp);
            return Err(failed(e));
        }
    };
    // Only the file staged is removed by its name, never one put there since.
    let discard_staged = || {
        if path_identity(&temp).as_ref() == Some(&staged_id) {
            let _ = fs::remove_file(&temp);
        }
    };
    // A name of its own to move the current file to; the rename replaces
    // the empty placeholder.
    let (aside, placeholder) = match create_exclusive_sibling_temp(file, "old") {
        Ok(created) => created,
        Err(e) => {
            discard_staged();
            return Err(failed(e));
        }
    };
    let placeholder_id = file_identity_from_file(&placeholder);
    drop(placeholder);
    // Whatever was moved aside goes back if the name is still free; else it
    // stays aside, at a path the error gives.
    let put_back = |outcome: RestoreWrittenError| match rename_no_replace(&aside, file) {
        Ok(()) => outcome,
        Err(e) => RestoreWrittenError::KeptAside(aside.clone(), e.to_string()),
    };
    if let Err(e) = library::retry_on_lock(|| displace(file, &aside, held)) {
        discard_staged();
        let outcome = if e.kind() == std::io::ErrorKind::NotFound {
            RestoreWrittenError::Changed
        } else {
            failed(e)
        };
        // A rename that reports an error may still have happened (a reply
        // lost and replayed over NFS): only the untouched placeholder goes.
        if placeholder_id.is_some() && path_identity(&aside) == placeholder_id {
            let _ = fs::remove_file(&aside);
            return Err(outcome);
        }
        // Only a confirmed absence means nothing was moved; a lookup that
        // fails otherwise leaves the file possibly aside, so its path is
        // given unless it goes back.
        return Err(match fs::symlink_metadata(&aside) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => outcome,
            _ => put_back(outcome),
        });
    }
    if !is_written(&aside) {
        // Saved by another program before it was moved: it goes back.
        discard_staged();
        return Err(put_back(RestoreWrittenError::Changed));
    }
    // The copy aside goes only while it is still the file written: one put
    // in its place since it was checked stays, at the path reported.
    let drop_aside = || {
        if is_written(&aside) {
            let _ = fs::remove_file(&aside);
            None
        } else {
            Some(aside.clone())
        }
    };
    match publish(&temp, file, staged, &staged_id) {
        Ok(()) => Ok(RestoredWritten { id: Some(staged_id), kept_aside: drop_aside() }),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another program saved a new file under the name meanwhile:
            // it stays, and the copy moved aside is only what was written.
            discard_staged();
            match drop_aside() {
                None => Err(RestoreWrittenError::Changed),
                Some(kept) => Err(RestoreWrittenError::KeptAside(
                    kept,
                    t("源文件已被修改或替换，请重试").to_string(),
                )),
            }
        }
        Err(e) => {
            discard_staged();
            Err(put_back(failed(e)))
        }
    }
}

/// Gives `file` (which must not exist) the file staged at `temp` (open as
/// `staged`, identity `staged_id`), and only that file: one put at `temp`
/// in its place is never published (`InvalidData`) and is left where it is.
fn publish_staged(temp: &Path, file: &Path, staged: File, staged_id: &FileIdentity) -> std::io::Result<()> {
    let substituted = || std::io::Error::new(std::io::ErrorKind::InvalidData, t("源文件已被修改或替换，请重试"));
    #[cfg(windows)]
    {
        // The rename goes through a handle whose identity is checked first.
        let _ = substituted;
        drop(staged);
        move_handle_no_replace(temp, file, Some(staged_id))
    }
    #[cfg(target_os = "linux")]
    {
        // The new name is linked to the open file itself, so a file put at
        // `temp` meanwhile is never the one published; `temp` then goes.
        use std::ffi::{CString, c_char, c_int};
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        const AT_FDCWD: c_int = -100;
        const AT_SYMLINK_FOLLOW: c_int = 0x400;
        unsafe extern "C" {
            fn linkat(olddirfd: c_int, oldpath: *const c_char, newdirfd: c_int, newpath: *const c_char, flags: c_int) -> c_int;
        }
        let proc_fd = format!("/proc/self/fd/{}", staged.as_raw_fd());
        if Path::new(&proc_fd).exists() {
            let src = CString::new(proc_fd).map_err(|_| substituted())?;
            let dst = CString::new(file.as_os_str().as_bytes())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL"))?;
            // SAFETY: `src` and `dst` are NUL-terminated `CString`s outliving the call.
            if unsafe { linkat(AT_FDCWD, src.as_ptr(), AT_FDCWD, dst.as_ptr(), AT_SYMLINK_FOLLOW) } != 0 {
                let err = std::io::Error::last_os_error();
                return Err(match err.raw_os_error() {
                    Some(17) => std::io::Error::new(std::io::ErrorKind::AlreadyExists, err),
                    // The staged file has no name left: it was replaced.
                    Some(2) => substituted(),
                    // No hard links here (FAT, say): published by name.
                    Some(1 | 95) => return publish_checked(temp, file, staged, staged_id, substituted),
                    _ => err,
                });
            }
            if path_identity(temp).as_ref() == Some(staged_id) {
                let _ = fs::remove_file(temp);
            }
            drop(staged);
            return Ok(());
        }
        publish_checked(temp, file, staged, staged_id, substituted)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        publish_checked(temp, file, staged, staged_id, substituted)
    }
    #[cfg(not(any(windows, unix)))]
    {
        drop(staged);
        let _ = (temp, file, staged_id);
        Err(substituted())
    }
}

/// `publish_staged` by name: the name must still lead to the staged file,
/// which stays open meanwhile so its number cannot go to another file.
#[cfg(unix)]
fn publish_checked(
    temp: &Path,
    file: &Path,
    staged: File,
    staged_id: &FileIdentity,
    substituted: impl Fn() -> std::io::Error,
) -> std::io::Result<()> {
    if path_identity(temp).as_ref() != Some(staged_id) {
        return Err(substituted());
    }
    let published = rename_no_replace(temp, file);
    drop(staged);
    published
}

pub(super) fn disk_writes_have_drift(disk_writes: &[PreparedDiskWrite]) -> bool {
    disk_writes.iter().any(|w| {
        w.held.as_ref().is_some_and(|h| !h.still_linked())
            || w.expected_id
                .as_ref()
                .is_some_and(|exp| path_identity(&w.orig_path).as_ref() != Some(exp))
            || fs::read(&w.orig_path).ok().as_deref() != Some(w.before_bytes.as_slice())
    })
}

pub(super) fn write_bytes_atomic(file: &Path, prefix: &str, bytes: &[u8]) -> std::io::Result<()> {
    let (temp, mut f) = create_exclusive_sibling_temp(file, prefix)?;
    let res = (|| -> std::io::Result<()> {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        library::retry_on_lock(|| fs::rename(&temp, file))
    })();
    if res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    res
}

/// Bytes written over a file as Electron's `FileStore.replace` writes them:
/// a backup of `before` first (no backup, no write), then an exclusive unique
/// temporary file renamed over it after a last check that it still holds
/// `before` and is still the file `held` keeps open. Returns the backup's path.
/// Where file numbers are never reused (NTFS) the file is closed before the
/// backup, as a batch closes its files (`held_for_batch_with`), and the
/// identity and bytes read guard the write alone.
pub(super) fn replace_file(
    file: &Path,
    before: &[u8],
    expected_id: &FileIdentity,
    held: &HeldFile,
    after: &[u8],
    backups: &Path,
) -> Result<(PathBuf, Option<FileIdentity>), String> {
    replace_file_with(file, before, expected_id, held, after, backups, backups::backup)
}

pub(super) fn replace_file_with(
    file: &Path,
    before: &[u8],
    expected_id: &FileIdentity,
    held: &HeldFile,
    after: &[u8],
    backups: &Path,
    backup: impl FnOnce(&Path, &Path, &[u8]) -> std::io::Result<PathBuf>,
) -> Result<(PathBuf, Option<FileIdentity>), String> {
    let name = file_label(file);
    let held = held_for_write(file, file, held.clone());
    let backup = backup(backups, file, before)
        .map_err(|e| tf!("无法备份“{name}”，未改写：{e}", name => name, e => e))?;
    let after_id = replace_file_atomic_checked(file, before, Some(expected_id), held.as_ref(), after)?;
    Ok((backup, after_id))
}

/// A note rewritten by Marklore itself outside a rename or move (a link
/// repair; Electron's `FileStore.rewrite`): `change` gets its text with
/// `\n` line endings and gives the new text, or None to leave it; bytes
/// outside the changed ranges keep their line endings (Electron gives all the
/// note's main one). Backed up and replaced as `replace_file` does.
/// Returns the record undo needs, or None when nothing changed.
pub fn rewrite_note(
    file: &Path,
    backups: &Path,
    mut change: impl FnMut(&str) -> Option<String>,
) -> Result<Option<FileRewriteRecord>, String> {
    rewrite_note_links(file, backups, |text| change_lines(text, &mut change))
}

/// `rewrite_note` for a `change` that keeps line ends itself (`edit_lines`):
/// it gets the note's own.
pub fn rewrite_note_links(
    file: &Path,
    backups: &Path,
    change: impl FnMut(&str) -> Option<String>,
) -> Result<Option<FileRewriteRecord>, String> {
    let _lock = lock_tree_writes();
    rewrite_file_with(file, backups, change).map(|write| write.map(|(record, _, _)| record))
}

pub(super) fn rewrite_file_with(
    file: &Path,
    backups: &Path,
    change: impl FnMut(&str) -> Option<String>,
) -> Result<Option<(FileRewriteRecord, Vec<u8>, Vec<u8>)>, String> {
    rewrite_file_from_read(file, backups, read_file_held(file)?, change)
}

fn rewrite_file_from_read(
    file: &Path,
    backups: &Path,
    (before, expected_id, held): (Vec<u8>, FileIdentity, HeldFile),
    mut change: impl FnMut(&str) -> Option<String>,
) -> Result<Option<(FileRewriteRecord, Vec<u8>, Vec<u8>)>, String> {
    let text = library::decode_note_str(&before).map_err(|e| e.to_string())?;
    let Some(updated) = change(text).filter(|updated| updated != text) else {
        return Ok(None);
    };
    write_rewritten_text_bytes(file, backups, &before, &expected_id, &held, &updated)
}

pub(super) fn write_rewritten_text_bytes(
    file: &Path,
    backups: &Path,
    before: &[u8],
    expected_id: &FileIdentity,
    held: &HeldFile,
    final_text: &str,
) -> Result<Option<(FileRewriteRecord, Vec<u8>, Vec<u8>)>, String> {
    library::decode_note_str(final_text.as_bytes()).map_err(|e| e.to_string())?;
    let after = final_text.as_bytes().to_vec();
    let (backup, after_id) = replace_file(file, before, expected_id, held, &after, backups)?;
    Ok(Some((
        FileRewriteRecord {
            path: file.to_path_buf(),
            before: backups::sha256_hex(before),
            after: backups::sha256_hex(&after),
            backup,
            after_backup: None,
            inverse_edits: Vec::new(),
            after_id,
        },
        before.to_vec(),
        after,
    )))
}

pub(super) fn push_unchecked(unchecked: &mut Vec<PathBuf>, file: &Path) {
    if !unchecked.iter().any(|path| path == file) {
        unchecked.push(file.to_path_buf());
    }
}

/// Library-relative labels for files we could not inspect.
pub fn unchecked_names(root: &Path, files: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<_> = files.iter().map(|path| {
        crate::paths::display_path(path.strip_prefix(root).unwrap_or(path))
    }).collect();
    names.sort_by(|a, b| library::name_order(a, b));
    names
}

/// After a rename or move every file is rewritten on its own: one that fails
/// (its backup or the write) is named in `failed` and left as it was, and the
/// batch is still kept for undo (Electron's `run`).
pub(super) fn kept_named<T>(
    failed: &mut Vec<String>,
    label: String,
    result: Result<Option<T>, String>,
) -> Option<T> {
    result.unwrap_or_else(|_| {
        failed.push(label);
        None
    })
}

/// The backup folder made ready before anything moves, so that a rename or
/// move never goes ahead when no file could be backed up.
pub(super) fn prepare_backups(backups: &Path) -> Result<(), String> {
    fs::create_dir_all(backups).map_err(|e| tf!("无法创建备份文件夹，未改动任何文件：{e}", e => e))
}

pub(super) fn tree_path(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let relative = path.strip_prefix(root).map_err(|_| t("文件位于所选文件夹之外"))?;
    library::resolve(root, relative).map_err(|e| e.to_string())
}

pub(super) fn tree_child(root: &Path, folder: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || library::hidden(name) || is_index_name(name) {
        return Err(t("未授权的文件").into());
    }
    tree_path(root, &folder.join(name))
}

fn saved_index(folder: &Path, drafts: &HashMap<String, String>) -> Result<Option<PathBuf>, String> {
    let Some(index) = find_index_file(folder) else { return Ok(None) };
    let meta = fs::symlink_metadata(&index).map_err(|e| e.to_string())?;
    if library::link(&meta) || !meta.is_file() {
        return Err(t("未授权的目录文件").into());
    }
    if drafts.contains_key(&path_key(&index.to_string_lossy())) {
        return Err(tf!("{} 有未保存的修改，请先保存，再调整目录", file_label(&index)));
    }
    Ok(Some(index))
}

/// Returns the rewritten index path and its (before, after) text when it is UTF-8.
pub fn edit_tree_index(
    root: &Path,
    folder: &Path,
    name: &str,
    edit: &IndexEdit,
    drafts: &HashMap<String, String>,
    backups: &Path,
) -> Result<Option<(PathBuf, Option<(String, String)>)>, String> {
    let _lock = lock_tree_writes();
    tree_child(root, folder, name)?;
    if let IndexEdit::Drop { target, .. } = edit {
        tree_child(root, folder, target)?;
    }
    let index = saved_index(folder, drafts)?.ok_or_else(|| t("这个文件夹没有目录文件"))?;
    let mut children: Vec<(String, bool)> = Vec::new();
    for entry in fs::read_dir(folder).map_err(|e| folder_read_error(folder, Some(root), &e))? {
        let entry = entry.map_err(|e| folder_read_error(folder, Some(root), &e))?;
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        children.push((entry.file_name().to_string_lossy().into_owned(), is_dir));
    }
    let names = crate::index_list::FolderNames::new(children.iter().map(|(n, _)| n.as_str()));
    rewrite_file_with(&index, backups, |text| {
        edit_index_text(text, &names, name, edit, |n| names.find(n).is_some_and(|i| children[i].1))
    })
    .map(|write| write.map(|(record, before, after)| {
        let text = library::decode_note_bytes(before).ok().zip(library::decode_note_bytes(after).ok());
        (record.path, text)
    }))
}

pub fn create_index(root: &Path, folder: &Path) -> Result<PathBuf, String> {
    let _lock = lock_tree_writes();
    let folder_canon = ensure_inside_root(root, folder)?;
    let r_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let relative = folder_canon.strip_prefix(&r_canon).map_err(|e| e.to_string())?;
    let folder_resolved = library::resolve(&r_canon, relative).map_err(|e| e.to_string())?;
    let children = index_text::collect_new_index_children(&folder_resolved)?;
    let title = folder_canon
        .file_name()
        .unwrap_or(folder_canon.as_os_str())
        .to_string_lossy();
    let content = new_index_text(&title, &children);
    let target = folder_canon.join(starter_index_name_for(None));
    create_file_atomic_no_replace_with_id_locked(&target, content.as_bytes()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            t("已有同名的文件或文件夹").to_string()
        } else {
            e.to_string()
        }
    })?;
    Ok(target)
}

/// `Listings::present_spelling` of one path.
#[cfg(test)]
pub(super) fn disk_spelling(path: &Path) -> PathBuf {
    Listings::default().present_spelling(path)
}

/// The index selected by lookup, with its file open so its identity cannot
/// be reused between selection and the rewrite's read. The lookup checks it
/// is a regular file through that same handle (`open_rewrite_file`).
pub(super) struct SelectedIndex {
    pub(super) path: PathBuf,
    /// The entry selected, as its folder spells it (`lookup_spelling_with`).
    entry: PathBuf,
    /// The twins of `entry` when it was selected.
    twins: CaseTwins,
    file: Result<(File, FileIdentity), String>,
}

impl SelectedIndex {
    /// The index at `path`. `folders` is what the operation lists its folders
    /// to hold.
    pub(super) fn open_in(folders: &mut Listings, path: PathBuf) -> Self {
        let file = open_rewrite_file(&path);
        let entry = match &file {
            Ok((f, id)) => lookup_spelling_with(&path, f, id, |path| folders.present_spelling(path)),
            Err(_) => path.clone(),
        };
        let twins = CaseTwins::present(folders, [&entry]);
        Self { path, entry, twins, file }
    }

    pub(super) fn read_at(self, path: &Path) -> Result<(Vec<u8>, FileIdentity, HeldFile), String> {
        let (file, id) = self.file?;
        if file_identity(path).as_ref() != Some(&id) {
            return Err(t("关联文件刚被修改，请重试").to_string());
        }
        read_open_file_held(path, file, id)
    }
}

/// The name `path` was opened by (`file`, identity `id`), as its folder
/// (`list`) spells it. Another spelling is the same entry only where case is
/// ignored: it counts only while both names lead to the file opened and that
/// file has a single link, so one entry. A twin of another case hard-linked
/// to it on a case-sensitive disk is another entry and never counts, even if
/// the listing missed `path` while another program renamed it for a moment.
pub(super) fn lookup_spelling_with(
    path: &Path,
    file: &File,
    id: &FileIdentity,
    list: impl FnOnce(&Path) -> PathBuf,
) -> PathBuf {
    let listed = list(path);
    if listed == path {
        return listed;
    }
    if path_identity(path).as_ref() == Some(id)
        && path_identity(&listed).as_ref() == Some(id)
        && single_link(file)
    {
        listed
    } else {
        path.to_path_buf()
    }
}

/// Whether the open file has one directory entry (no hard links).
fn single_link(file: &File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata().is_ok_and(|m| m.nlink() == 1)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandle(
                hFile: *mut std::ffi::c_void,
                lpFileInformation: *mut WinByHandleFileInfo,
            ) -> i32;
        }
        let mut info = std::mem::MaybeUninit::<WinByHandleFileInfo>::uninit();
        // SAFETY: `file` stays open for the call; `info` is a stack `MaybeUninit<WinByHandleFileInfo>`
        // matching `BY_HANDLE_FILE_INFORMATION`.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return false;
        }
        // SAFETY: `GetFileInformationByHandle` returned non-zero and initialized all fields of `info`.
        unsafe { info.assume_init() }.nNumberOfLinks == 1
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        false
    }
}

pub(super) fn rewrite_selected_index(
    index: SelectedIndex,
    backups: &Path,
    change: impl FnMut(&str) -> Option<String>,
) -> Result<Option<ParentIndexChange>, String> {
    // Only the entry selected is written, never a twin that took its place.
    let (on_disk, twins) = (index.entry.clone(), index.twins.clone());
    let read = index.read_at(&on_disk)?;
    let written = rewrite_file_from_read(&on_disk, backups, read, change)?;
    Ok(written.map(|_| ParentIndexChange { draft: None, rewritten: Some((on_disk, twins)) }))
}

pub fn create_entry_with_template(
    root: &Path,
    folder: &Path,
    typed_name: &str,
    is_folder: bool,
    under: Option<&str>,
    drafts: &HashMap<String, String>,
    backups: &Path,
    template: Option<(&str, crate::localtime::LocalTime)>,
) -> Result<(PathBuf, ParentIndexChange), String> {
    let _lock = lock_tree_writes();
    create_entry_in(
        root, folder, typed_name, is_folder, under, drafts, backups, template, find_index_for_rewrite,
    )
}

/// `create_entry_with_template` with the folder's index found by `find_index`.
pub(super) fn create_entry_in(
    root: &Path,
    folder: &Path,
    typed_name: &str,
    is_folder: bool,
    under: Option<&str>,
    drafts: &HashMap<String, String>,
    backups: &Path,
    template: Option<(&str, crate::localtime::LocalTime)>,
    find_index: impl FnOnce(&Path) -> Option<SelectedIndex>,
) -> Result<(PathBuf, ParentIndexChange), String> {
    let folder_canon = ensure_inside_root(root, folder)?;
    let mut listings = Listings::default();
    let mut dir_names: Vec<String> = listings
        .read_names(&folder_canon)
        .map_err(|e| folder_read_error(&folder_canon, Some(root), &e))?
        .into_iter()
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    if find_index_in(&mut listings, &folder_canon).is_some() {
        prepare_backups(backups)?;
    }
    let trimmed = typed_name.trim();
    if trimmed.is_empty() {
        return Err(t("名称不能为空").to_string());
    }
    let full = if is_folder {
        safe_base(trimmed, 120)
    } else {
        let (title, ext) = new_note_name(trimmed);
        safe_file_name(title, ext, 120)
    };
    if full.is_empty() {
        return Err(t("名称不能为空").to_string());
    }
    check_name(&full)?;
    if !is_folder && !is_markdown_path(&full) {
        return Err(t("笔记名称须以 .md 结尾").to_string());
    }
    let target = folder_canon.join(&full);
    if is_folder {
        fs::create_dir(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                t("已有同名的文件或文件夹").to_string()
            } else {
                e.to_string()
            }
        })?;
    } else {
        let title = base_name(trimmed);
        let start = template
            .map(|(tpl, now)| {
                let stem = full.rsplit_once('.').map(|(s, _)| s).unwrap_or(&full);
                crate::ctxanchor::template_note(tpl, stem, now)
            })
            .unwrap_or_default();
        let body = set_note_name(&start, Some(title), Some(title), true).unwrap_or(start);
        create_file_atomic_no_replace_with_id_locked(&target, body.as_bytes()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                t("已有同名的文件或文件夹").to_string()
            } else {
                e.to_string()
            }
        })?;
    }

    let mut change = ParentIndexChange::default();
    if let Some(index) = find_index(&folder_canon) {
        if !dir_names.iter().any(|n| n == &full) {
            dir_names.push(full.clone());
        }
        let names = crate::index_list::FolderNames::new(dir_names.iter().map(String::as_str));
        let idx_key = path_key(&index.path.to_string_lossy());
        let apply = |idx_text: &str| -> Option<String> {
            let mut next = idx_text.to_string();
            if let Some(u) = under {
                if let Some(added_parent) = insert_entry_in(&next, &names, u, false, None, None) {
                    next = added_parent;
                }
                if let Some(added) = insert_entry_in(&next, &names, &full, is_folder, None, Some(u)) {
                    next = added;
                }
            } else if let Some(added) = insert_entry_in(&next, &names, &full, is_folder, None, None) {
                next = added;
            }
            (next != idx_text).then_some(next)
        };
        if let Some(draft_text) = drafts.get(&idx_key) {
            if let Some(next) = apply(draft_text) {
                change.draft = Some(DraftPatch::from_texts(index.path, draft_text.clone(), next));
            }
        } else if let Some(rewritten) = rewrite_selected_index(index, backups, &apply)? {
            change = rewritten;
        }
    }

    Ok((target, change))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::time::Duration;

    #[test]
    fn retry_on_lock_bounds_attempts_and_skips_non_lock_errors() {
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let res = library::retry_on_lock_with(
            library::LOCK_RETRY_TRIES,
            Duration::from_millis(library::LOCK_RETRY_BASE_MS),
            |d| sleeps.push(d),
            || {
                calls += 1;
                if calls <= 2 {
                    #[cfg(windows)]
                    let err = io::Error::from_raw_os_error(32);
                    #[cfg(not(windows))]
                    let err = io::Error::from_raw_os_error(16);
                    Err(err)
                } else {
                    Ok(42)
                }
            },
        )
        .unwrap();
        assert_eq!(res, 42);
        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![Duration::from_millis(50), Duration::from_millis(100)]);

        for kind in [io::ErrorKind::AlreadyExists, io::ErrorKind::NotFound, io::ErrorKind::InvalidData] {
            calls = 0;
            sleeps.clear();
            let err = library::retry_on_lock_with(
                library::LOCK_RETRY_TRIES,
                Duration::from_millis(library::LOCK_RETRY_BASE_MS),
                |d| sleeps.push(d),
                || -> io::Result<()> {
                    calls += 1;
                    Err(io::Error::new(kind, "non-lock"))
                },
            )
            .unwrap_err();
            assert_eq!(err.kind(), kind);
            assert_eq!(calls, 1);
            assert!(sleeps.is_empty());
        }
    }

    #[test]
    fn replace_file_atomic_checked_retries_transient_lock_and_never_leaves_partial_write() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.md");
        fs::write(&file, b"v1\n").unwrap();
        let id = path_identity(&file).unwrap();

        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let next_id = replace_tree_file_checked_with(
            &file,
            b"v1\n",
            Some(&id),
            None,
            b"v2\n",
            |path| File::open(path),
            |from, to| {
                calls += 1;
                if calls <= 2 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "defender"))
                } else {
                    fs::rename(from, to)
                }
            },
            |d| sleeps.push(d),
            FileIdentity::try_from_file,
        )
        .map_err(ReplaceCheckedError::into_message)
        .unwrap();
        assert!(next_id.is_some());
        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![Duration::from_millis(50), Duration::from_millis(100)]);
        assert_eq!(fs::read(&file).unwrap(), b"v2\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let id2 = path_identity(&file).unwrap();
        calls = 0;
        sleeps.clear();
        let err = replace_tree_file_checked_with(
            &file,
            b"v2\n",
            Some(&id2),
            None,
            b"v3\n",
            |path| File::open(path),
            |_, _| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "onedrive"))
            },
            |d| sleeps.push(d),
            FileIdentity::try_from_file,
        )
        .map_err(ReplaceCheckedError::into_message)
        .unwrap_err();
        assert!(err.contains("onedrive"), "unexpected err: {err}");
        assert_eq!(calls, library::LOCK_RETRY_TRIES);
        assert_eq!(sleeps.len(), library::LOCK_RETRY_TRIES - 1);
        assert_eq!(fs::read(&file).unwrap(), b"v2\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        calls = 0;
        sleeps.clear();
        let err = replace_tree_file_checked_with(
            &file,
            b"v2\n",
            Some(&id2),
            None,
            b"v3\n",
            |path| File::open(path),
            |_, _| {
                calls += 1;
                Err(io::Error::new(io::ErrorKind::AlreadyExists, "exists"))
            },
            |d| sleeps.push(d),
            FileIdentity::try_from_file,
        )
        .map_err(ReplaceCheckedError::into_message)
        .unwrap_err();
        assert!(err.contains("exists"), "unexpected err: {err}");
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"v2\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    /// A rename refused by a lock is retried only while the file is still the
    /// one read: replaced meanwhile (same bytes, new file) or edited in place,
    /// it is left as the other program wrote it.
    #[test]
    fn replace_rechecks_the_file_before_each_retry() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-retry-recheck-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let swap_in_new_file = |bytes: &[u8]| {
            let other = dir.join("other.tmp");
            fs::write(&other, bytes).unwrap();
            fs::rename(&other, &file).unwrap();
        };
        let edit_in_place = |bytes: &[u8]| fs::write(&file, bytes).unwrap();
        let cases: [(&dyn Fn(&[u8]), &[u8]); 2] =
            [(&swap_in_new_file, before), (&edit_in_place, b"See [A](A.md). Edited.\n")];
        for (change, replacement) in cases {
            fs::write(&file, before).unwrap();
            let id = path_identity(&file).unwrap();
            let mut calls = 0usize;
            let err = replace_tree_file_checked_with(
                &file,
                before,
                Some(&id),
                None,
                b"See [B](B.md).\n",
                |path| File::open(path),
                |from, to| {
                    calls += 1;
                    if calls == 1 {
                        Err(io::Error::new(io::ErrorKind::PermissionDenied, "sharing violation"))
                    } else {
                        fs::rename(from, to)
                    }
                },
                |_| change(replacement),
                FileIdentity::try_from_file,
            );
            assert!(matches!(err, Err(ReplaceCheckedError::Drifted(_))), "unexpected: {err:?}");
            assert_eq!(calls, 1);
            assert_eq!(fs::read(&file).unwrap(), replacement);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Stable identities and relocating files release their handles. Files
    /// beyond the first chunk close after their preview read.
    #[test]
    fn prepared_writes_hold_handles_only_where_ids_can_be_reused() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-hold-rules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        fs::write(&file, "x").unwrap();
        let held = || read_file_held(&file).unwrap().2;

        let stable = HoldRules { may_hold: true, ids_never_reused: true };
        let h = held();
        assert!(held_for_batch_with(stable, h.clone()).is_none());
        assert!(!h.is_open());

        let reused = HoldRules { may_hold: true, ids_never_reused: false };
        assert!(held_for_batch_with(reused, held()).is_some());
        let moving = HoldRules { may_hold: false, ids_never_reused: false };
        assert!(held_for_batch_with(moving, held()).is_none());

        let full = vec![
            PreparedDiskWrite {
                orig_path: file.clone(),
                now_path: file.clone(),
                expected_id: None,
                held: None,
                before_bytes: Vec::new(),
                after_bytes: Vec::new(),
                counts_as_link_rewrite: false,
            };
            HELD_FILES_MAX
        ];
        let h = held();
        assert!(held_for_batch(&full, &file, &file, h.clone()).is_none());
        assert!(!h.is_open());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The retry's check reads the bytes through the handle whose identity it
    /// checked, then makes sure the name still leads to that file: a file
    /// with the same bytes swapped in once the check opened the old one is
    /// not renamed over.
    #[test]
    fn replace_recheck_binds_the_bytes_read_to_the_file_checked() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-recheck-bind-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        fs::write(&file, before).unwrap();
        let id = path_identity(&file).unwrap();
        let mut opens = 0usize;
        let mut renames = 0usize;
        let err = replace_tree_file_checked_with(
            &file,
            before,
            Some(&id),
            None,
            b"See [B](B.md).\n",
            |path| {
                let opened = File::open(path);
                opens += 1;
                if opens == 2 {
                    // The retry's check has the old file open; another
                    // program saves the same bytes as a new file.
                    let other = dir.join("other.tmp");
                    fs::write(&other, before).unwrap();
                    fs::rename(&other, path).unwrap();
                }
                opened
            },
            |from, to| {
                renames += 1;
                if renames == 1 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "sharing violation"))
                } else {
                    fs::rename(from, to)
                }
            },
            |_| {},
            FileIdentity::try_from_file,
        );
        assert!(matches!(err, Err(ReplaceCheckedError::Drifted(_))), "unexpected: {err:?}");
        assert_eq!(renames, 1);
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_ne!(path_identity(&file), Some(id));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Where file numbers are never reused (NTFS), an index rewrite closes
    /// the file it read before the backup, as a batch does, so another
    /// program can save it meanwhile; the identity and bytes read still
    /// guard the write. Where numbers can be reused it stays open.
    #[test]
    fn index_rewrite_closes_the_file_before_the_backup_where_ids_are_never_reused() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-release-backup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("_目录.md");
        let before: &[u8] = b"- [A](A.md)\n";
        fs::write(&file, before).unwrap();
        let backups = dir.join("backups");
        let rewrite = |never_reused: bool| {
            TEST_IDS_NEVER_REUSED.set(never_reused);
            let (_, id, held) = read_file_held(&file).unwrap();
            assert!(held.is_open());
            let mut open_at_backup = None;
            let res = replace_file_with(&file, before, &id, &held, b"- [B](B.md)\n", &backups, |_, _, _| {
                open_at_backup = Some(held.is_open());
                Err(io::Error::other("backup stopped by the test"))
            });
            TEST_IDS_NEVER_REUSED.set(false);
            assert!(res.is_err());
            assert_eq!(fs::read(&file).unwrap(), before);
            open_at_backup.expect("the backup runs")
        };
        assert!(!rewrite(true));
        #[cfg(unix)]
        assert!(rewrite(false));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rewrite keeps the file it read open, so its deletion shows even when
    /// the same bytes created in its place carry its identity (ext4 may give
    /// the next file the freed inode within one timestamp tick). The new
    /// file's identity stands in for the old one here: only the handle tells
    /// them apart.
    #[test]
    fn held_rewrite_refuses_a_recreated_file_that_took_the_old_identity() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("_目录.md");
        let before: &[u8] = b"- [A](A.md)\n";
        fs::write(&file, before).unwrap();
        let (read, _, held) = read_file_held(&file).unwrap();
        assert_eq!(read, before);
        assert!(held.still_linked());

        fs::remove_file(&file).unwrap();
        fs::write(&file, before).unwrap();
        let taken_id = path_identity(&file).unwrap();
        assert!(!held.still_linked());
        let replace = |held: Option<&HeldFile>| {
            replace_tree_file_checked_with(
                &file,
                before,
                Some(&taken_id),
                held,
                b"- [B](B.md)\n",
                |path| File::open(path),
                |from, to| fs::rename(from, to),
                |_| {},
                FileIdentity::try_from_file,
            )
        };
        assert!(matches!(replace(Some(&held)), Err(ReplaceCheckedError::Drifted(_))));
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        // Without the handle the identity alone lets it through.
        assert!(replace(None).is_ok());
        assert_eq!(fs::read(&file).unwrap(), b"- [B](B.md)\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_checks_identity_before_reading_and_bounds_the_read() {
        use std::io::Seek;

        let dir = std::env::temp_dir().join(format!("marklore-fsio-restore-read-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let written = b"written\n";
        fs::write(&file, written).unwrap();
        let (current, written_id) = open_rewrite_file(&file).unwrap();
        let mut current_cursor = current.try_clone().unwrap();
        let before = b"original\n";
        let never_displace = |_: &Path, _: &Path, _: Option<&HeldFile>| -> io::Result<()> {
            panic!("changed file was displaced")
        };

        // A much larger replacement must be refused without reading it.
        let replacement = dir.join("Replacement.md");
        File::create(&replacement).unwrap().set_len(1024 * 1024).unwrap();
        let (other, other_id) = open_rewrite_file(&replacement).unwrap();
        let mut other_cursor = other.try_clone().unwrap();
        let res = restore_written_with(
            &replacement, &written_id, written, before, Ok((other, other_id)), never_displace,
        );
        assert!(matches!(res, Err(RestoreWrittenError::Changed)));
        assert_eq!(other_cursor.stream_position().unwrap(), 0);

        // The expected file can also grow between checking its identity
        // and reading it. The first extra byte is enough to refuse it.
        fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(64).unwrap();
        let res = restore_written_with(
            &file, &written_id, written, before, Ok((current, written_id.clone())), never_displace,
        );
        assert!(matches!(res, Err(RestoreWrittenError::Changed)));
        assert_eq!(current_cursor.stream_position().unwrap(), written.len() as u64 + 1);
        drop((current_cursor, other_cursor));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rollback puts the old bytes back over what the operation wrote, and
    /// never over a save another program makes up to the moment the file
    /// is moved aside: in place, as a new file, or as a new file with the
    /// very bytes written, the save stays.
    #[test]
    fn rollback_never_puts_back_over_a_later_save() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        let saved: &[u8] = b"See [A](B.md). Saved later.\n";

        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let restored = restore_written(&file, &id, written, before).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(path_identity(&file), restored.id);
        assert_eq!(restored.kept_aside, None);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let new_file = |path: &Path, bytes: &[u8]| {
            let other = dir.join("other.tmp");
            fs::write(&other, bytes).unwrap();
            fs::rename(&other, path).unwrap();
        };
        let save_in_place = |path: &Path| fs::write(path, saved).unwrap();
        let save_new_file = |path: &Path| new_file(path, saved);
        let save_same_bytes = |path: &Path| new_file(path, written);
        let saves: [(&dyn Fn(&Path), &[u8]); 3] =
            [(&save_in_place, saved), (&save_new_file, saved), (&save_same_bytes, written)];
        for (save, kept) in saves {
            fs::write(&file, written).unwrap();
            let id = path_identity(&file).unwrap();
            let mut saved_id = None;
            let opened = open_rewrite_file(&file);
            let res = restore_written_with(&file, &id, written, before, opened, |from, to, _| {
                save(&file);
                saved_id = path_identity(&file);
                fs::rename(from, to)
            });
            assert!(matches!(res, Err(RestoreWrittenError::Changed)), "unexpected: {res:?}");
            assert_eq!(fs::read(&file).unwrap(), kept);
            assert_eq!(path_identity(&file), saved_id);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// A move aside that reports an error may still have happened (a reply
    /// lost and replayed over NFS): what it moved is never deleted. It goes
    /// back when the name is free, else stays where the error says.
    #[test]
    fn rollback_keeps_what_an_uncertain_move_aside_moved() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-restore-uncertain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        let saved: &[u8] = b"See [A](B.md). Saved later.\n";

        // Moved, then reported as not found: the save goes back.
        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let opened = open_rewrite_file(&file);
        let res = restore_written_with(&file, &id, written, before, opened, |from, to, _| {
            fs::write(from, saved).unwrap();
            fs::rename(from, to)?;
            Err(io::ErrorKind::NotFound.into())
        });
        assert!(matches!(res, Err(RestoreWrittenError::Changed)), "unexpected: {res:?}");
        assert_eq!(fs::read(&file).unwrap(), saved);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        // Moved, reported as failed, and the name taken meanwhile: the save
        // stays aside, at the full path the error gives.
        let newer: &[u8] = b"Newer still.\n";
        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let opened = open_rewrite_file(&file);
        let res = restore_written_with(&file, &id, written, before, opened, |from, to, _| {
            fs::write(from, saved).unwrap();
            fs::rename(from, to)?;
            fs::write(from, newer).unwrap();
            Err(io::Error::other("reply lost"))
        });
        let Err(RestoreWrittenError::KeptAside(aside, _)) = res else { panic!("unexpected: {res:?}") };
        assert_eq!(aside.parent(), Some(dir.as_path()));
        assert_eq!(fs::read(&aside).unwrap(), saved);
        assert_eq!(fs::read(&file).unwrap(), newer);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The old bytes are published only from the file staged for them: a
    /// file put at the staging name before the rename is never published.
    #[test]
    fn rollback_never_publishes_a_file_put_in_place_of_the_staged_one() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-restore-staged-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        let planted: &[u8] = b"Not the old bytes.\n";
        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let mut staging = None;
        let opened = open_rewrite_file(&file);
        let res = restore_written_with(&file, &id, written, before, opened, |from, to, _| {
            let temp = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(".marklore-tmp-"))
                .expect("the staged file");
            let other = dir.join("planted.txt");
            fs::write(&other, planted).unwrap();
            fs::rename(&other, &temp).unwrap();
            staging = Some(temp);
            fs::rename(from, to)
        });
        assert!(matches!(res, Err(RestoreWrittenError::Failed(_))), "unexpected: {res:?}");
        assert_eq!(fs::read(&file).unwrap(), written);
        // The file put there is left where it was.
        assert_eq!(fs::read(staging.unwrap()).unwrap(), planted);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The no-replace fallback never unlinks the destination once it is
    /// published: another program may have saved over it before the source
    /// failed to go.
    #[cfg(not(windows))]
    #[test]
    fn link_fallback_leaves_the_destination_when_the_source_stays() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-link-fallback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("from.md");
        let to = dir.join("to.md");
        fs::write(&from, "moved\n").unwrap();
        let err = link_then_unlink_source(&from, &to, |_| {
            let other = dir.join("other.tmp");
            fs::write(&other, "saved over it\n").unwrap();
            fs::rename(&other, &to).unwrap();
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("from.md"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&to).unwrap(), "saved over it\n");
        assert_eq!(fs::read_to_string(&from).unwrap(), "moved\n");

        // A source already gone means the move is done.
        let _ = fs::remove_file(&to);
        link_then_unlink_source(&from, &to, |from| {
            fs::remove_file(from).unwrap();
            Err(io::ErrorKind::NotFound.into())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "moved\n");
        assert!(!from.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The index spelling chosen at lookup is never a hard-linked twin of
    /// another case, even when the listing missed the selected name because
    /// another program renamed it for a moment.
    #[test]
    fn index_spelling_is_never_a_hard_linked_case_twin() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-twin-spelling-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let usual = dir.join("_目录.md");
        let upper = dir.join("_目录.MD");
        fs::write(&usual, "# Index\n").unwrap();
        match fs::hard_link(&usual, &upper) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Case is ignored here: there is no second entry.
                let _ = fs::remove_dir_all(&dir);
                return;
            }
            Err(e) => panic!("could not link a case twin: {e}"),
        }
        let (file, id) = open_rewrite_file(&usual).unwrap();
        let spelling = lookup_spelling_with(&usual, &file, &id, |path| {
            let away = dir.join("away.tmp");
            fs::rename(path, &away).unwrap();
            let listed = disk_spelling(path);
            fs::rename(&away, path).unwrap();
            listed
        });
        assert_eq!(spelling, usual);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file that differs from the one read only by its birth time (same
    /// device, inode, size and modification time: a replacement that took a
    /// freed inode) is neither written nor rolled back over.
    #[cfg(unix)]
    #[test]
    fn writes_and_rollbacks_tell_files_apart_by_birth_time() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-born-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        fs::write(&file, before).unwrap();
        if fs::metadata(&file).unwrap().created().is_err() {
            eprintln!("skipped: this disk keeps no birth time");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let id = path_identity(&file).unwrap();
        let born = id.born.expect("the identity carries the birth time");
        let earlier = FileIdentity { born: Some(born - Duration::from_secs(1)), ..id.clone() };
        assert_eq!(FileIdentity { born: None, ..id.clone() }, id);

        let res = replace_file_atomic_checked_detailed(&file, before, Some(&earlier), None, b"x\n");
        assert!(matches!(res, Err(ReplaceCheckedError::Drifted(_))), "unexpected: {res:?}");
        let res = restore_written(&file, &earlier, before, b"x\n");
        assert!(matches!(res, Err(RestoreWrittenError::Changed)), "unexpected: {res:?}");
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(path_identity(&file), Some(id));
        let _ = fs::remove_dir_all(&dir);
    }

    // Identify the test volume by its mount path, independently of the
    // production check on the open file handle.
    #[cfg(windows)]
    fn test_volume_is_ntfs(file: &Path) -> bool {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetVolumePathNameW(file: *const u16, root: *mut u16, root_size: u32) -> i32;
            fn GetVolumeInformationW(
                root: *const u16,
                label: *mut u16,
                label_size: u32,
                serial: *mut u32,
                component_length: *mut u32,
                flags: *mut u32,
                filesystem: *mut u16,
                filesystem_size: u32,
            ) -> i32;
        }
        let path: Vec<_> = file.as_os_str().encode_wide().chain([0]).collect();
        let mut root = vec![0u16; 32768];
        let mut filesystem = [0u16; 32];
        let found = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        assert_ne!(found, 0, "{}", io::Error::last_os_error());
        let found = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        };
        assert_ne!(found, 0, "{}", io::Error::last_os_error());
        String::from_utf16_lossy(&filesystem).trim_end_matches('\0') == "NTFS"
    }

    /// A same-byte replacement counts as drift on both NTFS and Unix.
    #[test]
    fn prepared_writes_hold_their_files_until_written() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-held-batch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        fs::write(&file, "See [A](A.md).\n").unwrap();
        let mut writes = Vec::new();
        upsert_prepared_disk_write(&mut writes, &file, file.clone(), None, true, &mut Vec::new(), |t| {
            Some(t.replace("A.md", "B.md"))
        })
        .unwrap();
        assert_eq!(writes.len(), 1);
        #[cfg(unix)]
        assert!(writes[0].held.as_ref().is_some_and(HeldFile::is_open));
        #[cfg(windows)]
        if test_volume_is_ntfs(&file) {
            assert!(writes[0].held.is_none());
        }
        assert!(!disk_writes_have_drift(&writes));

        fs::remove_file(&file).unwrap();
        fs::write(&file, "See [A](A.md).\n").unwrap();
        assert!(disk_writes_have_drift(&writes));
        let w = &writes[0];
        let err = replace_file_atomic_checked(
            &w.now_path,
            &w.before_bytes,
            w.expected_id.as_ref(),
            w.held.as_ref(),
            &w.after_bytes,
        )
        .unwrap_err();
        assert!(err.contains("修改或替换"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "See [A](A.md).\n");

        drop(writes);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A fallback move whose source removal finds the source locked retries
    /// the removal alone: the destination it already linked is never taken
    /// for a collision, and a source that stays locked is reported with both
    /// names kept.
    #[cfg(not(windows))]
    #[test]
    fn half_done_fallback_move_retries_only_the_source_removal() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-fallback-retry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("from.md");
        let to = dir.join("to.md");
        fs::write(&from, "moved\n").unwrap();
        TEST_LINK_FALLBACK_LOCKED_REMOVALS.set(Some(2));
        let res = rename_no_replace(&from, &to);
        TEST_LINK_FALLBACK_LOCKED_REMOVALS.set(None);
        res.unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "moved\n");
        assert!(!from.exists());

        fs::rename(&to, &from).unwrap();
        TEST_LINK_FALLBACK_LOCKED_REMOVALS.set(Some(usize::MAX));
        let res = rename_no_replace(&from, &to);
        TEST_LINK_FALLBACK_LOCKED_REMOVALS.set(None);
        let err = res.unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::AlreadyExists, "unexpected: {err}");
        assert!(err.to_string().contains("from.md"), "unexpected: {err}");
        assert_eq!(fs::read_to_string(&to).unwrap(), "moved\n");
        assert_eq!(fs::read_to_string(&from).unwrap(), "moved\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_unlink_retry_preserves_a_replacement_at_the_source() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-fallback-replaced-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("from.md");
        let to = dir.join("to.md");
        let replacement = dir.join("editor.tmp");
        fs::write(&from, "original\n").unwrap();
        fs::write(&replacement, "later save\n").unwrap();
        let mut attempts = 0;
        let err = link_then_unlink_source(&from, &to, |from| {
            attempts += 1;
            if attempts == 1 {
                // Between the failed unlink and its retry, an editor saves
                // over the source while the destination keeps the original.
                fs::rename(&replacement, from).unwrap();
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            fs::remove_file(from)
        })
        .unwrap_err();
        assert!(err.to_string().contains("from.md"), "unexpected: {err}");
        assert_eq!(attempts, 1);
        assert_eq!(fs::read_to_string(&from).unwrap(), "later save\n");
        assert_eq!(fs::read_to_string(&to).unwrap(), "original\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_unlink_retry_rejects_replaced_destination_when_source_is_gone() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-fallback-dest-replaced-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let from = dir.join("from.md");
        let to = dir.join("to.md");
        let replacement = dir.join("editor.tmp");
        fs::write(&from, "original\n").unwrap();
        fs::write(&replacement, "later save\n").unwrap();
        let mut attempts = 0;
        let err = link_then_unlink_source(&from, &to, |from| {
            attempts += 1;
            // Model the changes made by another process during lock backoff.
            fs::remove_file(from).unwrap();
            fs::rename(&replacement, &to).unwrap();
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(attempts, 1);
        assert!(!from.exists());
        assert_eq!(fs::read_to_string(&to).unwrap(), "later save\n");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A move aside reported as failed whose aside then cannot be looked up
    /// (an I/O error, not a confirmed absence) may have happened: the error
    /// gives the full path where the file may be.
    #[cfg(unix)]
    #[test]
    fn uncertain_move_aside_gives_the_aside_when_its_lookup_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("marklore-fsio-aside-lookup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let locked = |mode: u32| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        locked(0o000);
        let unlookable = fs::symlink_metadata(dir.join("probe")).is_err_and(|e| e.kind() != io::ErrorKind::NotFound);
        locked(0o755);
        if !unlookable {
            eprintln!("skipped: running with permission to look into any folder");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let opened = open_rewrite_file(&file);
        let res = restore_written_with(&file, &id, written, before, opened, |from, to, _| {
            fs::rename(from, to)?;
            locked(0o000);
            Err(io::Error::other("reply lost"))
        });
        locked(0o755);
        let Err(RestoreWrittenError::KeptAside(aside, _)) = res else { panic!("unexpected: {res:?}") };
        assert_eq!(aside.parent(), Some(dir.as_path()));
        assert_eq!(fs::read(&aside).unwrap(), written);
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file another program puts at the aside name after the written file
    /// was checked there is kept and reported, never deleted with the copy.
    #[test]
    fn rollback_keeps_a_file_put_at_the_aside_name_after_its_check() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-aside-replaced-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        let other: &[u8] = b"Put there by another program.\n";
        fs::write(&file, written).unwrap();
        let id = path_identity(&file).unwrap();
        let aside = std::cell::RefCell::new(None);
        let res = restore_held_with(
            &file,
            &id,
            written,
            before,
            None,
            |from, to, _| {
                *aside.borrow_mut() = Some(to.to_path_buf());
                fs::rename(from, to)
            },
            |temp, to, staged, staged_id| {
                let replacement = dir.join("other.tmp");
                fs::write(&replacement, other).unwrap();
                fs::rename(&replacement, aside.borrow().as_ref().unwrap()).unwrap();
                publish_staged(temp, to, staged, staged_id)
            },
        )
        .unwrap();
        let aside = aside.into_inner().expect("moved aside");
        assert_eq!(res.kept_aside.as_ref(), Some(&aside));
        assert_eq!(fs::read(&aside).unwrap(), other);
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(path_identity(&file), res.id);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A rollback keeps the written file open from its check on, so its
    /// deletion shows even when the same bytes created in its place carry
    /// its identity (ext4 may give the next file the freed inode within one
    /// timestamp tick). The new file's identity stands in for the old one
    /// here: only the handle tells them apart.
    #[test]
    fn rollback_refuses_a_recreated_file_that_took_the_written_identity() {
        let dir = std::env::temp_dir().join(format!("marklore-fsio-restore-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Note.md");
        let before: &[u8] = b"See [A](A.md).\n";
        let written: &[u8] = b"See [A](B.md).\n";
        fs::write(&file, written).unwrap();
        let (_, _, held) = read_file_held(&file).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, written).unwrap();
        let taken_id = path_identity(&file).unwrap();
        assert!(!held.still_linked());
        let restore = |held: Option<&HeldFile>| {
            restore_held_with(&file, &taken_id, written, before, held, |from, to, _| fs::rename(from, to), publish_staged)
        };
        let res = restore(Some(&held));
        assert!(matches!(res, Err(RestoreWrittenError::Changed)), "unexpected: {res:?}");
        assert_eq!(fs::read(&file).unwrap(), written);
        assert_eq!(path_identity(&file), Some(taken_id.clone()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        // Without the handle the identity alone lets it through.
        assert!(restore(None).is_ok());
        assert_eq!(fs::read(&file).unwrap(), before);

        #[cfg(unix)]
        {
            fs::write(&file, written).unwrap();
            let id = path_identity(&file).unwrap();
            let opened = open_rewrite_file(&file);
            restore_written_with(&file, &id, written, before, opened, |from, to, held| {
                let held = held.expect("wrapper forwarded the held file");
                let checked = held.0.lock().unwrap();
                assert_eq!(checked.as_ref().and_then(file_identity_from_file).as_ref(), Some(&id));
                fs::rename(from, to)
            })
            .unwrap();
            assert_eq!(fs::read(&file).unwrap(), before);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_file_unchanged_matches_each_callers_rules() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum CheckKind {
            Unchanged,
            NotFound,
            BytesChanged,
            Replaced,
            Io,
        }
        #[derive(Clone)]
        enum Lookup {
            Id(Option<FileIdentity>),
            Err(io::ErrorKind),
        }
        impl Lookup {
            fn into_result(self) -> io::Result<Option<FileIdentity>> {
                match self {
                    Self::Id(id) => Ok(id),
                    Self::Err(kind) => Err(io::Error::new(kind, "injected")),
                }
            }
        }
        let kind = |res: FileCheck| match res {
            FileCheck::Unchanged(_) => CheckKind::Unchanged,
            FileCheck::NotFound(_) => CheckKind::NotFound,
            FileCheck::BytesChanged => CheckKind::BytesChanged,
            FileCheck::Replaced => CheckKind::Replaced,
            FileCheck::Io(_) => CheckKind::Io,
        };

        let dir = std::env::temp_dir().join(format!("marklore-fsio-checkshare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let before = b"hello\n";
        let present_file = dir.join("present.md");
        fs::write(&present_file, before).unwrap();
        let (_, _, live_held) = read_file_held(&present_file).unwrap();
        assert!(live_held.still_linked());

        let changed_file = dir.join("changed.md");
        fs::write(&changed_file, b"HELLO\n").unwrap();

        let missing_file = dir.join("missing.md");

        let recreated_file = dir.join("recreated.md");
        fs::write(&recreated_file, before).unwrap();
        let (_, _, unlinked_held) = read_file_held(&recreated_file).unwrap();
        fs::remove_file(&recreated_file).unwrap();
        fs::write(&recreated_file, before).unwrap();
        assert!(!unlinked_held.still_linked());

        let t0 = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let t1 = t0 + Duration::from_secs(120);
        let orig = FileIdentity {
            volume_or_dev: 7,
            file_id: 42,
            size: before.len() as u64,
            modified: Some(t0),
            born: Some(t0),
        };
        let orig_tree = orig.clone().for_tree_ops();
        let other = FileIdentity { file_id: 43, ..orig.clone() };
        let mtime_only = FileIdentity { modified: Some(t1), ..orig.clone() };
        let born_only = FileIdentity { born: Some(t1), ..orig.clone() };

        let tree_born_expected = if cfg!(unix) { CheckKind::Replaced } else { CheckKind::Unchanged };
        let cases: [(&str, &Path, Lookup, Lookup, &HeldFile, [CheckKind; 4]); 9] = [
            (
                "unchanged",
                &present_file,
                Lookup::Id(Some(orig.clone())),
                Lookup::Id(Some(orig.clone())),
                &live_held,
                [CheckKind::Unchanged; 4],
            ),
            (
                "new_file_same_bytes",
                &present_file,
                Lookup::Id(Some(other.clone())),
                Lookup::Id(Some(other.clone())),
                &live_held,
                [CheckKind::Replaced, CheckKind::Replaced, CheckKind::Unchanged, CheckKind::Replaced],
            ),
            (
                "same_id_changed_bytes",
                &changed_file,
                Lookup::Id(Some(orig.clone())),
                Lookup::Id(Some(orig.clone())),
                &live_held,
                [CheckKind::BytesChanged; 4],
            ),
            (
                "mtime_changed_only",
                &present_file,
                Lookup::Id(Some(mtime_only.clone())),
                Lookup::Id(Some(mtime_only)),
                &live_held,
                [CheckKind::Unchanged, CheckKind::Replaced, CheckKind::Unchanged, CheckKind::Replaced],
            ),
            (
                "born_changed_only",
                &present_file,
                Lookup::Id(Some(born_only.clone())),
                Lookup::Id(Some(born_only)),
                &live_held,
                [CheckKind::Unchanged, tree_born_expected, CheckKind::Unchanged, tree_born_expected],
            ),
            (
                "identity_unsupported",
                &present_file,
                Lookup::Err(io::ErrorKind::Unsupported),
                Lookup::Err(io::ErrorKind::Unsupported),
                &live_held,
                [CheckKind::Unchanged, CheckKind::Replaced, CheckKind::Unchanged, CheckKind::Replaced],
            ),
            (
                "file_removed",
                &missing_file,
                Lookup::Id(Some(orig.clone())),
                Lookup::Id(Some(orig.clone())),
                &live_held,
                [CheckKind::NotFound; 4],
            ),
            (
                "name_leads_to_another_file",
                &present_file,
                Lookup::Id(Some(orig.clone())),
                Lookup::Id(Some(other)),
                &live_held,
                [CheckKind::Replaced; 4],
            ),
            (
                "held_handle_unlinked",
                &recreated_file,
                Lookup::Id(Some(orig.clone())),
                Lookup::Id(Some(orig.clone())),
                &unlinked_held,
                [CheckKind::Unchanged, CheckKind::Replaced, CheckKind::Replaced, CheckKind::Replaced],
            ),
        ];

        for (label, path, handle_res, path_res, held, [exp_save, exp_tree, exp_legacy, exp_rollback]) in cases {
            let mut check_identity = true;
            let got_save = kind(check_file_unchanged_with(
                path,
                before,
                None,
                IdentityPolicy::SaveObject { expected: Some(&orig), check_identity: &mut check_identity },
                |p| File::open(p),
                |_| handle_res.clone().into_result(),
                |_| path_res.clone().into_result(),
            ));
            assert_eq!(got_save, exp_save, "{label}: save");
            if label == "identity_unsupported" {
                assert!(!check_identity, "{label}: check_identity cleared");
            }

            let got_tree = kind(check_file_unchanged_with(
                path,
                before,
                Some(held),
                IdentityPolicy::TreeExact { expected: Some(&orig_tree) },
                |p| File::open(p),
                |_| handle_res.clone().into_result(),
                |_| path_res.clone().into_result(),
            ));
            assert_eq!(got_tree, exp_tree, "{label}: tree replace");

            let got_legacy = kind(check_file_unchanged_with(
                path,
                before,
                Some(held),
                IdentityPolicy::TreeExact { expected: None },
                |p| File::open(p),
                |_| handle_res.clone().into_result(),
                |_| path_res.clone().into_result(),
            ));
            assert_eq!(got_legacy, exp_legacy, "{label}: tree replace legacy");

            let got_rollback = kind(check_file_unchanged_with(
                path,
                before,
                Some(held),
                IdentityPolicy::TreeExact { expected: Some(&orig_tree) },
                |p| File::open(p),
                |_| handle_res.clone().into_result(),
                |_| path_res.clone().into_result(),
            ));
            assert_eq!(got_rollback, exp_rollback, "{label}: rollback");
        }

        // SaveObject missing-identity and path-lookup error behavior.
        let mut check_identity = true;
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                None,
                IdentityPolicy::SaveObject { expected: None, check_identity: &mut check_identity },
                |p| File::open(p),
                |_| Ok(None),
                |_| panic!("path_identity should not be called when both sides are None"),
            )),
            CheckKind::Unchanged
        );
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                None,
                IdentityPolicy::SaveObject { expected: Some(&orig), check_identity: &mut check_identity },
                |p| File::open(p),
                |_| Ok(None),
                |_| Ok(Some(orig.clone())),
            )),
            CheckKind::Replaced
        );
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                None,
                IdentityPolicy::SaveObject { expected: None, check_identity: &mut check_identity },
                |p| File::open(p),
                |_| Ok(Some(orig.clone())),
                |_| Ok(Some(orig.clone())),
            )),
            CheckKind::Replaced
        );
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                None,
                IdentityPolicy::SaveObject { expected: Some(&orig), check_identity: &mut check_identity },
                |p| File::open(p),
                |_| Ok(Some(orig.clone())),
                |_| Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")),
            )),
            CheckKind::Io
        );
        assert!(check_identity);
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                Some(&live_held),
                IdentityPolicy::TreeExact { expected: Some(&orig_tree) },
                |p| File::open(p),
                |_| Ok(Some(orig.clone())),
                |_| Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")),
            )),
            CheckKind::Replaced
        );
        assert_eq!(
            kind(check_file_unchanged_with(
                &present_file,
                before,
                None,
                IdentityPolicy::SaveObject { expected: Some(&orig), check_identity: &mut check_identity },
                |p| File::open(p),
                |_| Ok(Some(orig.clone())),
                |_| Err(io::ErrorKind::Unsupported.into()),
            )),
            CheckKind::Unchanged
        );
        assert!(!check_identity);

        live_held.release();
        unlinked_held.release();
        let _ = fs::remove_dir_all(&dir);
    }
}
