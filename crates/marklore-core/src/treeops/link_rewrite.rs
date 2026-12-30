use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::backlinks::{
    join_split, relative_split, split_str_path as split_path, SplitPath,
};
use crate::index_list::{FolderMatch, FolderNames};
use crate::linktarget::{LinkTarget, Place, ends_destination, has_drive, in_form_of, path_and_anchor};
use super::*;

// ---- Link rewriting (`desktop/link-rewrite.mjs`) ----

pub fn path_key(p: &str) -> String {
    crate::backlinks::path_key(Path::new(p))
}

pub(super) fn dir_of(p: &str) -> SplitPath {
    let mut sp = split_path(p);
    sp.parts.pop();
    sp
}

pub fn is_under(p: &str, folder: &str) -> bool {
    crate::backlinks::is_within(Path::new(folder), Path::new(p))
}

/// What folders hold, each listed once however many of its entries are asked
/// about: its names by their lowercase. An operation makes one before it
/// moves anything and hands it on, so that it asks about one state of the disk.
#[derive(Default)]
pub struct Listings {
    folders: HashMap<PathBuf, Directory>,
    pages: HashMap<PathBuf, Option<std::sync::Arc<crate::index_list::IndexScan>>>,
    headings: HashMap<PathBuf, Option<String>>,
}

#[derive(Default)]
struct Directory {
    by_lower: HashMap<String, Vec<OsString>>,
    error: Option<std::io::Error>,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static READ_PATHS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// How many folders `Listings` read on this thread.
    pub(super) static FOLDER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many folders `Listings` read on this thread since the last call.
#[cfg(any(test, feature = "test-support"))]
pub fn take_folder_reads() -> usize {
    FOLDER_READS.with(|reads| reads.replace(0))
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_folder_paths() -> Vec<PathBuf> {
    READ_PATHS.with(|paths| paths.take())
}

impl Listings {
    /// What `folder` holds.
    fn list(&mut self, folder: &Path) -> &Directory {
        self.folders.entry(folder.to_owned()).or_insert_with(|| {
            #[cfg(any(test, feature = "test-support"))]
            {
                FOLDER_READS.with(|reads| reads.set(reads.get() + 1));
                READ_PATHS.with(|paths| paths.borrow_mut().push(folder.to_owned()));
            }
            let mut dir = Directory::default();
            dir.error = std::fs::read_dir(folder).and_then(|entries| {
                for entry in entries {
                    let name = entry?.file_name();
                    dir.by_lower.entry(name.to_string_lossy().to_lowercase()).or_default().push(name);
                }
                Ok(())
            }).err();
            dir
        })
    }

    /// First enumeration and later lookups share exact OS names. A listing
    /// that needs the full folder also receives enumeration failures.
    pub fn read_names(&mut self, folder: &Path) -> std::io::Result<Vec<OsString>> {
        let dir = self.list(folder);
        if let Some(e) = &dir.error {
            return Err(std::io::Error::new(e.kind(), e.to_string()));
        }
        Ok(dir.by_lower.values().flatten().cloned().collect())
    }

    /// One page version per load. A supplied open document supersedes disk.
    pub fn index_page(&mut self, path: &Path, live: Option<&str>) -> Option<std::sync::Arc<crate::index_list::IndexScan>> {
        let page = self.pages.entry(path.to_owned()).or_insert_with(|| {
            if live.is_some() { return None; }
            crate::library::read_text_capped(path).ok()
                .map(|s| std::sync::Arc::new(crate::index_list::scan_index(&s)))
        });
        if let Some(text) = live && page.as_ref().is_none_or(|p| p.source != text) {
            *page = Some(std::sync::Arc::new(crate::index_list::scan_index(text)));
        }
        page.clone()
    }

    pub(crate) fn index_heading(&mut self, path: &Path) -> Option<String> {
        if let Some(page) = self.pages.get(path) {
            return page.as_ref().and_then(|p| crate::library::index_start_heading(&p.source));
        }
        self.headings.entry(path.to_owned())
            .or_insert_with(|| crate::library::file_leading_heading(path)).clone()
    }

    /// Whether `folder` was already listed in this `Listings` instance.
    pub(crate) fn has_listed(&self, folder: &Path) -> bool {
        self.folders.contains_key(folder)
    }

    #[cfg(test)]
    pub(crate) fn inject_error(&mut self, folder: &Path, err: std::io::Error) {
        self.folders.insert(
            folder.to_owned(),
            Directory { by_lower: HashMap::new(), error: Some(err) },
        );
    }

    /// Reads the complete directory listing into a [`FolderNames`], failing
    /// with a localized message naming `folder` when enumeration fails.
    pub(crate) fn folder_names(&mut self, folder: &Path, root: Option<&Path>) -> Result<FolderNames, String> {
        let raw = self.read_names(folder).map_err(|e| folder_read_error(folder, root, &e))?;
        let owned: Vec<String> = raw.into_iter().map(|n| n.to_string_lossy().into_owned()).collect();
        Ok(FolderNames::new(owned.iter().map(String::as_str)))
    }

    /// The entries of `folder` named `name` up to letter case.
    fn alike(&mut self, folder: &Path, name: &OsStr) -> &[OsString] {
        self.list(folder).by_lower.get(&name.to_string_lossy().to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// Which entry in `path`'s folder `path` means ([`FolderNames::resolve`]),
    /// spelled as listed on disk.
    pub fn resolve(&mut self, path: &Path) -> FolderMatch<PathBuf> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return FolderMatch::None;
        };
        let dir = self.list(folder);
        if let Some(err) = &dir.error {
            if err.kind() == std::io::ErrorKind::NotFound
                || std::fs::symlink_metadata(folder).is_ok_and(|m| !m.is_dir())
            {
                return FolderMatch::None;
            }
            return FolderMatch::Unreadable;
        }
        let alike = dir.by_lower.get(&name.to_string_lossy().to_lowercase()).map_or(&[][..], Vec::as_slice);
        let names: Vec<String> = alike.iter().map(|listed| listed.to_string_lossy().into_owned()).collect();
        FolderNames::new(names.iter().map(String::as_str))
            .resolve(&name.to_string_lossy())
            .map(|at| folder.join(&alike[at]))
    }

    /// `path` spelled as its folder lists it when that matches one entry;
    /// otherwise `path` as given.
    pub(super) fn present_spelling(&mut self, path: &Path) -> PathBuf {
        self.resolve(path).one().unwrap_or_else(|| path.to_path_buf())
    }
}

pub(crate) fn folder_read_error(folder: &Path, root: Option<&Path>, err: &std::io::Error) -> String {
    let label = match root {
        Some(r) => {
            let stripped = folder.strip_prefix(r).ok().map(Path::to_path_buf).or_else(|| {
                let fc = crate::paths::strip_verbatim_path(folder);
                let rc = crate::paths::strip_verbatim_path(r);
                fc.strip_prefix(&rc).ok().map(Path::to_path_buf)
            });
            match stripped {
                Some(p) if !p.as_os_str().is_empty() => {
                    crate::paths::display_path(&p).replace('\\', "/")
                }
                Some(_) => file_label(folder),
                None => crate::paths::display_path(folder).replace('\\', "/"),
            }
        }
        None => crate::paths::display_path(folder).replace('\\', "/"),
    };
    crate::i18n::tf!("无法读取文件夹“{folder}”的内容：{e}", folder => label, e => err)
}

/// Labels paths in one batch operation: bare file name when unique in the
/// batch, or relative path (inside `root` or the batch's common parent folder)
/// when two or more paths share the same file name.
pub(super) struct BatchLabels {
    base: Option<PathBuf>,
    counts: HashMap<String, usize>,
}

impl BatchLabels {
    pub(super) fn new<'a>(root: Option<&Path>, paths: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut collected: Vec<PathBuf> = Vec::new();
        for p in paths {
            *counts.entry(file_label(p).to_lowercase()).or_insert(0) += 1;
            collected.push(p.to_path_buf());
        }
        let base = if let Some(r) = root {
            Some(r.to_path_buf())
        } else {
            let mut common: Option<SplitPath> = None;
            for p in &collected {
                let Some(parent) = p.parent() else { continue };
                let sp = split_path(&parent.to_string_lossy());
                common = match common {
                    None => Some(sp),
                    Some(mut acc) => {
                        if acc.root.to_lowercase() != sp.root.to_lowercase() {
                            acc.parts.clear();
                            Some(acc)
                        } else {
                            let len = acc
                                .parts
                                .iter()
                                .zip(&sp.parts)
                                .take_while(|(a, b)| a.to_lowercase() == b.to_lowercase())
                                .count();
                            acc.parts.truncate(len);
                            Some(acc)
                        }
                    }
                };
            }
            common
                .filter(|c| !c.root.is_empty() || !c.parts.is_empty())
                .map(|c| PathBuf::from(join_split(&c)))
        };
        Self { base, counts }
    }

    pub(super) fn label(&self, path: &Path) -> String {
        let name = file_label(path);
        if self.counts.get(&name.to_lowercase()).copied().unwrap_or(0) <= 1 {
            return name;
        }
        if let Some(base) = &self.base {
            let stripped = path.strip_prefix(base).ok().map(Path::to_path_buf).or_else(|| {
                let pc = crate::paths::strip_verbatim_path(path);
                let bc = crate::paths::strip_verbatim_path(base);
                pc.strip_prefix(&bc).ok().map(Path::to_path_buf)
            });
            if let Some(rel) = stripped.filter(|p| !p.as_os_str().is_empty()) {
                return crate::paths::display_path(&rel).replace('\\', "/");
            }
        }
        crate::paths::display_path(path).replace('\\', "/")
    }
}

/// Entries whose path equals that of a moved or trashed entry, or of a
/// folder above it, up to letter case but that are distinct on disk (a
/// case-sensitive folder): `(path_key of their folder, exact name)`. Read on
/// the thread that moved or trashed them, so matching later (`under`,
/// `moved_path`) never touches the disk. A path spelled with other letter
/// case follows the move or trash unless one of its differing components
/// names such an entry or its folder could not be read: where case is ignored
/// there is none, and the spelling meant the moved entry itself.
///
/// Which paths go along with a move is asked here only. There is no value
/// for "nobody looked": where nothing moved, `read` of no entries has
/// nothing to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseTwins {
    twins: Vec<(String, String)>,
    unreadable: Vec<String>,
}

impl CaseTwins {
    /// `read` for entries that are still there: one named with other letter
    /// case than its folder lists is no twin of itself.
    pub fn read_present<P: AsRef<Path>>(entries: impl IntoIterator<Item = P>) -> Self {
        Self::present(&mut Listings::default(), entries)
    }

    /// `read_present` from what the operation listed before.
    pub(super) fn present<P: AsRef<Path>>(folders: &mut Listings, entries: impl IntoIterator<Item = P>) -> Self {
        let spelled: Vec<PathBuf> = entries.into_iter().map(|entry| folders.present_spelling(entry.as_ref())).collect();
        Self::listed(folders, spelled)
    }

    /// The twins of `entries` that are gone from their places: moved,
    /// trashed or missing.
    pub fn read<P: AsRef<Path>>(entries: impl IntoIterator<Item = P>) -> Self {
        Self::listed(&mut Listings::default(), entries)
    }

    /// `read` from what the operation listed before.
    pub(super) fn listed<P: AsRef<Path>>(folders: &mut Listings, entries: impl IntoIterator<Item = P>) -> Self {
        let mut twins = Vec::new();
        let mut unreadable = Vec::new();
        let mut asked = HashSet::new();
        for entry in entries {
            for level in entry.as_ref().ancestors() {
                let (Some(parent), Some(name)) = (level.parent(), level.file_name()) else {
                    continue;
                };
                if !asked.insert(level.to_path_buf()) {
                    continue;
                }
                let dir = folders.list(parent);
                if let Some(err) = &dir.error {
                    if err.kind() != std::io::ErrorKind::NotFound
                        && !std::fs::symlink_metadata(parent).is_ok_and(|m| !m.is_dir())
                    {
                        unreadable.push(path_key(&parent.to_string_lossy()));
                    }
                    continue;
                }
                let alike = dir.by_lower.get(&name.to_string_lossy().to_lowercase()).map_or(&[][..], Vec::as_slice);
                for other in alike.iter().filter(|other| *other != name) {
                    twins.push((path_key(&parent.to_string_lossy()), other.to_string_lossy().into_owned()));
                }
            }
        }
        twins.sort();
        twins.dedup();
        unreadable.sort();
        unreadable.dedup();
        Self { twins, unreadable }
    }

    /// A twin named `name` in `folder` (as test fixtures describe one).
    pub fn with(mut self, folder: &Path, name: &str) -> Self {
        self.twins.push((path_key(&folder.to_string_lossy()), name.to_string()));
        self
    }

    /// These twins and those of other moves.
    pub fn extend(&mut self, other: &Self) {
        self.twins.extend_from_slice(&other.twins);
        self.unreadable.extend_from_slice(&other.unreadable);
        self.unreadable.sort();
        self.unreadable.dedup();
    }

    /// Whether `p` names `entry` itself on disk, not something inside it.
    pub(crate) fn names(&self, p: &SplitPath, entry: &SplitPath) -> bool {
        p.parts.len() == entry.parts.len() && self.reaches(p, entry)
    }

    /// Whether `p` names something at or inside `folder` on disk.
    pub fn under(&self, p: &str, folder: &str) -> bool {
        self.reaches(&split_path(p), &split_path(folder))
    }

    /// Where `p` is after `moves`: it goes along with the move of itself or
    /// of the nearest folder above it.
    pub fn moved_path(&self, p: &str, moves: &[(String, String)]) -> String {
        let target = split_path(p);
        let moves: Vec<(SplitPath, &str)> = moves.iter().map(|(from, to)| (split_path(from), to.as_str())).collect();
        let Some((from, to)) = self.taken_by(&target, &moves) else {
            return p.to_string();
        };
        let rest = &target.parts[from.parts.len()..];
        if rest.is_empty() {
            return to.to_string();
        }
        let sep = if to.contains('\\') || (!to.contains('/') && p.contains('\\')) { "\\" } else { "/" };
        format!("{}{sep}{}", to.trim_end_matches(['\\', '/']), rest.join(sep))
    }

    fn reaches(&self, p: &SplitPath, folder: &SplitPath) -> bool {
        p.root.to_lowercase() == folder.root.to_lowercase()
            && p.parts.len() >= folder.parts.len()
            && folder.parts.iter().zip(&p.parts).enumerate().all(|(i, (moved, named))| {
                if moved == named {
                    return true;
                }
                if moved.to_lowercase() != named.to_lowercase() {
                    return false;
                }
                let above = SplitPath { root: folder.root.clone(), parts: folder.parts[..i].to_vec() };
                let key = join_split(&above).to_lowercase();
                if self.unreadable.iter().any(|u| u == &key) {
                    return false;
                }
                FolderNames::matches_unique(
                    moved,
                    self.twins.iter().filter(|(k, _)| k == &key).map(|(_, n)| n.as_str()),
                    named,
                )
            })
    }

    /// The move that takes `p` along: of those of `p` or of a folder above
    /// it, the one deepest down, spelled exactly like `p` before one in other
    /// letter case (the first of two moves of one entry).
    fn taken_by<'m, T>(&self, p: &SplitPath, moves: &'m [(SplitPath, T)]) -> Option<&'m (SplitPath, T)> {
        moves
            .iter()
            .rev()
            .filter(|(from, _)| self.reaches(p, from))
            .max_by_key(|(from, _)| (from.parts.len(), p.parts.starts_with(&from.parts)))
    }
}

/// Whether `a` and `b`, both still there, name one entry: spelled alike, or
/// with other letter case where the folder does not list both.
pub(super) fn same_entry(folders: &mut Listings, a: &Path, b: &Path) -> bool {
    a == b
        || crate::backlinks::same_path(a, b)
            && CaseTwins::present(folders, [a]).under(&b.to_string_lossy(), &a.to_string_lossy())
}

/// Whether the source text of a link would read the mark at `at` in `name` as
/// something else: a backslash, or an `&` that starts an entity (the last one
/// may with what follows the name).
pub(super) fn reads_as_escape(name: &str, at: usize) -> bool {
    match name.as_bytes()[at] {
        b'\\' => true,
        b'&' => at + 1 == name.len() || crate::rawview::entity_at(&name[at..]).is_some(),
        _ => false,
    }
}

pub(super) struct LinkStyle {
    angle: bool,
    bare: bool,
    /// In a quoted HTML attribute.
    html: bool,
    space: bool,
    non_ascii: bool,
}

pub(super) fn encode_segment(segment: &str, style: &LinkStyle) -> String {
    let mut out = String::with_capacity(segment.len());
    let push_hex = |c: char, out: &mut String| {
        let mut buf = [0u8; 4];
        for b in c.encode_utf8(&mut buf).as_bytes() {
            out.push_str(&format!("%{b:02X}"));
        }
    };
    for (at, c) in segment.char_indices() {
        if reads_as_escape(segment, at) || (style.html && matches!(c, '"' | '\'')) {
            push_hex(c, &mut out);
        } else if c == ' ' && style.angle && !style.space {
            out.push(c);
        } else if matches!(c, '%' | '#' | '?' | '<' | '>') || ends_destination(c) {
            push_hex(c, &mut out);
        } else if (c == '(' || c == ')') && style.bare {
            push_hex(c, &mut out);
        } else if !c.is_ascii() && style.non_ascii {
            push_hex(c, &mut out);
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) fn has_percent_non_ascii(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i] == b'%'
            && matches!(b[i + 1], b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F')
            && b[i + 2].is_ascii_hexdigit()
        {
            return true;
        }
        i += 1;
    }
    false
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnchorMove {
    pub file: String,
    pub from: String,
    pub to: String,
}

/// Whether `raw` stands in angle brackets, its path, what is behind the path,
/// and the byte of that where the anchor's name starts.
fn parse_destination(raw: &str, kind: DestKind) -> (bool, &str, &str, Option<usize>) {
    let angle = raw.starts_with('<') && raw.ends_with('>') && raw.len() >= 2;
    let inner = if angle { &raw[1..raw.len() - 1] } else { raw };
    let (end, anchor) = path_and_anchor(inner, kind);
    let (target, suffix) = inner.split_at(end);
    (angle, target, suffix, anchor.map(|at| at - end))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DestKind {
    Inline,
    Reference,
    Html,
}

#[derive(Debug, Clone)]
pub(crate) struct InlineSpan {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) label_from: usize,
    pub(crate) label_to: usize,
    pub(crate) image: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct DestMatch {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) kind: DestKind,
    pub(crate) inline: Option<InlineSpan>,
}

/// Every destination in the text of a note, by its place there. This is the
/// one search for links to rewrite, repair or compare; the front matter is
/// text of the properties and holds none.
pub(crate) fn find_destinations(text: &str) -> Vec<DestMatch> {
    crate::index_list::parse_page(text, false, true).destinations
}

/// `raw`, a link of the note that was `from`, as it reads after `moves`;
/// `moved_to` is the note's new folder when the note itself moved (callers
/// compare the folders once per note). `new_anchor` gives the new name of an
/// anchor from the note's path key and the old name.
pub(super) fn rewrite_destination<'a>(
    raw: &str,
    kind: DestKind,
    from: &SplitPath,
    old_dir: &SplitPath,
    moved_to: Option<&SplitPath>,
    moves: &[(SplitPath, SplitPath)],
    twins: &CaseTwins,
    self_key: &str,
    new_anchor: Option<&dyn Fn(&str, &str) -> Option<&'a str>>,
) -> Option<String> {
    let (angle, target, suffix, anchor_at) = parse_destination(raw, kind);
    let link = LinkTarget::found(raw, kind);
    let new_suffix = |key: Option<&str>| -> String {
        let Some(at) = anchor_at else {
            return suffix.to_string();
        };
        let Some(fragment) = link.anchor.as_deref() else {
            return suffix.to_string();
        };
        let Some(to) = key.zip(new_anchor).and_then(|(key, find)| find(key, fragment)) else {
            return suffix.to_string();
        };
        let enc = encode_segment(
            to,
            &LinkStyle {
                angle,
                bare: !angle && kind != DestKind::Html,
                html: kind == DestKind::Html,
                space: true,
                non_ascii: has_percent_non_ascii(suffix),
            },
        );
        format!("{}{enc}", &suffix[..at])
    };

    if link.place == Place::Own {
        let next = new_suffix(Some(self_key));
        if next == suffix {
            return None;
        }
        return Some(if angle { format!("<{next}>") } else { next });
    }
    let resolved = link.split(from)?;
    let mapped = twins.taken_by(&resolved, moves).map(|(from, to)| {
        let mut parts = to.parts.clone();
        parts.extend_from_slice(&resolved.parts[from.parts.len()..]);
        SplitPath { root: to.root.clone(), parts }
    });
    let dest_split = mapped.as_ref().unwrap_or(&resolved);
    let after = new_suffix(new_anchor.map(|_| path_key(&join_split(dest_split))).as_deref());

    // A link from the root or a drive says the same in another folder.
    let absolute = link.place == Place::Absolute;
    if mapped.is_none() && (absolute || moved_to.is_none()) {
        if after == suffix {
            return None;
        }
        return Some(if angle {
            format!("<{target}{after}>")
        } else {
            format!("{target}{after}")
        });
    }

    let is_folder = target.ends_with(['\\', '/']);
    let style = LinkStyle {
        angle,
        bare: !angle && kind != DestKind::Html,
        html: kind == DestKind::Html,
        space: target.contains("%20"),
        non_ascii: has_percent_non_ascii(target),
    };
    let encoded = |path: &str| {
        path.split('/')
            .map(|part| if part == "." || part == ".." { part.to_string() } else { encode_segment(part, &style) })
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut out = if absolute {
        let same_root = dest_split.root.to_lowercase() == resolved.root.to_lowercase();
        let path = if same_root && !has_drive(&link.path) {
            join_split(&SplitPath { root: String::new(), parts: dest_split.parts.clone() })
        } else {
            join_split(dest_split)
        };
        if path.starts_with("//") {
            return None;
        }
        in_form_of(target, &encoded(&path))
    } else if let Some(mut rel) = relative_split(moved_to.unwrap_or(old_dir), dest_split) {
        let dotted = target.starts_with("./") || target.starts_with(".\\");
        if rel.is_empty() {
            rel = ".".to_string();
        } else if dotted && !rel.starts_with("../") || rel.split('/').next().is_some_and(|first| first.contains(':')) {
            rel = format!("./{rel}");
        }
        encoded(&rel)
    } else {
        let uri = crate::backlinks::drive_file_uri(Path::new(&join_split(dest_split)))?;
        in_form_of(&uri, &encoded(&join_split(dest_split)))
    };
    if is_folder && !out.ends_with('/') {
        out.push('/');
    }
    let full = if angle {
        format!("<{out}{after}>")
    } else {
        format!("{out}{after}")
    };
    (full != raw).then_some(full)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewriteResult {
    pub text: String,
    pub count: usize,
}

pub(super) fn is_index_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_index_name)
}

/// The text used for line-based edits and exact-text proposals.
pub fn unix(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\r') {
        std::borrow::Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// Joining a bare CR to an LF must still represent two breaks.
pub(crate) fn append_fragment(out: &mut String, fragment: &str) {
    if out.ends_with('\r') && fragment.starts_with('\n') {
        out.push('\r');
    }
    out.push_str(fragment);
}

/// The line ending a note's new lines take (Electron's `eol`): CRLF when
/// the note has one, else LF.
pub(crate) fn note_eol(raw: &str) -> &'static str {
    if raw.contains("\r\n") { "\r\n" } else { "\n" }
}

/// `updated`, made from `raw` (a range of a note) with its line ends as `\n`,
/// with each line ending again as it did in `raw`. When lines were added or
/// removed, all end with `raw`'s CRLF if it has one, and with `eol` when it
/// holds no line end of its own.
fn restore_line_endings_in(raw: &str, updated: &str, eol: &str) -> String {
    let eols: Vec<_> = crate::properties::line_ranges(raw)
        .filter(|(line, next)| line.end != *next)
        .map(|(line, next)| &raw[line.end..next])
        .collect();
    if updated.matches('\n').count() != eols.len() {
        let eol = if eols.is_empty() { eol } else { note_eol(raw) };
        return unix(updated).replace('\n', eol);
    }
    let mut out = String::with_capacity(updated.len() + eols.len());
    for (line, eol) in updated.split('\n').zip(eols.into_iter().chain([""])) {
        out.push_str(line);
        append_fragment(&mut out, eol);
    }
    out
}

/// `raw` after `edits`, which gets it with its line ends as `\n` and gives
/// ranges of that text with what replaces them, sorted: each replaces its own
/// bytes and every other byte stays, so a line keeps its line end also in a
/// note that mixes them. None when two of the ranges overlap.
pub fn edit_lines(raw: &str, edits: impl FnOnce(&str) -> Vec<(usize, usize, String)>) -> Option<String> {
    if !raw.contains('\r') {
        return splice_byte_edits(raw, edits(raw));
    }
    let normalized = unix(raw);
    // Offset in `raw` of each byte of `normalized` (a CRLF's `\n` is its `\r`).
    let bytes = raw.as_bytes();
    let mut at: Vec<usize> = (0..bytes.len()).filter(|&i| !(bytes[i] == b'\n' && i > 0 && bytes[i - 1] == b'\r')).collect();
    at.push(raw.len());
    // A line added where `raw` has no line end of its own (an empty range, or
    // part of one line) ends as the note's lines do.
    let eol = note_eol(raw);
    let mut replacements = Vec::new();
    let mut cursor = 0;
    for (from, to, new) in edits(&normalized) {
        if from < cursor {
            return None;
        }
        cursor = to;
        let old = normalized.get(from..to)?;
        // An exact match may include many unchanged lines to make it unique.
        // Refine inside that match, never across adjacent edits.
        for part in super::fs_io::diff_text_edits_with_dests(old, &new, &[], &[]) {
            let start = at[from + part.start];
            let end = at[from + part.end];
            let insert = restore_line_endings_in(&raw[start..end], &part.new, eol);
            replacements.push((start, end, insert));
        }
    }
    splice_byte_edits(raw, replacements)
}

/// `edit_lines` for a `change` that gives the whole new text: the ranges are
/// refined within the full note. A change that knows its own ranges gives
/// them to `edit_lines` instead: lines that read alike cannot be told apart
/// afterwards. None when nothing changed.
pub(super) fn change_lines(raw: &str, change: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    if !raw.contains('\r') {
        return change(raw).filter(|updated| updated != raw);
    }
    edit_lines(raw, |text| {
        change(text).map(|updated| vec![(0, text.len(), updated)]).unwrap_or_default()
    })
    .filter(|updated| updated != raw)
}

/// `try_rewrite_links`; a note it refuses is left as it is.
pub fn rewrite_links(
    text: &str,
    file: &str,
    from: &str,
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
) -> RewriteResult {
    try_rewrite_links(text, file, from, moves, twins, anchors)
        .unwrap_or_else(|| RewriteResult { text: text.to_string(), count: 0 })
}

/// The links of `text`, the note `file` that was `from`, as they read after
/// `moves` (`desktop/link-rewrite.mjs::rewriteLinks`), its line ends kept;
/// None when two edits overlap (a link inside another's destination).
pub(crate) fn try_rewrite_links(
    text: &str,
    file: &str,
    from: &str,
    moves: &[(String, String)],
    twins: &CaseTwins,
    anchors: &[AnchorMove],
) -> Option<RewriteResult> {
    let old_dir = dir_of(from);
    let from = split_path(from);
    let new_dir = dir_of(file);
    let moved_to = (path_key(&join_split(&old_dir)) != path_key(&join_split(&new_dir))).then_some(&new_dir);
    let parsed_moves: Vec<(SplitPath, SplitPath)> = moves
        .iter()
        .map(|(a, b)| (split_path(a), split_path(b)))
        .collect();
    let mut anchor_map: HashMap<String, Vec<&AnchorMove>> = HashMap::new();
    for a in anchors {
        anchor_map.entry(path_key(&a.file)).or_default().push(a);
    }
    let new_anchor = |key: &str, fragment: &str| {
        let moves = anchor_map.get(key)?;
        if let Some(m) = moves.iter().find(|m| m.from == fragment) {
            return Some(m.to.as_str());
        }
        let lower = fragment.to_lowercase();
        moves
            .iter()
            .find(|m| m.from.to_lowercase() == lower)
            .map(|m| m.to.as_str())
    };
    let self_key = path_key(file);

    let mut edits = Vec::new();
    for dest in find_destinations(text) {
        let raw = &text[dest.from..dest.to];
        let insert = rewrite_destination(
            raw,
            dest.kind,
            &from,
            &old_dir,
            moved_to,
            &parsed_moves,
            twins,
            &self_key,
            if anchor_map.is_empty() { None } else { Some(&new_anchor) },
        );
        if let Some(insert) = insert {
            edits.push((dest.from, dest.to, insert));
        }
    }
    let count = edits.len();
    let text = splice_byte_edits(text, edits)?;
    Some(RewriteResult { text, count })
}
