use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::backlinks::{SplitPath, join_split, split_str_path as split_path};
use crate::backups;
use crate::i18n::{t, tf};
use crate::index_list::{self, FolderNames, has_short_extension, scan_index};
use crate::library;
use crate::linktarget::LinkTarget;
use super::*;

// ---- Unify names, unlisted notes, and index repair ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChange {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifyChange {
    pub path: PathBuf,
    pub folder: PathBuf,
    pub name: String,
    pub title: String,
    pub to: Option<String>,
    pub heading: Option<String>,
    pub entry: Option<TextChange>,
    pub front: Option<TextChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedNote {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifyPlan {
    pub folder: PathBuf,
    pub notes: Vec<UnifyChange>,
    pub skipped: Vec<SkippedNote>,
    pub unchecked: Vec<PathBuf>,
}

pub(super) fn is_skipped_dir_name(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "__pycache__" | "site-packages")
}

pub(super) fn is_numbered_form(item_name: &str, base: &str, ext: &str) -> bool {
    let lower_item = item_name.to_lowercase();
    let lower_base = base.to_lowercase();
    let lower_ext = ext.to_lowercase();
    let Some(rest) = lower_item.strip_prefix(&lower_base) else {
        return false;
    };
    let Some(mid) = rest.strip_suffix(&lower_ext) else {
        return false;
    };
    let Some(digits) = mid.strip_prefix(" (").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Deterministic key representing what a `UnifyPlan` would change (`note-names.mjs::unifyKey`).
pub fn unify_key(notes: &[UnifyChange]) -> String {
    let mut out = String::new();
    for (ix, n) in notes.iter().enumerate() {
        if ix > 0 {
            out.push('\x1e');
        }
        let parts = [
            n.path.to_string_lossy().into_owned(),
            n.to.clone().unwrap_or_default(),
            n.heading.clone().unwrap_or_default(),
            n.entry.as_ref().map(|e| e.to.as_str()).unwrap_or("").to_string(),
            n.front.as_ref().map(|f| f.to.as_str()).unwrap_or("").to_string(),
        ];
        for (j, part) in parts.iter().enumerate() {
            if j > 0 {
                out.push('\x1f');
            }
            out.push_str(&undo_escape(part));
        }
    }
    out
}

/// Plans unifying note file names, headings, index entries, and front-matter titles
/// (`desktop/files.mjs::unifyPlan`).
pub fn plan_unify(
    root: &Path,
    folder: &Path,
    deep: bool,
    only: Option<&str>,
    drafts: &HashMap<String, String>,
) -> Result<UnifyPlan, String> {
    let deep = deep && only.is_none();
    let root_folder = tree_path(root, folder)?;
    let mut folders = vec![root_folder.clone()];
    let mut i = 0usize;
    while deep && i < folders.len() && folders.len() < 2000 {
        let cur = folders[i].clone();
        i += 1;
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_skipped_dir_name(&name) {
                continue;
            }
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            if !library::link(&meta) && meta.is_dir() {
                subdirs.push((name, p));
            }
        }
        subdirs.sort_by(|a, b| library::name_order(&a.0, &b.0));
        for (_, p) in subdirs {
            if folders.len() >= 2000 {
                break;
            }
            folders.push(p);
        }
    }

    let mut notes = Vec::new();
    let mut skipped = Vec::new();
    let mut unchecked = Vec::new();
    let mut read = |path: &Path| {
        library::read_text_capped(path)
            .inspect_err(|_| push_unchecked(&mut unchecked, path))
            .ok()
    };
    for dir in folders {
        let rd = fs::read_dir(&dir).map_err(|e| folder_read_error(&dir, Some(&root_folder), &e))?;
        let mut items: Vec<(String, PathBuf, fs::Metadata)> = Vec::new();
        for entry in rd {
            let entry = entry.map_err(|e| folder_read_error(&dir, Some(&root_folder), &e))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            items.push((name, p, meta));
        }
        items.sort_by(|a, b| library::name_order(&a.0, &b.0));

        let names: Vec<&str> = items.iter().map(|(n, _, _)| n.as_str()).collect();
        let mut taken: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
        let regular_names: Vec<_> = items.iter()
            .filter(|(_, _, meta)| meta.is_file() && !library::link(meta))
            .map(|(name, _, _)| name.as_str())
            .collect();
        let entries = find_index_name(&regular_names)
            .and_then(|idx_name| read(&dir.join(idx_name)))
            .map_or(Vec::new(), |text| scan_index(&text).entries);
        let in_folder = FolderNames::new(names.iter().copied());

        let folder_len = crate::paths::strip_verbatim_prefix(&dir.to_string_lossy()).encode_utf16().count();
        for (name, file, meta) in &items {
            if library::link(meta)
                || !meta.is_file()
                || name.starts_with('.')
                || !is_note_file(name)
                || is_index_name(name)
            {
                continue;
            }
            if let Some(target_only) = only
                && name.to_lowercase() != target_only.to_lowercase()
            {
                continue;
            }
            if drafts.contains_key(&path_key(&file.to_string_lossy())) {
                skipped.push(SkippedNote { path: file.clone(), name: name.clone() });
                continue;
            }
            let Some(text) = read(file) else { continue };
            let head = leading_heading(&text);
            let entry = in_folder.entry_of(&entries, name);
            let entry_text = entry.map(|e| entries[e].title.trim().to_string());
            let title = if let Some(h) = &head {
                h.title.clone()
            } else {
                let from_entry = entry_text
                    .as_deref()
                    .map(plain_title)
                    .filter(|s| !s.is_empty());
                from_entry.unwrap_or_else(|| base_name(name).to_string())
            };
            let ext = note_extension(name).unwrap_or(".md");
            let ext_len = ext.encode_utf16().count();
            let max = 250usize
                .saturating_sub(folder_len + ext_len + 6)
                .min(120)
                .max(MIN_NAME);
            let base = {
                let b = safe_base(&title, max);
                if b.is_empty() {
                    base_name(name).to_string()
                } else {
                    b
                }
            };
            let own = name.to_lowercase();
            let plain_candidate = format!("{base}{ext}");
            let mut to = None;
            if plain_candidate.to_lowercase() != own && !is_numbered_form(name, &base, ext) {
                for n in 1..1000usize {
                    let candidate = if n == 1 {
                        plain_candidate.clone()
                    } else {
                        numbered_name(&plain_candidate, n)
                    };
                    if !taken.contains(&candidate.to_lowercase()) {
                        to = Some(candidate);
                        break;
                    }
                }
                if let Some(new_name) = &to {
                    taken.remove(&own);
                    taken.insert(new_name.to_lowercase());
                }
            }
            let front = front_title(&text);
            let change = UnifyChange {
                path: file.clone(),
                folder: dir.clone(),
                name: name.clone(),
                title: title.clone(),
                to,
                heading: head.is_none().then(|| title.clone()),
                entry: entry_text
                    .filter(|et| et != &title)
                    .map(|from| TextChange { from, to: title.clone() }),
                front: front
                    .filter(|f| f.value != title)
                    .map(|f| TextChange { from: f.value, to: title.clone() }),
            };
            if change.to.is_some()
                || change.heading.is_some()
                || change.entry.is_some()
                || change.front.is_some()
            {
                notes.push(change);
            }
        }
    }

    Ok(UnifyPlan { folder: root_folder, notes, skipped, unchecked })
}

/// Applies `plan_unify` in one undoable batch (`desktop/files.mjs::unifyNames` + `note-moves.mjs`).
/// Returns the outcome and the number of notes in the plan, including failed writes.
pub fn execute_unify_with_undo(
    root: &Path,
    folder: &Path,
    deep: bool,
    only: Option<&str>,
    expect_key: Option<&str>,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
) -> Result<(OpOutcome, usize), BatchError> {
    execute_unify_with_undo_hook(
        root,
        folder,
        deep,
        only,
        expect_key,
        drafts,
        backups,
        last_move_path,
        |_, _| {},
        || {},
    )
}

pub(super) fn execute_unify_with_undo_hook(
    root: &Path,
    folder: &Path,
    deep: bool,
    only: Option<&str>,
    expect_key: Option<&str>,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
    before_write: impl FnMut(usize, &Path),
    mut after_writes_hook: impl FnMut(),
) -> Result<(OpOutcome, usize), BatchError> {
    let _lock = lock_tree_writes();
    let plan = plan_unify(root, folder, deep, only, drafts)?;
    if let Some(expected) = expect_key
        && unify_key(&plan.notes) != expected
    {
        return Err(t("文件夹在检查后有变化，请重新统一名字").into());
    }
    let changed_notes = plan.notes.len();
    if changed_notes == 0 {
        return Ok((
            OpOutcome {
                rename: None,
                target_path: plan.folder,
                case_twins: CaseTwins::read::<&Path>([]),
                moves: Vec::new(),
                rewritten_paths: Vec::new(),
                rewritten_count: 0,
                draft_patches: Vec::new(),
                disk_rewrites: Vec::new(),
                undo: None,
                notices: Vec::new(),
                failed: Vec::new(),
                unchecked: unchecked_names(root, &plan.unchecked),
            },
            0,
        ));
    }

    let all_notes = collect_all_notes(root);

    let planned_moves: Vec<(PathBuf, PathBuf)> = plan
        .notes
        .iter()
        .filter_map(|c| c.to.as_ref().map(|to| (c.path.clone(), c.folder.join(to))))
        .collect();
    let moves_str: Vec<(String, String)> = planned_moves
        .iter()
        .map(|(f, t)| (f.to_string_lossy().into_owned(), t.to_string_lossy().into_owned()))
        .collect();

    let twins = CaseTwins::read_present(planned_moves.iter().map(|(from, _)| from));

    let mut folder_order: Vec<PathBuf> = Vec::new();
    let mut by_folder: HashMap<PathBuf, Vec<&UnifyChange>> = HashMap::new();
    for change in &plan.notes {
        if change.to.is_none() && change.entry.is_none() {
            continue;
        }
        if !by_folder.contains_key(&change.folder) {
            folder_order.push(change.folder.clone());
        }
        by_folder.entry(change.folder.clone()).or_default().push(change);
    }

    let mut draft_map: HashMap<String, (PathBuf, String, String)> = HashMap::new();
    let mut disk_writes: Vec<PreparedDiskWrite> = Vec::new();
    let mut unchecked = plan.unchecked;
    for change in &plan.notes {
        if change.heading.is_none() && change.front.is_none() {
            continue;
        }
        let now_path = match &change.to {
            Some(to) => change.folder.join(to),
            None => change.path.clone(),
        };
        let heading = change.heading.clone();
        let title = change.title.clone();
        let has_heading = change.heading.is_some();
        upsert_prepared_disk_write(
            &mut disk_writes,
            &change.path,
            now_path,
            None,
            false,
            &mut unchecked,
            |t| set_note_name(t, heading.as_deref(), Some(&title), has_heading),
        )?;
    }

    let mut listings = Listings::default();
    for dir in &folder_order {
        let Some(idx_path) = find_index_in(&mut listings, dir) else { continue };
        let changes = &by_folder[dir];
        let in_folder = listings.folder_names(dir, Some(root))?;
        let apply_ops = |text: &str| -> Option<String> {
            let mut cur = text.to_string();
            for change in changes {
                let next = if let Some(to) = &change.to {
                    rename_in_index(&cur, dir, &change.name, to, &twins, Some(&change.title))
                } else {
                    let scan = scan_index(&cur);
                    in_folder
                        .entry_of(&scan.entries, &change.name)
                        .and_then(|entry| scan.retitle(entry, &change.title))
                        .map(|edit| edit.text)
                };
                if let Some(next) = next {
                    cur = next;
                }
            }
            (cur != text).then_some(cur)
        };
        let idx_key = path_key(&idx_path.to_string_lossy());
        if let Some(dtext) = drafts.get(&idx_key) {
            if let Some(next) = apply_ops(dtext) {
                draft_map.insert(idx_key, (idx_path, dtext.clone(), next));
            }
        } else {
            upsert_prepared_disk_write(
                &mut disk_writes,
                &idx_path,
                idx_path.clone(),
                None,
                false,
                &mut unchecked,
                apply_ops,
            )?;
        }
    }

    if !moves_str.is_empty() {
        prepare_move_link_rewrites(all_notes, &moves_str, &twins, drafts, &mut draft_map, &mut disk_writes, &mut unchecked)?;
    }
    let unchecked = unchecked_names(root, &unchecked);

    let draft_patches = finalize_draft_patches(draft_map);
    validate_rewrites(&disk_writes, &draft_patches)?;
    prepare_backups(backups)?;

    let mut draft_undos = build_draft_undos(Some(root), &draft_patches, &planned_moves, backups)?;
    let (planned_backups, pre_writes) = prepare_backups_for_writes(&disk_writes, backups);
    let pre_move_ids: Vec<Option<FileIdentity>> = planned_moves.iter().map(|(s, _)| path_identity(s)).collect();
    let pre_undo = (!planned_moves.is_empty() || !pre_writes.is_empty() || !draft_undos.is_empty())
        .then(|| UndoBatch {
            kind: UndoKind::Unify { name: file_label(&plan.folder) },
            moves: planned_moves.clone(),
            move_ids: pre_move_ids.clone(),
            writes: pre_writes,
            draft_undos: draft_undos.clone(),
            links: true,
            anchors: Vec::new(),
            earlier: None,
        });
    let prev_last_move = UndoBatch::save_ahead(last_move_path, pre_undo.as_ref())?;

    let partial_undo = |moves, move_ids, writes| UndoBatch {
        kind: UndoKind::Unify { name: file_label(&plan.folder) },
        moves,
        move_ids,
        writes,
        // Draft patches are applied only once the operation succeeds.
        draft_undos: Vec::new(),
        links: true,
        anchors: Vec::new(),
        earlier: None,
    };
    relocate_batch_or_rollback(
        &planned_moves, &pre_move_ids, last_move_path, prev_last_move.clone(), partial_undo, |_| {},
    )?;
    let moves = planned_moves;

    let applied = match apply_prepared_disk_writes(Some(root), &disk_writes, planned_backups, true, 0, before_write) {
        Ok(applied) => applied,
        Err(mut drift) => {
            let remaining = roll_back_moves(&moves, &pre_move_ids, &mut drift);
            return Err(drift_error(drift, remaining, last_move_path, prev_last_move, partial_undo));
        }
    };
    after_writes_hook();

    refresh_draft_undo_ids(&mut draft_undos);
    let move_ids = moves.iter().map(|(_, to)| path_identity(to)).collect();
    let undo = (!moves.is_empty() || !applied.writes.is_empty() || !draft_undos.is_empty()).then(|| {
        UndoBatch {
            kind: UndoKind::Unify { name: file_label(&plan.folder) },
            moves: moves.clone(),
            move_ids,
            writes: applied.writes,
            draft_undos,
            links: true,
            anchors: Vec::new(),
            earlier: None,
        }
    });
    let notices = keep_last_move(last_move_path, pre_undo.is_some(), undo.as_ref(), prev_last_move);

    Ok((
        OpOutcome {
            rename: None,
            target_path: plan.folder,
            case_twins: twins,
            moves,
            rewritten_paths: applied.rewritten_paths,
            rewritten_count: applied.link_count + applied.other_count,
            draft_patches,
            disk_rewrites: applied.disk_rewrites,
            undo,
            notices,
            failed: applied.failed,
            unchecked,
        },
        changed_notes,
    ))
}

fn resolve_index_link_target(link: &LinkTarget, index_file: &str) -> Option<String> {
    link.split(&split_path(index_file)).map(|sp| join_split(&sp))
}

/// Markdown notes in `folder` not listed in its index (`desktop/note-repair.mjs`).
pub fn unlisted_notes(folder: &Path, index_text: &str) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || is_index_name(&name) || !is_markdown_path(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        if library::link(&meta) || !meta.is_file() {
            continue;
        }
        names.push(name);
    }
    names.sort_by(|a, b| library::name_order(a, b));
    let in_folder = FolderNames::new(names.iter().map(String::as_str));
    let entries = scan_index(index_text).entries;
    let listed: HashSet<usize> = entries.iter().filter_map(|e| in_folder.find(e.name.as_deref()?)).collect();
    (0..names.len()).filter(|i| !listed.contains(i)).map(|i| folder.join(&names[i])).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckableEntry {
    pub line: usize,
    pub title: String,
    pub href: String,
    pub name: Option<String>,
    pub target: String,
}

/// Entries in a folder index that can be missing (`desktop/folder-index.mjs::checkableEntries`),
/// of those spelled alike the first.
pub fn checkable_entries(text: &str, index_file: &str) -> Vec<CheckableEntry> {
    checkable_in(&scan_index(text), index_file)
}

fn checkable_in(scan: &index_list::IndexScan, index_file: &str) -> Vec<CheckableEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in &scan.entries {
        let is_folder = index_list::folder_entry(&entry.href, |_| false);
        let Some(target) = resolve_index_link_target(&entry.address.target, index_file) else {
            continue;
        };
        let kept = if let Some(ref child) = entry.name {
            is_markdown_path(child) || is_folder || !has_short_extension(child)
        } else {
            is_markdown_path(&target)
        };
        if !kept || !seen.insert(target.clone()) {
            continue;
        }
        out.push(CheckableEntry {
            line: entry.line,
            title: entry.title.clone(),
            href: entry.href.clone(),
            name: entry.name.clone(),
            target,
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingIndexEntry {
    pub line: usize,
    pub title: String,
    pub href: String,
    pub name: String,
    pub target: PathBuf,
}

/// The `checkable_entries` of `folder`'s index, each with the three-way match
/// outcome and path it checked (`real` for `One`, `spelled` for `None` or
/// `Ambiguous`). Missing entries are deduplicated by their parent folder's
/// identity on disk (or normalized Windows drive path) and exact last name;
/// ambiguous matches are never folded into missing.
pub(crate) fn checked_targets_in(
    folders: &mut Listings,
    folder: &Path,
    index_file: &Path,
    scan: &index_list::IndexScan,
) -> Vec<(CheckableEntry, crate::index_list::FolderMatch<PathBuf>, PathBuf)> {
    let mut seen_present: HashSet<String> = HashSet::new();
    let mut seen_missing: Vec<(SplitPath, String)> = Vec::new();
    let mut out = Vec::new();
    for item in checkable_in(scan, &index_file.to_string_lossy()) {
        let spelled = match &item.name {
            Some(name) => folder.join(name),
            None => index_target_path(&item.target),
        };
        match library::resolve_path_on_disk_in(folders, None, &spelled) {
            crate::index_list::FolderMatch::One(real) => {
                if seen_present.insert(library::exact_path_key(&real)) {
                    out.push((item, crate::index_list::FolderMatch::One(real.clone()), real));
                }
            }
            crate::index_list::FolderMatch::Ambiguous => {
                out.push((item, crate::index_list::FolderMatch::Ambiguous, spelled));
            }
            crate::index_list::FolderMatch::Unreadable => {
                out.push((item, crate::index_list::FolderMatch::Unreadable, spelled));
            }
            crate::index_list::FolderMatch::None => {
                let sp = split_path(&spelled.to_string_lossy());
                let name = sp.parts.last().cloned().unwrap_or_default();
                let parent_sp = index_text::parent_split(&sp);
                let dup = seen_missing.iter().any(|(other_parent, other_name)| {
                    other_name == &name
                        && index_text::same_missing_parent(folders, &parent_sp, other_parent)
                });
                if !dup {
                    seen_missing.push((parent_sp, name));
                    out.push((item, crate::index_list::FolderMatch::None, spelled));
                }
            }
        }
    }
    out
}

/// Index entries whose note or folder does not exist on disk (`desktop/files.mjs::missingEntries`).
/// Entries whose match is ambiguous are never reported as missing.
pub fn missing_index_entries(folder: &Path, index_file: &Path, text: &str) -> Vec<MissingIndexEntry> {
    checked_targets_in(&mut Listings::default(), folder, index_file, &scan_index(text))
        .into_iter()
        .filter(|(_, outcome, target)| {
            matches!(outcome, crate::index_list::FolderMatch::None) && !library::index_link_present(target)
        })
        .map(|(item, _, target)| MissingIndexEntry {
            line: item.line,
            title: item.title,
            href: item.href,
            name: item.name.unwrap_or_else(|| file_label(&target)),
            target,
        })
        .collect()
}

pub(crate) fn index_target_path(target: &str) -> PathBuf {
    // Verbatim Windows paths do not accept the slashes used by link resolution.
    if cfg!(windows) {
        PathBuf::from(target.replace('/', "\\"))
    } else {
        PathBuf::from(target)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexRepairReason {
    SameName,
    Unlisted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRepairCandidate {
    pub path: PathBuf,
    pub name: String,
    pub rel: String,
    pub reason: IndexRepairReason,
}

/// Candidates for repairing a missing index entry (`desktop/note-repair.mjs::candidates`).
pub fn index_repair_candidates(
    root: &Path,
    index_file: &Path,
    index_text: &str,
    missing_target: &Path,
) -> Vec<IndexRepairCandidate> {
    let mut out: Vec<IndexRepairCandidate> = Vec::new();
    let target_key = path_key(&missing_target.to_string_lossy());
    let mut add = |p: PathBuf, reason: IndexRepairReason| {
        let k = path_key(&p.to_string_lossy());
        if k == target_key || out.iter().any(|c| path_key(&c.path.to_string_lossy()) == k) {
            return;
        }
        let name = file_label(&p);
        let Some(rel) = crate::backlinks::link_picker_rel(index_file, &p).filter(|r| !r.is_empty()) else {
            return;
        };
        out.push(IndexRepairCandidate { path: p, name, rel, reason });
    };

    let wanted = file_label(missing_target).to_lowercase();
    if is_markdown_path(&wanted) {
        let mut same: Vec<PathBuf> = collect_all_notes(root)
            .into_iter()
            .filter(|p| file_label(p).to_lowercase() == wanted)
            .collect();
        same.sort();
        for p in same.into_iter().take(20) {
            add(p, IndexRepairReason::SameName);
        }
    }
    if let Some(folder) = index_file.parent() {
        for p in unlisted_notes(folder, index_text) {
            add(p, IndexRepairReason::Unlisted);
        }
    }
    out.truncate(30);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexRepairAction {
    Relocate(PathBuf),
    Remove,
    Create,
}

fn tree_path_in_roots(roots: &[PathBuf], path: &Path) -> Result<PathBuf, String> {
    let mut last_err = t("文件位于所选文件夹之外").to_string();
    for root in roots {
        let res = library::relative_to_root(root, path)
            .map_err(|_| t("文件位于所选文件夹之外").to_string())
            .and_then(|rel| library::resolve(root, &rel).map_err(|e| e.to_string()));
        match res {
            Ok(resolved) => return Ok(resolved),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

pub(super) fn relocate_index_text(
    text: &str,
    index_file: &Path,
    target_str: &str,
    to: &Path,
) -> Option<String> {
    let idx_s = index_file.to_string_lossy();
    let to_s = to.to_string_lossy();
    let idx_dir = path_key(&join_split(&dir_of(&idx_s)));
    let in_folder = path_key(&join_split(&dir_of(&to_s))) == idx_dir
        && path_key(&join_split(&dir_of(target_str))) == idx_dir;
    // The entry names a file that is gone, whatever stands beside it; one that
    // is spelled otherwise names another.
    let (note, missing) = (split_path(&idx_s), split_path(target_str));
    let twins = scan_index(text)
        .entries
        .iter()
        .filter_map(|entry| entry.address.target.split(&note))
        .filter(|to| *to != missing)
        .fold(CaseTwins::read([target_str]), |twins, to| {
            let path = PathBuf::from(join_split(&to));
            match (path.parent(), to.parts.last()) {
                (Some(folder), Some(name)) => twins.with(folder, name),
                _ => twins,
            }
        });
    if let Some(folder) = index_file.parent().filter(|_| in_folder) {
        let from_name = split_path(target_str).parts.pop().unwrap_or_default();
        let to_name = split_path(&to_s).parts.pop().unwrap_or_default();
        rename_in_index(text, folder, &from_name, &to_name, &twins, None)
    } else {
        let moves = vec![(target_str.to_string(), to_s.into_owned())];
        let res = rewrite_links(text, &idx_s, &idx_s, &moves, &twins, &[]);
        (res.count > 0 && res.text != text).then_some(res.text)
    }
}

/// Applies one repair action to a missing entry in `index_file` (`desktop/note-repair.mjs::apply`).
pub fn apply_index_repair(
    roots: &[PathBuf],
    index_file: &Path,
    href: &str,
    action: &IndexRepairAction,
    drafts: &HashMap<String, String>,
    backups: &Path,
    last_move_path: Option<&Path>,
) -> Result<(OpOutcome, String), String> {
    let _lock = lock_tree_writes();
    tree_path_in_roots(roots, index_file)?;
    let idx_str = index_file.to_string_lossy().into_owned();
    let target_str = resolve_index_link_target(&LinkTarget::written(href), &idx_str).ok_or_else(|| t("无效链接"))?;
    let target_path = index_target_path(&target_str);
    let target_name = file_label(&target_path);

    if matches!(action, IndexRepairAction::Create) {
        let parent = target_path.parent().ok_or_else(|| t("无效路径"))?;
        if !is_markdown_path(&target_name)
            || tree_path_in_roots(roots, parent).is_err()
            || target_name.starts_with('.')
        {
            return Err(t("只能在笔记库中新建笔记").to_string());
        }
        let body = format!("# {}\n", base_name(&target_name));
        let created_id = create_file_atomic_no_replace_with_id_locked(&target_path, body.as_bytes())
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    t("所在的文件夹不存在").to_string()
                } else if e.kind() == std::io::ErrorKind::AlreadyExists {
                    t("已有同名的文件或文件夹").to_string()
                } else {
                    e.to_string()
                }
            })?;
        let msg = tf!("已新建“{target_name}”", target_name => target_name);
        let undo = UndoBatch {
            kind: UndoKind::RepairCreate {
                name: file_label(index_file),
                to: target_name,
                path: target_path.clone(),
                after: backups::sha256_hex(body.as_bytes()),
                created_id: Some(created_id),
            },
            moves: Vec::new(),
            move_ids: Vec::new(),
            writes: Vec::new(),
            draft_undos: Vec::new(),
            links: false,
            anchors: Vec::new(),
            earlier: None,
        };
        if let Some(lmp) = last_move_path {
            let _ = undo.save_locked(lmp);
        }
        return Ok((
            OpOutcome {
                rename: None,
                target_path,
                case_twins: CaseTwins::read::<&Path>([]),
                moves: Vec::new(),
                rewritten_paths: Vec::new(),
                rewritten_count: 0,
                draft_patches: Vec::new(),
                disk_rewrites: Vec::new(),
                undo: Some(undo),
                notices: Vec::new(),
                failed: Vec::new(),
                unchecked: Vec::new(),
            },
            msg,
        ));
    }

    let (message, change): (String, Box<dyn Fn(&str) -> Option<String>>) = match action {
        IndexRepairAction::Relocate(to) => {
            if tree_path_in_roots(roots, to).is_err() {
                return Err(t("目标不在笔记库中，或已不存在").to_string());
            }
            let to_name = file_label(to);
            let msg = tf!("链接已改为指向“{to_name}”", to_name => to_name);
            let idx_p = index_file.to_path_buf();
            let tgt_s = target_str.clone();
            let to_p = to.clone();
            (
                msg,
                Box::new(move |text| relocate_index_text(text, &idx_p, &tgt_s, &to_p)),
            )
        }
        IndexRepairAction::Remove => {
            let idx_s = idx_str.clone();
            let tgt = target_str.clone();
            let msg = tf!("已移除指向“{target_name}”的链接", target_name => target_name);
            (msg, Box::new(move |text| remove_entries_to(text, &idx_s, &tgt)))
        }
        IndexRepairAction::Create => unreachable!(),
    };

    let idx_key = path_key(&idx_str);
    if let Some(dtext) = drafts.get(&idx_key) {
        let draft_patches = change(dtext)
            .map(|text| vec![DraftPatch::from_texts(index_file.to_path_buf(), dtext.clone(), text)])
            .unwrap_or_default();
        return Ok((
            OpOutcome {
                rename: None,
                target_path: index_file.to_path_buf(),
                case_twins: CaseTwins::read::<&Path>([]),
                moves: Vec::new(),
                rewritten_paths: Vec::new(),
                rewritten_count: 0,
                draft_patches,
                disk_rewrites: Vec::new(),
                undo: None,
                notices: Vec::new(),
                failed: Vec::new(),
                unchecked: Vec::new(),
            },
            message,
        ));
    }

    prepare_backups(backups)?;
    let write = rewrite_file_with(index_file, backups, change)?;
    let (rewritten_paths, rewritten_count, disk_rewrites, undo) = match write {
        Some((rec, before_b, after_b)) => {
            let mut rewrites = Vec::new();
            if let (Ok(bs), Ok(as_)) = (library::decode_note_bytes(before_b), library::decode_note_bytes(after_b)) {
                rewrites.push((index_file.to_path_buf(), bs, as_));
            }
            (
                vec![index_file.to_path_buf()],
                1,
                rewrites,
                Some(UndoBatch::repair(index_file, &target_path, rec)),
            )
        }
        None => (Vec::new(), 0, Vec::new(), None),
    };
    if let (Some(lmp), Some(u)) = (last_move_path, &undo) {
        let _ = u.save_locked(lmp);
    }
    Ok((
        OpOutcome {
            rename: None,
            target_path: index_file.to_path_buf(),
            case_twins: CaseTwins::read::<&Path>([]),
            moves: Vec::new(),
            rewritten_paths,
            rewritten_count,
            draft_patches: Vec::new(),
            disk_rewrites,
            undo,
            notices: Vec::new(),
            failed: Vec::new(),
            unchecked: Vec::new(),
        },
        message,
    ))
}
