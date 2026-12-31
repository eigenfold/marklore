use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use gpui::App;
use gpui::Context;
use marklore_core::index_list::{self, FolderNames, IndexScan};
use marklore_core::treeops;

use crate::backlinks::{LibraryChange, LibraryChanges};
use crate::editor::Editor;
use super::*;

pub(super) fn visible_scan_excerpt_targets(
    scan: &IndexScan,
    level_base: usize,
    scope: &str,
    nested: bool,
    root_entry_count: usize,
    folded: &HashSet<String>,
    mut is_dir: impl FnMut(&str) -> bool,
    title_of: impl Fn(Option<&str>, &str) -> String,
) -> HashSet<String> {
    pub(super) fn walk(
        scan: &IndexScan,
        i: usize,
        level_base: usize,
        scope: &str,
        nested: bool,
        root_entry_count: usize,
        folded: &HashSet<String>,
        is_dir: &mut impl FnMut(&str) -> bool,
        title_of: &impl Fn(Option<&str>, &str) -> String,
        out: &mut HashSet<String>,
    ) {
        let entry = &scan.entries[i];
        let is_folder = index_list::folder_entry(&entry.href, &mut *is_dir);
        if !is_folder && entry.rest.trim().is_empty() {
            if let Some(name) = &entry.name {
                out.insert(name.to_lowercase());
            }
        }
        if entry.children.is_empty() {
            return;
        }
        let title = if is_folder {
            let fname = entry.name.as_deref().unwrap_or("");
            folder_entry_row_title(&entry.title, fname, None)
        } else {
            title_of(entry.name.as_deref(), &entry.title)
        };
        let f_key = fold_key_for(entry.name.as_deref(), &entry.href, &title, scope);
        let default_closed =
            entry_default_closed(root_entry_count, level_base + entry.depth, nested, is_folder);
        if !is_entry_closed(folded, &f_key, default_closed) {
            for &child_ix in &entry.children {
                walk(
                    scan,
                    child_ix,
                    level_base,
                    scope,
                    nested,
                    root_entry_count,
                    folded,
                    is_dir,
                    title_of,
                    out,
                );
            }
        }
    }

    let mut out = HashSet::new();
    let total = scan.entries.len();
    for run in &scan.runs {
        for &root_ix in &run.roots {
            walk(
                scan,
                root_ix,
                level_base,
                scope,
                nested,
                root_entry_count.max(total),
                folded,
                &mut is_dir,
                &title_of,
                &mut out,
            );
        }
    }
    out
}

pub(super) fn visible_own_excerpt_targets(
    scan: &IndexScan,
    folded: &HashSet<String>,
    info: Option<&FolderInfo>,
) -> HashSet<String> {
    visible_scan_excerpt_targets(
        scan,
        1,
        "",
        false,
        scan.entries.len(),
        folded,
        |n| info.and_then(|inf| inf.child(Some(n))).is_some_and(|c| c.directory),
        |name, fallback| {
            info.and_then(|inf| inf.child(name))
                .and_then(|c| c.title.clone())
                .unwrap_or_else(|| fallback.to_string())
        },
    )
}


pub(super) fn should_present_prepared_snapshot(
    cur_prep_gen: u64,
    req_prep_gen: u64,
    cur_doc_rev: u64,
    req_doc_rev: u64,
    cur_fold_rev: (u64, bool),
    req_fold_rev: (u64, bool),
    cur_folder: &Path,
    req_folder: &Path,
) -> bool {
    cur_prep_gen == req_prep_gen
        && cur_doc_rev == req_doc_rev
        && cur_fold_rev == req_fold_rev
        && path_lower(cur_folder) == path_lower(req_folder)
}

pub(super) fn scan_needs_sync_status_checks(scan: &IndexScan) -> bool {
    scan.entries.iter().any(|entry| {
        index_list::is_local_href(&entry.href)
            && (explicit_folder_index_name(&entry.href).is_some() || entry.name.is_none())
    })
}

pub(super) fn scan_has_open_subfolders(
    scan: &IndexScan,
    children: &[FolderChild],
    folded: &HashSet<String>,
) -> bool {
    let names = FolderNames::new(children.iter().map(|c| c.name.as_str()));
    let child_of = |name: &str| names.find(name).map(|i| &children[i]);
    let root_count = scan.entries.len();
    for entry in &scan.entries {
        let child = entry.name.as_deref().and_then(child_of);
        let is_folder = index_list::folder_entry(&entry.href, |n| child_of(n).is_some_and(|c| c.directory));
        if !is_folder || child.is_none() {
            continue;
        }
        let level = 1 + entry.depth;
        let fname = child.map(|c| c.name.as_str()).unwrap_or("");
        let title = folder_entry_row_title(
            &entry.title,
            fname,
            child.and_then(|c| c.title.as_deref()),
        );
        let f_key = fold_key_for(entry.name.as_deref(), &entry.href, &title, "");
        let default_closed = entry_default_closed(root_count, level, false, true);
        if !is_entry_closed(folded, &f_key, default_closed) {
            return true;
        }
    }
    false
}

pub(super) fn visible_own_excerpt_targets_cold_in(
    folders: &mut treeops::Listings,
    scan: &IndexScan,
    folded: &HashSet<String>,
    folder_path: &Path,
    library_root: Option<&Path>,
) -> HashSet<String> {
    visible_scan_excerpt_targets(
        scan,
        1,
        "",
        false,
        scan.entries.len(),
        folded,
        |n| {
            resolve_child_in_library_in(folders, library_root, folder_path, n)
                .one()
                .is_some_and(|p| p.is_dir())
        },
        |_, fallback| fallback.to_string(),
    )
}

#[cfg(test)]
pub(super) fn visible_own_excerpt_targets_cold(
    scan: &IndexScan,
    folded: &HashSet<String>,
    folder_path: &Path,
    library_root: Option<&Path>,
) -> HashSet<String> {
    visible_own_excerpt_targets_cold_in(
        &mut treeops::Listings::default(),
        scan,
        folded,
        folder_path,
        library_root,
    )
}

pub(super) fn read_note_meta(path: &Path, need_excerpt: bool) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(text) = marklore_core::library::read_text_head(path, READ_BYTES_LIMIT) else {
        return (None, None, None);
    };
    // The leading heading only (`files.mjs` `headingOf`); a YAML `title:` is no row title.
    let heading = treeops::leading_heading(&text).map(|h| h.title);
    let excerpt = need_excerpt.then(|| index_list::note_excerpt(&text, heading.as_deref().unwrap_or("")));
    (heading.clone(), heading, excerpt)
}

pub(super) struct FolderListResult {
    pub(super) items: Vec<FolderChild>,
    pub(super) index_path: Option<PathBuf>,
    pub(super) index_scan: Option<std::sync::Arc<IndexScan>>,
    pub(super) all_meta_loaded: bool,
    pub(super) has_case_temps: bool,
}

fn enqueue_index_case_temp_recovery(
    ed: &Editor,
    folders: Vec<PathBuf>,
    cx: &mut Context<Editor>,
) {
    if folders.is_empty() {
        return;
    }
    let Some(shell) = ed.ai_marks.shell.clone() else {
        return;
    };
    cx.spawn(async move |_, cx| {
        let _ = shell.update(cx, |s, cx| {
            crate::treedialogs::TreeOpJob::enqueue_case_temp_recovery(s, folders, cx);
        });
    })
    .detach();
}

pub(crate) fn format_case_recovery_toast(report: &treeops::CaseRecoveryReport) -> Option<String> {
    let mut parts = Vec::new();
    if !report.restored.is_empty() {
        let names: Vec<String> = report
            .restored
            .iter()
            .map(|(_, orig)| {
                orig.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| orig.display().to_string())
            })
            .collect();
        parts.push(marklore_core::i18n::tf!("已恢复上次未完成改名的文件：{}", names.join(", ")));
    }
    if !report.stranded.is_empty() {
        let items: Vec<String> = report
            .stranded
            .iter()
            .map(|(tmp, orig)| {
                let tmp_s = tmp.display().to_string();
                match orig {
                    Some(name) => marklore_core::i18n::tf!("{tmp_s} (原文件名：{name})", tmp_s => tmp_s, name => name),
                    None => tmp_s,
                }
            })
            .collect();
        parts.push(marklore_core::i18n::tf!(
            "发现上次未完成改名的临时文件（未覆盖已有文件）：{}",
            items.join(", ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(marklore_core::i18n::t("；")))
}

pub(super) fn list_folder_sync(
    library_root: Option<&Path>,
    folder: &Path,
    include_index: bool,
    excerpt_names: Option<&HashSet<String>>,
    read_meta_names: Option<&HashSet<String>>,
    open_index_texts: Option<&HashMap<String, String>>,
) -> std::io::Result<FolderListResult> {
    list_folder_sync_in(
        &mut treeops::Listings::default(),
        library_root,
        folder,
        include_index,
        excerpt_names,
        read_meta_names,
        open_index_texts,
    )
}

pub(super) fn list_folder_sync_in(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    folder: &Path,
    include_index: bool,
    excerpt_names: Option<&HashSet<String>>,
    read_meta_names: Option<&HashSet<String>>,
    open_index_texts: Option<&HashMap<String, String>>,
) -> std::io::Result<FolderListResult> {
    let folder = resolve_library_path_in(folders, library_root, folder)
        .one()
        .ok_or_else(|| std::io::Error::other("folder outside library or linked"))?;
    let mut raw_entries: Vec<(String, PathBuf, bool)> = Vec::new();
    let mut has_case_temps = false;
    for raw_name in folders.read_names(&folder)? {
        let name = raw_name.to_string_lossy().into_owned();
        if treeops::is_case_rename_temp_name(&name) {
            has_case_temps = true;
        }
        if marklore_core::library::hidden(&name) || !is_single_normal_component(&raw_name) {
            continue;
        }
        // `folder` was already validated inside `library_root` with disk spelling.
        let path = folder.join(&raw_name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if marklore_core::library::link(&meta) {
            continue;
        }
        if meta.is_dir() {
            raw_entries.push((name, path, true));
        } else if meta.is_file() {
            raw_entries.push((name, path, false));
        }
    }

    let index_path = if include_index {
        let file_names: Vec<&str> = raw_entries
            .iter()
            .filter(|(_, _, is_dir)| !*is_dir)
            .map(|(n, _, _)| n.as_str())
            .collect();
        treeops::find_index_name(&file_names).map(|n| folder.join(n))
    } else {
        None
    };
    let index_scan = index_path.as_ref().and_then(|p| {
        let live = open_index_texts.and_then(|m| m.get(&path_lower(p)));
        folders.index_page(p, live.map(String::as_str))
    });
    let sub_excerpt_names = if include_index && excerpt_names.is_none() {
        index_scan.as_ref().map(|scan| {
            scan.runs
                .iter()
                .flat_map(|r| r.roots.iter())
                .filter_map(|&ri| {
                    let e = &scan.entries[ri];
                    (!index_list::folder_entry(&e.href, |_| false) && e.rest.trim().is_empty())
                        .then(|| e.name.as_ref().map(|n| n.to_lowercase()))
                        .flatten()
                })
                .collect::<HashSet<String>>()
        })
    } else {
        None
    };
    let wanted_excerpts = excerpt_names.or(sub_excerpt_names.as_ref());

    let mut items = Vec::new();
    let mut all_meta_loaded = true;
    for (name, path, is_dir) in raw_entries {
        if is_dir {
            // A folder's title is its own index's heading (its display name).
            let (page_count, title) = if read_meta_names.is_none_or(|set| set.contains(&name.to_lowercase())) {
                marklore_core::library::folder_meta_in(folders, &path, true)
            } else {
                (None, None)
            };
            items.push(FolderChild {
                name,
                path,
                directory: true,
                title,
                heading: None,
                excerpt: None,
                page_count,
            });
        } else if treeops::is_markdown_path(&name) {
            let lower = name.to_lowercase();
            let need_meta = read_meta_names.is_none_or(|set| set.contains(&lower));
            let need_excerpt = need_meta
                && !treeops::is_index_name(&name)
                && wanted_excerpts.is_none_or(|set| set.contains(&lower));
            let (title, heading, excerpt) = if need_meta && index_path.as_ref() == Some(&path) {
                let title = index_scan.as_ref().and_then(|p| treeops::leading_heading(&p.source)).map(|h| h.title);
                (title.clone(), title, None)
            } else if need_meta {
                read_note_meta(&path, need_excerpt)
            } else {
                all_meta_loaded = false;
                (None, None, None)
            };
            items.push(FolderChild {
                name,
                path,
                directory: false,
                title,
                heading,
                excerpt,
                page_count: None,
            });
        }
    }
    items.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| marklore_core::library::name_order(&a.name, &b.name))
    });
    Ok(FolderListResult {
        items,
        index_path,
        index_scan,
        all_meta_loaded,
        has_case_temps,
    })
}

/// The title of a folder's entry row on an index page: the entry's text as
/// written on that page, else the folder's display name. Only that row
/// shows the entry text; everywhere else the folder goes by
/// [`folder_display_name`].
pub(super) fn folder_entry_row_title(
    entry_title: &str,
    folder_name: &str,
    index_heading: Option<&str>,
) -> String {
    if let Some(written) = index_list::writable_title(entry_title) {
        return written;
    }
    folder_display_name(folder_name, None, index_heading)
}

pub(super) fn sync_index_view(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let Some(folder_path) = this_ed.index_folder_path() else {
        return;
    };
    let is_generated = this_ed.is_generated_index();
    let is_edit = (this_ed.modes.mode == crate::modes::Mode::Edit || this_ed.modes.banner_suppressed)
        && !this_ed.is_diff()
        && !is_generated;
    let layout = IndexLayout::read(f32::from(this_ed.style.size));
    let doc_rev = this_ed.doc_rev();
    let cur_blocks = this_ed.doc.blocks.len();
    let cur_runs_sig = index_runs_sig(&this_ed.doc);
    let fold_rev = load::modes_fold_rev(this_ed);
    let lib_changes = this_ed.library_index.as_ref().map(|lib| {
        let l = lib.read(cx);
        let seq = this_ed.index_view.as_ref().map_or(0, |ix| ix.last_lib_change_seq);
        (l.change_seq(), l.changes_since(seq))
    });

    let (need_scan, scan_changed, mode_changed, fold_changed, nav_size_changed) = {
        let ix = this_ed.index_view.as_mut().unwrap();
        let rev_changed = ix.doc_rev != doc_rev;
        let structure_changed = !ix.list_initialized
            || ix.doc_block_count != cur_blocks
            || ix.index_runs_sig != cur_runs_sig;
        let scan_changed = structure_changed || (rev_changed && is_generated);
        let mode_changed = ix.mode_is_edit != is_edit;
        if !is_edit && ix.mode_is_edit {
            ix.new_page = None;
            ix.drag = None;
        }
        if scan_changed {
            ix.new_page = None;
            ix.close_relocate();
            ix.row_bounds.invalidate();
        } else if rev_changed {
            ix.doc_rev = doc_rev;
        }
        let nav_size_changed = ix
            .layout
            .replace(layout)
            .is_some_and(|before| before.nav_size != layout.nav_size);
        let fold_changed = ix.last_fold_rev != fold_rev;
        (scan_changed, scan_changed, mode_changed, fold_changed, nav_size_changed)
    };
    if nav_size_changed {
        actions::size_name_inputs(this_ed, layout.ui, cx);
    }

    if need_scan {
        // The rows show what is written, a title being typed stands in the row of its entry.
        let prev_scan = this_ed.index_view.as_ref().map(|ix| ix.scan.clone());
        let keep_unlisted = prev_scan
            .as_ref()
            .is_some_and(|prev| this_ed.has_unfinished_index_title_in(prev));
        let scan = std::sync::Arc::new(index_list::scan_index(&this_ed.written_text()));
        this_ed.relocate_title(&scan, PageEdit::Replaced, keep_unlisted, cx);
        let ix = this_ed.index_view.as_mut().unwrap();
        ix.doc_rev = doc_rev;
        ix.scan = scan;
        let pruned = prune_unused_status_targets(ix);
        ix.mark_dirty();
        if pruned {
            this_ed.notify_shell_follow_disk(cx);
        }
    }
    if let Some(ix) = &mut this_ed.index_view {
        let stale_relocate = ix.relocate.as_ref().is_some_and(|m| {
            m.doc_rev != doc_rev
                || !ix
                    .scan
                    .entries
                    .iter()
                    .any(|e| e.line == m.entry_line && e.href == m.orig_href)
        });
        if stale_relocate {
            ix.close_relocate();
        }
    }

    let same_folder = this_ed
        .index_view
        .as_ref()
        .and_then(|ix| ix.folder.as_ref())
        .is_some_and(|f| path_lower(&f.folder_path) == path_lower(&folder_path));

    if !same_folder {
        let cached = this_ed
            .ai_marks
            .shell
            .as_ref()
            .and_then(|sh| sh.upgrade())
            .and_then(|sh| sh.read(cx).cached_index_folder(&folder_path))
            .or_else(|| {
                this_ed.on_cached_folder
                    .as_ref()
                    .and_then(|cb| cb(&folder_path, cx))
                    .map(|c| (c, 0, false))
            });
        let scan_root = this_ed.index_view.as_ref().unwrap().scan.clone();
        let mut fast_info: Option<FolderInfo> = None;
        if let Some((children, cache_gen, refreshing)) = cached.as_ref() {
            let can_fast = if is_generated {
                let gen_root_count = children
                    .iter()
                    .filter(|c| !treeops::is_index_name(&c.name))
                    .count();
                !children.iter().any(|c| {
                    if !c.directory {
                        return false;
                    }
                    let title = folder_display_name(&c.name, None, c.title.as_deref());
                    let fk = fold_key_for(
                        Some(&c.name),
                        &index_list::href_for(&c.name, true),
                        &title,
                        "",
                    );
                    let def = entry_default_closed(gen_root_count, 1, false, true);
                    !is_entry_closed(&this_ed.modes.folds.folded, &fk, def)
                })
            } else {
                !scan_needs_sync_status_checks(&scan_root)
                    && !scan_has_open_subfolders(&scan_root, children, &this_ed.modes.folds.folded)
            };
            if can_fast {
                let mut candidate = FolderInfo::new(folder_path.clone());
                candidate.set_children(children.clone());
                candidate.status = LoadStatus::Ready;
                candidate.has_presented = true;
                candidate.seeded_tree_gen = Some(*cache_gen);
                candidate.unlisted_meta_loaded = true;
                if *refreshing {
                    candidate.stale = true;
                }
                let visible_names = if is_generated {
                    HashSet::new()
                } else {
                    visible_own_excerpt_targets(
                        &scan_root,
                        &this_ed.modes.folds.folded,
                        Some(&candidate),
                    )
                };
                let mut all_excerpts_in_memory = true;
                for c in &candidate.children {
                    let want = if is_generated {
                        !c.directory && !treeops::is_index_name(&c.name)
                    } else {
                        !c.directory && visible_names.contains(&c.name.to_lowercase())
                    };
                    if want {
                        let key = if is_generated {
                            path_lower(&c.path)
                        } else {
                            format!("own:{}", c.name.to_lowercase())
                        };
                        if let Some(live_text) = load::read_open_note_excerpt_prefix(this_ed, &c.path, cx) {
                            let ex = index_list::note_excerpt(
                                &live_text,
                                c.title.as_deref().unwrap_or(""),
                            );
                            candidate.asked.insert(key.clone());
                            candidate.excerpts.insert(key, ex);
                        } else if let Some(ex) = &c.excerpt {
                            candidate.asked.insert(key.clone());
                            candidate.excerpts.insert(key, ex.clone());
                        } else if candidate.asked.len() < EXCERPT_LIMIT {
                            all_excerpts_in_memory = false;
                            break;
                        }
                    }
                }
                if all_excerpts_in_memory {
                    fast_info = Some(candidate);
                }
            }
        }

        let had_subfolders = !this_ed.index_view.as_ref().unwrap().subfolders.is_empty();
        if let Some(info) = fast_info {
            let ix = this_ed.index_view.as_mut().unwrap();
            ix.prep_gen = ix.prep_gen.wrapping_add(1);
            ix.prep_changes = Some(Vec::new());
            ix.folder = Some(info);
            ix.close_relocate();
            ix.subfolders.clear();
            ix.sub_tasks.clear();
            ix.folder_task = None;
            ix.excerpt_queue.clear();
            ix.excerpt_task = None;
            ix.excerpt_gen = ix.excerpt_gen.wrapping_add(1);
            ix.excerpt_in_flight_stale.clear();
            ix.status_queue.clear();
            ix.status_task = None;
            ix.status_gen = ix.status_gen.wrapping_add(1);
            ix.hover.borrow_mut().clear_row_hover_quiet();
            ix.last_lib_change_seq = lib_changes.as_ref().map_or(0, |(cur, _)| *cur);
            ix.mark_dirty();
            if had_subfolders {
                this_ed.notify_shell_follow_disk(cx);
            }
        } else {
            let mut loading_info = FolderInfo::new(folder_path.clone());
            loading_info.status = LoadStatus::Loading;
            loading_info.has_presented = false;
            let (req_prep_gen, req_doc_rev, req_fold_rev) = {
                let ix = this_ed.index_view.as_mut().unwrap();
                ix.prep_gen = ix.prep_gen.wrapping_add(1);
                ix.prep_changes = Some(Vec::new());
                ix.folder = Some(loading_info);
                ix.close_relocate();
                ix.subfolders.clear();
                ix.sub_tasks.clear();
                ix.folder_task = None;
                ix.excerpt_queue.clear();
                ix.excerpt_task = None;
                ix.excerpt_gen = ix.excerpt_gen.wrapping_add(1);
                ix.excerpt_in_flight_stale.clear();
                ix.status_queue.clear();
                ix.status_task = None;
                ix.status_gen = ix.status_gen.wrapping_add(1);
                ix.hover.borrow_mut().clear_row_hover_quiet();
                ix.last_lib_change_seq = lib_changes.as_ref().map_or(0, |(cur, _)| *cur);
                ix.mark_dirty();
                (ix.prep_gen, ix.doc_rev, load::modes_fold_rev(this_ed))
            };
            if had_subfolders {
                this_ed.notify_shell_follow_disk(cx);
            }
            let (cached_subfolders, watch_roots) = this_ed
                .ai_marks
                .shell
                .as_ref()
                .and_then(|sh| sh.upgrade())
                .map(|sh| {
                    let s = sh.read(cx);
                    (s.cached_subfolders_under(&folder_path), s.roots())
                })
                .unwrap_or_else(|| (HashMap::new(), this_ed.library_root.iter().cloned().collect()));
            let (open_note_prefixes, open_index_texts) = load::snapshot_open_notes_for_prep(this_ed, 
                &folder_path,
                &scan_root,
                &this_ed.modes.folds.folded,
                cached.as_ref().map(|(c, _, _)| c.as_slice()),
                Some(cx.entity_id()),
                cx,
            );
            let prep_input = PreparedIndexInput {
                library_root: this_ed.library_root.clone(),
                watch_roots,
                folder_path: folder_path.clone(),
                is_generated,
                scan_root: scan_root.clone(),
                folded: this_ed.modes.folds.folded.clone(),
                cached_root: cached,
                cached_subfolders,
                open_note_prefixes,
                open_index_texts,
            };
            let req_folder = folder_path.clone();
            this_ed.index_view.as_mut().unwrap().folder_task = Some(cx.spawn(async move |this, cx| {
                let mut snapshot = cx
                    .background_executor()
                    .spawn(async move { prepare_index_snapshot_bg(prep_input) })
                    .await;
                let _ = this.update(cx, |ed, cx| {
                    let cur_fold_rev = load::modes_fold_rev(ed);
                    let cur_doc_rev = ed.doc_rev();
                    let matches_req = ed.index_view.as_ref().is_some_and(|ix| {
                        let cur_folder = ix
                            .folder
                            .as_ref()
                            .map(|f| f.folder_path.as_path())
                            .unwrap_or(Path::new(""));
                        should_present_prepared_snapshot(
                            ix.prep_gen,
                            req_prep_gen,
                            cur_doc_rev,
                            req_doc_rev,
                            cur_fold_rev,
                            req_fold_rev,
                            cur_folder,
                            &req_folder,
                        )
                    });
                    if !matches_req {
                        let should_reprep = ed
                            .index_view
                            .as_mut()
                            .is_some_and(|ix| ix.clear_rejected_cold_prep(req_prep_gen));
                        if should_reprep && ed.is_index_view() {
                            load::sync_index_view(ed, cx);
                            cx.notify();
                        }
                        return;
                    }

                    // Refresh live open-tab excerpt overrides (self-safe) in case tabs changed while preparing.
                    for c in &snapshot.info.children {
                        if !c.directory {
                            let key = if is_generated {
                                path_lower(&c.path)
                            } else {
                                format!("own:{}", c.name.to_lowercase())
                            };
                            if snapshot.info.asked.contains(&key) {
                                if let Some(live) = load::read_open_note_excerpt_prefix(ed, &c.path, cx) {
                                    let ex = index_list::note_excerpt(
                                        &live,
                                        c.title.as_deref().unwrap_or(""),
                                    );
                                    snapshot.info.excerpts.insert(key, ex);
                                }
                            }
                        }
                    }
                    for sub in snapshot.subfolders.values() {
                        if sub.status == LoadStatus::Ready {
                            for item in &sub.items {
                                if !item.directory {
                                    let key = path_lower(&item.path);
                                    if snapshot.info.asked.contains(&key) {
                                        if let Some(live) =
                                            load::read_open_note_excerpt_prefix(ed, &item.path, cx)
                                        {
                                            let ex = index_list::note_excerpt(
                                                &live,
                                                item.title.as_deref().unwrap_or(""),
                                            );
                                            snapshot.info.excerpts.insert(key, ex);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(sh) = ed.ai_marks.shell.as_ref().and_then(|sh| sh.upgrade()) {
                        let sh_r = sh.read(cx);
                        if let Some(seeded_gen) = snapshot.info.seeded_tree_gen {
                            if let Some((g, refreshing)) = sh_r.folder_cache_gen(&req_folder) {
                                if refreshing || g != seeded_gen {
                                    snapshot.info.stale = true;
                                }
                            }
                        }
                        for sub in snapshot.subfolders.values_mut() {
                            if let Some(seeded_gen) = sub.seeded_tree_gen {
                                if let Some((g, refreshing)) = sh_r.folder_cache_gen(&sub.folder_path) {
                                    if refreshing || g != seeded_gen {
                                        sub.stale = true;
                                    }
                                }
                            }
                        }
                    }

                    // Its subfolders are watched, and its seeded marks' targets polled where
                    // no watched folder reports them (#T358).
                    let follow = !snapshot.subfolders.is_empty() || !snapshot.info.statuses.is_empty();
                    let prev_stale = ed
                        .index_view
                        .as_ref()
                        .and_then(|ix| ix.folder.as_ref())
                        .is_some_and(|f| f.stale);
                    if prev_stale {
                        snapshot.info.stale = true;
                        snapshot.subfolders.values_mut().for_each(|sub| sub.stale = true);
                    }
                    snapshot.info.has_presented = true;
                    let need_reload = snapshot.info.stale;
                    let recovery_folders = std::mem::take(&mut snapshot.recovery_folders);
                    if let Some(ix) = &mut ed.index_view {
                        ix.revalidate_prepared_statuses(&mut snapshot.info);
                        ix.folder = Some(snapshot.info);
                        ix.subfolders = snapshot.subfolders;
                        ix.folder_task = None;
                        ix.mark_dirty();
                    }
                    if follow {
                        ed.notify_shell_follow_disk(cx);
                    }
                    if !recovery_folders.is_empty() {
                        enqueue_index_case_temp_recovery(ed, recovery_folders, cx);
                    }
                    if need_reload {
                        load::start_folder_load(ed, req_folder, cx);
                    }
                    cx.notify();
                });
            }));
        }
    } else {
        let (cur_cache_gen, sub_cache_gens) = this_ed
            .ai_marks
            .shell
            .as_ref()
            .and_then(|sh| sh.upgrade())
            .map(|sh| {
                let s = sh.read(cx);
                let root_gen = s.folder_cache_gen(&folder_path);
                let sub_gens: Vec<(PathBuf, Option<u64>, bool)> = this_ed
                    .index_view
                    .as_ref()
                    .map(|ix| {
                        ix.subfolders
                            .values()
                            .filter(|sub| !sub.stale && sub.seeded_tree_gen.is_some())
                            .map(|sub| {
                                let p = &sub.folder_path;
                                let cg = s.folder_cache_gen(p);
                                (p.clone(), cg.map(|(g, _)| g), cg.is_some_and(|(_, r)| r))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (root_gen, sub_gens)
            })
            .unwrap_or((None, Vec::new()));
        let ix = this_ed.index_view.as_mut().unwrap();
        if !ix.folder.as_ref().is_some_and(|f| f.stale) {
            if cur_cache_gen.is_some_and(|(_, r)| r) {
                if let Some(f) = &mut ix.folder {
                    if f.seeded_tree_gen.is_some() {
                        f.stale = true;
                        ix.mark_dirty();
                    }
                }
            } else {
                ix.invalidate_if_tree_cache_stale(
                    &folder_path,
                    cur_cache_gen.map(|(g, _)| g),
                );
            }
        }
        for (sub_path, sub_gen, sub_refreshing) in sub_cache_gens {
            if sub_refreshing {
                let sub_key = marklore_core::backlinks::path_key(&sub_path);
                if let Some(sub) = ix.subfolders.get_mut(&sub_key) {
                    if sub.seeded_tree_gen.is_some() {
                        sub.stale = true;
                        ix.sub_version += 1;
                        ix.mark_dirty();
                    }
                }
            } else {
                ix.invalidate_if_tree_cache_stale(&sub_path, sub_gen);
            }
        }
        if let Some((_, changes)) = lib_changes {
            match changes {
                LibraryChanges::None => {}
                LibraryChanges::Events(seq, events) => {
                    ix.last_lib_change_seq = seq;
                    ix.apply_library_changes(&this_ed.file, &events);
                }
                LibraryChanges::Full(seq) => {
                    ix.last_lib_change_seq = seq;
                    ix.apply_library_changes(&this_ed.file, &[LibraryChange::All]);
                }
            }
        }
    }

    let (need_folder, need_rebuild) = {
        let ix = this_ed.index_view.as_ref().unwrap();
        let need_folder = ix.folder.as_ref().is_some_and(|f| {
            (f.status == LoadStatus::Idle || (f.stale && f.status != LoadStatus::Loading))
                && ix.folder_task.is_none()
        });
        let layout_changed = ix.list_layout != Some(layout);
        let need_rebuild = scan_changed
            || mode_changed
            || fold_changed
            || layout_changed
            || ix.slots_rev != ix.list_rev
            || this_ed.list.item_count() != ix.slots.len();
        (need_folder, need_rebuild)
    };

    if need_folder {
        load::start_folder_load(this_ed, folder_path.clone(), cx);
    }

    if need_rebuild {
        slots::rebuild_index_slots(this_ed, is_edit, cx);
    }
    let need_outline = this_ed
        .index_view
        .as_ref()
        .is_some_and(|ix| ix.outline_slots_rev != ix.slots_rev || this_ed.outline_dirty);
    if need_outline {
        slots::sync_index_outline(this_ed, cx);
    }
}

pub(super) fn on_tree_cache_updated(this_ed: &mut Editor,
    folder: &Path,
    new_gen: Option<u64>,
    cx: &mut Context<Editor>,
) {
    let reload_dir = {
        let Some(ix) = &mut this_ed.index_view else {
            return;
        };
        let mut changed = ix.invalidate_if_tree_cache_stale(folder, new_gen);
        let folder_low = path_lower(folder);
        if let Some(info) = &mut ix.folder {
            for c in &mut info.children {
                if c.directory && path_lower(&c.path) == folder_low && c.page_count.is_some() {
                    c.page_count = None;
                    info.stale = true;
                    info.version += 1;
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        ix.mark_dirty();
        (ix.folder_task.is_none() && ix.folder.as_ref().is_some_and(|f| f.stale))
            .then(|| ix.folder.as_ref().map(|f| f.folder_path.clone()))
            .flatten()
    };
    if let Some(dir) = reload_dir {
        load::start_folder_load(this_ed, dir, cx);
    }
    cx.notify();
}

pub(super) fn invalidate_index_from_changes(this_ed: &mut Editor,
    changes: &[LibraryChange],
    cx: &mut Context<Editor>,
) {
    let Some(ix) = &mut this_ed.index_view else {
        return;
    };
    if ix.apply_library_changes(&this_ed.file, changes) {
        cx.notify();
    }
}

pub(super) fn modes_fold_rev(this_ed: &Editor) -> (u64, bool) {
    (this_ed.modes.folds.rev(), this_ed.modes.is_read())
}

pub(super) fn snapshot_open_notes_for_prep(this_ed: &Editor,
    folder_path: &Path,
    scan_root: &IndexScan,
    folded: &HashSet<String>,
    cached_root: Option<&[FolderChild]>,
    self_entity_id: Option<gpui::EntityId>,
    cx: &App,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let is_generated = this_ed.is_generated_index();
    let shell = this_ed.ai_marks.shell.as_ref().and_then(|sh| sh.upgrade());
    let open_index_dirs = match (cached_root.is_none(), &shell) {
        (true, Some(sh)) => open_descendant_index_dirs(folder_path, sh.read(cx).tabs.iter().filter_map(|t| {
            t.editor().is_some_and(|ed| self_entity_id != Some(ed.entity_id()) && !ed.read(cx).is_diff() && !ed.read(cx).is_generated_index()).then_some(t.path.as_path())
        })),
        _ => HashSet::new(),
    };
    let scope = PrepOpenTabScope::from_scan(scan_root, folded, cached_root, &open_index_dirs);
    let (mut prefixes, index_texts) = shell
        .map(|sh| {
            sh.read(cx).snapshot_open_notes_filtered(
                self_entity_id,
                EXCERPT_READ_BYTES_LIMIT as usize,
                |tab_path| {
                    if is_generated {
                        let Some(rel) = strip_library_prefix(folder_path, tab_path) else {
                            return (false, false);
                        };
                        let comps: Vec<_> = rel
                            .components()
                            .filter_map(|c| match c {
                                std::path::Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
                                _ => None,
                            })
                            .collect();
                        if comps.len() == 1 {
                            return (!is_index_file(tab_path), false);
                        }
                        if comps.len() >= 2 {
                            let is_idx = is_index_file(tab_path);
                            return (!is_idx, is_idx);
                        }
                        (false, false)
                    } else {
                        scope.classify(folder_path, tab_path, folded)
                    }
                },
                cx,
            )
        })
        .unwrap_or_default();
    if !is_generated && !this_ed.is_diff() && scope.classify(folder_path, &this_ed.file, folded).0 {
        prefixes.insert(
            path_lower(&this_ed.file),
            this_ed.excerpt_prefix(EXCERPT_READ_BYTES_LIMIT as usize),
        );
    }
    (prefixes, index_texts)
}

pub(super) fn snapshot_open_index_text_in(this_ed: &Editor,
    folder_path: &Path,
    self_entity_id: Option<gpui::EntityId>,
    cx: &App,
) -> HashMap<String, String> {
    this_ed.ai_marks
        .shell
        .as_ref()
        .and_then(|sh| sh.upgrade())
        .map(|sh| {
            sh.read(cx)
                .snapshot_open_notes_filtered(
                    self_entity_id,
                    0,
                    |tab_path| (false, is_direct_index_child(folder_path, tab_path)),
                    cx,
                )
                .1
        })
        .unwrap_or_default()
}

pub(super) fn start_folder_load(this_ed: &mut Editor, folder_path: PathBuf, cx: &mut Context<Editor>) {
    let library_root = this_ed.library_root.clone();
    let is_generated = this_ed.is_generated_index();
    let (excerpt_targets, read_meta_names) = if is_generated {
        (None, None)
    } else {
        this_ed
            .index_view
            .as_ref()
            .map(|ix| {
                let ex = visible_own_excerpt_targets(
                    &ix.scan,
                    &this_ed.modes.folds.folded,
                    ix.folder.as_ref(),
                );
                let meta = (!ix.tray_open).then(|| {
                    ix.scan
                        .entries
                        .iter()
                        .filter_map(|e| e.name.as_ref().map(|n| n.to_lowercase()))
                        .collect::<HashSet<String>>()
                });
                (Some(ex), meta)
            })
            .unwrap_or((None, None))
    };
    if let Some(ix) = &mut this_ed.index_view {
        if let Some(f) = &mut ix.folder {
            f.stale = false;
            if f.status == LoadStatus::Idle {
                f.status = LoadStatus::Loading;
            }
        }
        let read_path = folder_path.clone();
        ix.folder_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    list_folder_sync(
                        library_root.as_deref(),
                        &read_path,
                        false,
                        excerpt_targets.as_ref(),
                        read_meta_names.as_ref(),
                        None,
                    )
                })
                .await;
            let _ = this.update(cx, |ed, cx| {
                let is_gen = ed.is_generated_index();
                let live_excerpts: Vec<(String, String)> = match &res {
                    Ok(listed) => listed
                        .items
                        .iter()
                        .filter(|c| !c.directory && c.excerpt.is_some() && !(is_gen && treeops::is_index_name(&c.name)))
                        .map(|c| {
                            let key = if is_gen {
                                path_lower(&c.path)
                            } else {
                                format!("own:{}", c.name.to_lowercase())
                            };
                            let ex = load::read_open_note_excerpt_prefix(ed, &c.path, cx)
                                .map(|live| {
                                    index_list::note_excerpt(
                                        &live,
                                        c.title.as_deref().unwrap_or(""),
                                    )
                                })
                                .unwrap_or_else(|| c.excerpt.clone().unwrap_or_default());
                            (key, ex)
                        })
                        .collect(),
                    Err(_) => Vec::new(),
                };
                let Some(ix) = &mut ed.index_view else { return };
                let Some(info) = &mut ix.folder else { return };
                if path_lower(&info.folder_path) != path_lower(&folder_path) {
                    return;
                }
                let loaded_ok = res.is_ok();
                let recover_folder = res
                    .as_ref()
                    .ok()
                    .is_some_and(|listed| listed.has_case_temps)
                    .then(|| folder_path.clone());
                match res {
                    Ok(listed) => {
                        info.set_children(listed.items);
                        info.seeded_tree_gen = None;
                        info.unlisted_meta_loaded = listed.all_meta_loaded;
                        for (key, ex) in live_excerpts {
                            info.asked.insert(key.clone());
                            info.excerpts.insert(key, ex);
                        }
                        info.status = LoadStatus::Ready;
                        info.has_presented = true;
                        info.statuses.clear();
                        info.checking.clear();
                    }
                    Err(_) => {
                        if info.status != LoadStatus::Ready {
                            info.status = LoadStatus::Error;
                            info.has_presented = true;
                        }
                    }
                }
                let restale = info.stale;
                info.version += 1;
                if loaded_ok {
                    ix.status_queue.clear();
                    ix.status_task = None;
                    ix.status_gen = ix.status_gen.wrapping_add(1);
                }
                ix.folder_task = None;
                ix.mark_dirty();
                if let Some(dir) = recover_folder {
                    enqueue_index_case_temp_recovery(ed, vec![dir], cx);
                }
                if restale {
                    load::start_folder_load(ed, folder_path, cx);
                }
                cx.notify();
            });
        }));
    }
}

pub(super) fn start_subfolder_load(this_ed: &mut Editor, folder_path: PathBuf, cx: &mut Context<Editor>) {
    let sub_key = marklore_core::backlinks::path_key(&folder_path);
    let mut inserted_new = false;
    {
        let Some(ix) = &mut this_ed.index_view else { return };
        if let Some(sub) = ix.subfolders.get_mut(&sub_key) {
            if !sub.stale || sub.status == LoadStatus::Loading {
                return;
            }
            sub.stale = false;
            sub.status = LoadStatus::Loading;
        } else {
            ix.subfolders.insert(sub_key.clone(), SubfolderInfo::new(folder_path.clone()));
            inserted_new = true;
        }
    }
    if inserted_new {
        this_ed.notify_shell_follow_disk(cx);
    }
    let library_root = this_ed.library_root.clone();
    let open_index_texts =
        load::snapshot_open_index_text_in(this_ed, &folder_path, Some(cx.entity_id()), cx);
    let read_path = folder_path.clone();
    let task_key = sub_key.clone();
    let task = cx.spawn(async move |this, cx| {
        let res = cx
            .background_executor()
            .spawn(async move {
                list_folder_sync(
                    library_root.as_deref(),
                    &read_path,
                    true,
                    None,
                    None,
                    Some(&open_index_texts),
                )
            })
            .await;
        let _ = this.update(cx, |ed, cx| {
            let sub_excerpts: Vec<(String, String)> = match &res {
                Ok(listed) => listed
                    .items
                    .iter()
                    .filter(|c| !c.directory && c.excerpt.is_some())
                    .map(|c| {
                        let key = path_lower(&c.path);
                        let ex = load::read_open_note_excerpt_prefix(ed, &c.path, cx)
                            .map(|live| {
                                index_list::note_excerpt(
                                    &live,
                                    c.title.as_deref().unwrap_or(""),
                                )
                            })
                            .unwrap_or_else(|| c.excerpt.clone().unwrap_or_default());
                        (key, ex)
                    })
                    .collect(),
                Err(_) => Vec::new(),
            };
            let Some(ix) = &mut ed.index_view else { return };
            if let Some(info) = &mut ix.folder {
                for (key, ex) in sub_excerpts {
                    info.asked.insert(key.clone());
                    info.excerpts.insert(key, ex);
                }
            }
            let recover_folder = res
                .as_ref()
                .ok()
                .is_some_and(|listed| listed.has_case_temps)
                .then(|| folder_path.clone());
            let mut updated_sub = false;
            if let Some(sub) = ix.subfolders.get_mut(&sub_key) {
                match res {
                    Ok(listed) => {
                        sub.set_items(listed.items);
                        sub.index_path = listed.index_path;
                        sub.index_scan = listed.index_scan;
                        sub.seeded_tree_gen = None;
                        sub.status = LoadStatus::Ready;
                    }
                    Err(_) => {
                        sub.status = LoadStatus::Error;
                    }
                }
                ix.sub_version += 1;
                ix.sub_tasks.remove(&sub_key);
                ix.mark_dirty();
                updated_sub = true;
            }
            if updated_sub {
                if let Some(dir) = recover_folder {
                    enqueue_index_case_temp_recovery(ed, vec![dir], cx);
                }
                cx.notify();
            }
        });
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.sub_tasks.insert(task_key, task);
    }
}

pub(super) fn open_descendant_index_dirs<'a>(
    folder_path: &Path,
    tab_paths: impl IntoIterator<Item = &'a Path>,
) -> HashSet<String> {
    tab_paths
        .into_iter()
        .filter(|p| is_index_file(p))
        .filter_map(|p| {
            let rel = strip_library_prefix(folder_path, p)?;
            let mut comps = rel.components();
            let std::path::Component::Normal(first) = comps.next()? else { return None };
            let mut rest = comps.peekable();
            (rest.peek().is_some() && rest.all(|c| matches!(c, std::path::Component::Normal(_))))
                .then(|| first.to_string_lossy().to_lowercase())
        })
        .collect()
}

pub(super) struct PrepOpenTabScope {
    pub(super) root_note_names: HashSet<String>,
    pub(super) open_root_subfolders: HashSet<String>,
}

impl PrepOpenTabScope {
    pub(super) fn from_scan(
        scan: &IndexScan,
        folded: &HashSet<String>,
        cached_root: Option<&[FolderChild]>,
        open_index_dirs: &HashSet<String>,
    ) -> Self {
        let cached_dirs: Option<HashSet<String>> = cached_root.map(|children| {
            children
                .iter()
                .filter(|c| c.directory)
                .map(|c| c.name.to_lowercase())
                .collect()
        });
        let cached_titles: HashMap<String, Option<&str>> = cached_root
            .map(|children| {
                children
                    .iter()
                    .map(|c| (c.name.to_lowercase(), c.title.as_deref()))
                    .collect()
            })
            .unwrap_or_default();
        let mut scope = Self {
            root_note_names: HashSet::new(),
            open_root_subfolders: HashSet::new(),
        };
        fn walk(
            scan: &IndexScan,
            i: usize,
            folded: &HashSet<String>,
            cached_dirs: Option<&HashSet<String>>,
            cached_titles: &HashMap<String, Option<&str>>,
            open_index_dirs: &HashSet<String>,
            scope: &mut PrepOpenTabScope,
        ) {
            let entry = &scan.entries[i];
            let is_folder_known = index_list::folder_entry(&entry.href, |n| {
                cached_dirs.is_some_and(|dirs| dirs.contains(&n.to_lowercase()))
            });
            let could_be_folder = index_list::folder_entry(&entry.href, |n| {
                cached_dirs.map_or_else(
                    || !index_list::is_attachment(n) || open_index_dirs.contains(&n.to_lowercase()),
                    |dirs| dirs.contains(&n.to_lowercase()),
                )
            });
            let level = 1 + entry.depth;
            let fname = entry.name.as_deref().unwrap_or("");
            let title = if could_be_folder {
                folder_entry_row_title(
                    &entry.title,
                    fname,
                    cached_titles.get(&fname.to_lowercase()).copied().flatten(),
                )
            } else {
                entry.title.clone()
            };
            let f_key = fold_key_for(entry.name.as_deref(), &entry.href, &title, "");
            let default_closed =
                entry_default_closed(scan.entries.len(), level, false, could_be_folder);
            let closed = is_entry_closed(folded, &f_key, default_closed);
            if let Some(n) = entry.name.as_deref() {
                let lower = n.to_lowercase();
                if !is_folder_known && entry.rest.trim().is_empty() {
                    scope.root_note_names.insert(lower.clone());
                }
                if could_be_folder && !closed {
                    scope.open_root_subfolders.insert(lower);
                }
            }
            if closed {
                return;
            }
            for &k in &entry.children {
                walk(scan, k, folded, cached_dirs, cached_titles, open_index_dirs, scope);
            }
        }
        for run in &scan.runs {
            for &ri in &run.roots {
                walk(scan, ri, folded, cached_dirs.as_ref(), &cached_titles, open_index_dirs, &mut scope);
            }
        }
        scope
    }

    pub(super) fn classify(&self, folder_path: &Path, tab_path: &Path, folded: &HashSet<String>) -> (bool, bool) {
        let Some(rel) = strip_library_prefix(folder_path, tab_path) else {
            return (false, false);
        };
        let mut comps = Vec::new();
        for comp in rel.components() {
            match comp {
                std::path::Component::Normal(seg) => comps.push(seg.to_string_lossy().to_lowercase()),
                _ => return (false, false),
            }
        }
        if comps.is_empty() {
            return (false, false);
        }
        if comps.len() == 1 {
            return (self.root_note_names.contains(&comps[0]), false);
        }
        let dirs = &comps[..comps.len() - 1];
        if dirs.len() > 9 || !self.open_root_subfolders.contains(&dirs[0]) {
            return (false, false);
        }
        for k in 1..dirs.len() {
            let f_key = format!("ix:{}", dirs[..=k].join("/"));
            if is_entry_closed(folded, &f_key, true) {
                return (false, false);
            }
        }
        let is_idx = is_index_file(tab_path);
        (!is_idx, is_idx)
    }
}

pub(super) fn is_direct_index_child(folder_path: &Path, tab_path: &Path) -> bool {
    if !is_index_file(tab_path) {
        return false;
    }
    let Some(rel) = strip_library_prefix(folder_path, tab_path) else {
        return false;
    };
    let mut comps = rel.components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

pub(super) struct PreparedIndexInput {
    pub(super) library_root: Option<PathBuf>,
    pub(super) watch_roots: Vec<PathBuf>,
    pub(super) folder_path: PathBuf,
    pub(super) is_generated: bool,
    pub(super) scan_root: std::sync::Arc<IndexScan>,
    pub(super) folded: HashSet<String>,
    pub(super) cached_root: Option<(Vec<FolderChild>, u64, bool)>,
    pub(super) cached_subfolders: HashMap<String, (Vec<FolderChild>, u64, bool)>,
    pub(super) open_note_prefixes: HashMap<String, String>,
    pub(super) open_index_texts: HashMap<String, String>,
}

pub(super) struct PreparedIndexSnapshot {
    pub(super) info: FolderInfo,
    pub(super) subfolders: HashMap<String, SubfolderInfo>,
    pub(super) recovery_folders: Vec<PathBuf>,
}

pub(super) fn prepare_index_snapshot_bg(input: PreparedIndexInput) -> PreparedIndexSnapshot {
    let library_root = input.library_root.as_deref();
    let mut folders = treeops::Listings::default();
    let mut info = FolderInfo::new(input.folder_path.clone());
    let mut recovery_folders = Vec::new();
    if resolve_library_path_in(&mut folders, library_root, &input.folder_path).one().is_none() {
        info.status = LoadStatus::Error;
        return PreparedIndexSnapshot {
            info,
            subfolders: HashMap::new(),
            recovery_folders,
        };
    }

    if let Some((children, cache_gen, refreshing)) = input.cached_root {
        info.set_children(children);
        info.status = LoadStatus::Ready;
        info.seeded_tree_gen = Some(cache_gen);
        info.unlisted_meta_loaded = true;
        if refreshing {
            info.stale = true;
        }
        let visible_names = if input.is_generated {
            HashSet::new()
        } else {
            visible_own_excerpt_targets(
                &input.scan_root,
                &input.folded,
                Some(&info),
            )
        };
        for c in &info.children {
            let want = if input.is_generated {
                !c.directory && !treeops::is_index_name(&c.name)
            } else {
                !c.directory && visible_names.contains(&c.name.to_lowercase())
            };
            if want {
                let key = if input.is_generated {
                    path_lower(&c.path)
                } else {
                    format!("own:{}", c.name.to_lowercase())
                };
                if let Some(live_text) = input.open_note_prefixes.get(&path_lower(&c.path)) {
                    let ex = index_list::note_excerpt(
                        live_text,
                        c.title.as_deref().unwrap_or(""),
                    );
                    info.asked.insert(key.clone());
                    info.excerpts.insert(key, ex);
                } else if let Some(ex) = &c.excerpt {
                    info.asked.insert(key.clone());
                    info.excerpts.insert(key, ex.clone());
                } else if info.asked.len() < EXCERPT_LIMIT {
                    if let Some(valid_path) =
                        resolve_child_in_library_in(&mut folders, library_root, &input.folder_path, &c.name).one()
                    {
                        let (_, _, ex_opt) = read_note_meta(&valid_path, true);
                        if let Some(ex) = ex_opt {
                            info.asked.insert(key.clone());
                            info.excerpts.insert(key, ex);
                        }
                    }
                }
            }
        }
    } else {
        let listed_names: HashSet<String> = input
            .scan_root
            .entries
            .iter()
            .filter_map(|e| e.name.as_ref().map(|n| n.to_lowercase()))
            .collect();
        let visible_names = if input.is_generated {
            HashSet::new()
        } else {
            visible_own_excerpt_targets_cold_in(
                &mut folders,
                &input.scan_root,
                &input.folded,
                &input.folder_path,
                library_root,
            )
        };
        match list_folder_sync_in(
            &mut folders,
            library_root,
            &input.folder_path,
            false,
            (!input.is_generated).then_some(&visible_names),
            (!input.is_generated).then_some(&listed_names),
            Some(&input.open_index_texts),
        ) {
            Ok(listed) => {
                if listed.has_case_temps {
                    recovery_folders.push(input.folder_path.clone());
                }
                info.set_children(listed.items);
                info.status = LoadStatus::Ready;
                info.seeded_tree_gen = None;
                info.unlisted_meta_loaded = listed.all_meta_loaded;
                for c in &info.children {
                    let want = if input.is_generated {
                        !c.directory && !treeops::is_index_name(&c.name) && c.excerpt.is_some()
                    } else {
                        !c.directory && (c.excerpt.is_some() || visible_names.contains(&c.name.to_lowercase()))
                    };
                    if want {
                        let key = if input.is_generated {
                            path_lower(&c.path)
                        } else {
                            format!("own:{}", c.name.to_lowercase())
                        };
                        if let Some(live_text) = input.open_note_prefixes.get(&path_lower(&c.path)) {
                            let ex = index_list::note_excerpt(
                                live_text,
                                c.title.as_deref().unwrap_or(""),
                            );
                            info.asked.insert(key.clone());
                            info.excerpts.insert(key, ex);
                        } else if let Some(ex) = &c.excerpt {
                            info.asked.insert(key.clone());
                            info.excerpts.insert(key, ex.clone());
                        }
                    }
                }
            }
            Err(_) => {
                info.status = LoadStatus::Error;
            }
        }
    }

    let mut subfolders: HashMap<String, SubfolderInfo> = HashMap::new();
    if info.status == LoadStatus::Ready {
        if !input.is_generated {
            seed_visible_status_checks_with_roots_in(
                &mut folders,
                library_root,
                &input.watch_roots,
                &input.scan_root,
                &mut info,
            );
        }
        prepare_open_subfolders_bg(
            &mut folders,
            library_root,
            input.is_generated,
            &input.scan_root,
            &mut info,
            &mut subfolders,
            &mut recovery_folders,
            &input.folded,
            &input.cached_subfolders,
            &input.open_note_prefixes,
            &input.open_index_texts,
        );
    }
    PreparedIndexSnapshot { info, subfolders, recovery_folders }
}

pub(super) fn prepare_open_subfolders_bg(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    is_generated: bool,
    root_scan: &IndexScan,
    info: &mut FolderInfo,
    subfolders: &mut HashMap<String, SubfolderInfo>,
    recovery_folders: &mut Vec<PathBuf>,
    folded: &HashSet<String>,
    cached_subfolders: &HashMap<String, (Vec<FolderChild>, u64, bool)>,
    open_note_prefixes: &HashMap<String, String>,
    open_index_texts: &HashMap<String, String>,
) {
    const MAX_SUB_DEPTH: usize = 8;
    const MAX_PREPARED_SUBS: usize = 32;
    struct PrepState<'a> {
        folders: &'a mut treeops::Listings,
        library_root: Option<&'a Path>,
        info: &'a mut FolderInfo,
        subfolders: &'a mut HashMap<String, SubfolderInfo>,
        recovery_folders: &'a mut Vec<PathBuf>,
        folded: &'a HashSet<String>,
        cached_subfolders: &'a HashMap<String, (Vec<FolderChild>, u64, bool)>,
        open_note_prefixes: &'a HashMap<String, String>,
        open_index_texts: &'a HashMap<String, String>,
        root_entry_count: usize,
        loaded_subs: usize,
    }

    pub(super) fn load_sub_bg(
        st: &mut PrepState<'_>,
        owner_folder: &Path,
        sub_name: &str,
        sub_dir_fallback: &Path,
        level_next: usize,
        next_scope: &str,
    ) -> SubfolderInfo {
        let Some(sub_dir) = resolve_child_in_library_in(st.folders, st.library_root, owner_folder, sub_name).one() else {
            let mut err = SubfolderInfo::new(sub_dir_fallback.to_path_buf());
            err.status = LoadStatus::Error;
            return err;
        };
        let index_path = treeops::find_index_in(st.folders, &sub_dir).and_then(|p| {
            let name = p.file_name()?;
            resolve_child_in_library_in(st.folders, st.library_root, &sub_dir, name).one()
        });
        let index_scan = index_path.as_ref().and_then(|p| {
            let live = st.open_index_texts.get(&path_lower(p));
            st.folders.index_page(p, live.map(String::as_str))
        });
        let (wanted_excerpts, wanted_meta) = if let Some(sub_scan) = &index_scan {
            let ex = visible_scan_excerpt_targets(
                sub_scan,
                level_next,
                next_scope,
                true,
                st.root_entry_count,
                st.folded,
                |n| {
                    resolve_child_in_library_in(st.folders, st.library_root, &sub_dir, n)
                        .one()
                        .is_some_and(|p| p.is_dir())
                },
                |_, fallback| fallback.to_string(),
            );
            let meta: HashSet<String> = sub_scan
                .entries
                .iter()
                .filter_map(|e| e.name.as_ref().map(|n| n.to_lowercase()))
                .collect();
            (Some(ex), Some(meta))
        } else {
            (None, None)
        };

        let cached = st.cached_subfolders.get(&path_lower(&sub_dir)).cloned();
        let (items, seeded_tree_gen, seeded_stale) =
            if let Some((mut children, cache_gen, refreshing)) = cached {
                let mut preloaded = 0usize;
                for c in &mut children {
                    if c.directory || treeops::is_index_name(&c.name) {
                        continue;
                    }
                    let lower = c.name.to_lowercase();
                    if wanted_excerpts.as_ref().is_some_and(|w| !w.contains(&lower)) {
                        continue;
                    }
                    let key = path_lower(&c.path);
                    if let Some(live) = st.open_note_prefixes.get(&key) {
                        let ex_title = c.title.as_deref().unwrap_or("");
                        c.excerpt = Some(index_list::note_excerpt(live, ex_title));
                    } else if c.excerpt.is_none() && preloaded < EXCERPT_LIMIT {
                        if let Some(valid) =
                            resolve_child_in_library_in(st.folders, st.library_root, &sub_dir, &c.name).one()
                        {
                            let (title, _, ex) = read_note_meta(&valid, true);
                            if c.title.is_none() {
                                c.title = title;
                            }
                            c.excerpt = ex;
                            preloaded += 1;
                        }
                    }
                }
                (children, Some(cache_gen), refreshing)
            } else if let Ok(listed) = list_folder_sync_in(
                st.folders,
                st.library_root,
                &sub_dir,
                false,
                wanted_excerpts.as_ref(),
                wanted_meta.as_ref(),
                Some(st.open_index_texts),
            ) {
                if listed.has_case_temps {
                    st.recovery_folders.push(sub_dir.clone());
                }
                (listed.items, None, false)
            } else {
                let mut err = SubfolderInfo::new(sub_dir);
                err.status = LoadStatus::Error;
                return err;
            };

        let mut sub = SubfolderInfo::new(sub_dir);
        sub.set_items(items);
        sub.index_path = index_path;
        sub.index_scan = index_scan;
        sub.seeded_tree_gen = seeded_tree_gen;
        sub.stale = seeded_stale;
        sub.status = LoadStatus::Ready;
        sub
    }

    pub(super) fn walk_scan(
        st: &mut PrepState<'_>,
        scan: &IndexScan,
        i: usize,
        level_base: usize,
        scope: &str,
        nested: bool,
        owner_folder: &Path,
        sub_info: Option<&SubfolderInfo>,
        ancestors: &HashSet<String>,
        depth: usize,
    ) {
        if depth > MAX_SUB_DEPTH || st.loaded_subs >= MAX_PREPARED_SUBS {
            return;
        }
        let entry = &scan.entries[i];
        let explicit_idx = explicit_folder_index_name(&entry.href);
        let s_key = status_check_key(owner_folder, &entry.href);
        let matched = match_entry(entry, &s_key, Some(st.info), sub_info, nested);
        let (child, missing, ambiguous, unreadable, is_folder) = (
            matched.child,
            matched.state == EntryMatchState::Missing,
            matched.state == EntryMatchState::Ambiguous,
            matched.state == EntryMatchState::Unreadable,
            matched.is_folder,
        );
        let child = child.cloned();
        let can_follow_sub = is_folder
            && child.is_some()
            && !ambiguous
            && !unreadable
            && !(explicit_idx.is_some() && missing)
            && !ancestors.contains(&path_lower(&child.as_ref().unwrap().path));

        let level = level_base + entry.depth;
        let title = if is_folder {
            let fname = child
                .as_ref()
                .map(|c| c.name.as_str())
                .or(entry.name.as_deref())
                .unwrap_or("");
            folder_entry_row_title(
                &entry.title,
                fname,
                child.as_ref().and_then(|c| c.title.as_deref()),
            )
        } else {
            child
                .as_ref()
                .and_then(|c| c.title.clone())
                .unwrap_or_else(|| entry.title.clone())
        };
        let f_key = fold_key_for(entry.name.as_deref(), &entry.href, &title, scope);
        let default_closed =
            entry_default_closed(st.root_entry_count, level, nested, is_folder);
        let closed = is_entry_closed(st.folded, &f_key, default_closed);
        if closed {
            return;
        }

        for &k in &entry.children {
            walk_scan(
                st,
                scan,
                k,
                level_base,
                scope,
                nested,
                owner_folder,
                sub_info,
                ancestors,
                depth + 1,
            );
        }

        if can_follow_sub {
            let c = child.unwrap();
            follow_subfolder(st, &c, owner_folder, level, scope, ancestors, depth);
        }
    }

    fn record_sub_excerpts(st: &mut PrepState<'_>, sub: &SubfolderInfo) {
        if sub.status != LoadStatus::Ready {
            return;
        }
        for item in &sub.items {
            if !item.directory {
                let key = path_lower(&item.path);
                if let Some(live) = st.open_note_prefixes.get(&key) {
                    let ex = index_list::note_excerpt(live, item.title.as_deref().unwrap_or(""));
                    st.info.asked.insert(key.clone());
                    st.info.excerpts.insert(key, ex);
                } else if let Some(ex) = &item.excerpt {
                    st.info.asked.insert(key.clone());
                    st.info.excerpts.insert(key, ex.clone());
                }
            }
        }
    }

    fn follow_subfolder(
        st: &mut PrepState<'_>,
        c: &FolderChild,
        owner_folder: &Path,
        level: usize,
        scope: &str,
        ancestors: &HashSet<String>,
        depth: usize,
    ) {
        if depth > MAX_SUB_DEPTH || st.loaded_subs >= MAX_PREPARED_SUBS {
            return;
        }
        let next_scope = if scope.is_empty() {
            c.name.to_lowercase()
        } else {
            format!("{scope}/{}", c.name.to_lowercase())
        };
        let sub_key = marklore_core::backlinks::path_key(&c.path);
        if !st.subfolders.contains_key(&sub_key) {
            st.loaded_subs += 1;
            let sub = load_sub_bg(st, owner_folder, &c.name, &c.path, level + 1, &next_scope);
            record_sub_excerpts(st, &sub);
            st.subfolders.insert(sub_key.clone(), sub);
        }
        let sub_clone = st.subfolders.get(&sub_key).cloned();
        if let Some(sub) = sub_clone.filter(|s| s.status == LoadStatus::Ready) {
            let mut next_anc = ancestors.clone();
            next_anc.insert(path_lower(&c.path));
            if let Some(res) = resolve_subfolder(&sub) {
                if let Some(sub_scan) = &res.scan {
                    for &rk in &res.roots {
                        walk_scan(
                            st,
                            sub_scan,
                            rk,
                            level + 1,
                            &next_scope,
                            true,
                            &sub.folder_path,
                            Some(&sub),
                            &next_anc,
                            depth + 1,
                        );
                    }
                } else if let Some(items) = &res.items {
                    walk_tree_children(
                        st,
                        items,
                        &sub.folder_path,
                        level + 1,
                        &next_scope,
                        true,
                        &next_anc,
                        depth + 1,
                    );
                }
            }
        }
    }

    fn walk_tree_children(
        st: &mut PrepState<'_>,
        items: &[FolderChild],
        owner_folder: &Path,
        level: usize,
        scope: &str,
        nested: bool,
        ancestors: &HashSet<String>,
        depth: usize,
    ) {
        if depth > MAX_SUB_DEPTH || st.loaded_subs >= MAX_PREPARED_SUBS {
            return;
        }
        for item in items {
            if !item.directory || ancestors.contains(&path_lower(&item.path)) {
                continue;
            }
            let item_title =
                folder_display_name(&item.name, None, item.title.as_deref());
            let item_href = index_list::href_for(&item.name, true);
            let fk = fold_key_for(Some(&item.name), &item_href, &item_title, scope);
            let def_c = entry_default_closed(st.root_entry_count, level, nested, true);
            if !is_entry_closed(st.folded, &fk, def_c) {
                follow_subfolder(st, item, owner_folder, level, scope, ancestors, depth);
            }
        }
    }

    let mut ancestors = HashSet::new();
    ancestors.insert(path_lower(&info.folder_path));
    let owner_folder = info.folder_path.clone();
    let root_entry_count = if is_generated {
        info.children
            .iter()
            .filter(|c| !treeops::is_index_name(&c.name))
            .count()
    } else {
        root_scan.entries.len()
    };
    let root_items = is_generated.then(|| {
        info.children
            .iter()
            .filter(|c| !treeops::is_index_name(&c.name))
            .cloned()
            .collect::<Vec<_>>()
    });
    let mut st = PrepState {
        folders,
        library_root,
        info,
        subfolders,
        recovery_folders,
        folded,
        cached_subfolders,
        open_note_prefixes,
        open_index_texts,
        root_entry_count,
        loaded_subs: 0,
    };
    if let Some(items) = root_items {
        walk_tree_children(&mut st, &items, &owner_folder, 1, "", false, &ancestors, 0);
    } else {
        for run in &root_scan.runs {
            for &root_i in &run.roots {
                walk_scan(
                    &mut st,
                    root_scan,
                    root_i,
                    1,
                    "",
                    false,
                    &owner_folder,
                    None,
                    &ancestors,
                    0,
                );
            }
        }
    }
}

pub(super) fn start_status_checks(this_ed: &mut Editor,
    requests: Vec<(String, PathBuf, bool)>,
    cx: &mut Context<Editor>,
) {
    if requests.is_empty() {
        return;
    }
    let should_pump = {
        let Some(ix) = &mut this_ed.index_view else { return };
        let Some(info) = &mut ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        for (key, path, file_only) in requests {
            if info.checking.insert(key.clone()) {
                register_target(info, &key, &path, file_only);
                ix.status_queue.push_back((key, path, file_only));
            }
        }
        ix.status_task.is_none() && !ix.status_queue.is_empty()
    };
    if should_pump {
        load::pump_status_queue(this_ed, cx);
    }
}

pub(super) fn register_target(info: &mut FolderInfo, key: &str, path: &Path, file_only: bool) {
    info.status_targets.entry(key.to_owned())
        .or_insert_with(|| (path_lower(path), path.to_owned(), file_only, 0));
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct StatusCheckOutcome {
    pub(super) key: String,
    pub(super) probe: TargetProbe,
    pub(super) via_link: bool,
    pub(super) linked: Option<LinkedFolder>,
}

/// Publishes status check outcomes atomically (existence, resolved disk
/// spelling, via-link flag, and linked folder). Returns `(any_changed, retarget)`.
pub(super) fn apply_status_check_outcomes(
    info: &mut FolderInfo,
    outcomes: Vec<StatusCheckOutcome>,
    batch_obs_gen: Option<u64>,
) -> (bool, bool) {
    let mut any_changed = false;
    let mut retarget = false;
    for outcome in outcomes {
        let key = &outcome.key;
        if let Some(target) = info.status_targets.get_mut(key)
            && let Some(obs_gen) = batch_obs_gen
        {
            target.3 = obs_gen;
        }
        let changed = info.statuses.get(key) != Some(&outcome);
        any_changed |= changed;
        retarget |= changed || batch_obs_gen.is_some();
        info.statuses.insert(key.clone(), outcome);
    }
    (any_changed, retarget)
}

pub(super) fn active_status_keys(ix: &IndexViewState) -> HashSet<String> {
    let mut active = HashSet::new();
    let collect = |folder: &Path, scan: &IndexScan, out: &mut HashSet<String>| {
        for entry in &scan.entries {
            if entry.address.target.place == Place::Relative
                && (explicit_folder_index_name(&entry.href).is_some() || entry.name.is_none())
            {
                out.insert(status_check_key(folder, &entry.href));
            }
        }
    };
    if let Some(info) = &ix.folder {
        collect(&info.folder_path, &ix.scan, &mut active);
    }
    for sub in ix.subfolders.values() {
        if let Some(scan) = sub.live_scan.as_ref().or(sub.index_scan.as_ref()) {
            collect(&sub.folder_path, scan, &mut active);
        }
    }
    active
}

pub(super) fn prune_unused_status_targets(ix: &mut IndexViewState) -> bool {
    let active = active_status_keys(ix);
    let mut pruned = false;
    if let Some(info) = &mut ix.folder {
        let before = info.status_targets.len();
        info.status_targets.retain(|k, _| active.contains(k));
        let before_st = info.statuses.len();
        info.statuses.retain(|k, _| active.contains(k));
        let before_ck = info.checking.len();
        info.checking.retain(|k| active.contains(k));
        if info.status_targets.len() != before
            || info.statuses.len() != before_st
            || info.checking.len() != before_ck
        {
            info.version += 1;
            pruned = true;
        }
    }
    let before_q = ix.status_queue.len();
    ix.status_queue.retain(|(k, ..)| active.contains(k));
    if ix.status_queue.len() != before_q {
        pruned = true;
    }
    pruned
}

fn probe_status_batch(
    batch: Vec<(String, PathBuf, bool)>,
    library_root: Option<&Path>,
    watch_roots: &[PathBuf],
) -> Vec<StatusCheckOutcome> {
    let mut folders = treeops::Listings::default();
    let mut link_cache = HashMap::new();
    batch
        .into_iter()
        .map(|(key, path, is_file_only)| {
            let probe = probe_index_link_target_in(
                &mut folders,
                library_root,
                &path,
                is_file_only,
            );
            let via_link = crate::tree::path_via_link(watch_roots, &path, &mut link_cache);
            let linked = match &probe {
                TargetProbe::Found { path: valid, .. } => {
                    checked_folder_in(&mut folders, &key, valid, is_file_only)
                }
                TargetProbe::Ambiguous | TargetProbe::Unreadable | TargetProbe::Missing => None,
            };
            StatusCheckOutcome { key, probe, via_link, linked }
        })
        .collect()
}

fn finish_status_batch(
    ed: &mut Editor,
    gen_id: u64,
    folder_path: &Path,
    results: Vec<StatusCheckOutcome>,
    cx: &mut Context<Editor>,
) {
    let Some(ix) = &mut ed.index_view else { return };
    if ix.status_gen != gen_id {
        return;
    }
    let Some(info) = &mut ix.folder else { return };
    if path_lower(&info.folder_path) != path_lower(folder_path) {
        return;
    }
    // A change during the read invalidates that target alone.
    let results: Vec<_> = results
        .into_iter()
        .filter(|r| {
            info.checking.contains(&r.key) && !ix.status_queue.iter().any(|(k, ..)| k == &r.key)
        })
        .collect();
    let batch_obs_gen = (!results.is_empty()).then(crate::watch::next_obs_gen);
    let (any_changed, retarget) = apply_status_check_outcomes(info, results, batch_obs_gen);
    ix.status_task = None;
    let has_more = !ix.status_queue.is_empty();
    if any_changed {
        info.version += 1;
        ix.mark_dirty();
        cx.notify();
    }
    if retarget {
        ed.notify_shell_follow_disk(cx);
    }
    if has_more {
        load::pump_status_queue(ed, cx);
    }
}

pub(super) fn pump_status_queue(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let library_root = this_ed.library_root.clone();
    let shell_weak = this_ed.ai_marks.shell.clone();
    let (batch, folder_path, gen_id) = {
        let Some(ix) = &mut this_ed.index_view else { return };
        if ix.status_task.is_some() || ix.status_queue.is_empty() {
            return;
        }
        let Some(info) = &ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        let batch: Vec<(String, PathBuf, bool)> = ix.status_queue.drain(..).collect();
        (batch, info.folder_path.clone(), ix.status_gen)
    };
    let task = cx.spawn(async move |this, cx| {
        let watch_roots = shell_weak
            .as_ref()
            .and_then(|sh| sh.read_with(cx, |s, _| s.roots()).ok())
            .unwrap_or_else(|| library_root.iter().cloned().collect());
        let results = cx
            .background_executor()
            .spawn(async move {
                probe_status_batch(batch, library_root.as_deref(), &watch_roots)
            })
            .await;
        let _ = this.update(cx, |ed, cx| {
            finish_status_batch(ed, gen_id, &folder_path, results, cx);
        });
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.status_task = Some(task);
    }
}

#[cfg(all(test, feature = "shot"))]
pub(super) fn pump_status_queue_gated(
    this_ed: &mut Editor,
    cx: &mut Context<Editor>,
    probed_tx: async_channel::Sender<Vec<StatusCheckOutcome>>,
    release_rx: async_channel::Receiver<()>,
) {
    let library_root = this_ed.library_root.clone();
    let shell_weak = this_ed.ai_marks.shell.clone();
    let (batch, folder_path, gen_id) = {
        let Some(ix) = &mut this_ed.index_view else { return };
        if ix.status_task.is_some() || ix.status_queue.is_empty() {
            return;
        }
        let Some(info) = &ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        let batch: Vec<(String, PathBuf, bool)> = ix.status_queue.drain(..).collect();
        (batch, info.folder_path.clone(), ix.status_gen)
    };
    let task = cx.spawn(async move |this, cx| {
        let watch_roots = shell_weak
            .as_ref()
            .and_then(|sh| sh.read_with(cx, |s, _| s.roots()).ok())
            .unwrap_or_else(|| library_root.iter().cloned().collect());
        let results = cx
            .background_executor()
            .spawn(async move {
                let res = probe_status_batch(batch, library_root.as_deref(), &watch_roots);
                let _ = probed_tx.send(res.clone()).await;
                let _ = release_rx.recv().await;
                res
            })
            .await;
        let _ = this.update(cx, |ed, cx| {
            finish_status_batch(ed, gen_id, &folder_path, results, cx);
        });
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.status_task = Some(task);
    }
}


pub(super) fn read_open_note_full(this_ed: &Editor, path: &Path, cx: &App) -> Option<(String, bool)> {
    if marklore_core::backlinks::same_path(path, &this_ed.file) {
        return (!this_ed.is_diff()).then(|| (this_ed.note_text(), this_ed.is_dirty()));
    }
    this_ed.on_read_open_note.as_ref().and_then(|cb| cb(path, cx))
}

pub(super) fn read_open_note_excerpt_prefix(this_ed: &Editor, path: &Path, cx: &App) -> Option<String> {
    if marklore_core::backlinks::same_path(path, &this_ed.file) {
        return (!this_ed.is_diff()).then(|| this_ed.excerpt_prefix(EXCERPT_READ_BYTES_LIMIT as usize));
    }
    if let Some(sh) = this_ed.ai_marks.shell.as_ref().and_then(|w| w.upgrade()) {
        return sh
            .read(cx)
            .read_open_note_prefix(path, EXCERPT_READ_BYTES_LIMIT as usize, cx)
            .map(|(text, _)| text);
    }
    this_ed.on_read_open_note
        .as_ref()
        .and_then(|cb| cb(path, cx))
        .map(|(text, _)| text)
}

pub(super) fn start_excerpt_loads(this_ed: &mut Editor, requests: Vec<ExcerptRequest>, cx: &mut Context<Editor>) {
    if requests.is_empty() {
        return;
    }
    let self_file = this_ed.file.clone();
    let self_prefix =
        (!this_ed.is_diff()).then(|| this_ed.excerpt_prefix(EXCERPT_READ_BYTES_LIMIT as usize));
    let sh_weak = this_ed.ai_marks.shell.clone();
    let read_open = this_ed.on_read_open_note.clone();
    let should_pump = {
        let Some(ix) = &mut this_ed.index_view else { return };
        let Some(info) = &mut ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        let req_keys: Vec<String> = requests.iter().map(|r| r.excerpt_key.clone()).collect();
        let live_updated =
            enqueue_excerpt_requests(info, &mut ix.excerpt_queue, requests, |path| {
                if marklore_core::backlinks::same_path(path, &self_file) {
                    self_prefix.clone()
                } else if let Some(sh) = sh_weak.as_ref().and_then(|w| w.upgrade()) {
                    sh.read(cx)
                        .read_open_note_prefix(path, EXCERPT_READ_BYTES_LIMIT as usize, cx)
                        .map(|(t, _)| t)
                } else {
                    read_open.as_ref().and_then(|cb| cb(path, cx)).map(|(t, _)| t)
                }
            });
        let changed: HashSet<String> = if live_updated
            && crate::settings::current().index_excerpt == crate::settings::IndexExcerptMode::Below
        {
            req_keys
                .into_iter()
                .filter(|k| info.excerpts.get(k).is_some_and(|ex| !ex.is_empty()))
                .collect()
        } else {
            HashSet::new()
        };
        if live_updated {
            ix.mark_dirty();
        }
        let remeasure_live = affected_excerpt_slot_indices(&ix.slots, &changed);
        let pump = ix.excerpt_task.is_none() && !ix.excerpt_queue.is_empty();
        (pump, remeasure_live)
    };
    let (should_pump, remeasure_live) = should_pump;
    let item_count = this_ed.list.item_count();
    for slot_ix in remeasure_live {
        if slot_ix < item_count {
            this_ed.list.remeasure_items(slot_ix..slot_ix + 1);
        }
    }
    if should_pump {
        load::pump_excerpt_queue(this_ed, cx);
    }
}

pub(super) fn pump_excerpt_queue(this_ed: &mut Editor, cx: &mut Context<Editor>) {
    let library_root = this_ed.library_root.clone();
    let (batch, folder_path, gen_id) = {
        let Some(ix) = &mut this_ed.index_view else { return };
        if ix.excerpt_task.is_some() || ix.excerpt_queue.is_empty() {
            return;
        }
        let Some(info) = &ix.folder else { return };
        if info.status != LoadStatus::Ready {
            return;
        }
        ix.excerpt_in_flight_stale.clear();
        let batch: Vec<ExcerptRequest> = ix.excerpt_queue.drain(..).collect();
        (batch, info.folder_path.clone(), ix.excerpt_gen)
    };
    let task = cx.spawn(async move |this, cx| {
        let loaded = cx
            .background_executor()
            .spawn(async move {
                let mut folders = treeops::Listings::default();
                let mut out = Vec::with_capacity(batch.len());
                for req in batch {
                    let mut text = String::new();
                    if let Some(valid) =
                        resolve_library_path_in(&mut folders, library_root.as_deref(), &req.path).one()
                        && let Ok(t) = marklore_core::library::read_text_head(&valid, EXCERPT_READ_BYTES_LIMIT)
                    {
                        text = t;
                    }
                    let ex = index_list::note_excerpt(&text, &req.title);
                    out.push((req.excerpt_key, ex));
                }
                out
            })
            .await;
        let _ = this.update(cx, |ed, cx| {
            let Some(ix) = &mut ed.index_view else { return };
            if ix.excerpt_gen != gen_id {
                return;
            }
            let Some(info) = &mut ix.folder else { return };
            if path_lower(&info.folder_path) != path_lower(&folder_path) {
                return;
            }
            let stale = std::mem::take(&mut ix.excerpt_in_flight_stale);
            let (any_non_empty, any_stale, changed_keys) =
                apply_excerpt_batch_results(info, &stale, loaded);
            ix.excerpt_task = None;
            let has_more = !ix.excerpt_queue.is_empty();
            let remeasure_slots = if crate::settings::current().index_excerpt
                == crate::settings::IndexExcerptMode::Below
            {
                affected_excerpt_slot_indices(&ix.slots, &changed_keys)
            } else {
                Vec::new()
            };
            if any_stale {
                info.version += 1;
                ix.mark_dirty();
                cx.notify();
            } else if any_non_empty {
                info.version += 1;
                cx.notify();
            }
            let item_count = ed.list.item_count();
            for slot_ix in remeasure_slots {
                if slot_ix < item_count {
                    ed.list.remeasure_items(slot_ix..slot_ix + 1);
                }
            }
            if has_more {
                load::pump_excerpt_queue(ed, cx);
            }
        });
    });
    if let Some(ix) = &mut this_ed.index_view {
        ix.excerpt_task = Some(task);
    }
}

#[cfg(test)]
pub(super) fn seed_visible_status_checks_sync(
    library_root: Option<&Path>,
    scan: &IndexScan,
    info: &mut FolderInfo,
) {
    let roots: Vec<PathBuf> = library_root.iter().map(|r| r.to_path_buf()).collect();
    seed_visible_status_checks_with_roots(library_root, &roots, scan, info);
}

#[cfg(test)]
pub(super) fn seed_visible_status_checks_with_roots(
    library_root: Option<&Path>,
    watch_roots: &[PathBuf],
    scan: &IndexScan,
    info: &mut FolderInfo,
) {
    seed_visible_status_checks_with_roots_in(
        &mut treeops::Listings::default(),
        library_root,
        watch_roots,
        scan,
        info,
    );
}

pub(super) fn seed_visible_status_checks_with_roots_in(
    folders: &mut treeops::Listings,
    library_root: Option<&Path>,
    watch_roots: &[PathBuf],
    scan: &IndexScan,
    info: &mut FolderInfo,
) {
    const MAX_SYNC_STATUS_CHECKS: usize = 64;
    let folder_path = info.folder_path.clone();
    let mut link_cache = HashMap::new();
    let mut outcomes = Vec::new();
    let mut checked = 0usize;
    for entry in &scan.entries {
        if checked >= MAX_SYNC_STATUS_CHECKS {
            break;
        }
        if entry.address.target.place != Place::Relative {
            continue;
        }
        let explicit_idx = explicit_folder_index_name(&entry.href);
        if explicit_idx.is_none() && entry.name.is_some() {
            continue;
        }
        let s_key = status_check_key(&folder_path, &entry.href);
        if info.checking.contains(&s_key) {
            continue;
        }
        let Some(resolved) = resolve_relative_target(&folder_path, &entry.address.target) else {
            continue;
        };
        let fname = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if explicit_idx.is_none() && index_list::is_attachment(fname) {
            continue;
        }
        let probe =
            probe_index_link_target_in(folders, library_root, &resolved, explicit_idx.is_some());
        let via_link = crate::tree::path_via_link(watch_roots, &resolved, &mut link_cache);
        let linked = match &probe {
            TargetProbe::Found { path: valid, .. } => {
                checked_folder_in(folders, &s_key, valid, explicit_idx.is_some())
            }
            TargetProbe::Ambiguous | TargetProbe::Unreadable | TargetProbe::Missing => None,
        };
        info.checking.insert(s_key.clone());
        register_target(info, &s_key, &resolved, explicit_idx.is_some());
        outcomes.push(StatusCheckOutcome { key: s_key, probe, via_link, linked });
        checked += 1;
    }
    let _ = apply_status_check_outcomes(info, outcomes, Some(crate::watch::next_obs_gen()));
}

/// The folder a checked local link reaches (#T308), at any depth: the folder
/// of an explicit index file (`a/b/_目录.md`), or the target itself when it is
/// a folder. Runs off the paint path, with the status checks. Its pages are not
/// counted when the address in `key` ([`status_check_key`]) names a direct
/// child, which the listing counts, or when its index is a large one.
#[cfg(test)]
pub(super) fn checked_folder(key: &str, valid: &Path, index_file: bool) -> Option<LinkedFolder> {
    checked_folder_in(&mut treeops::Listings::default(), key, valid, index_file)
}

pub(super) fn checked_folder_in(
    folders: &mut treeops::Listings,
    key: &str,
    valid: &Path,
    index_file: bool,
) -> Option<LinkedFolder> {
    let dir = if index_file { valid.parent()? } else { valid };
    let meta = fs::symlink_metadata(dir).ok()?;
    (meta.is_dir() && !marklore_core::library::link(&meta)).then(|| {
        let listed = key.split_once('|').is_some_and(|(_, target)| treeops::child_name(target).is_some());
        // The index that is read, which may be another than the linked one.
        let small = |index: PathBuf| {
            fs::metadata(index).is_ok_and(|m| m.len() <= marklore_core::library::LARGE_INDEX_BYTES)
        };
        let count = index_file && !listed && treeops::find_index_in(folders, dir).is_some_and(small);
        let (page_count, heading) = marklore_core::library::folder_meta_in(folders, dir, count);
        LinkedFolder { name: heading.unwrap_or_else(|| marklore_core::library::path_display_name(dir)), page_count }
    })
}

/// Names the check of the entry `[…](href)` of the index in `owner_folder`,
/// as both are written: `a.md` and `A.md` may be two files.
pub(super) fn status_check_key(owner_folder: &Path, href: &str) -> String {
    format!("{}|{href}", owner_folder.display())
}


pub(super) fn enqueue_excerpt_requests(
    info: &mut FolderInfo,
    queue: &mut VecDeque<ExcerptRequest>,
    requests: Vec<ExcerptRequest>,
    mut read_live: impl FnMut(&Path) -> Option<String>,
) -> bool {
    let mut live_updated = false;
    let mut queued_keys: HashSet<String> = queue.iter().map(|r| r.excerpt_key.clone()).collect();
    for req in requests {
        if info.asked.contains(&req.excerpt_key) || queued_keys.contains(&req.excerpt_key) {
            continue;
        }
        if info.asked.len() >= EXCERPT_LIMIT {
            break;
        }
        info.asked.insert(req.excerpt_key.clone());
        if let Some(live_text) = read_live(&req.path) {
            let ex = index_list::note_excerpt(&live_text, &req.title);
            if !ex.is_empty() {
                live_updated = true;
            }
            info.excerpts.insert(req.excerpt_key, ex);
        } else {
            queued_keys.insert(req.excerpt_key.clone());
            queue.push_back(req);
        }
    }
    if live_updated {
        info.version += 1;
    }
    live_updated
}

pub(super) fn affected_excerpt_slot_indices(
    slots: &[IndexSlot],
    changed_keys: &HashSet<String>,
) -> Vec<usize> {
    if changed_keys.is_empty() {
        return Vec::new();
    }
    slots
        .iter()
        .enumerate()
        .filter_map(|(ix, slot)| match slot {
            IndexSlot::Entry(row)
                if !row.missing
                    && !row.is_folder
                    && row.rest.trim().is_empty()
                    && row
                        .excerpt_key
                        .as_ref()
                        .is_some_and(|ek| changed_keys.contains(ek)) =>
            {
                Some(ix)
            }
            _ => None,
        })
        .collect()
}

pub(super) fn apply_excerpt_batch_results(
    info: &mut FolderInfo,
    stale: &HashSet<String>,
    loaded: Vec<(String, String)>,
) -> (bool, bool, HashSet<String>) {
    let mut any_non_empty = false;
    let mut any_stale = false;
    let mut changed_keys = HashSet::new();
    for (k, ex) in loaded {
        if stale.contains(&k) {
            info.asked.remove(&k);
            if info.excerpts.remove(&k).is_some_and(|prev| !prev.is_empty()) {
                changed_keys.insert(k);
            }
            any_stale = true;
        } else {
            if !ex.is_empty() {
                any_non_empty = true;
            }
            let prev = info.excerpts.get(&k).map(String::as_str);
            if prev != Some(ex.as_str())
                && (!ex.is_empty() || prev.is_some_and(|p| !p.is_empty()))
            {
                changed_keys.insert(k.clone());
            }
            info.excerpts.insert(k, ex);
        }
    }
    (any_non_empty, any_stale, changed_keys)
}
