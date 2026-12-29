use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::backlinks::{
    indent_width, is_escaped as is_escaped_byte,
    is_list_item_prefix as is_list_item, join_split, relative_split,
    split_str_path as split_path, SplitPath,
};
use crate::index_list::{FolderNames, is_atx_heading_line};
use crate::linktarget::{LinkTarget, Place, ends_destination, has_drive, in_form_of, path_and_anchor};
use crate::properties::front_blanked;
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
pub(super) struct Listings(HashMap<PathBuf, HashMap<String, Vec<OsString>>>);

#[cfg(test)]
thread_local! {
    /// How many folders `Listings` read on this thread.
    pub(super) static FOLDER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Listings {
    /// What `folder` holds.
    fn list(&mut self, folder: &Path) -> &HashMap<String, Vec<OsString>> {
        if !self.0.contains_key(folder) {
            #[cfg(test)]
            FOLDER_READS.with(|reads| reads.set(reads.get() + 1));
            let mut by_lower: HashMap<String, Vec<OsString>> = HashMap::new();
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let listed = entry.file_name();
                by_lower.entry(listed.to_string_lossy().to_lowercase()).or_default().push(listed);
            }
            self.0.insert(folder.to_path_buf(), by_lower);
        }
        &self.0[folder]
    }

    /// The names in `folder`.
    pub(super) fn names(&mut self, folder: &Path) -> Vec<String> {
        self.list(folder).values().flatten().filter_map(|name| name.to_str().map(str::to_string)).collect()
    }

    /// The entries of `folder` named `name` up to letter case.
    fn alike(&mut self, folder: &Path, name: &OsStr) -> &[OsString] {
        self.list(folder).get(&name.to_string_lossy().to_lowercase()).map_or(&[], Vec::as_slice)
    }

    /// The file or folder `path` means among those its folder lists
    /// ([`FolderNames::find`]), spelled as listed.
    pub(super) fn meant(&mut self, path: &Path) -> Option<PathBuf> {
        let (folder, name) = (path.parent()?, path.file_name()?);
        let alike = self.alike(folder, name);
        let names: Vec<String> = alike.iter().map(|listed| listed.to_string_lossy().into_owned()).collect();
        let at = FolderNames::new(names.iter().map(String::as_str)).find(&name.to_string_lossy())?;
        Some(folder.join(&alike[at]))
    }

    /// `path` with its last name as its folder lists it: that name if listed,
    /// else the entry equal to it up to letter case.
    pub(super) fn spelling(&mut self, path: &Path) -> PathBuf {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_path_buf();
        };
        let alike = self.alike(folder, name);
        match alike.first() {
            Some(other) if !alike.iter().any(|listed| listed == name) => folder.join(other),
            _ => path.to_path_buf(),
        }
    }
}

/// Entries whose path equals that of a moved or trashed entry, or of a
/// folder above it, up to letter case but that are distinct on disk (a
/// case-sensitive folder): `(path_key of their folder, exact name)`. Read on
/// the thread that moved or trashed them, so matching later (`under`,
/// `moved_path`) never touches the disk. A path spelled with other letter
/// case follows the move or trash unless one of its differing components
/// names such an entry: where case is ignored there is none, and the
/// spelling meant the moved entry itself.
///
/// Which paths go along with a move is asked here only. There is no value
/// for "nobody looked": where nothing moved, `read` of no entries has
/// nothing to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseTwins(Vec<(String, String)>);

impl CaseTwins {
    /// `read` for entries that are still there: one named with other letter
    /// case than its folder lists is no twin of itself.
    pub fn read_present<P: AsRef<Path>>(entries: impl IntoIterator<Item = P>) -> Self {
        Self::present(&mut Listings::default(), entries)
    }

    /// `read_present` from what the operation listed before.
    pub(super) fn present<P: AsRef<Path>>(folders: &mut Listings, entries: impl IntoIterator<Item = P>) -> Self {
        let spelled: Vec<PathBuf> = entries.into_iter().map(|entry| folders.spelling(entry.as_ref())).collect();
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
        let mut asked = HashSet::new();
        for entry in entries {
            for level in entry.as_ref().ancestors() {
                let (Some(parent), Some(name)) = (level.parent(), level.file_name()) else {
                    continue;
                };
                if !asked.insert(level.to_path_buf()) {
                    continue;
                }
                for other in folders.alike(parent, name).iter().filter(|other| *other != name) {
                    twins.push((path_key(&parent.to_string_lossy()), other.to_string_lossy().into_owned()));
                }
            }
        }
        twins.sort();
        twins.dedup();
        Self(twins)
    }

    /// A twin named `name` in `folder` (as test fixtures describe one).
    pub fn with(mut self, folder: &Path, name: &str) -> Self {
        self.0.push((path_key(&folder.to_string_lossy()), name.to_string()));
        self
    }

    /// These twins and those of other moves.
    pub fn extend(&mut self, other: &Self) {
        self.0.extend_from_slice(&other.0);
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
                moved == named
                    || moved.to_lowercase() == named.to_lowercase() && {
                        let above = SplitPath { root: folder.root.clone(), parts: folder.parts[..i].to_vec() };
                        let key = join_split(&above).to_lowercase();
                        !self.0.iter().any(|(k, n)| *k == key && n == named)
                    }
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

pub(super) fn strip_quote_prefix(line: &str) -> &str {
    let mut s = line;
    loop {
        let mut i = 0;
        let b = s.as_bytes();
        while i < b.len() && i < 3 && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        if b.get(i) == Some(&b'>') {
            i += 1;
            if matches!(b.get(i), Some(b' ' | b'\t')) {
                i += 1;
            }
            s = &s[i..];
        } else {
            break;
        }
    }
    s
}

/// Which lines of a note are code, asked one after the other: fenced, or
/// indented by four columns outside a list and not behind text they go on with.
#[derive(Default)]
pub(crate) struct CodeLines {
    /// The mark of the open fence and how many of it opened it.
    fence: Option<(u8, usize)>,
    in_list: bool,
    /// The line before was text a line may go on with.
    after_text: bool,
}

impl CodeLines {
    pub(crate) fn is_code(&mut self, line: &str) -> bool {
        let rest = strip_quote_prefix(line);
        let start = rest.trim_start_matches([' ', '\t']);
        let mark = start.bytes().next().filter(|b| matches!(b, b'`' | b'~'));
        let run = mark.map_or(0, |mark| start.bytes().take_while(|&b| b == mark).count());
        let tail = &start[run..];
        let fence = mark.filter(|_| run >= 3).map(|mark| (mark, run));
        let after_text = std::mem::replace(&mut self.after_text, false);

        if let Some((open, len)) = self.fence {
            if tail.trim().is_empty() && fence.is_some_and(|(mark, run)| mark == open && run >= len) {
                self.fence = None;
            }
            return true;
        }
        // A blank line neither starts nor ends an indented block.
        if start.trim().is_empty() {
            return false;
        }
        let indent = indent_width(rest);
        if indent >= 4 && !self.in_list && !after_text {
            return true;
        }
        self.fence = fence.filter(|(mark, _)| *mark == b'~' || !tail.contains('`'));
        self.after_text = self.fence.is_none() && !is_atx_heading_line(rest);
        if is_list_item(rest) {
            self.in_list = true;
        } else if indent == 0 && !(after_text && self.after_text) {
            self.in_list = false;
        }
        self.fence.is_some()
    }
}

/// Blanks fenced code blocks, indented code blocks, HTML comments, and
/// paragraph-scoped inline code spans while preserving exact byte offsets.
pub(super) fn mask_code(text: &str) -> Vec<u8> {
    let mut buf = text.as_bytes().to_vec();
    let blank = |buf: &mut [u8], from: usize, to: usize| {
        for b in &mut buf[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };

    let mut code = CodeLines::default();
    let mut at = 0usize;
    for line in text.split('\n') {
        let end = at + line.len();
        if code.is_code(line) {
            blank(&mut buf, at, end);
        }
        at = end + 1;
    }

    // HTML comments `<!-- ... -->`
    let mut i = 0;
    while i + 4 <= buf.len() {
        if &buf[i..i + 4] == b"<!--" {
            if let Some(close_rel) = buf[i + 4..].windows(3).position(|w| w == b"-->") {
                let close = i + 4 + close_rel + 3;
                blank(&mut buf, i, close);
                i = close;
                continue;
            }
        }
        i += 1;
    }

    // Inline code spans, paragraph by paragraph (delimited by `\n[ \t>]*\n`).
    let mut para_start = 0usize;
    let len = buf.len();
    while para_start < len {
        let mut para_end = para_start;
        while para_end < len {
            if buf[para_end] == b'\n' {
                let mut k = para_end + 1;
                while k < len && matches!(buf[k], b' ' | b'\t' | b'>') {
                    k += 1;
                }
                if k < len && buf[k] == b'\n' {
                    break;
                }
            }
            para_end += 1;
        }
        // Mask matching backtick runs inside buf[para_start..para_end].
        let mut p = para_start;
        while p < para_end {
            if buf[p] != b'`' {
                p += 1;
                continue;
            }
            let tick_len = buf[p..para_end].iter().take_while(|&&b| b == b'`').count();
            let after_open = p + tick_len;
            let mut q = after_open;
            let mut matched = None;
            while q < para_end {
                if buf[q] == b'`' {
                    let run = buf[q..para_end].iter().take_while(|&&b| b == b'`').count();
                    if run == tick_len && q > after_open {
                        matched = Some(q + run);
                        break;
                    }
                    q += run;
                } else {
                    q += 1;
                }
            }
            if let Some(end_span) = matched {
                blank(&mut buf, p, end_span);
                p = end_span;
            } else {
                p = after_open;
            }
        }
        para_start = para_end + 1;
    }

    buf
}

pub(super) fn has_blank_line_ahead(buf: &[u8], from: usize) -> bool {
    let mut i = from + 1;
    while i < buf.len() && matches!(buf[i], b' ' | b'\t') {
        i += 1;
    }
    if i < buf.len() && buf[i] == b'\r' {
        i += 1;
    }
    i < buf.len() && buf[i] == b'\n'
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

pub(super) fn inline_destination(buf: &[u8], k: usize) -> Option<(usize, usize, usize)> {
    let mut i = k;
    while i < buf.len() && (buf[i] == b' ' || buf[i] == b'\t') {
        i += 1;
    }
    if buf.get(i) == Some(&b'\n') {
        i += 1;
        while i < buf.len() && (buf[i] == b' ' || buf[i] == b'\t') {
            i += 1;
        }
    }
    let from = i;
    if buf.get(i) == Some(&b'<') {
        i += 1;
        while i < buf.len() && buf[i] != b'>' && buf[i] != b'\n' {
            if buf[i] == b'<' && !is_escaped_byte(buf, i) {
                return None;
            }
            i += 1;
        }
        if buf.get(i) != Some(&b'>') {
            return None;
        }
        i += 1;
    } else {
        let mut depth = 0usize;
        while i < buf.len() {
            let b = buf[i];
            if b == b'\\' {
                i += 2;
                continue;
            }
            if ends_destination(char::from(b)) {
                break;
            }
            if b == b'(' {
                depth += 1;
            } else if b == b')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            i += 1;
        }
        if depth > 0 {
            return None;
        }
    }
    let to = i;
    let mut j = i;
    while j < buf.len() && (buf[j] == b' ' || buf[j] == b'\t') {
        j += 1;
    }
    if buf.get(j) == Some(&b'\n') {
        j += 1;
        while j < buf.len() && (buf[j] == b' ' || buf[j] == b'\t') {
            j += 1;
        }
    }
    let close = match buf.get(j) {
        Some(b'"') => Some(b'"'),
        Some(b'\'') => Some(b'\''),
        Some(b'(') => Some(b')'),
        _ => None,
    };
    if let Some(cl) = close.filter(|_| j > to) {
        j += 1;
        while j < buf.len() && buf[j] != cl {
            if buf[j] == b'\\' {
                j += 1;
            } else if buf[j] == b'\n' && has_blank_line_ahead(buf, j) {
                return None;
            }
            j += 1;
        }
        if buf.get(j) != Some(&cl) {
            return None;
        }
        j += 1;
        while j < buf.len() && (buf[j] == b' ' || buf[j] == b'\t') {
            j += 1;
        }
    }
    if buf.get(j) != Some(&b')') || from == to {
        return None;
    }
    Some((from, to, j + 1))
}

/// Every destination in the text of a note, by its place there. This is the
/// one search for links to rewrite, repair or compare; the front matter is
/// text of the properties and holds none.
pub(crate) fn find_destinations(text: &str) -> Vec<DestMatch> {
    let buf = mask_code(&front_blanked(text));
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    // 1. Inline links and images
    for i in 0..buf.len() {
        if buf[i] != b'[' || is_escaped_byte(&buf, i) {
            continue;
        }
        let mut depth = 0usize;
        let mut j = i;
        while j < buf.len() {
            let b = buf[j];
            if b == b'\\' {
                j += 2;
                continue;
            }
            if b == b'\n' && has_blank_line_ahead(&buf, j) {
                break;
            }
            if b == b'[' {
                depth += 1;
            } else if b == b']' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        if buf.get(j) != Some(&b']') || buf.get(j + 1) != Some(&b'(') {
            continue;
        }
        if let Some((from, to, end)) = inline_destination(&buf, j + 2) {
            if seen.insert(from) {
                let image = i > 0 && buf[i - 1] == b'!' && !is_escaped_byte(&buf, i - 1);
                found.push(DestMatch {
                    from,
                    to,
                    kind: DestKind::Inline,
                    inline: Some(InlineSpan { from: if image { i - 1 } else { i }, to: end, label_from: i + 1, label_to: j, image }),
                });
            }
        }
    }

    // 2. Reference definitions `[label]: dest`
    let mut line_start = 0usize;
    while line_start < buf.len() {
        let line_end = buf[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|rel| line_start + rel)
            .unwrap_or(buf.len());
        let mut p = line_start;
        let mut sp = 0usize;
        while p < line_end && buf[p] == b' ' && sp < 3 {
            p += 1;
            sp += 1;
        }
        while p < line_end && buf[p] == b'>' {
            p += 1;
            if p < line_end && (buf[p] == b' ' || buf[p] == b'\t') {
                p += 1;
            }
        }
        while p < line_end && (buf[p] == b' ' || buf[p] == b'\t') {
            p += 1;
        }
        if buf.get(p) == Some(&b'[') && buf.get(p + 1) != Some(&b'^') {
            let mut k = p + 1;
            let mut valid = k < line_end;
            while k < line_end {
                if buf[k] == b'\\' && k + 1 < line_end {
                    k += 2;
                    continue;
                }
                if buf[k] == b']' {
                    break;
                }
                k += 1;
            }
            if valid && k < line_end && buf[k] == b']' && buf.get(k + 1) == Some(&b':') {
                k += 2;
                while k < buf.len() && (buf[k] == b' ' || buf[k] == b'\t') {
                    k += 1;
                }
                if buf.get(k) == Some(&b'\n') {
                    k += 1;
                    while k < buf.len() && matches!(buf[k], b' ' | b'\t' | b'>') {
                        k += 1;
                    }
                }
                if k < buf.len() {
                    let from = k;
                    let to = if buf[k] == b'<' {
                        let mut e = k + 1;
                        while e < buf.len() && buf[e] != b'>' && buf[e] != b'\n' {
                            e += 1;
                        }
                        if buf.get(e) == Some(&b'>') {
                            e + 1
                        } else {
                            valid = false;
                            k
                        }
                    } else {
                        let mut e = k;
                        while e < buf.len() && !ends_destination(char::from(buf[e])) && buf[e] != b'<' {
                            e += 1;
                        }
                        e
                    };
                    if valid && to > from && seen.insert(from) {
                        found.push(DestMatch { from, to, kind: DestKind::Reference, inline: None });
                    }
                }
            }
        }
        line_start = line_end + 1;
    }

    // 3. HTML tags `<a|img|source|video|audio|iframe|embed ... href|src="...">`
    const HTML_TAGS: [&str; 7] = ["a", "img", "source", "video", "audio", "iframe", "embed"];
    let mut i = 0;
    while i < buf.len() {
        if buf[i] != b'<' {
            i += 1;
            continue;
        }
        let mut name_end = i + 1;
        while name_end < buf.len() && buf[name_end].is_ascii_alphabetic() {
            name_end += 1;
        }
        let tag_name = std::str::from_utf8(&buf[i + 1..name_end]).unwrap_or("");
        let next_is_ws_or_close = buf
            .get(name_end)
            .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>');
        if !next_is_ws_or_close
            || !HTML_TAGS.iter().any(|t| t.eq_ignore_ascii_case(tag_name))
        {
            i += 1;
            continue;
        }
        let mut j = name_end;
        let mut quote: Option<u8> = None;
        while j < buf.len() {
            let b = buf[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        if buf.get(j) != Some(&b'>') {
            i += 1;
            continue;
        }
        // Scan attributes inside buf[name_end..j]
        let mut k = name_end;
        while k < j {
            if !buf[k].is_ascii_whitespace() {
                k += 1;
                continue;
            }
            while k < j && buf[k].is_ascii_whitespace() {
                k += 1;
            }
            let attr_start = k;
            while k < j && buf[k].is_ascii_alphabetic() {
                k += 1;
            }
            let attr_name = std::str::from_utf8(&buf[attr_start..k]).unwrap_or("");
            if attr_name.eq_ignore_ascii_case("href") || attr_name.eq_ignore_ascii_case("src") {
                while k < j && buf[k].is_ascii_whitespace() {
                    k += 1;
                }
                if buf.get(k) == Some(&b'=') {
                    k += 1;
                    while k < j && buf[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if let Some(&q @ (b'"' | b'\'')) = buf.get(k) {
                        let val_start = k + 1;
                        if let Some(rel_end) = buf[val_start..j].iter().position(|&b| b == q) {
                            let val_end = val_start + rel_end;
                            if val_end > val_start && seen.insert(val_start) {
                                found.push(DestMatch {
                                    from: val_start,
                                    to: val_end,
                                    kind: DestKind::Html,
                                    inline: None,
                                });
                            }
                            k = val_end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i = j + 1;
    }

    found.sort_by_key(|m| m.from);
    found
}

/// `raw`, a link of the note that was `from`, as it reads after `moves`;
/// `moved_to` is the note's new folder when the note itself moved (callers
/// compare the folders once per note).
#[allow(clippy::too_many_arguments)]
fn rewrite_destination(
    raw: &str,
    kind: DestKind,
    from: &SplitPath,
    old_dir: &SplitPath,
    moved_to: Option<&SplitPath>,
    moves: &[(SplitPath, SplitPath)],
    twins: &CaseTwins,
    anchors: &HashMap<String, &AnchorMove>,
    self_key: &str,
) -> Option<String> {
    let (angle, target, suffix, anchor_at) = parse_destination(raw, kind);
    let link = LinkTarget::found(raw, kind);
    let new_suffix = |key: Option<&str>| -> String {
        let Some(anchor) = key.and_then(|k| anchors.get(k)) else {
            return suffix.to_string();
        };
        let names = |fragment: &String| fragment.to_lowercase() == anchor.from.to_lowercase();
        let Some(at) = anchor_at.filter(|_| link.anchor.as_ref().is_some_and(names)) else {
            return suffix.to_string();
        };
        let enc = encode_segment(
            &anchor.to,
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
    let after = new_suffix((!anchors.is_empty()).then(|| path_key(&join_split(dest_split))).as_deref());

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
    let bytes = raw.as_bytes();
    let eols: Vec<&str> = raw
        .match_indices(['\r', '\n'])
        .filter(|&(i, s)| s == "\r" || i == 0 || bytes[i - 1] != b'\r')
        .map(|(i, s)| if s == "\r" && bytes.get(i + 1) == Some(&b'\n') { "\r\n" } else { s })
        .collect();
    if updated.matches('\n').count() != eols.len() {
        let eol = if eols.is_empty() { eol } else { note_eol(raw) };
        return updated.replace("\r\n", "\n").replace('\r', "\n").replace('\n', eol);
    }
    let mut out = String::with_capacity(updated.len() + eols.len());
    for (line, eol) in updated.split('\n').zip(eols.into_iter().chain([""])) {
        out.push_str(line);
        out.push_str(eol);
    }
    out
}

/// `raw` after `edits`, which gets it with its line ends as `\n` and gives
/// ranges of that text with what replaces them, sorted: each replaces its own
/// bytes and every other byte stays, so a line keeps its line end also in a
/// note that mixes them. None when two of the ranges overlap.
pub(crate) fn edit_lines(raw: &str, edits: impl FnOnce(&str) -> Vec<(usize, usize, String)>) -> Option<String> {
    if !raw.contains('\r') {
        return splice_byte_edits(raw, edits(raw));
    }
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    // Offset in `raw` of each byte of `normalized` (a CRLF's `\n` is its `\r`).
    let bytes = raw.as_bytes();
    let mut at: Vec<usize> = (0..bytes.len()).filter(|&i| !(bytes[i] == b'\n' && i > 0 && bytes[i - 1] == b'\r')).collect();
    at.push(raw.len());
    // A line added where `raw` has no line end of its own (an empty range, or
    // part of one line) ends as the note's lines do.
    let eol = note_eol(raw);
    let edits = edits(&normalized)
        .into_iter()
        .map(|(from, to, new)| (at[from], at[to], restore_line_endings_in(&raw[at[from]..at[to]], &new, eol)))
        .collect();
    splice_byte_edits(raw, edits)
}

/// `edit_lines` for a `change` that gives the whole new text: the ranges are
/// those `diff_text_edits` finds. A change that knows its own ranges gives
/// them to `edit_lines` instead: lines that read alike cannot be told apart
/// afterwards. None when nothing changed.
pub(super) fn change_lines(raw: &str, change: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    if !raw.contains('\r') {
        return change(raw).filter(|updated| updated != raw);
    }
    edit_lines(raw, |text| {
        let updated = change(text).unwrap_or_else(|| text.to_string());
        diff_text_edits(text, &updated).into_iter().map(|e| (e.start, e.end, e.new)).collect()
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
    let anchor_map: HashMap<String, &AnchorMove> =
        anchors.iter().map(|a| (path_key(&a.file), a)).collect();
    let self_key = path_key(file);

    let mut count = 0;
    let text = edit_lines(text, |text| {
        let mut edits = Vec::new();
        for dest in find_destinations(text) {
            let raw = &text[dest.from..dest.to];
            let insert = rewrite_destination(
                raw, dest.kind, &from, &old_dir, moved_to, &parsed_moves, twins, &anchor_map, &self_key,
            );
            if let Some(insert) = insert {
                edits.push((dest.from, dest.to, insert));
            }
        }
        count = edits.len();
        edits
    })?;
    Some(RewriteResult { text, count })
}
