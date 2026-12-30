use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::backlinks::{SplitPath, join_split, split_str_path};
use crate::i18n::t;
use crate::index_list::{self, FolderNames, escape_label};
use crate::library;
use crate::linktarget::{LinkTarget, has_drive};
use super::*;

// ---- Folder index (`desktop/folder-index.mjs`) ----

/// The names an index page may have, the usual one first: the only such list.
pub(crate) const INDEX_NAMES: [&str; 2] = ["_目录.md", "SUMMARY.md"];

pub fn is_index_name(name: &str) -> bool {
    INDEX_NAMES.iter().any(|k| k.eq_ignore_ascii_case(name))
}

/// Returns `"SUMMARY.md"` when the enclosing index uses that name, else `"_目录.md"`.
pub fn starter_index_name_for(current_index_name: Option<&str>) -> &'static str {
    if current_index_name.is_some_and(|n| n.eq_ignore_ascii_case(INDEX_NAMES[1])) {
        INDEX_NAMES[1]
    } else {
        INDEX_NAMES[0]
    }
}

/// The index pages among `names`, the one a folder takes first: the usual
/// name before the other, each spelled so before in other letter case.
fn in_index_order<'a>(names: &[&'a str]) -> Vec<&'a str> {
    let mut found: Vec<(usize, bool, &'a str)> = names
        .iter()
        .filter_map(|name| {
            let at = INDEX_NAMES.iter().position(|wanted| wanted.eq_ignore_ascii_case(name))?;
            Some((at, *name != INDEX_NAMES[at], *name))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(.., name)| name).collect()
}

/// The index page of a folder that holds the files `names`.
pub fn find_index_name<'a>(names: &[&'a str]) -> Option<&'a str> {
    in_index_order(names).first().copied()
}

/// The index page of `folder`: a real file, never a link.
pub fn find_index_file(folder: &Path) -> Option<PathBuf> {
    find_index_in(&mut Listings::default(), folder)
}

/// `find_index_file` from what the operation listed before.
pub fn find_index_in(folders: &mut Listings, folder: &Path) -> Option<PathBuf> {
    find_index_with(folders, folder, |_, path| path)
}

/// The index found as `find_index_file` finds it, selected through the handle
/// `SelectedIndex::open_in` checks it with: the look at its name only picks it.
pub(super) fn find_index_for_rewrite(folder: &Path) -> Option<SelectedIndex> {
    find_index_with(&mut Listings::default(), folder, SelectedIndex::open_in)
}

/// The index page of `folder` as `select` takes it. `folders` is what the
/// operation lists its folders to hold.
pub(super) fn find_index_with<T>(
    folders: &mut Listings,
    folder: &Path,
    mut select: impl FnMut(&mut Listings, PathBuf) -> T,
) -> Option<T> {
    let mut check = |folders: &mut Listings, path: PathBuf| {
        let meta = fs::symlink_metadata(&path).ok()?;
        (meta.is_file() && !library::link(&meta)).then(|| select(folders, path))
    };
    // The usual name, which comes first anyway, without listing the folder.
    if let Some(index) = check(folders, folder.join(INDEX_NAMES[0])) {
        return Some(index);
    }
    let names = folders.names(folder);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    in_index_order(&names).into_iter().find_map(|name| check(folders, folder.join(name)))
}

/// The file or folder directly in the index's folder that an entry `href`
/// stands for: `a.md`, `sub`, or `sub/_目录.md` for `sub`.
pub fn child_name(href: &str) -> Option<String> {
    child_of(&LinkTarget::written(href))
}

/// `child_name` of an address that is read already.
pub(crate) fn child_of(target: &LinkTarget) -> Option<String> {
    match target.parts()?[..] {
        [name] => Some(name.to_string()),
        [folder, index] if is_index_name(index) => Some(folder.to_string()),
        _ => None,
    }
}

pub fn href_for(name: &str, folder: bool) -> String {
    let mut out = String::with_capacity(name.len() + 1);
    for (at, c) in name.char_indices() {
        if c.is_whitespace()
            || link_rewrite::reads_as_escape(name, at)
            || matches!(c, '%' | '(' | ')' | '<' | '>' | '[' | ']' | '#' | '?')
        {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).as_bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    if folder {
        out.push('/');
    }
    out
}

pub fn title_for(name: &str, folder: bool) -> &str {
    if folder { name } else { base_name(name) }
}

pub use crate::index_list::Place as DropPlace;

/// A change the tree asks for: where one entry goes.
#[derive(Clone, Debug)]
pub enum IndexEdit {
    Drop { target: String, place: DropPlace },
    Shift { up: bool },
    Indent,
    Outdent,
}

/// The index after the tree moved the entry of `name`, or dropped a child no
/// entry stands for into the list. Nothing goes under a folder's entry, nor a
/// folder under a note's.
pub(super) fn edit_index_text(
    text: &str,
    names: &FolderNames,
    name: &str,
    edit: &IndexEdit,
    is_folder: impl Fn(&str) -> bool,
) -> Option<String> {
    let scan = index_list::scan_index(text);
    let entries = &scan.entries;
    let from = names.entry_of(entries, name);
    let (to, place) = match edit {
        IndexEdit::Drop { target, place } => {
            let to = names.entry_of(entries, target)?;
            if *place == DropPlace::Into && (is_folder(name) || is_folder(target)) {
                return None;
            }
            (to, *place)
        }
        IndexEdit::Outdent => return scan.outdent(from?).map(|edit| edit.text),
        IndexEdit::Indent => {
            let from = from?;
            let to = index_list::beside_across_headings(&scan, from, true)?;
            if [from, to].iter().any(|&i| index_list::folder_entry(&entries[i].href, &is_folder)) {
                return None;
            }
            (to, DropPlace::Into)
        }
        IndexEdit::Shift { up } => {
            let place = if *up { DropPlace::Before } else { DropPlace::After };
            (index_list::beside_across_headings(&scan, from?, *up)?, place)
        }
    };
    let edited = match from {
        Some(from) => scan.move_to(from, to, place),
        None => {
            let folder = is_folder(name);
            scan.insert_at(title_for(name, folder), &href_for(name, folder), Some(to), place, None)
        }
    };
    edited.map(|edit| edit.text)
}

/// The index with an entry for `name`: under that of `under`, else last; None
/// when it has one.
pub fn insert_entry(
    text: &str,
    name: &str,
    folder: bool,
    title: Option<&str>,
    under: Option<&str>,
) -> Option<String> {
    insert_entry_in(text, &FolderNames::default(), name, folder, title, under)
}

pub(super) fn insert_entry_in(
    text: &str,
    names: &FolderNames,
    name: &str,
    folder: bool,
    title: Option<&str>,
    under: Option<&str>,
) -> Option<String> {
    let scan = index_list::scan_index(text);
    let entries = &scan.entries;
    if names.entry_of(entries, name).is_some() {
        return None;
    }
    let target = match under {
        Some(under) => Some(names.entry_of(entries, under)?),
        None => None,
    };
    let title = title.unwrap_or_else(|| title_for(name, folder));
    scan.insert_at(title, &href_for(name, folder), target, DropPlace::Into, None).map(|edit| edit.text)
}

pub fn remove_entry(text: &str, name: &str) -> Option<String> {
    remove_entry_in(text, &FolderNames::default(), name)
}

pub(super) fn remove_entry_in(text: &str, names: &FolderNames, name: &str) -> Option<String> {
    let scan = index_list::scan_index(text);
    let i = names.entry_of(&scan.entries, name)?;
    scan.remove_at(i).map(|edit| edit.text)
}

pub(super) fn parent_split(sp: &SplitPath) -> SplitPath {
    let mut parts = sp.parts.clone();
    parts.pop();
    SplitPath { root: sp.root.clone(), parts }
}

pub(super) fn same_missing_parent(folders: &mut Listings, a: &SplitPath, b: &SplitPath) -> bool {
    if a == b {
        return true;
    }
    let pa = index_target_path(&join_split(a));
    let pb = index_target_path(&join_split(b));
    let id_of = |folders: &mut Listings, p: &Path| {
        path_identity(p).or_else(|| {
            library::resolve_path_on_disk_in(folders, None, p)
                .one()
                .and_then(|real| path_identity(&real))
        })
    };
    match (id_of(folders, &pa), id_of(folders, &pb)) {
        (Some(ia), Some(ib)) => ia == ib,
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => {
            has_drive(&a.root)
                && has_drive(&b.root)
                && a.root.eq_ignore_ascii_case(&b.root)
                && a.parts.len() == b.parts.len()
                && a.parts.iter().zip(&b.parts).all(|(x, y)| x.to_lowercase() == y.to_lowercase())
        }
    }
}

/// The index without its entries to the missing file `target`. Entries match
/// when their last component matches exactly and their parent directory is the
/// same folder on disk (or the same Windows drive path when not on disk).
pub fn remove_entries_to(text: &str, index_file: &str, target: &str) -> Option<String> {
    let (note, want) = (split_str_path(index_file), split_str_path(target));
    let want_name = want.parts.last()?;
    let want_parent = parent_split(&want);
    let mut folders = Listings::default();
    let mut scan = index_list::scan_index(text);
    let mut out: Option<String> = None;
    for i in (0..scan.entries.len()).rev() {
        let Some(to) = scan.entries[i].address.target.split(&note) else {
            continue;
        };
        if to.parts.last() == Some(want_name)
            && same_missing_parent(&mut folders, &parent_split(&to), &want_parent)
        {
            if let Some(next) = out.take() {
                scan = index_list::scan_index(&next);
            }
            out = Some(scan.remove_at(i)?.text);
        }
    }
    out
}

/// `text` with the `(from, to, insert)` edits, sorted by `from`, applied;
/// None when two of them overlap.
pub(crate) fn splice_byte_edits(text: &str, edits: Vec<(usize, usize, String)>) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for (from, to, insert) in edits {
        append_fragment(&mut out, text.get(at..from)?);
        append_fragment(&mut out, &insert);
        at = to;
    }
    append_fragment(&mut out, &text[at..]);
    Some(out)
}

/// Destinations outside the links that list the folder's children. A second
/// link on an entry line is still a reference.
pub(super) fn index_references(text: &str) -> Vec<&str> {
    let parsed = index_list::parse_page(text, true, true);
    let labels: HashSet<usize> = parsed
        .items
        .iter()
        .filter(|item| item.name.is_some())
        .map(|item| item.label_from)
        .collect();
    parsed
        .destinations
        .into_iter()
        .filter(|d| d.inline.as_ref().is_none_or(|span| !labels.contains(&span.label_from)))
        .map(|d| &text[d.from..d.to])
        .collect()
}

/// The index `text` of `folder` after its entry `from` became `to`; an entry
/// that `twins` knows as another file stays.
pub fn rename_in_index(
    text: &str,
    folder: &Path,
    from: &str,
    to: &str,
    twins: &CaseTwins,
    title: Option<&str>,
) -> Option<String> {
    rename_in_index_inner(text, folder, from, to, twins, None, title, None)
}

pub(super) fn rename_in_index_for_kind(
    text: &str,
    folder: &Path,
    from: &str,
    to: &str,
    twins: &CaseTwins,
    directory: bool,
    title: Option<&str>,
) -> Option<String> {
    rename_in_index_inner(text, folder, from, to, twins, Some(directory), title, None)
}

pub(super) fn rename_in_index_for_entry(
    text: &str,
    folder: &Path,
    from: &str,
    to: &str,
    twins: &CaseTwins,
    directory: bool,
    title: Option<&str>,
    only_label_from: Option<usize>,
) -> Option<String> {
    rename_in_index_inner(text, folder, from, to, twins, Some(directory), title, only_label_from)
}

fn rename_in_index_inner(
    text: &str,
    folder: &Path,
    from: &str,
    to: &str,
    twins: &CaseTwins,
    directory: Option<bool>,
    title: Option<&str>,
    only_label_from: Option<usize>,
) -> Option<String> {
    let path = |name: &str| folder.join(name).to_string_lossy().into_owned();
    let moved = path(from);
    let parsed = index_list::parse_page(text, true, true);
    let only_dest = only_label_from
        .and_then(|lf| parsed.items.iter().find(|item| item.label_from == lf).map(|item| item.dest_from));
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut seen_dests: HashSet<usize> = HashSet::new();
    let mut rewritten_dests: HashSet<usize> = HashSet::new();

    if from != to {
        let index_file = path("_index.md");
        let old_dir = dir_of(&index_file);
        let from_split = split_str_path(&index_file);
        let parsed_moves = vec![(split_str_path(&moved), split_str_path(&path(to)))];
        let self_key = path_key(&index_file);
        for dest in &parsed.destinations {
            if let Some(d) = only_dest
                && dest.from != d
            {
                continue;
            }
            seen_dests.insert(dest.from);
            let raw = &text[dest.from..dest.to];
            if let Some(insert) = link_rewrite::rewrite_destination(
                raw,
                dest.kind,
                &from_split,
                &old_dir,
                None,
                &parsed_moves,
                twins,
                &self_key,
                None,
            ) {
                rewritten_dests.insert(dest.from);
                edits.push((dest.from, dest.to, insert));
            }
        }
    }

    let mut label_ranges: Vec<(usize, usize)> = Vec::new();
    let same_ci = from.to_lowercase() == to.to_lowercase();
    for item in &parsed.items {
        if only_label_from.is_some_and(|lf| item.label_from != lf) {
            continue;
        }
        let Some(ref name) = item.name else { continue };
        if !twins.under(&path(name), &moved) {
            continue;
        }
        let dest_changed = from == to
            || rewritten_dests.contains(&item.dest_from)
            || (same_ci && seen_dests.contains(&item.dest_from));
        if !dest_changed {
            continue;
        }
        let is_folder = directory.unwrap_or_else(|| {
            index_list::folder_entry(&text[item.label_to + 2..item.link_end - 1], |_| false)
        });
        let cur_title = index_list::unescape_label(&text[item.label_from..item.label_to]);
        let target_title = match title.and_then(index_list::writable_title) {
            Some(clean) => clean,
            None if cur_title == title_for(from, is_folder) => {
                match index_list::writable_title(title_for(to, is_folder)) {
                    Some(clean) => clean,
                    None => continue,
                }
            }
            None => continue,
        };
        if target_title == cur_title {
            continue;
        }
        label_ranges.push((item.label_from, item.label_to));
        edits.push((item.label_from, item.label_to, escape_label(&target_title)));
    }

    if !label_ranges.is_empty() {
        edits.retain(|&(ef, et, _)| {
            !label_ranges.iter().any(|&(lf, lt)| ef >= lf && et <= lt && !(ef == lf && et == lt))
        });
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|e| (e.0, e.1));
    let next = splice_byte_edits(text, edits)?;
    (next != text).then_some(next)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtreeItem {
    pub name: String,
    pub title: String,
    pub parent: Option<String>,
}

/// What `name` stands for in the index with what is listed under it, each
/// child once.
pub fn subtree_of(text: &str, name: &str) -> Vec<SubtreeItem> {
    subtree_in(&index_list::scan_index(text), &FolderNames::default(), None, name)
}

pub(super) fn subtree_in(
    scan: &index_list::IndexScan,
    names: &FolderNames,
    disk_names: Option<&[String]>,
    name: &str,
) -> Vec<SubtreeItem> {
    let Some(i) = names.entry_of(&scan.entries, name) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut name_of: HashMap<usize, String> = HashMap::new();
    let mut seen_disk: HashSet<usize> = HashSet::new();
    let mut seen_name: HashSet<String> = HashSet::new();
    for entry in &scan.entries[i..=index_list::last_under(scan, i)] {
        let Some(entry_name) = &entry.name else { continue };
        let resolved = match disk_names {
            Some(disk) => {
                let Some(idx) = names.find(entry_name) else { continue };
                if !seen_disk.insert(idx) {
                    continue;
                }
                disk[idx].clone()
            }
            None => {
                if !seen_name.insert(entry_name.to_lowercase()) {
                    continue;
                }
                entry_name.clone()
            }
        };
        let parent = std::iter::successors(entry.parent, |&up| scan.entries[up].parent)
            .find_map(|up| name_of.get(&up).cloned());
        name_of.insert(entry.index, resolved.clone());
        out.push(SubtreeItem { name: resolved, title: entry.title.clone(), parent });
    }
    out
}

/// A note or folder listed on a new index page.
pub struct NewIndexChild {
    pub name: String,
    pub folder: bool,
    /// The file name of a folder's own index page.
    pub index: Option<String>,
    /// The heading of a folder's own index page, which its entry shows.
    pub heading: Option<String>,
}

pub(super) fn collect_new_index_children(folder: &Path) -> Result<Vec<NewIndexChild>, String> {
    collect_new_index_children_with(folder, &mut |idx| library::file_leading_heading(idx))
}

pub(super) fn collect_new_index_children_with(
    folder: &Path,
    read_heading: &mut impl FnMut(&Path) -> Option<String>,
) -> Result<Vec<NewIndexChild>, String> {
    let mut items: Vec<(String, PathBuf, bool)> = Vec::new();
    for entry in fs::read_dir(folder).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if library::hidden(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if library::link(&meta) {
            continue;
        }
        if meta.is_file() && is_index_name(&name) {
            return Err(t("这个文件夹已有目录文件").to_string());
        }
        let is_dir = meta.is_dir();
        let is_md = meta.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if is_dir || is_md {
            items.push((name, path, is_dir));
        }
    }
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| library::name_order(&a.0, &b.0)));
    let children = items
        .into_iter()
        .map(|(name, path, is_dir)| {
            let (index, heading) = if is_dir {
                match find_index_file(&path) {
                    Some(idx_path) => {
                        let idx_name = idx_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned());
                        let heading = read_heading(&idx_path);
                        (idx_name, heading)
                    }
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            NewIndexChild {
                name,
                folder: is_dir,
                index,
                heading,
            }
        })
        .collect();
    Ok(children)
}

pub fn new_index_text(title: &str, children: &[NewIndexChild]) -> String {
    let mut lines = vec![format!("# {title}"), String::new()];
    for child in children {
        let mut href = href_for(&child.name, child.folder);
        if let Some(index) = child.index.as_deref().filter(|_| child.folder) {
            href.push_str(&href_for(index, false));
        }
        let shown = child.heading.as_deref().filter(|h| child.folder && !h.trim().is_empty());
        lines.push(format!("- [{}]({href})", escape_label(shown.unwrap_or_else(|| title_for(&child.name, child.folder)))));
    }
    lines.push(String::new());
    lines.join("\n")
}
