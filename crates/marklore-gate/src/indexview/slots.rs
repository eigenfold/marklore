use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{Context, ListOffset, Pixels, px};
use marklore_core::index_list::{self, IndexListEntry, IndexScan};
use marklore_core::{Block, RawKind, treeops};

use crate::ctxmenu::{ListEdge, ListStep};
use crate::editor::{Editor, OpenDisposition};
use crate::indexrow::{
    self, Disclosure, HierarchyList, HierarchyRow, HorizontalStep, RowRole, VerticalStep,
};
use crate::settings::IndexExcerptMode;
use crate::shell_style::{index_page as ix_css, sidebar, space};
use super::*;

/// The id of the row of the page's own entry in this line.
pub(super) fn own_row_id(line: usize) -> String {
    format!("own:{line}")
}

/// The id of the row of a child of the page's folder that no entry stands for.
pub(super) fn unlisted_row_id(name: &str) -> String {
    format!("unlisted:{name}")
}

fn project_index_rows(slots: &[IndexSlot]) -> Vec<HierarchyRow> {
    let mut unlisted_hdr = None;
    slots
        .iter()
        .enumerate()
        .map(|(ix, slot)| match slot {
            IndexSlot::Loading => {
                unlisted_hdr = None;
                HierarchyRow::meta("", "loading", 0, RowRole::Passive)
            }
            IndexSlot::Empty(m) => {
                unlisted_hdr = None;
                HierarchyRow::meta("", format!("empty:{m}"), 0, RowRole::Passive)
            }
            IndexSlot::Prose { block_ix, .. } => {
                unlisted_hdr = None;
                HierarchyRow::meta("", format!("prose:{block_ix}"), 0, RowRole::Prose { block_ix: *block_ix })
            }
            IndexSlot::RunHeader { run_idx, show_add, .. } => {
                unlisted_hdr = None;
                HierarchyRow::meta(
                    run_header_focus_id(*run_idx),
                    // Not its count or fold button: a key that changes with a fold below takes
                    // every row down to that fold, and the scroll place with them.
                    format!("run-hdr:{run_idx}:{show_add}"),
                    0,
                    RowRole::Header { navigable: *show_add },
                )
            }
            IndexSlot::Entry(r) => {
                unlisted_hdr = None;
                HierarchyRow::node(
                    r.ix_id.clone(),
                    format!("entry:{}", r.ix_id),
                    r.level.saturating_sub(1),
                    Disclosure::from_state(r.expandable, r.closed),
                    Some(r.fold_key.clone()),
                    RowRole::Item,
                )
            }
            IndexSlot::NewPageRow { level, .. } => {
                HierarchyRow::meta("", format!("new:{level}"), level.saturating_sub(1), RowRole::InlineInput)
            }
            IndexSlot::RunFooter { run_idx, is_edit, .. } => {
                unlisted_hdr = None;
                HierarchyRow::meta("", format!("run-ftr:{run_idx}:{is_edit}"), 0, RowRole::Passive)
            }
            IndexSlot::UnlistedHeader { open, .. } => {
                unlisted_hdr = (*open).then_some(ix);
                HierarchyRow::node(
                    "unlisted:header",
                    "unlisted-hdr",
                    0,
                    if *open { Disclosure::Open } else { Disclosure::Closed },
                    None,
                    RowRole::Group,
                )
            }
            IndexSlot::UnlistedItem { child, .. } => HierarchyRow::meta(
                unlisted_row_id(&child.name),
                unlisted_row_id(&child.name),
                0,
                RowRole::Item,
            )
            .with_parent(unlisted_hdr),
        })
        .collect()
}

pub(super) fn project_index_hierarchy(slots: &[IndexSlot]) -> HierarchyList {
    HierarchyList::from_rows(project_index_rows(slots))
}

fn stamp_slot_ancestor_rails(slots: &mut [IndexSlot]) {
    let h = project_index_hierarchy(slots);
    for (i, slot) in slots.iter_mut().enumerate() {
        match slot {
            IndexSlot::Entry(r) => r.ancestor_rails = h.ancestor_rails(i),
            IndexSlot::NewPageRow { ancestor_rails, .. } => *ancestor_rails = h.ancestor_rails(i),
            _ => {}
        }
    }
}

pub(super) fn live_hierarchy(ix: &IndexViewState) -> Cow<'_, HierarchyList> {
    if ix.hierarchy.len() == ix.slots.len() {
        Cow::Borrowed(&ix.hierarchy)
    } else {
        Cow::Owned(project_index_hierarchy(&ix.slots))
    }
}

fn scan_run_entry_ordinals(scan: &IndexScan) -> Vec<(usize, usize)> {
    fn walk(scan: &IndexScan, ei: usize, run_i: usize, ord: &mut usize, out: &mut [(usize, usize)]) {
        out[ei] = (run_i, *ord);
        *ord += 1;
        for &ch in &scan.entries[ei].children {
            walk(scan, ch, run_i, ord, out);
        }
    }
    let mut out = vec![(0, 0); scan.entries.len()];
    for (run_i, run) in scan.runs.iter().enumerate() {
        let mut ord = 0usize;
        for &r in &run.roots {
            walk(scan, r, run_i, &mut ord, &mut out);
        }
    }
    out
}

#[derive(Clone)]
pub(super) struct ResolvedSub {
    pub(super) items: Option<Vec<FolderChild>>,
    pub(super) scan: Option<IndexScan>,
    pub(super) roots: Vec<usize>,
}

pub(super) fn resolve_subfolder(
    sub: &SubfolderInfo,
    live_text: Option<String>,
) -> Option<ResolvedSub> {
    if sub.status != LoadStatus::Ready {
        return None;
    }
    if sub.index_path.is_some() {
        if let Some(txt) = live_text.or_else(|| sub.index_text.clone()) {
            let scan = index_list::scan_index(&txt);
            let roots = scan
                .runs
                .iter()
                .flat_map(|r| r.roots.iter().copied())
                .collect();
            return Some(ResolvedSub {
                items: None,
                scan: Some(scan),
                roots,
            });
        }
    }
    let items: Vec<FolderChild> = sub
        .items
        .iter()
        .filter(|c| !treeops::is_index_name(&c.name))
        .cloned()
        .collect();
    Some(ResolvedSub {
        items: Some(items),
        scan: None,
        roots: Vec::new(),
    })
}

impl ResolvedSub {
    /// What `leave_out` moves up beside the folders `listed` already.
    fn moved_up(
        &self,
        folder: &Path,
        sub_info: Option<&SubfolderInfo>,
        root_info: Option<&FolderInfo>,
        listed: &HashSet<String>,
    ) -> HashSet<String> {
        let Some(scan) = &self.scan else { return HashSet::new() };
        let target = |k: usize| entry_target(folder, &scan.entries[k], sub_info, root_info);
        let children = |k: usize| scan.entries[k].children.clone();
        indexrow::moved_up_targets(&self.roots, listed, &target, &children)
    }

    /// Drops what the entry of this `folder` has nested under it already (`listed`), and
    /// gives how many rows are left, at every depth.
    pub(super) fn leave_out(
        &mut self,
        folder: &Path,
        sub_info: Option<&SubfolderInfo>,
        root_info: Option<&FolderInfo>,
        listed: &HashSet<String>,
    ) -> usize {
        if let Some(scan) = &self.scan {
            let target = |k: usize| entry_target(folder, &scan.entries[k], sub_info, root_info);
            let children = |k: usize| scan.entries[k].children.clone();
            self.roots = indexrow::rows_not_listed(&self.roots, listed, &target, &children);
            indexrow::count_not_listed(&self.roots, listed, &target, &children)
        } else if let Some(items) = &mut self.items {
            items.retain(|c| !listed.contains(&marklore_core::library::exact_path_key(&c.path)));
            items.len()
        } else {
            0
        }
    }
}

/// The file or folder an entry of the index in `owner_folder` stands for,
/// using the on-disk spelling resolved by the listing or status check.
pub(super) fn entry_target(
    owner_folder: &Path,
    entry: &IndexListEntry,
    sub_info: Option<&SubfolderInfo>,
    root_info: Option<&FolderInfo>,
) -> Option<String> {
    if let Some(child) = match sub_info {
        Some(sub) => sub.child(entry.name.as_deref()),
        None => root_info.and_then(|inf| inf.child(entry.name.as_deref())),
    } {
        return Some(marklore_core::library::exact_path_key(&child.path));
    }
    if let Some(inf) = root_info {
        let s_key = status_check_key(owner_folder, &entry.href);
        if let Some(real) = inf.resolved_targets.get(&s_key) {
            let path = if explicit_folder_index_name(&entry.href).is_some() {
                real.parent().unwrap_or(real.as_path())
            } else {
                real.as_path()
            };
            return Some(marklore_core::library::exact_path_key(path));
        }
    }
    if let Some(name) = &entry.name {
        return Some(marklore_core::library::exact_path_key(&owner_folder.join(name)));
    }
    linked_path(owner_folder, entry)
        .as_deref()
        .map(marklore_core::library::exact_path_key)
}

/// Where the link of an entry of the index in `owner_folder` leads.
fn linked_path(owner_folder: &Path, entry: &IndexListEntry) -> Option<PathBuf> {
    let path = resolve_relative_target(owner_folder, &entry.address.target)?;
    // A link to a folder's index is a link to the folder.
    if explicit_folder_index_name(&entry.href).is_some() {
        path.parent().map(Path::to_path_buf)
    } else {
        Some(path)
    }
}

/// The folder an entry links deeper than a direct child: no list of `owner_folder` has it.
fn deeper_folder(
    owner_folder: &Path,
    entry: &IndexListEntry,
    linked: &LinkedFolder,
    resolved: Option<&Path>,
) -> Option<FolderChild> {
    let path = match resolved {
        Some(real) => {
            if explicit_folder_index_name(&entry.href).is_some() {
                real.parent()?.to_path_buf()
            } else {
                real.to_path_buf()
            }
        }
        None => linked_path(owner_folder, entry)?,
    };
    let path_key = marklore_core::library::exact_path_key(&path);
    let owner_key = marklore_core::library::exact_path_key(owner_folder);
    if entry.name.is_some() || !is_same_or_under(&path_key, &owner_key) {
        return None;
    }
    Some(FolderChild {
        name: path.file_name()?.to_string_lossy().into_owned(),
        path,
        directory: true,
        title: None,
        heading: None,
        excerpt: None,
        page_count: linked.page_count,
    })
}

/// The number a row shows closed, and whether its folder is known to be empty. `nested`: the
/// pages listed under the row itself; `own`: those its folder adds to them, once it is read;
/// `listed`: what the page lists above the folder's contents.
pub(super) fn subfolder_count_and_empty(
    nested: usize,
    own: Option<usize>,
    sub_is_stale: bool,
    child: Option<&FolderChild>,
    listed: &HashSet<String>,
) -> (usize, bool) {
    let folder = child
        .map(|c| marklore_core::library::exact_path_key(&c.path))
        .unwrap_or_default();
    let count = indexrow::closed_count(
        nested,
        own.filter(|_| !sub_is_stale),
        child.and_then(|c| c.page_count),
        &folder,
        listed,
    );
    (count, own == Some(0) && !sub_is_stale)
}

pub(super) fn rebuild_index_slots(this_ed: &mut Editor, is_edit: bool, cx: &mut Context<Editor>) {
    let mut to_load_subfolders: Vec<PathBuf> = Vec::new();
    let mut status_requests: Vec<(String, PathBuf, bool)> = Vec::new();
    let mut excerpt_requests: Vec<ExcerptRequest> = Vec::new();
    let mut seeded_excerpts: Vec<(String, PathBuf, String, String)> = Vec::new();
    let layout = this_ed.index_layout();

    // Snapshot subfolder live texts if open in tabs.
    let mut sub_live_texts: HashMap<String, String> = HashMap::new();
    if let Some(ix) = &this_ed.index_view {
        for sub in ix.subfolders.values() {
            if let Some(idx_p) = &sub.index_path {
                if let Some((txt, _)) = load::read_open_note_full(this_ed, idx_p, cx) {
                    sub_live_texts.insert(marklore_core::backlinks::path_key(&sub.folder_path), txt);
                }
            }
        }
    }

    let focus_line_target = this_ed
        .index_view
        .as_mut()
        .and_then(|ix| ix.focus_line_after.take());
    let mut pending_focus_ix_id: Option<String> = None;

    let owner = cx.entity_id();
    let animating_sections = if this_ed.modes.is_read() {
        crate::motion::fold_animating_sections(owner)
    } else {
        HashSet::new()
    };
    let mut expanding_section_clips: HashMap<String, Vec<IndexSlot>> = HashMap::new();

    let (mut new_slots, pending_cold_load) = {
        let Some(ix) = &this_ed.index_view else { return };
        let scan = &ix.scan;
        let info = ix.folder.as_ref();
        let pending_cold_load =
            info.is_some_and(|f| f.status == LoadStatus::Loading && !f.has_presented);
        let folder_ready = info.is_some_and(|f| f.status == LoadStatus::Ready);
        let is_generated = ix.generated_folder.is_some();
        let owner_root = ix
            .generated_folder
            .clone()
            .or_else(|| info.map(|f| f.folder_path.clone()))
            .unwrap_or_else(|| this_ed.file.parent().map(Path::to_path_buf).unwrap_or_default());
        let folded = &this_ed.modes.folds.folded;

        struct BuildCtx<'a> {
            info: Option<&'a FolderInfo>,
            subfolders: &'a HashMap<String, SubfolderInfo>,
            sub_live_texts: &'a HashMap<String, String>,
            folded: &'a HashSet<String>,
            root_entry_count: usize,
            can_unify: bool,
            new_page_parent: Option<&'a str>,
            scan_run_ords: &'a [(usize, usize)],
            to_load_subfolders: &'a mut Vec<PathBuf>,
            status_requests: &'a mut Vec<(String, PathBuf, bool)>,
            excerpt_requests: &'a mut Vec<ExcerptRequest>,
            seeded_excerpts: &'a mut Vec<(String, PathBuf, String, String)>,
            focus_line_target: Option<usize>,
            pending_focus_ix_id: &'a mut Option<String>,
            out: Vec<IndexSlot>,
        }

        /// `listed`: what the page lists above this index already; `above`: also what the rows
        /// above this one in the index lead to, which the folders under them leave out.
        #[allow(clippy::too_many_arguments)]
        fn emit_scan_entry(
            ctx: &mut BuildCtx<'_>,
            sub_scan: &IndexScan,
            i: usize,
            block_ix: Option<usize>,
            run_idx: Option<usize>,
            level: usize,
            scope: &str,
            nested: bool,
            owner_folder: &Path,
            sub_info: Option<&SubfolderInfo>,
            first_top_in_run: bool,
            ancestors_paths: &HashSet<String>,
            listed: &HashSet<String>,
            above: &HashSet<String>,
        ) {
            let entry = &sub_scan.entries[i];
            let is_local = entry.address.target.place == Place::Relative;
            let explicit_idx = explicit_folder_index_name(&entry.href);
            let s_key = status_check_key(owner_folder, &entry.href);
            let resolved_target = ctx.info.and_then(|inf| inf.resolved_targets.get(&s_key)).map(PathBuf::as_path);
            if is_local && (explicit_idx.is_some() || entry.name.is_none()) {
                let already_checking = ctx.info.is_some_and(|inf| inf.checking.contains(&s_key));
                if !already_checking && let Some(resolved) = resolve_relative_target(owner_folder, &entry.address.target) {
                    let fname = resolved
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    if explicit_idx.is_some() || !index_list::is_attachment(fname) {
                        ctx.status_requests.push((
                            s_key.clone(),
                            resolved,
                            explicit_idx.is_some(),
                        ));
                    }
                }
            }
            let (child, child_ambiguous) = if nested {
                match sub_info.filter(|s| s.status == LoadStatus::Ready).zip(entry.name.as_deref()) {
                    Some((s, n)) => match s.by_name.resolve(n) {
                        index_list::FolderMatch::One(ix) => (s.items.get(ix), false),
                        index_list::FolderMatch::Ambiguous => (None, true),
                        index_list::FolderMatch::None => (None, false),
                    },
                    None => (None, false),
                }
            } else {
                match ctx.info.filter(|inf| inf.status == LoadStatus::Ready).zip(entry.name.as_deref()) {
                    Some((inf, n)) => match inf.by_name.resolve(n) {
                        index_list::FolderMatch::One(ix) => (inf.children.get(ix), false),
                        index_list::FolderMatch::Ambiguous => (None, true),
                        index_list::FolderMatch::None => (None, false),
                    },
                    None => (None, false),
                }
            };
            let parent_ready = if nested {
                sub_info.is_some_and(|s| s.status == LoadStatus::Ready)
            } else {
                ctx.info.is_some_and(|inf| inf.status == LoadStatus::Ready)
            };
            let status_missing = ctx
                .info
                .and_then(|inf| inf.statuses.get(&s_key).copied())
                == Some(false);
            let missing = if !is_local || child_ambiguous {
                false
            } else if explicit_idx.is_some() {
                if entry.name.is_some() {
                    (parent_ready && child.is_none()) || status_missing
                } else {
                    status_missing
                }
            } else if let Some(n) = entry.name.as_deref() {
                parent_ready && child.is_none() && !index_list::is_attachment(n)
            } else {
                parent_ready && status_missing
            };
            // A folder linked deeper than a direct child (`a/b/_目录.md`): its
            // display name, once the status check has loaded it (#T308).
            let deep_folder = (is_local && child.is_none() && !missing)
                .then(|| ctx.info.and_then(|inf| inf.linked_folders.get(&s_key)))
                .flatten();
            let is_folder = deep_folder.is_some()
                || index_list::folder_entry(&entry.href, |n| {
                    if nested {
                        sub_info.and_then(|s| s.child(Some(n))).is_some_and(|c| c.directory)
                    } else {
                        ctx.info
                            .and_then(|inf| inf.child(Some(n)))
                            .is_some_and(|c| c.directory)
                    }
                });
            let deeper = deep_folder.and_then(|linked| deeper_folder(owner_folder, entry, linked, resolved_target));
            let child = child.or(deeper.as_ref());
            let ix_id = if nested {
                let sc = if scope.is_empty() { "sub" } else { scope };
                format!("{sc}:L{}", entry.line)
            } else {
                own_row_id(entry.line)
            };
            if !nested && ctx.focus_line_target == Some(entry.line) {
                *ctx.pending_focus_ix_id = Some(ix_id.clone());
            }

            let can_follow_sub = is_folder
                && child.is_some()
                && !(explicit_idx.is_some() && missing)
                && !ancestors_paths.contains(&path_lower(&child.unwrap().path));
            let raw_sub = if can_follow_sub {
                ctx.subfolders.get(&marklore_core::backlinks::path_key(&child.unwrap().path))
            } else {
                None
            };
            let target = |k: usize| entry_target(owner_folder, &sub_scan.entries[k], sub_info, ctx.info);
            let children = |k: usize| sub_scan.entries[k].children.clone();
            let own_children = indexrow::rows_not_listed(&entry.children, listed, &target, &children);
            let own_count = indexrow::count_not_listed(&own_children, listed, &target, &children);
            let above = indexrow::also_listed(above, &own_children, &target, &children);
            let mut resolved_sub = raw_sub.and_then(|s| {
                resolve_subfolder(
                    s,
                    ctx.sub_live_texts
                        .get(&marklore_core::backlinks::path_key(&s.folder_path))
                        .cloned(),
                )
            });
            let moved_up = match (&resolved_sub, child) {
                (Some(res), Some(c)) if !own_children.is_empty() => res.moved_up(&c.path, raw_sub, ctx.info, &above),
                _ => HashSet::new(),
            };
            let sub_count = match (&mut resolved_sub, child) {
                (Some(res), Some(c)) => Some(res.leave_out(&c.path, raw_sub, ctx.info, &above)),
                _ => (!can_follow_sub).then_some(0),
            };
            let (total_count, sub_empty) = subfolder_count_and_empty(
                own_count,
                sub_count,
                raw_sub.is_some_and(|s| s.stale),
                child,
                &above,
            );
            let sub_err = raw_sub.is_some_and(|s| s.status == LoadStatus::Error);
            let has_own_children = !own_children.is_empty();
            let expandable = has_own_children || (can_follow_sub && !sub_empty && !sub_err);

            let own_folder = !nested;
            let folder_name = is_folder.then(|| {
                if let Some(linked) = deep_folder {
                    return linked.name.clone();
                }
                let fname = child
                    .map(|c| c.name.as_str())
                    .or(entry.name.as_deref())
                    .unwrap_or("");
                folder_display_name(
                    fname,
                    raw_sub.filter(|s| !s.stale).and_then(|s| s.index_text.as_deref()),
                    child.and_then(|c| c.title.as_deref()),
                )
            })
            // A deeper folder not (yet) found keeps the entry text.
            .filter(|name| !name.is_empty());
            let title = if let Some(name) = &folder_name {
                folder_entry_row_title(&entry.title, name, None)
            } else {
                child
                    .and_then(|c| c.title.clone())
                    .unwrap_or_else(|| {
                        index_list::writable_title(&entry.title).unwrap_or_else(|| entry.title.clone())
                    })
            };

            let f_key = fold_key_for(entry.name.as_deref(), &entry.href, &title, scope);
            let default_closed =
                entry_default_closed(ctx.root_entry_count, level, nested, is_folder);
            let closed = if expandable {
                is_entry_closed(ctx.folded, &f_key, default_closed)
            } else {
                false
            };

            let excerpt_key = if !is_folder {
                child.map(|c| {
                    if own_folder {
                        format!("own:{}", c.name.to_lowercase())
                    } else {
                        path_lower(&c.path)
                    }
                })
            } else {
                None
            };
            if let (Some(ek), Some(c)) = (&excerpt_key, child) {
                if !c.directory && entry.rest.trim().is_empty() {
                    let already_asked = ctx.info.is_some_and(|inf| inf.asked.contains(ek));
                    if !already_asked {
                        if let Some(ex) = &c.excerpt {
                            ctx.seeded_excerpts.push((
                                ek.clone(),
                                c.path.clone(),
                                title.clone(),
                                ex.clone(),
                            ));
                        } else {
                            ctx.excerpt_requests.push(ExcerptRequest {
                                excerpt_key: ek.clone(),
                                path: c.path.clone(),
                                title: entry.title.clone(),
                            });
                        }
                    }
                }
            }

            let can_unify = own_folder
                && ctx.can_unify
                && !is_folder
                && child.is_some_and(|c| {
                    !c.directory
                        && c.title.as_ref().is_some_and(|t| !treeops::file_matches(t, &c.name))
                });
            let written = if let Some(n) = &entry.name {
                if is_folder {
                    format!("{n}/")
                } else {
                    n.clone()
                }
            } else {
                entry.address.target.address.clone()
            };

            let can_create_missing = missing
                && own_folder
                && ctx.can_unify
                && parse_missing_create_target(&entry.href).is_some();

            let line_start = (!nested)
                .then(|| sub_scan.lines.get(entry.line).map(|l| l.start))
                .flatten();
            let run_entry_ord = (!nested)
                .then(|| ctx.scan_run_ords.get(i).map(|(_, o)| *o))
                .flatten();
            ctx.out.push(IndexSlot::Entry(Box::new(EntryRowData {
                ix_id: ix_id.clone(),
                level,
                line: (!nested).then_some(entry.line),
                line_start,
                entry_index: (!nested).then_some(entry.index),
                href: entry.href.clone(),
                title,
                folder_name,
                written,
                rest: entry.rest.clone(),
                excerpt_key,
                is_folder,
                missing,
                can_create_missing,
                can_unify,
                expandable,
                closed,
                default_closed,
                fold_key: f_key,
                total_count,
                own_folder,
                child_path: child
                    .map(|c| c.path.clone())
                    .or_else(|| resolved_target.filter(|_| !missing && !is_folder).map(Path::to_path_buf)),
                child_name: child.map(|c| c.name.clone()),
                owner_folder: owner_folder.to_path_buf(),
                first_top_in_run,
                ancestor_rails: Vec::new(),
                block_ix,
                run_idx,
                run_entry_ord,
            })));

            if can_follow_sub && !closed {
                if let Some(c) = child {
                    if raw_sub.is_none_or(|s| s.stale) {
                        ctx.to_load_subfolders.push(c.path.clone());
                    }
                }
            }

            if expandable && !closed {
                // The entries nested here leave out what moved up beside them as well.
                let beside = indexrow::joined(&above, moved_up);
                for k in own_children {
                    emit_scan_entry(
                        ctx,
                        sub_scan,
                        k,
                        block_ix,
                        run_idx,
                        level + 1,
                        scope,
                        nested,
                        owner_folder,
                        sub_info,
                        false,
                        ancestors_paths,
                        listed,
                        &beside,
                    );
                }
                if let (Some(c), Some(res)) = (child, &resolved_sub) {
                    // The same folder may also be listed by its parent, with rows of its own.
                    let tail = if deeper.is_some() { &entry.href } else { &c.name }.clone();
                    let next_scope = if scope.is_empty() { tail } else { format!("{scope}/{tail}") };
                    emit_sub_rows(
                        ctx,
                        res,
                        block_ix,
                        run_idx,
                        level + 1,
                        &next_scope,
                        &c.path,
                        raw_sub,
                        ancestors_paths,
                        &above,
                    );
                }
            }
            if ctx.new_page_parent == Some(ix_id.as_str()) {
                ctx.out.push(IndexSlot::NewPageRow {
                    level: level + 1,
                    ancestor_rails: Vec::new(),
                    block_ix,
                });
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn emit_tree_child(
            ctx: &mut BuildCtx<'_>,
            child: &FolderChild,
            block_ix: Option<usize>,
            run_idx: Option<usize>,
            level: usize,
            scope: &str,
            owner_folder: &Path,
            ancestors_paths: &HashSet<String>,
            first_top_in_run: bool,
            nested: bool,
            listed: &HashSet<String>,
        ) {
            let is_folder = child.directory;
            let title = if is_folder {
                folder_display_name(&child.name, None, child.title.as_deref())
            } else {
                child
                    .title
                    .clone()
                    .unwrap_or_else(|| treeops::base_name(&child.name).to_string())
            };
            let href = index_list::href_for(&child.name, is_folder);
            let ix_id = if scope.is_empty() {
                format!("gen:{}", child.name)
            } else {
                format!("{scope}:N:{}", child.name)
            };
            let next_scope = if scope.is_empty() {
                child.name.clone()
            } else {
                format!("{scope}/{}", child.name)
            };
            let can_follow = is_folder && !ancestors_paths.contains(&path_lower(&child.path));
            let raw_sub = if can_follow {
                ctx.subfolders.get(&marklore_core::backlinks::path_key(&child.path))
            } else {
                None
            };
            let mut resolved_sub = raw_sub.and_then(|s| {
                resolve_subfolder(
                    s,
                    ctx.sub_live_texts
                        .get(&marklore_core::backlinks::path_key(&s.folder_path))
                        .cloned(),
                )
            });
            let sub_count = match &mut resolved_sub {
                Some(res) => Some(res.leave_out(&child.path, raw_sub, ctx.info, listed)),
                None => (!can_follow).then_some(0),
            };
            let (total_count, sub_empty) = subfolder_count_and_empty(
                0,
                sub_count,
                raw_sub.is_some_and(|s| s.stale),
                Some(child),
                listed,
            );
            let sub_err = raw_sub.is_some_and(|s| s.status == LoadStatus::Error);
            let expandable = can_follow && !sub_empty && !sub_err;
            let f_key = fold_key_for(Some(&child.name), &href, &title, scope);
            let default_closed =
                entry_default_closed(ctx.root_entry_count, level, nested, is_folder);
            let closed = if expandable {
                is_entry_closed(ctx.folded, &f_key, default_closed)
            } else {
                false
            };
            let excerpt_key = (!is_folder).then(|| path_lower(&child.path));
            if let Some(ek) = &excerpt_key {
                let already_asked = ctx.info.is_some_and(|inf| inf.asked.contains(ek));
                if !already_asked {
                    if let Some(ex) = &child.excerpt {
                        ctx.seeded_excerpts.push((
                            ek.clone(),
                            child.path.clone(),
                            title.clone(),
                            ex.clone(),
                        ));
                    } else {
                        ctx.excerpt_requests.push(ExcerptRequest {
                            excerpt_key: ek.clone(),
                            path: child.path.clone(),
                            title: title.clone(),
                        });
                    }
                }
            }
            let written = if is_folder {
                format!("{}/", child.name)
            } else {
                child.name.clone()
            };
            ctx.out.push(IndexSlot::Entry(Box::new(EntryRowData {
                ix_id,
                level,
                line: None,
                line_start: None,
                entry_index: None,
                href,
                title,
                folder_name: None,
                written,
                rest: String::new(),
                excerpt_key,
                is_folder,
                missing: false,
                can_create_missing: false,
                can_unify: false,
                expandable,
                closed,
                default_closed,
                fold_key: f_key,
                total_count,
                own_folder: false,
                child_path: Some(child.path.clone()),
                child_name: Some(child.name.clone()),
                owner_folder: owner_folder.to_path_buf(),
                first_top_in_run,
                ancestor_rails: Vec::new(),
                block_ix,
                run_idx,
                run_entry_ord: None,
            })));
            if can_follow && !closed && raw_sub.is_none_or(|s| s.stale) {
                ctx.to_load_subfolders.push(child.path.clone());
            }
            if expandable && !closed {
                if let Some(res) = &resolved_sub {
                    emit_sub_rows(
                        ctx,
                        res,
                        block_ix,
                        run_idx,
                        level + 1,
                        &next_scope,
                        &child.path,
                        raw_sub,
                        ancestors_paths,
                        listed,
                    );
                }
            }
        }

        /// The rows of an open folder's own contents.
        #[allow(clippy::too_many_arguments)]
        fn emit_sub_rows(
            ctx: &mut BuildCtx<'_>,
            res: &ResolvedSub,
            block_ix: Option<usize>,
            run_idx: Option<usize>,
            level: usize,
            scope: &str,
            folder: &Path,
            info: Option<&SubfolderInfo>,
            ancestors_paths: &HashSet<String>,
            listed: &HashSet<String>,
        ) {
            let mut ancestors = ancestors_paths.clone();
            ancestors.insert(path_lower(folder));
            if let Some(scan) = &res.scan {
                let target = |k: usize| entry_target(folder, &scan.entries[k], info, ctx.info);
                let children = |k: usize| scan.entries[k].children.clone();
                let sub_above = indexrow::also_listed(listed, &res.roots, &target, &children);
                for &k in &res.roots {
                    emit_scan_entry(
                        ctx, scan, k, block_ix, run_idx, level, scope, true, folder, info, false, &ancestors, listed,
                        &sub_above,
                    );
                }
            } else if let Some(items) = &res.items {
                for child in items {
                    emit_tree_child(
                        ctx, child, block_ix, run_idx, level, scope, folder, &ancestors, false, true, listed,
                    );
                }
            }
        }

        let gen_items: Vec<&FolderChild> = if is_generated && folder_ready {
            info.map(|inf| {
                inf.children
                    .iter()
                    .filter(|c| !treeops::is_index_name(&c.name))
                    .collect()
            })
            .unwrap_or_default()
        } else {
            Vec::new()
        };
        let scan_run_ords = scan_run_entry_ordinals(scan);
        let new_page_parent = ix
            .new_page
            .as_ref()
            .and_then(|n| n.parent_ix_id.as_deref());
        let mut ctx = BuildCtx {
            info,
            subfolders: &ix.subfolders,
            sub_live_texts: &sub_live_texts,
            folded,
            root_entry_count: if is_generated { gen_items.len() } else { scan.entries.len() },
            can_unify: !is_generated && this_ed.library_root.is_some(),
            new_page_parent,
            scan_run_ords: &scan_run_ords,
            to_load_subfolders: &mut to_load_subfolders,
            status_requests: &mut status_requests,
            excerpt_requests: &mut excerpt_requests,
            seeded_excerpts: &mut seeded_excerpts,
            focus_line_target,
            pending_focus_ix_id: &mut pending_focus_ix_id,
            out: Vec::new(),
        };

        let emit_unlisted = |out: &mut Vec<IndexSlot>| {
            if !folder_ready {
                return;
            }
            let Some(inf) = info else { return };
            let listed: HashSet<&str> = scan
                .entries
                .iter()
                .filter_map(|e| inf.child(e.name.as_deref()))
                .map(|c| c.name.as_str())
                .collect();
            let own_name = this_ed
                .file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            let unlisted: Vec<&FolderChild> = inf
                .children
                .iter()
                .filter(|c| {
                    !treeops::is_index_name(&c.name)
                        && c.name.to_lowercase() != own_name
                        && !listed.contains(c.name.as_str())
                })
                .collect();
            if unlisted.is_empty() {
                return;
            }
            out.push(IndexSlot::UnlistedHeader {
                count: unlisted.len(),
                open: ix.tray_open,
            });
            if ix.tray_open {
                for child in unlisted {
                    let display = if child.directory {
                        folder_display_name(
                            &child.name,
                            None,
                            child.title.as_deref(),
                        )
                    } else {
                        child
                            .title
                            .clone()
                            .unwrap_or_else(|| child.name.clone())
                    };
                    let can_u = this_ed.library_root.is_some()
                        && !child.directory
                        && child.title.as_ref().is_some_and(|t| {
                            !treeops::file_matches(t, &child.name)
                        });
                    out.push(IndexSlot::UnlistedItem {
                        child: child.clone(),
                        display,
                        can_unify: can_u,
                    });
                }
            }
        };

        let new_entry_run = ix
            .new_page
            .as_ref()
            .filter(|n| n.parent_ix_id.is_none())
            .map(|n| n.run_idx);
        let anc = {
            let mut s = HashSet::new();
            s.insert(path_lower(&owner_root));
            s
        };
        let nothing_listed = HashSet::new();
        let root_listed: HashSet<String> = scan
            .entries
            .iter()
            .filter_map(|e| entry_target(&owner_root, e, None, info))
            .collect();
        let sections_map = this_ed.cached_sections();
        let mut r_idx = 0usize;
        let mut emitted_loading = false;
        let mut unlisted_emitted = false;
        let total_runs = scan.runs.len();
        for (block_ix, doc_entry) in this_ed.doc.blocks.iter().enumerate() {
            let is_run = matches!(
                &doc_entry.block,
                Block::Raw {
                    kind: RawKind::IndexRun,
                    ..
                }
            );
            let mut clip_target_sec: Option<String> = None;
            if this_ed.folded_away(block_ix) {
                if let Some(map) = sections_map.as_ref()
                    && !animating_sections.is_empty()
                {
                    let mut expanding_owner: Option<(usize, String)> = None;
                    let mut folded_by_other = false;
                    let mut at = map.owner.get(block_ix).copied().flatten();
                    while let Some(s) = at {
                        let sec = &map.list[s];
                        if sec.head != block_ix {
                            if folded.contains(&sec.key) {
                                folded_by_other = true;
                                break;
                            }
                            if animating_sections.contains(&sec.key) {
                                expanding_owner = Some((s, sec.key.clone()));
                            }
                        }
                        at = sec.parent;
                    }
                    if !folded_by_other && let Some((_, key)) = expanding_owner {
                        clip_target_sec = Some(key);
                    }
                }
                if clip_target_sec.is_none() {
                    if is_run {
                        r_idx += 1;
                    }
                    continue;
                }
            }
            let saved_out = clip_target_sec.as_ref().map(|_| std::mem::take(&mut ctx.out));
            if is_run && !is_generated {
                if pending_cold_load && saved_out.is_none() {
                    ctx.out.push(IndexSlot::Loading);
                    emitted_loading = true;
                } else if !pending_cold_load && let Some(run) = scan.runs.get(r_idx) {
                    let header_ix = ctx.out.len();
                    let count = run.entries.len();
                    ctx.out.push(IndexSlot::RunHeader {
                        run_idx: r_idx,
                        count,
                        expandable: false,
                        any_open: false,
                        show_add: is_edit,
                        block_ix: Some(block_ix),
                    });
                    for (ord, &root_i) in run.roots.iter().enumerate() {
                        emit_scan_entry(
                            &mut ctx,
                            scan,
                            root_i,
                            Some(block_ix),
                            Some(r_idx),
                            1,
                            "",
                            false,
                            &owner_root,
                            None,
                            ord == 0,
                            &anc,
                            &nothing_listed,
                            &root_listed,
                        );
                    }
                    let mut run_expandable = false;
                    let mut run_any_open = false;
                    for slot in &ctx.out[header_ix + 1..] {
                        if let IndexSlot::Entry(r) = slot
                            && r.expandable
                        {
                            run_expandable = true;
                            if !r.closed {
                                run_any_open = true;
                            }
                        }
                    }
                    if let Some(IndexSlot::RunHeader {
                        expandable,
                        any_open,
                        ..
                    }) = ctx.out.get_mut(header_ix)
                    {
                        *expandable = run_expandable;
                        *any_open = run_any_open;
                    }
                    if is_edit && saved_out.is_none() && new_entry_run == Some(r_idx) {
                        ctx.out.push(IndexSlot::NewPageRow {
                            level: 1,
                            ancestor_rails: Vec::new(),
                            block_ix: Some(block_ix),
                        });
                    }
                    ctx.out.push(IndexSlot::RunFooter {
                        run_idx: r_idx,
                        is_edit,
                        block_ix: Some(block_ix),
                    });
                    if saved_out.is_none() && r_idx + 1 == total_runs {
                        emit_unlisted(&mut ctx.out);
                        unlisted_emitted = true;
                    }
                }
                r_idx += 1;
                if let (Some(sec_key), Some(prev_out)) = (clip_target_sec, saved_out) {
                    let built = std::mem::replace(&mut ctx.out, prev_out);
                    expanding_section_clips.entry(sec_key).or_default().extend(built);
                }
                continue;
            }
            let is_comment = matches!(
                &doc_entry.block,
                Block::Raw {
                    kind: RawKind::Html,
                    source
                } if is_comment_only_html(source)
            );
            if !is_edit && is_comment {
                if let Some(prev_out) = saved_out {
                    ctx.out = prev_out;
                }
                continue;
            }
            let space_above = this_ed.places.get(block_ix).map_or(0.0, |p| p.space_above);
            ctx.out.push(IndexSlot::Prose { block_ix, space_above });
            if let (Some(sec_key), Some(prev_out)) = (clip_target_sec, saved_out) {
                let built = std::mem::replace(&mut ctx.out, prev_out);
                expanding_section_clips.entry(sec_key).or_default().extend(built);
            }
        }
        if !is_generated && pending_cold_load && !emitted_loading && scan.runs.is_empty() {
            ctx.out.push(IndexSlot::Loading);
        }

        if is_generated {
            if !pending_cold_load {
                if folder_ready {
                    if gen_items.is_empty() {
                        ctx.out.push(IndexSlot::Empty("暂无笔记或子文件夹")); // i18n-key
                    } else {
                        for (ord, child) in gen_items.iter().enumerate() {
                            emit_tree_child(
                                &mut ctx,
                                child,
                                None,
                                None,
                                1,
                                "",
                                &owner_root,
                                &anc,
                                ord == 0,
                                false,
                                &nothing_listed,
                            );
                        }
                    }
                } else if info.is_some_and(|f| f.status == LoadStatus::Error) {
                    ctx.out.push(IndexSlot::Empty("无法读取文件夹")); // i18n-key
                }
            }
        } else if !pending_cold_load {
            if scan.runs.is_empty() {
                ctx.out.push(IndexSlot::RunHeader {
                    run_idx: 0,
                    count: 0,
                    expandable: false,
                    any_open: false,
                    show_add: is_edit,
                    block_ix: None,
                });
                if !is_edit {
                    ctx.out.push(IndexSlot::Empty("暂无页面")); // i18n-key
                }
                if is_edit && new_entry_run == Some(0) {
                    ctx.out.push(IndexSlot::NewPageRow {
                        level: 1,
                        ancestor_rails: Vec::new(),
                        block_ix: None,
                    });
                }
                ctx.out.push(IndexSlot::RunFooter {
                    run_idx: 0,
                    is_edit,
                    block_ix: None,
                });
            }
            if !unlisted_emitted {
                emit_unlisted(&mut ctx.out);
            }
        }

        (ctx.out, pending_cold_load)
    };

    if !seeded_excerpts.is_empty() {
        let live_resolved: Vec<(String, String)> = seeded_excerpts
            .into_iter()
            .map(|(ek, path, title, cached_ex)| {
                let ex = load::read_open_note_excerpt_prefix(this_ed, &path, cx)
                    .map(|live| index_list::note_excerpt(&live, &title))
                    .unwrap_or(cached_ex);
                (ek, ex)
            })
            .collect();
        if let Some(ix) = &mut this_ed.index_view {
            if let Some(info) = &mut ix.folder {
                for (ek, ex) in live_resolved {
                    info.asked.insert(ek.clone());
                    info.excerpts.insert(ek, ex);
                }
            }
        }
    }

    stamp_slot_ancestor_rails(&mut new_slots);
    for clip_slots in expanding_section_clips.values_mut() {
        stamp_slot_ancestor_rails(clip_slots);
    }
    let animate = crate::motion::enabled(cx);
    let fold_started_anchors = sync_slot_fold_clips(this_ed, &mut new_slots, owner, animate);
    if !expanding_section_clips.is_empty()
        && let Some(ix) = &mut this_ed.index_view
    {
        for (sec_key, clip_slots) in expanding_section_clips {
            if !clip_slots.is_empty() {
                ix.fold_clips
                    .insert(crate::motion::FoldKey::Section(sec_key), clip_slots);
            }
        }
    }

    let doc_block_count = this_ed.doc.blocks.len();
    let runs_sig = index_runs_sig(&this_ed.doc);
    let mut block_to_first_item = vec![usize::MAX; doc_block_count];
    let mut item_to_block = Vec::with_capacity(new_slots.len());
    for (slot_ix, slot) in new_slots.iter().enumerate() {
        let b = match slot {
            IndexSlot::Prose { block_ix, .. } => Some(*block_ix),
            IndexSlot::RunHeader { block_ix, .. }
            | IndexSlot::RunFooter { block_ix, .. }
            | IndexSlot::NewPageRow { block_ix, .. } => *block_ix,
            IndexSlot::Entry(r) => r.block_ix,
            _ => None,
        };
        item_to_block.push(b);
        if let Some(bi) = b
            && bi < block_to_first_item.len()
            && block_to_first_item[bi] == usize::MAX
        {
            block_to_first_item[bi] = slot_ix;
        }
    }
    retarget_section_folds(this_ed, owner, &block_to_first_item);

    let fold_rev = load::modes_fold_rev(this_ed);
    let line_height = this_ed.style.line_height;
    let next_h_rows = project_index_rows(&new_slots);
    let (mut hierarchy, can_splice, resized, restored_top) = {
        let ix = this_ed.index_view.as_mut().unwrap();
        let next_count = new_slots.len();
        let was_loading = ix.slots.iter().any(|s| matches!(s, IndexSlot::Loading));
        // A list with another number of items was reset for a replaced
        // document and no longer holds the previous rows.
        let same_sig = ix.list_initialized
            && this_ed.list.item_count() == ix.slots.len()
            && was_loading == pending_cold_load;
        let resized = ix.list_layout.replace(layout).is_some_and(|before| before != layout);
        let restored_top = (!same_sig).then(|| {
            let top = this_ed.list.logical_scroll_top();
            if was_loading && !pending_cold_load {
                remap_scroll_top_after_placeholder(&ix.slots, &new_slots, top)
            } else {
                ListOffset {
                    item_ix: top.item_ix.min(next_count.saturating_sub(1)),
                    offset_in_item: top.offset_in_item,
                }
            }
        });
        ix.slots = new_slots;
        ix.block_to_first_item = block_to_first_item;
        ix.item_to_block = item_to_block;
        ix.doc_block_count = doc_block_count;
        ix.index_runs_sig = runs_sig;
        ix.mode_is_edit = is_edit;
        ix.last_fold_rev = fold_rev;
        if let Some(id) = pending_focus_ix_id {
            ix.focused_ix_id = Some(id);
            ix.focused_action = None;
        } else if let Some(cur) = ix.focused_ix_id.clone() {
            if let Some(pos) = next_h_rows.iter().position(|r| r.role.is_navigable() && r.id == cur) {
                let act_len = row_actions_for_slot(&ix.slots[pos], is_edit).len();
                if ix.focused_action.is_some_and(|a| a >= act_len) {
                    ix.focused_action = None;
                }
            } else {
                ix.focused_ix_id = None;
                ix.focused_action = None;
            }
        }
        ix.list_rev = ix.slots_rev;
        (std::mem::take(&mut ix.hierarchy), same_sig, resized, restored_top)
    };

    let rebuilt = {
        let doc_ref = &this_ed.doc;
        let ix_ref = this_ed.index_view.as_ref().unwrap();
        hierarchy.sync_variable_list(
            &mut this_ed.list,
            None,
            next_h_rows,
            || {
                let excerpts = ix_ref.folder.as_ref().map(|f| &f.excerpts);
                estimate_slot_heights(
                    &ix_ref.slots,
                    Some(doc_ref),
                    layout.note_px,
                    line_height,
                    layout.ui,
                    layout.col_w,
                    layout.excerpt_mode,
                    excerpts,
                )
            },
            can_splice,
            resized,
            restored_top,
            &fold_started_anchors,
        )
    };
    if rebuilt {
        // Its glide would go on among the old rows.
        this_ed.smooth_scroll.cancel();
        this_ed.smooth_scroll = Rc::new(crate::smooth_scroll::SmoothScroller::new(
            this_ed.list.clone(),
            cx.weak_entity(),
        ));
        // A thumb still held would aim the new rows at a place among the old ones.
        this_ed.scrollbar.cancel(&this_ed.list);
    } else if resized {
        this_ed.smooth_scroll.cancel();
    }
    if let Some(ix) = &mut this_ed.index_view {
        ix.hierarchy = hierarchy;
        if rebuilt || resized {
            ix.list_gen = ix.list_gen.wrapping_add(1);
        }
        ix.list_initialized |= rebuilt;
    }

    for sub_dir in to_load_subfolders {
        load::start_subfolder_load(this_ed, sub_dir, cx);
    }
    load::start_status_checks(this_ed, status_requests, cx);
    load::start_excerpt_loads(this_ed, excerpt_requests, cx);
}

/// Rebuilds `Editor::outline_items` for the current index view by interleaving
/// its headings (`Editor.doc`) with its level-1 `IndexSlot::Entry` rows.
/// The outline's entries for an index page's top-level rows. A folder goes by
/// its display name there, not by the entry text its row shows.
pub(super) fn index_outline_entries(
    slots: &[IndexSlot],
    synthetic_base: usize,
) -> Vec<marklore_core::outline::IndexOutlineEntry> {
    let mut entries = Vec::new();
    for (slot_ix, slot) in slots.iter().enumerate() {
        if let IndexSlot::Entry(row) = slot
            && row.level == 1
        {
            entries.push(marklore_core::outline::IndexOutlineEntry {
                label: row.folder_name.clone().unwrap_or_else(|| row.title.clone()),
                from: row.line_start.unwrap_or(synthetic_base + slot_ix),
                key: row.ix_id.clone(),
                slot_ix,
                depth: 0,
            });
        }
    }
    entries
}

pub(super) fn sync_index_outline(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let sections = this_ed.sections().clone();
    let next_items = {
        let Some(ix) = &this_ed.index_view else {
            return;
        };
        let offsets = crate::modes::slot_offsets(&this_ed.doc, ix.scan.source.len());
        let headings: Vec<(usize, marklore_core::outline::OutlineItem)> =
            marklore_core::outline::extract_outline(&this_ed.doc)
                .into_iter()
                .map(|mut item| {
                    let block_ix = item.path.block;
                    let from = this_ed
                        .doc
                        .blocks
                        .get(block_ix)
                        .and_then(|e| e.origin)
                        .and_then(|o| offsets.get(o).copied())
                        .unwrap_or(0);
                    let slot_ix = ix
                        .block_to_first_item
                        .get(block_ix)
                        .copied()
                        .filter(|&i| i < ix.slots.len())
                        .or_else(|| {
                            std::iter::successors(
                                sections.owner.get(block_ix).copied().flatten(),
                                |&s| sections.list[s].parent,
                            )
                            .find_map(|s| {
                                ix.block_to_first_item
                                    .get(sections.list[s].head)
                                    .copied()
                                    .filter(|&i| i < ix.slots.len())
                            })
                        })
                        .unwrap_or(0);
                    item.path = marklore_core::edit::TextPath::top(slot_ix);
                    (from, item)
                })
                .collect();

        let synthetic_base = ix.scan.source.len().saturating_add(1);
        let entries = index_outline_entries(&ix.slots, synthetic_base);
        Rc::new(marklore_core::outline::merge_index_entries(headings, &entries))
    };

    let slots_rev = this_ed.index_view.as_ref().map_or(0, |ix| ix.slots_rev);
    if let Some(ix) = &mut this_ed.index_view {
        ix.outline_slots_rev = slots_rev;
    }
    this_ed.outline_dirty = false;
    if *this_ed.outline_items != *next_items {
        this_ed.outline_items = next_items.clone();
        this_ed.reset_spy_cache();
        // Emitted here, not deferred, so Shell gets it before the OutlineSpy
        // that this rebuild's scroll position triggers.
        this_ed.emit_event(crate::editor::EditorEvent::OutlineItems(next_items), cx);
    }
}

/// Keyboard focus id of a run header's new page / new folder buttons (Edit mode).
pub(super) fn run_header_focus_id(run_idx: usize) -> String {
    format!("header:{run_idx}")
}

#[cfg(test)]
pub(super) fn slot_focus_id(slot: &IndexSlot, _is_generated: bool) -> Option<String> {
    project_index_rows(std::slice::from_ref(slot))
        .into_iter()
        .next()
        .filter(|r| r.role.is_navigable())
        .map(|r| r.id)
}

#[cfg(test)]
pub(super) fn navigable_slots(slots: &[IndexSlot], _is_generated: bool) -> Vec<(usize, String)> {
    project_index_rows(slots)
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| r.role.is_navigable().then_some((i, r.id)))
        .collect()
}

pub(super) fn row_actions_for_slot(slot: &IndexSlot, mode_is_edit: bool) -> Vec<IxRowAction> {
    let mut acts = Vec::new();
    match slot {
        IndexSlot::Entry(r) if r.missing && r.own_folder => {
            if r.can_create_missing {
                acts.push(IxRowAction::CreateMissing);
            }
            if r.entry_index.is_some() && r.line.is_some() {
                acts.push(IxRowAction::RelocateMissing);
                acts.push(IxRowAction::RemoveMissing);
            }
        }
        IndexSlot::UnlistedItem { can_unify, .. } if mode_is_edit => {
            if *can_unify {
                acts.push(IxRowAction::UnifyUnlisted);
            }
            acts.push(IxRowAction::AddUnlisted);
        }
        IndexSlot::RunHeader { show_add: true, .. } if mode_is_edit => {
            acts.push(IxRowAction::NewPage);
            acts.push(IxRowAction::NewFolder);
        }
        _ => {}
    }
    acts
}

#[cfg(test)]
pub(super) fn step_nav_focus(nav: &[(usize, String)], cur: Option<&str>, delta: isize) -> Option<(usize, String)> {
    let cur_ix = cur.and_then(|c| nav.iter().position(|(_, id)| id == c));
    crate::ctxmenu::step_list_cursor(cur_ix, ListStep::By(delta), nav.len(), |_| true, ListEdge::Clamp)
        .map(|i| nav[i].clone())
}

#[cfg(test)]
pub(super) fn edge_nav_focus(nav: &[(usize, String)], to_end: bool) -> Option<(usize, String)> {
    crate::ctxmenu::step_list_cursor(None, ListStep::Edge(to_end), nav.len(), |_| true, ListEdge::Clamp)
        .map(|i| nav[i].clone())
}

fn focused_slot_and_index(this_ed: &Editor) -> Option<(usize, &IndexSlot)> {
    let ix = this_ed.index_view.as_ref()?;
    let cur = ix.focused_ix_id.as_deref()?;
    let pos = live_hierarchy(ix).index_of_id(cur)?;
    ix.slots.get(pos).map(|s| (pos, s))
}

pub(super) fn focused_run_idx(this_ed: &Editor) -> usize {
    if let Some((_, slot)) = focused_slot_and_index(this_ed) {
        match slot {
            IndexSlot::Entry(r) => {
                if let Some(ri) = r.run_idx {
                    return ri;
                }
            }
            IndexSlot::RunFooter { run_idx, .. } | IndexSlot::RunHeader { run_idx, .. } => {
                return *run_idx;
            }
            _ => {}
        }
    }
    this_ed
        .index_view
        .as_ref()
        .map_or(0, |ix| ix.scan.runs.len().saturating_sub(1))
}

pub(super) fn toggle_run_expand_all(
    this_ed: &mut Editor,
    run_idx: usize,
    open: bool,
    cx: &mut Context<Editor>,
) {
    let targets: Vec<(String, bool)> = this_ed
        .index_view
        .as_ref()
        .map(|ix| {
            ix.slots
                .iter()
                .filter_map(|s| match s {
                    IndexSlot::Entry(r) if r.expandable && r.run_idx == Some(run_idx) => {
                        Some((r.fold_key.clone(), r.default_closed))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    if targets.is_empty() {
        return;
    }
    for (fk, def) in targets {
        set_entry_closed(&mut this_ed.modes.folds.folded, &fk, def, !open);
    }
    this_ed.modes.folds.changed();
    if let Some(ix) = &mut this_ed.index_view {
        ix.too_large_sig = None;
        ix.mark_dirty();
    }
    cx.notify();
}

pub(super) fn focus_slot_at(this_ed: &mut Editor, slot_ix: usize, id: String, cx: &mut Context<Editor>) {
    if let Some(ix) = &mut this_ed.index_view {
        ix.focused_ix_id = Some(id);
        ix.focused_action = None;
    }
    this_ed.stop_scrolling();
    if let Some(ix) = &this_ed.index_view {
        if ix.hierarchy.len() == ix.slots.len() {
            ix.hierarchy.reveal_index(slot_ix);
        } else {
            this_ed.list.scroll_to_reveal_item(slot_ix);
        }
    }
    cx.notify();
}

pub(super) fn next_focusable_from_prose(
    slots: &[IndexSlot],
    from_slot: usize,
    forward: bool,
    _is_gen: bool,
) -> Option<(usize, String)> {
    let h = project_index_hierarchy(slots);
    h.enter_from_prose(from_slot, forward)
        .map(|(i, id)| (i, id.to_string()))
}

fn guard_nav_or_relocate(this_ed: &mut Editor, delta: Option<isize>, to_end: bool, cx: &mut Context<Editor>) -> bool {
    if actions::index_has_inline_edit(this_ed) {
        cx.propagate();
        return true;
    }
    if let Some(menu) = this_ed.index_view.as_mut().and_then(|ix| ix.relocate.as_mut()) {
        if let Some(next) = render::step_relocate_choice(menu.loading, menu.choices.len(), menu.selected, delta, to_end) {
            menu.selected = next;
            cx.notify();
        }
        return true;
    }
    false
}

fn land_prose_from_index(this_ed: &mut Editor, block_ix: usize, from_top: bool, cx: &mut Context<Editor>) {
    this_ed.land_caret_from_index(block_ix, from_top);
    this_ed.request_reveal();
    cx.notify();
}

pub(super) fn handle_index_key_nav(this_ed: &mut Editor, delta: isize, cx: &mut Context<Editor>) {
    if guard_nav_or_relocate(this_ed, Some(delta), false, cx) {
        return;
    }
    let is_gen = this_ed.is_generated_index();
    let cur_slot = focused_slot_and_index(this_ed).map(|(i, _)| i);
    let step = {
        let Some(ix) = &this_ed.index_view else { return };
        let h = live_hierarchy(ix);
        match h.step_vertical_with_prose(cur_slot, delta, !is_gen) {
            VerticalStep::Row(ni) => h.row(ni).map(|r| Ok((ni, r.id.clone()))),
            VerticalStep::Prose { block_ix, from_top } => Some(Err((block_ix, from_top))),
            VerticalStep::None => None,
        }
    };
    match step {
        Some(Ok((slot_ix, next_id))) => focus_slot_at(this_ed, slot_ix, next_id, cx),
        Some(Err((block_ix, from_top))) => land_prose_from_index(this_ed, block_ix, from_top, cx),
        None => {}
    }
}

pub(super) fn handle_index_home_end(this_ed: &mut Editor, to_end: bool, cx: &mut Context<Editor>) {
    if guard_nav_or_relocate(this_ed, None, to_end, cx) {
        return;
    }
    let target = this_ed.index_view.as_ref().and_then(|ix| {
        let h = live_hierarchy(ix);
        let slot_ix = h.step_cursor(None, ListStep::Edge(to_end), ListEdge::Clamp)?;
        Some((slot_ix, h.row(slot_ix)?.id.clone()))
    });
    if let Some((slot_ix, next_id)) = target {
        focus_slot_at(this_ed, slot_ix, next_id, cx);
    }
}

pub(super) fn handle_index_arrow_lr(this_ed: &mut Editor, right: bool, cx: &mut Context<Editor>) {
    if actions::index_has_inline_edit(this_ed) {
        cx.propagate();
        return;
    }
    if this_ed.index_view.as_ref().is_some_and(|ix| ix.relocate.is_some()) {
        return;
    }
    enum LrAction {
        SetAction(Option<usize>),
        SetFold {
            key: String,
            def_closed: bool,
            closed: bool,
            child_path: Option<PathBuf>,
        },
        FocusSlot(usize, String),
        Prose(usize, bool),
        ToggleTray,
        None,
    }
    let is_gen = this_ed.is_generated_index();
    let action = {
        let Some(ix) = &this_ed.index_view else { return };
        let Some((cur_slot_ix, slot)) = focused_slot_and_index(this_ed) else { return };
        let acts = row_actions_for_slot(slot, ix.mode_is_edit);
        let h = live_hierarchy(ix);
        let closed_row = matches!(h.row(cur_slot_ix).map(|r| r.disclosure), Some(Disclosure::Closed));
        if matches!(slot, IndexSlot::RunHeader { .. }) && !acts.is_empty() {
            if right {
                let next = match ix.focused_action {
                    None | Some(0) if acts.len() > 1 => Some(1),
                    Some(i) => Some((i + 1).min(acts.len() - 1)),
                    None => Some(0),
                };
                LrAction::SetAction(next)
            } else {
                match ix.focused_action {
                    Some(i) if i > 1 => LrAction::SetAction(Some(i - 1)),
                    Some(_) => LrAction::SetAction(None),
                    None => LrAction::None,
                }
            }
        } else if right && !acts.is_empty() && !(ix.focused_action.is_none() && closed_row) {
            let next = match ix.focused_action {
                None => 0,
                Some(i) => (i + 1).min(acts.len() - 1),
            };
            LrAction::SetAction(Some(next))
        } else if !right && let Some(i) = ix.focused_action {
            LrAction::SetAction(if i > 0 { Some(i - 1) } else { None })
        } else {
            let allow_prose = !is_gen && matches!(slot, IndexSlot::Entry(_));
            let step = h.step_horizontal(cur_slot_ix, right, allow_prose);
            match step {
                HorizontalStep::Open(_) | HorizontalStep::Close(_) => {
                    let closed = matches!(step, HorizontalStep::Close(_));
                    match slot {
                        IndexSlot::Entry(row) => LrAction::SetFold {
                            key: row.fold_key.clone(),
                            def_closed: row.default_closed,
                            closed,
                            child_path: (!closed).then(|| row.child_path.clone()).flatten(),
                        },
                        IndexSlot::UnlistedHeader { .. } => LrAction::ToggleTray,
                        _ => LrAction::None,
                    }
                }
                HorizontalStep::Focus(target_ix) => h
                    .row(target_ix)
                    .map_or(LrAction::None, |r| LrAction::FocusSlot(target_ix, r.id.clone())),
                HorizontalStep::Prose { block_ix, from_top } => LrAction::Prose(block_ix, from_top),
                HorizontalStep::None => LrAction::None,
            }
        }
    };
    match action {
        LrAction::SetAction(next) => {
            if let Some(ix) = &mut this_ed.index_view {
                ix.focused_action = next;
                cx.notify();
            }
        }
        LrAction::SetFold {
            key,
            def_closed,
            closed,
            child_path,
        } => {
            actions::set_index_fold(this_ed, &key, def_closed, closed, child_path, cx);
        }
        LrAction::FocusSlot(slot_ix, id) => focus_slot_at(this_ed, slot_ix, id, cx),
        LrAction::Prose(block_ix, from_top) => land_prose_from_index(this_ed, block_ix, from_top, cx),
        LrAction::ToggleTray => actions::toggle_unlisted_tray(this_ed, cx),
        LrAction::None => {}
    }
}

pub(super) fn handle_index_tab(this_ed: &mut Editor, back: bool, cx: &mut Context<Editor>) {
    if actions::index_has_inline_edit(this_ed) {
        cx.propagate();
        return;
    }
    if this_ed.index_view.as_ref().is_some_and(|ix| ix.relocate.is_some()) {
        return;
    }
    let (is_own_edit_entry, act_len, cur_act) = {
        let Some(ix) = &this_ed.index_view else { return };
        let cur_act = ix.focused_action;
        if let Some((_, slot)) = focused_slot_and_index(this_ed) {
            let own_entry = matches!(
                slot,
                IndexSlot::Entry(r)
                    if r.own_folder
                        && this_ed.modes.mode == crate::modes::Mode::Edit
                        && !this_ed.is_diff()
                        && !this_ed.is_generated_index()
            );
            let acts = row_actions_for_slot(slot, ix.mode_is_edit);
            (own_entry, acts.len(), cur_act)
        } else {
            (false, 0, cur_act)
        }
    };
    if cur_act.is_none() && is_own_edit_entry {
        actions::index_edit_focused(this_ed, if back { IndexOp::Outdent } else { IndexOp::Indent }, cx);
        return;
    }
    if act_len > 0 {
        let is_header = focused_slot_and_index(this_ed)
            .is_some_and(|(_, s)| matches!(s, IndexSlot::RunHeader { .. }));
        if !back {
            let next = match cur_act {
                None if is_header && act_len > 1 => Some(1),
                None => Some(0),
                Some(i) if i + 1 < act_len => Some(i + 1),
                Some(_) => {
                    handle_index_key_nav(this_ed, 1, cx);
                    return;
                }
            };
            if let Some(ix) = &mut this_ed.index_view {
                ix.focused_action = next;
                cx.notify();
            }
            return;
        }
        if let Some(i) = cur_act {
            if let Some(ix) = &mut this_ed.index_view {
                ix.focused_action = if is_header && i <= 1 {
                    None
                } else if i > 0 {
                    Some(i - 1)
                } else {
                    None
                };
                cx.notify();
            }
            return;
        }
    }
    handle_index_key_nav(this_ed, if back { -1 } else { 1 }, cx);
}

pub(super) fn handle_index_activate(
    this_ed: &mut Editor,
    alt_enter: bool,
    disposition: OpenDisposition,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if actions::index_has_inline_edit(this_ed) {
        cx.propagate();
        return;
    }
    if let Some((loading, selected, has_choices)) = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.relocate.as_ref())
        .map(|m| (m.loading, m.selected, !m.choices.is_empty()))
    {
        if !alt_enter && !loading && has_choices && disposition == OpenDisposition::Default {
            actions::apply_relocate_choice(this_ed, selected, cx);
        }
        return;
    }
    enum Activate {
        OpenEntry {
            path: Option<PathBuf>,
            owner: PathBuf,
            href: String,
            is_folder: bool,
            title: String,
        },
        MissingCreate(ClickedRowTarget, String),
        MissingRelocate(ClickedRowTarget, Option<Bounds<Pixels>>),
        MissingRemove(ClickedRowTarget),
        NewEntry(NewEntryKind, usize),
        ToggleTray,
        OpenUnlisted {
            path: PathBuf,
            href: String,
            is_dir: bool,
            name: String,
        },
        UnifyUnlisted(PathBuf),
        AddUnlisted {
            name: String,
            is_dir: bool,
            display: String,
        },
    }
    let act = {
        let Some(ix) = &this_ed.index_view else { return };
        let Some((slot_ix, slot)) = focused_slot_and_index(this_ed) else { return };
        let acts = row_actions_for_slot(slot, ix.mode_is_edit);
        if let Some(ai) = ix.focused_action
            && let Some(&chosen) = acts.get(ai)
        {
            match (slot, chosen) {
                (IndexSlot::Entry(row), IxRowAction::CreateMissing) => {
                    let (Some(ei), Some(ln)) = (row.entry_index, row.line) else { return };
                    Activate::MissingCreate(
                        ClickedRowTarget {
                            ix_id: row.ix_id.clone(),
                            entry_index: ei,
                            line: ln,
                            line_start: row.line_start,
                            href: row.href.clone(),
                            doc_rev: ix.doc_rev,
                        },
                        row.title.clone(),
                    )
                }
                (IndexSlot::Entry(row), IxRowAction::RelocateMissing) => {
                    let (Some(ei), Some(ln)) = (row.entry_index, row.line) else { return };
                    let bounds = this_ed.index_row_bounds(slot_ix);
                    Activate::MissingRelocate(
                        ClickedRowTarget {
                            ix_id: row.ix_id.clone(),
                            entry_index: ei,
                            line: ln,
                            line_start: row.line_start,
                            href: row.href.clone(),
                            doc_rev: ix.doc_rev,
                        },
                        bounds,
                    )
                }
                (IndexSlot::Entry(row), IxRowAction::RemoveMissing) => {
                    let (Some(ei), Some(ln)) = (row.entry_index, row.line) else { return };
                    Activate::MissingRemove(ClickedRowTarget {
                        ix_id: row.ix_id.clone(),
                        entry_index: ei,
                        line: ln,
                        line_start: row.line_start,
                        href: row.href.clone(),
                        doc_rev: ix.doc_rev,
                    })
                }
                (IndexSlot::UnlistedItem { child, .. }, IxRowAction::UnifyUnlisted) => {
                    Activate::UnifyUnlisted(child.path.clone())
                }
                (IndexSlot::UnlistedItem { child, display, .. }, IxRowAction::AddUnlisted) => {
                    Activate::AddUnlisted {
                        name: child.name.clone(),
                        is_dir: child.directory,
                        display: display.clone(),
                    }
                }
                (IndexSlot::RunHeader { run_idx, show_add: true, .. }, IxRowAction::NewPage) => {
                    Activate::NewEntry(NewEntryKind::Page, *run_idx)
                }
                (IndexSlot::RunHeader { run_idx, show_add: true, .. }, IxRowAction::NewFolder) => {
                    Activate::NewEntry(NewEntryKind::Folder, *run_idx)
                }
                _ => return,
            }
        } else {
            match slot {
                IndexSlot::Entry(row) => {
                    if row.missing || alt_enter {
                        return;
                    }
                    Activate::OpenEntry {
                        path: row.child_path.clone(),
                        owner: row.owner_folder.clone(),
                        href: row.href.clone(),
                        is_folder: row.is_folder,
                        title: row.title.clone(),
                    }
                }
                IndexSlot::RunHeader { run_idx, show_add: true, .. } => {
                    Activate::NewEntry(NewEntryKind::Page, *run_idx)
                }
                IndexSlot::UnlistedHeader { .. } => Activate::ToggleTray,
                IndexSlot::UnlistedItem { child, .. } => {
                    if alt_enter {
                        return;
                    }
                    Activate::OpenUnlisted {
                        path: child.path.clone(),
                        href: index_list::href_for(&child.name, child.directory),
                        is_dir: child.directory,
                        name: child.name.clone(),
                    }
                }
                _ => return,
            }
        }
    };
    // A new tab is asked for: nothing but opening will do.
    if disposition == OpenDisposition::NewTab && !matches!(act, Activate::OpenEntry { .. } | Activate::OpenUnlisted { .. }) {
        return;
    }
    match act {
        Activate::OpenEntry {
            path,
            owner,
            href,
            is_folder,
            title,
        } => {
            actions::open_index_target(this_ed, path, Some(owner), &href, is_folder, &title, disposition, window, cx);
        }
        Activate::MissingCreate(target, title) => {
            actions::create_missing_entry(this_ed, target, &title, window, cx);
        }
        Activate::MissingRelocate(target, bounds) => {
            actions::open_relocate_menu(this_ed, target, bounds, window, cx);
        }
        Activate::MissingRemove(target) => {
            actions::remove_clicked_entry(this_ed, target, window, cx);
        }
        Activate::NewEntry(kind, run_idx) => {
            actions::start_index_new_entry(this_ed, kind, run_idx, None, window, cx);
        }
        Activate::ToggleTray => actions::toggle_unlisted_tray(this_ed, cx),
        Activate::OpenUnlisted {
            path,
            href,
            is_dir,
            name,
        } => {
            let parent = path.parent().map(Path::to_path_buf);
            actions::open_index_target(this_ed, Some(path), parent, &href, is_dir, &name, disposition, window, cx);
        }
        Activate::UnifyUnlisted(path) => {
            if let Some(sh) = this_ed.ai_marks.shell.clone() {
                let _ = sh.update(cx, |s, cx| s.start_unify_note(&path, window, cx));
            }
        }
        Activate::AddUnlisted {
            name,
            is_dir,
            display,
        } => {
            actions::add_unlisted_to_index(this_ed, &name, is_dir, &display, cx);
        }
    }
}

pub(super) fn is_comment_only_html(source: &str) -> bool {
    matches!(
        marklore_core::rawview::parse(RawKind::Html, source),
        marklore_core::rawview::RawView::Html(blocks)
            if blocks.len() == 1 && matches!(blocks[0], marklore_core::rawview::HtmlBlock::CommentOnly)
    )
}


pub(super) fn sum_measured_slot_heights(
    count: usize,
    range_start: usize,
    mut measured_height: impl FnMut(usize) -> Option<f32>,
) -> Option<f32> {
    if count == 0 {
        return None;
    }
    let mut sum = 0.0f32;
    for i in 0..count {
        let h = measured_height(range_start + i)?;
        if h <= 0.5 {
            return None;
        }
        sum += h;
    }
    (sum > 0.5).then_some(sum)
}

pub(super) fn measure_slot_heights(this_ed: &Editor, desc: &[IndexSlot], range_start: usize) -> Option<f32> {
    sum_measured_slot_heights(desc.len(), range_start, |ix| {
        this_ed.list.bounds_for_item(ix).map(|b| f32::from(b.size.height))
    })
}

fn sync_slot_fold_clips(
    this_ed: &mut Editor,
    new_slots: &mut Vec<IndexSlot>,
    owner: gpui::EntityId,
    animate: bool,
) -> Vec<usize> {
    let Some(ix) = &mut this_ed.index_view else {
        return Vec::new();
    };
    ix.finished_clips.clear();
    ix.fold_clips
        .retain(|k, _| crate::motion::fold_state(owner, k).is_some());
    let pending = std::mem::take(&mut ix.pending_expand_folds);
    let mut waiting = Vec::new();
    let mut started = Vec::new();
    // One group for a click; a level of them for the outline's unfold (#T318).
    for pend in pending.into_iter().filter(|_| animate) {
        let Some(ix) = &this_ed.index_view else { break };
        let (key, extracted) = if pend == UNLISTED_PENDING_KEY {
            let ready = ix.folder.as_ref().is_some_and(|f| f.status == LoadStatus::Ready && f.unlisted_meta_loaded);
            if !ready {
                waiting.push(pend);
                continue;
            }
            (crate::motion::FoldKey::IndexUnlisted, actions::collect_unlisted_clip_slots(new_slots))
        } else {
            let waiting_sub = ix.slots.iter().chain(new_slots.iter()).find_map(|s| match s {
                IndexSlot::Entry(r) if r.fold_key == pend => r.child_path.as_ref(),
                _ => None,
            }).is_some_and(|dir| {
                ix.subfolders
                    .get(&marklore_core::backlinks::path_key(dir))
                    .is_none_or(|sub| sub.status == LoadStatus::Loading)
            });
            let extracted = actions::collect_group_clip_slots(new_slots, &pend);
            if waiting_sub && extracted.as_ref().is_none_or(|(_, desc)| desc.is_empty()) {
                waiting.push(pend);
                continue;
            }
            (crate::motion::FoldKey::IndexGroup(pend), extracted)
        };
        if let Some((anchor_ix, desc)) = extracted
            && !desc.is_empty()
        {
            new_slots.drain(anchor_ix + 1..anchor_ix + 1 + desc.len());
            actions::begin_slot_fold_motion(this_ed, key.clone(), anchor_ix, desc, None, true, true, owner);
            started.push(key);
        }
    }
    if let Some(ix) = &mut this_ed.index_view {
        ix.pending_expand_folds = waiting;
        crate::indexrow::drain_fold_clips(new_slots, &mut ix.fold_clips, |slots, key| {
            clip_range(slots, key).map(|(_, r)| r)
        });
    }
    let active_keys: Vec<crate::motion::FoldKey> = this_ed
        .index_view
        .as_ref()
        .map(|ix| ix.fold_clips.keys().cloned().collect())
        .unwrap_or_default();
    // Each moving group's row where the rebuilt list has it: rows above it
    // may have moved, as when a level folds several groups.
    let mut started_anchors = Vec::new();
    let final_h = project_index_hierarchy(new_slots);
    for key in &active_keys {
        if let Some((anchor_ix, _)) = clip_range_in(&final_h, key) {
            crate::motion::fold_retarget(owner, key, anchor_ix);
            if started.contains(key) {
                started_anchors.push(anchor_ix);
            }
        }
    }
    // The group a level of folds keeps the view on, at its rebuilt row
    // (#T355): the rows of the groups above it that fold are gone.
    let kept_row = this_ed
        .index_view
        .as_mut()
        .and_then(|ix| ix.group_fold_anchor.take())
        .map(crate::motion::FoldKey::IndexGroup)
        .filter(|key| crate::motion::fold_state(owner, key).is_some())
        .and_then(|key| clip_range_in(&final_h, &key))
        .map(|(row, _)| row);
    if !started_anchors.is_empty() {
        let rows: Vec<usize> = started_anchors.iter().copied().chain(kept_row).collect();
        actions::set_level_fold_anchor(this_ed, owner, &rows);
    } else if let Some(row) = kept_row {
        crate::motion::fold_set_anchor(owner, row);
    }
    started_anchors
}

/// Each moving section's heading row where the rebuilt list has it, as for
/// groups: a level of section folds drops the rows of the sections above
/// (#T327). The view stays put on the anchor section's row.
fn retarget_section_folds(this_ed: &mut Editor, owner: gpui::EntityId, block_to_first_item: &[usize]) {
    let anchor_head = this_ed.index_view.as_mut().and_then(|ix| ix.section_fold_anchor.take());
    if !this_ed.modes.is_read() || !crate::motion::fold_has_active(owner) {
        return;
    }
    let Some(map) = this_ed.cached_sections() else { return };
    let row_of = |b: usize| block_to_first_item.get(b).copied().filter(|&i| i != usize::MAX);
    let moving = crate::motion::fold_animating_sections(owner);
    for sec in map.list.iter().filter(|s| moving.contains(&s.key)) {
        if let Some(row) = row_of(sec.head) {
            crate::motion::fold_retarget(owner, &crate::motion::FoldKey::Section(sec.key.clone()), row);
        }
    }
    if let Some(row) = anchor_head.and_then(row_of) {
        crate::motion::fold_set_anchor(owner, row);
    }
}

fn clip_range_in(h: &HierarchyList, key: &crate::motion::FoldKey) -> Option<(usize, std::ops::Range<usize>)> {
    match key {
        crate::motion::FoldKey::IndexGroup(fk) => h.descendant_range_by_fold_key(fk),
        crate::motion::FoldKey::IndexUnlisted => {
            let a = h.index_of_id("unlisted:header")?;
            Some((a, h.descendant_range(a)))
        }
        _ => None,
    }
}

/// A moving index fold's row in `slots` and the descendant range its clip covers.
pub(super) fn clip_range(slots: &[IndexSlot], key: &crate::motion::FoldKey) -> Option<(usize, std::ops::Range<usize>)> {
    clip_range_in(&project_index_hierarchy(slots), key)
}

#[cfg(test)]
pub(super) fn should_rebuild_list_state(
    initialized: bool,
    current_count: usize,
    next_count: usize,
    prev_sig: (u8, u32, u32),
    next_sig: (u8, u32, u32),
) -> bool {
    !initialized || current_count != next_count || prev_sig != next_sig
}

pub(super) fn remap_scroll_top_after_placeholder(
    old_slots: &[IndexSlot],
    new_slots: &[IndexSlot],
    saved_top: ListOffset,
) -> ListOffset {
    let target_ix = match old_slots.get(saved_top.item_ix) {
        Some(IndexSlot::Prose { block_ix, .. }) => new_slots.iter().position(|s| matches!(s, IndexSlot::Prose { block_ix: b, .. } if b == block_ix)),
        _ => None,
    };
    ListOffset { item_ix: target_ix.unwrap_or_else(|| saved_top.item_ix.min(new_slots.len().saturating_sub(1))), offset_in_item: saved_top.offset_in_item }
}

fn estimate_excerpt_lines(text: &str, avail_w: f32, font_px: f32) -> f32 {
    let cap_em = (avail_w / font_px).max(1.0);
    let text_em: f32 = text
        .chars()
        .map(|c| if c >= '\u{2E80}' { 1.0 } else { 0.52 })
        .sum();
    (text_em / cap_em).ceil().clamp(1.0, 8.0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_slot_heights(
    slots: &[IndexSlot],
    doc: Option<&Document>,
    font_px: f32,
    line_height: f32,
    ui: crate::shell_style::UiScale,
    col_w: f32,
    excerpt_mode: IndexExcerptMode,
    excerpts: Option<&HashMap<String, String>>,
) -> Vec<Pixels> {
    let eff_col_w = col_w.max(120.0);
    slots
        .iter()
        .map(|slot| match slot {
            IndexSlot::Loading => px(ui.sm.line_height + space::S5 * 2.0),
            IndexSlot::Empty(_) => px(ui.md.line_height + space::S4 * 2.0),
            IndexSlot::Entry(row) => {
                let top = if row.level == 1 && row.first_top_in_run {
                    space::S2
                } else {
                    space::S0
                };
                let excerpt_text = if row.missing || row.is_folder {
                    None
                } else if !row.rest.trim().is_empty() {
                    Some(row.rest.trim())
                } else {
                    row.excerpt_key
                        .as_ref()
                        .and_then(|ek| excerpts.and_then(|m| m.get(ek)))
                        .map(String::as_str)
                        .filter(|ex| !ex.is_empty())
                };
                let below = excerpt_mode == IndexExcerptMode::Below;
                let ex_lines = excerpt_text.filter(|_| below).map_or(0.0, |ex_text| {
                    let indent = indexrow::indent_px(row.level.saturating_sub(1));
                    let overhead = ix_css::TWISTY_W + sidebar::NOTE_RIGHT + ix_css::ROW_BORDER * 2.0;
                    estimate_excerpt_lines(ex_text, col_w - indent - overhead, indexrow::excerpt_size(ui.sm.size))
                });
                px(top + indexrow::row_height(ex_lines, ui))
            }
            IndexSlot::Prose { block_ix, space_above } => {
                let body = doc
                    .and_then(|d| d.blocks.get(*block_ix))
                    .map_or(font_px * line_height, |entry| {
                        crate::sections::block_height_hint(&entry.block, font_px, line_height, eff_col_w)
                    });
                px((*space_above + body).max(0.0))
            }
            IndexSlot::RunHeader { .. } => px(render::run_header_line_h() + space::S4 + space::S2 + sidebar::GUIDE),
            IndexSlot::NewPageRow { .. } | IndexSlot::UnlistedItem { .. } => px(ui.row_h),
            IndexSlot::RunFooter { .. } => px(space::S2 + space::S3 + sidebar::GUIDE),
            IndexSlot::UnlistedHeader { .. } => px(ui.row_h + space::S2),
        })
        .collect()
}
