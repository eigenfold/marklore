//! Pure operations on a folder index file's Markdown link list
//! (`_目录.md`, `SUMMARY.md`), ported 1:1 from Electron's `src/index-list.js`
//! and `folderEntry` from `desktop/folder-index.mjs`.
//!
//! Each edit changes only the lines it must (one line for a title/link update,
//! the moved lines for a move) and preserves front matter, headings, prose,
//! comments, code, BOM, each line's own line ending, bullet characters, and
//! tabs or spaces.

use std::collections::HashMap;
use std::path::is_separator;

use pulldown_cmark::{Event, Parser, Tag};

use crate::linktarget::{LinkTarget, Place as LinkPlace};
use crate::properties::{behind_front, front_lines};
use crate::treeops;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexLine {
    pub text: String,
    pub eol: String,
    pub start: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexListEntry {
    pub index: usize,
    pub line: usize,
    pub run: usize,
    pub lead: String,
    pub indent: usize,
    pub content: usize,
    pub marker: String,
    pub gap: String,
    pub label: String,
    pub title: String,
    pub href: String,
    pub name: Option<String>,
    pub label_from: usize,
    pub label_to: usize,
    pub href_from: usize,
    pub href_to: usize,
    pub rest: String,
    pub parent: Option<usize>,
    pub depth: usize,
    pub children: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRun {
    pub index: usize,
    pub entries: Vec<usize>,
    pub roots: Vec<usize>,
    pub first: usize,
    pub last: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexScan {
    pub source: String,
    pub bom: &'static str,
    pub lines: Vec<IndexLine>,
    pub eol: &'static str,
    pub skip: Vec<bool>,
    pub entries: Vec<IndexListEntry>,
    pub runs: Vec<IndexRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Before,
    After,
    Into,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChange {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEdit {
    pub text: String,
    pub change: TextChange,
    pub line: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBlock {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

fn columns(indent: &str) -> usize {
    let mut width = 0usize;
    for c in indent.chars() {
        width = if c == '\t' {
            width + 4 - (width % 4)
        } else {
            width + 1
        };
    }
    width
}

fn is_fence_open(line: &str) -> Option<(char, usize, &str)> {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() && i < 3 && b[i] == b' ' {
        i += 1;
    }
    let ch = *b.get(i)? as char;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = b[i..].iter().take_while(|&&x| x == ch as u8).count();
    (count >= 3).then_some((ch, count, &line[i + count..]))
}

fn is_atx_heading_line(line: &str) -> bool {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() && i < 3 && b[i] == b' ' {
        i += 1;
    }
    let hashes = b[i..].iter().take_while(|&&x| x == b'#').count();
    (1..=6).contains(&hashes) && matches!(b.get(i + hashes), None | Some(b' ' | b'\t'))
}

fn find_html_comment_open(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => {
                i += 2;
            }
            b'`' => {
                let tick_len = b[i..].iter().take_while(|&&x| x == b'`').count();
                let after_open = i + tick_len;
                let mut j = after_open;
                let mut closed = None;
                while j < b.len() {
                    if b[j] == b'`' {
                        let run = b[j..].iter().take_while(|&&x| x == b'`').count();
                        if run == tick_len {
                            closed = Some(j + run);
                            break;
                        }
                        j += run;
                    } else {
                        j += 1;
                    }
                }
                i = closed.unwrap_or(after_open);
            }
            b'<' if b[i..].starts_with(b"<!--") => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// Which `lines` of `text` hold no list entry: front matter, code and comments.
fn index_skips(text: &str, lines: &[&str]) -> Vec<bool> {
    let mut skip = vec![false; lines.len()];
    let mut i = front_lines(text);
    for s in &mut skip[..i] {
        *s = true;
    }
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    while i < lines.len() {
        let line = lines[i];
        if let Some((fch, flen)) = fence {
            skip[i] = true;
            if let Some((ch, len, rest)) = is_fence_open(line) {
                if ch == fch && len >= flen && rest.trim().is_empty() {
                    fence = None;
                }
            }
            i += 1;
            continue;
        }
        if comment {
            skip[i] = true;
            if line.contains("-->") {
                comment = false;
            }
            i += 1;
            continue;
        }
        if let Some((ch, len, _)) = is_fence_open(line) {
            fence = Some((ch, len));
            skip[i] = true;
            i += 1;
            continue;
        }
        if let Some(item) = parse_item(line) {
            let rest = &line[item.total_end..];
            if let Some(at) = find_html_comment_open(rest)
                && !rest[at + 4..].contains("-->")
            {
                comment = true;
            }
        } else if let Some(at) = find_html_comment_open(line)
            && !is_atx_heading_line(line)
        {
            skip[i] = true;
            if !line[at + 4..].contains("-->") {
                comment = true;
            }
        }
        i += 1;
    }
    skip
}

struct ParsedItem {
    lead_end: usize,
    marker_end: usize,
    gap_end: usize,
    label_from: usize,
    label_to: usize,
    href_from: usize,
    href_to: usize,
    total_end: usize,
}

fn parse_item(line: &str) -> Option<ParsedItem> {
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    let lead_end = i;
    if i >= b.len() {
        return None;
    }
    if matches!(b[i], b'-' | b'*' | b'+') {
        i += 1;
    } else if b[i].is_ascii_digit() {
        let mut digits = 0usize;
        while i < b.len() && b[i].is_ascii_digit() && digits < 9 {
            i += 1;
            digits += 1;
        }
        if !matches!(b.get(i), Some(b'.' | b')')) {
            return None;
        }
        i += 1;
    } else {
        return None;
    }
    let marker_end = i;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i == marker_end {
        return None;
    }
    let gap_end = i;
    if b.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    let label_from = i;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        if b[i] == b']' || b[i] == b'\n' {
            break;
        }
        i += 1;
    }
    if b.get(i) != Some(&b']') || b.get(i + 1) != Some(&b'(') {
        return None;
    }
    let label_to = i;
    i += 2;
    let href_from = i;
    if b.get(i) == Some(&b'<') {
        i += 1;
        while i < b.len() && b[i] != b'>' && b[i] != b'\n' {
            i += 1;
        }
        if b.get(i) != Some(&b'>') {
            return None;
        }
        i += 1;
        let mut depth = 0usize;
        while i < b.len() && b[i] != b'\n' {
            if b[i] == b'(' {
                depth += 1;
            } else if b[i] == b')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            i += 1;
        }
    } else {
        let mut depth = 0usize;
        while i < b.len() && b[i] != b'\n' {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if b[i] == b'(' {
                depth += 1;
            } else if b[i] == b')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            i += 1;
        }
    }
    if b.get(i) != Some(&b')') {
        return None;
    }
    let href_to = i;
    let total_end = i + 1;
    Some(ParsedItem {
        lead_end,
        marker_end,
        gap_end,
        label_from,
        label_to,
        href_from,
        href_to,
        total_end,
    })
}

pub fn unescape_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                if matches!(n, '\\' | '[' | ']')
                    || (n == '!' && out.ends_with('<') && chars.as_str().starts_with("--"))
                {
                    out.push(n);
                } else {
                    out.push('\\');
                    out.push(n);
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub fn escape_label(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for (i, c) in title.char_indices() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
        if c == '<' && title[i..].starts_with("<!--") {
            out.push('\\');
        }
    }
    out
}

pub fn href_for(name: &str, folder: bool) -> String {
    treeops::href_for(name, folder)
}

pub fn has_short_extension(name: &str) -> bool {
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    let ext = &name[dot + 1..];
    !ext.is_empty()
        && ext.len() <= 8
        && ext.as_bytes()[0].is_ascii_alphabetic()
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

pub fn is_attachment(name: &str) -> bool {
    has_short_extension(name) && !treeops::is_markdown_path(name)
}

/// The address of an entry `[…](href)` as the Markdown parser gives it
/// ([`LinkTarget::read`]); what it reads no link in is its first word, as for
/// [`LinkTarget::written`].
pub fn link_target(href: &str) -> String {
    Parser::new(&format!("[]({href})"))
        .find_map(|event| match event {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| href.split_whitespace().next().unwrap_or("").to_string())
}

/// Whether the entry `[…](href)` points to a path from the index's folder.
pub fn is_local_href(href: &str) -> bool {
    LinkTarget::written(href).place == LinkPlace::Relative
}

/// The index page an entry names with its folder or without (`sub/_目录.md`,
/// `../b/SUMMARY.md`, `_目录.md`): its file name.
pub fn explicit_folder_index_name(href: &str) -> Option<String> {
    let target = LinkTarget::written(href);
    let name = target.path.rsplit(is_separator).find(|p| !p.is_empty())?;
    (target.place == LinkPlace::Relative && treeops::is_index_name(name)).then(|| name.to_string())
}

/// Whether an entry stands for a folder: it says so (`sub/`), names the index
/// page of one at any depth (`a/b/_目录.md`), or is a child `is_folder` knows.
pub fn folder_entry(href: &str, is_folder: impl Fn(&str) -> bool) -> bool {
    let LinkTarget { place, path, .. } = LinkTarget::written(href);
    if place != LinkPlace::Relative {
        return false;
    }
    path.ends_with(is_separator)
        || explicit_folder_index_name(href).is_some()
            && path.split(is_separator).filter(|p| !p.is_empty() && *p != ".").count() > 1
        || treeops::child_name(href).is_some_and(|name| is_folder(&name))
}

/// The folder a local link on an index page points to, at any depth, as
/// path parts under the page's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkFolder {
    pub parts: Vec<String>,
    /// The link says it is a folder (`a/b/`, `a/b/_目录.md`); otherwise
    /// (`a/b`) only the disk can tell.
    pub explicit: bool,
}

impl LinkFolder {
    /// The folder's name on disk (its last part).
    pub fn name(&self) -> &str {
        self.parts.last().map_or("", String::as_str)
    }

    pub fn rel_path(&self) -> std::path::PathBuf {
        self.parts.iter().collect()
    }
}

/// The folder an index page's local link points to: `sub/`, `a/b/`,
/// `a/b/_目录.md`, `a/b/SUMMARY.md`, or a bare `a/b`. None for a site, an
/// anchor, an absolute path, a way out (`..`), the page's own index, or a
/// note or attachment.
pub fn link_folder(href: &str) -> Option<LinkFolder> {
    let target = LinkTarget::written(href);
    let mut explicit = target.path.ends_with(is_separator);
    let mut parts: Vec<String> = target.parts()?.into_iter().map(str::to_string).collect();
    if parts.last().is_some_and(|p| treeops::is_index_name(p)) {
        parts.pop();
        explicit = true;
    } else if !explicit && parts.last().is_some_and(|p| treeops::is_markdown_path(p) || is_attachment(p)) {
        return None;
    }
    (!parts.is_empty()).then_some(LinkFolder { parts, explicit })
}

pub fn scan_index(text: &str) -> IndexScan {
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let body = &text[bom.len()..];
    let mut lines = Vec::new();
    let mut offset = bom.len();
    let bytes = body.as_bytes();
    let mut line_start = 0usize;
    let mut i = 0usize;
    while i <= bytes.len() {
        if i == bytes.len() {
            let own = &body[line_start..i];
            lines.push(IndexLine {
                text: own.to_string(),
                eol: String::new(),
                start: offset,
            });
            break;
        }
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            let own = &body[line_start..i];
            lines.push(IndexLine {
                text: own.to_string(),
                eol: "\r\n".to_string(),
                start: offset,
            });
            offset += own.len() + 2;
            i += 2;
            line_start = i;
        } else if bytes[i] == b'\n' {
            let own = &body[line_start..i];
            lines.push(IndexLine {
                text: own.to_string(),
                eol: "\n".to_string(),
                start: offset,
            });
            offset += own.len() + 1;
            i += 1;
            line_start = i;
        } else {
            i += 1;
        }
    }

    let line_refs: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    let skip = index_skips(text, &line_refs);
    let mut entries: Vec<IndexListEntry> = Vec::new();
    let mut runs: Vec<IndexRun> = Vec::new();
    let mut current_run: Option<usize> = None;
    let mut stack: Vec<usize> = Vec::new();

    for (k, line) in lines.iter().enumerate() {
        let parsed = if skip[k] { None } else { parse_item(&line.text) };
        let Some(p) = parsed else {
            if current_run.is_some() && !skip[k] && line.text.trim().is_empty() {
                continue;
            }
            current_run = None;
            stack.clear();
            continue;
        };
        let run_ix = match current_run {
            Some(r) => r,
            None => {
                let r = runs.len();
                runs.push(IndexRun {
                    index: r,
                    entries: Vec::new(),
                    roots: Vec::new(),
                    first: k,
                    last: k,
                });
                current_run = Some(r);
                r
            }
        };
        let lead = &line.text[..p.lead_end];
        let marker = &line.text[p.lead_end..p.marker_end];
        let gap = &line.text[p.marker_end..p.gap_end];
        let label = &line.text[p.label_from..p.label_to];
        let href = &line.text[p.href_from..p.href_to];
        let indent = columns(lead);
        let content = indent + marker.len() + columns(gap);
        while let Some(&top) = stack.last() {
            if indent < entries[top].content {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().copied();
        let depth = stack.len();
        let idx = entries.len();
        let entry = IndexListEntry {
            index: idx,
            line: k,
            run: run_ix,
            lead: lead.to_string(),
            indent,
            content,
            marker: marker.to_string(),
            gap: gap.to_string(),
            label: label.to_string(),
            title: unescape_label(label),
            href: href.to_string(),
            name: treeops::child_name(href),
            label_from: p.label_from,
            label_to: p.label_to,
            href_from: p.href_from,
            href_to: p.href_to,
            rest: line.text[p.total_end..].to_string(),
            parent,
            depth,
            children: Vec::new(),
        };
        if let Some(par) = parent {
            entries[par].children.push(idx);
        } else {
            runs[run_ix].roots.push(idx);
        }
        entries.push(entry);
        runs[run_ix].entries.push(idx);
        runs[run_ix].last = k;
        stack.push(idx);
    }

    IndexScan {
        source: text.to_string(),
        bom,
        lines,
        eol: treeops::note_eol(text),
        skip,
        entries,
        runs,
    }
}

/// The names in one folder, to find which of them the name in an entry
/// means: the only place that compares the two.
#[derive(Clone, Debug, Default)]
pub struct FolderNames {
    exact: HashMap<String, usize>,
    /// By lowercase; None where several differ in letter case alone.
    other_case: HashMap<String, Option<usize>>,
}

impl FolderNames {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let (mut exact, mut other_case) = (HashMap::new(), HashMap::new());
        for (i, name) in names.into_iter().enumerate() {
            exact.insert(name.to_string(), i);
            other_case.entry(name.to_lowercase()).and_modify(|one| *one = None).or_insert(Some(i));
        }
        Self { exact, other_case }
    }

    /// Which of the names `name` means: the one spelled so, else the only one
    /// that differs from it in letter case alone.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.exact.get(name).copied().or_else(|| *self.other_case.get(&name.to_lowercase())?)
    }

    /// [`entry_of`] in the index of this folder, never the entry of another of
    /// its files.
    pub fn entry_of(&self, entries: &[IndexListEntry], name: &str) -> Option<usize> {
        let meant = self.find(name);
        entry_of(entries, name).filter(|&i| entries[i].name.as_deref().and_then(|n| self.find(n)) == meant)
    }
}

/// The entry that stands for the file or folder `name`: the first spelled so,
/// else the first in other letter case.
pub fn entry_of(entries: &[IndexListEntry], name: &str) -> Option<usize> {
    let first = |fits: &dyn Fn(&str) -> bool| entries.iter().position(|e| e.name.as_deref().is_some_and(fits));
    let lower = name.to_lowercase();
    first(&|n| n == name).or_else(|| first(&|n| n.to_lowercase() == lower))
}

/// Where the entry `i` of `before` stands in `now`: in the same place of an
/// unchanged list, else the only one with its address, else the only one with
/// its address and title under the same parent. None when neither says for certain.
pub fn same_entry(before: &IndexScan, i: usize, now: &IndexScan) -> Option<usize> {
    let entry = before.entries.get(i)?;
    let unchanged = before.entries.len() == now.entries.len()
        && before
            .entries
            .iter()
            .zip(&now.entries)
            .all(|(a, b)| a.href == b.href && a.title == b.title && a.parent == b.parent);
    if unchanged {
        return Some(i);
    }
    let only = |scan: &IndexScan, fits: &dyn Fn(&IndexListEntry) -> bool| -> Option<usize> {
        let mut fitting = scan.entries.iter().filter(|e| fits(e));
        let found = fitting.next()?.index;
        fitting.next().is_none().then_some(found)
    };
    let address = |e: &IndexListEntry| e.href == entry.href;
    if only(before, &address).is_some()
        && let Some(at) = only(now, &address)
    {
        return Some(at);
    }
    let parent = match entry.parent {
        Some(p) => Some(same_entry(before, p, now)?),
        None => None,
    };
    let alike = |e: &IndexListEntry, under: Option<usize>| address(e) && e.title == entry.title && e.parent == under;
    only(before, &|e| alike(e, entry.parent))?;
    only(now, &|e| alike(e, parent))
}

pub fn last_under(scan: &IndexScan, i: usize) -> usize {
    let entry = &scan.entries[i];
    if let Some(&last) = entry.children.last() {
        last_under(scan, last)
    } else {
        entry.index
    }
}

pub fn pages_under(scan: &IndexScan, i: usize) -> usize {
    scan.entries[i]
        .children
        .iter()
        .map(|&k| 1 + pages_under(scan, k))
        .sum()
}

pub fn line_end(scan: &IndexScan, k: usize) -> usize {
    scan.lines[k].start + scan.lines[k].text.len()
}

fn within(scan: &IndexScan, inner: usize, outer: usize) -> bool {
    let mut at = Some(inner);
    while let Some(cur) = at {
        if cur == outer {
            return true;
        }
        at = scan.entries[cur].parent;
    }
    false
}

pub fn siblings(scan: &IndexScan, i: usize) -> &[usize] {
    let entry = &scan.entries[i];
    match entry.parent {
        Some(p) => &scan.entries[p].children,
        None => &scan.runs[entry.run].roots,
    }
}

fn reindent(text: &str, width: usize, lead: &str) -> String {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut w = 0usize;
    while i < bytes.len() && w < width && (bytes[i] == b' ' || bytes[i] == b'\t') {
        w = if bytes[i] == b'\t' { w + 4 - (w % 4) } else { w + 1 };
        i += 1;
    }
    let extra = w.saturating_sub(w.min(width));
    format!("{lead}{}{}", " ".repeat(extra), &text[i..])
}

fn lead_of(text: &str) -> &str {
    let i = text.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
    &text[..i]
}

fn child_lead(scan: &IndexScan, goal: &IndexListEntry) -> String {
    let nested: Vec<&IndexListEntry> = scan.entries.iter().filter(|e| e.parent.is_some()).collect();
    if goal.lead.contains('\t') || nested.iter().any(|e| e.lead.contains('\t')) {
        let lead = format!("{}\t", goal.lead);
        let pad = goal.content.saturating_sub(columns(&lead));
        return format!("{lead}{}", " ".repeat(pad));
    }
    let step = nested
        .first()
        .and_then(|pair| pair.parent.map(|p| pair.indent.saturating_sub(scan.entries[p].indent)))
        .unwrap_or(0);
    let min_step = goal.content.saturating_sub(goal.indent);
    format!("{}{}", goal.lead, " ".repeat(step.max(min_step)))
}

fn is_ordered(marker: &str) -> bool {
    marker.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

fn marker_like(like: &str, n: usize) -> String {
    if is_ordered(like) {
        let delim = like.chars().last().unwrap_or('.');
        format!("{n}{delim}")
    } else {
        like.to_string()
    }
}

fn number_of(marker: &str) -> usize {
    if is_ordered(marker) {
        let digits: String = marker.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<usize>().unwrap_or(1)
    } else {
        1
    }
}

struct Spot {
    at: usize,
    lead: String,
    marker: String,
    gap: String,
}

fn placement(scan: &IndexScan, goal: &IndexListEntry, place: Place) -> Spot {
    match place {
        Place::Before => Spot {
            at: goal.line,
            lead: goal.lead.clone(),
            marker: marker_like(&goal.marker, number_of(&goal.marker)),
            gap: goal.gap.clone(),
        },
        Place::After => Spot {
            at: scan.entries[last_under(scan, goal.index)].line + 1,
            lead: goal.lead.clone(),
            marker: marker_like(&goal.marker, number_of(&goal.marker) + 1),
            gap: goal.gap.clone(),
        },
        Place::Into => {
            if let Some(&last_child) = goal.children.last() {
                placement(scan, &scan.entries[last_child], Place::After)
            } else {
                Spot {
                    at: goal.line + 1,
                    lead: child_lead(scan, goal),
                    marker: if is_ordered(&goal.marker) {
                        marker_like(&goal.marker, 1)
                    } else {
                        goal.marker.clone()
                    },
                    gap: goal.gap.clone(),
                }
            }
        }
    }
}

#[derive(Clone)]
struct LineBuf {
    text: String,
    eol: String,
}

fn copy_lines(scan: &IndexScan) -> Vec<LineBuf> {
    scan.lines
        .iter()
        .map(|l| LineBuf {
            text: l.text.clone(),
            eol: l.eol.clone(),
        })
        .collect()
}

pub fn difference(a: &str, b: &str) -> Option<TextChange> {
    if a == b {
        return None;
    }
    let mut from = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        from += ca.len_utf8();
    }
    let a_rest = &a[from..];
    let b_rest = &b[from..];
    let mut end = 0usize;
    for (ca, cb) in a_rest.chars().rev().zip(b_rest.chars().rev()) {
        if ca != cb {
            break;
        }
        end += ca.len_utf8();
    }
    let to = a.len() - end;
    let b_to = b.len() - end;
    Some(TextChange {
        from,
        to,
        insert: b[from..b_to].to_string(),
    })
}

fn finish(scan: &IndexScan, mut lines: Vec<LineBuf>, line: Option<usize>) -> Option<IndexEdit> {
    let len = lines.len();
    for line_item in lines.iter_mut().take(len.saturating_sub(1)) {
        if line_item.eol.is_empty() {
            line_item.eol = scan.eol.to_string();
        }
    }
    if let Some(last) = lines.last_mut() {
        last.eol.clear();
    }
    let mut text = String::from(scan.bom);
    for l in &lines {
        text.push_str(&l.text);
        text.push_str(&l.eol);
    }
    let change = difference(&scan.source, &text)?;
    Some(IndexEdit { text, change, line })
}

pub fn move_entry(text: &str, i: usize, target: usize, place: Place) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let from = scan.entries.get(i)?;
    let goal = scan.entries.get(target)?;
    if within(&scan, target, i) {
        return None;
    }
    let spot = placement(&scan, goal, place);
    let start = from.line;
    let end = scan.entries[last_under(&scan, i)].line;
    let mut lines = copy_lines(&scan);
    let mut block: Vec<LineBuf> = lines[start..=end]
        .iter()
        .enumerate()
        .map(|(k, line)| {
            if line.text.trim().is_empty() {
                return line.clone();
            }
            let mut moved = reindent(&line.text, from.indent, &spot.lead);
            if k == 0 && is_ordered(&from.marker) != is_ordered(&spot.marker) {
                let new_marker = marker_like(&spot.marker, number_of(&spot.marker));
                let rest_from = spot.lead.len() + from.marker.len();
                moved = format!("{}{}{}", spot.lead, new_marker, &moved[rest_from..]);
            } else if k == 0 && !is_ordered(&from.marker) && from.marker != spot.marker {
                let rest_from = spot.lead.len() + from.marker.len();
                moved = format!("{}{}{}", spot.lead, spot.marker, &moved[rest_from..]);
            }
            LineBuf {
                text: moved,
                eol: line.eol.clone(),
            }
        })
        .collect();

    if let Some(head) = parse_item(&block[0].text) {
        let head_lead = &block[0].text[..head.lead_end];
        let head_marker = &block[0].text[head.lead_end..head.marker_end];
        let head_gap = &block[0].text[head.marker_end..head.gap_end];
        let content = columns(head_lead) + head_marker.len() + columns(head_gap);
        for (k, blk_line) in block.iter_mut().enumerate().skip(1) {
            let own = &lines[start + k].text;
            if own.trim().is_empty() {
                continue;
            }
            let need = (columns(lead_of(own)) + content).saturating_sub(from.content);
            let lead = lead_of(&blk_line.text).to_string();
            let have = columns(&lead);
            if have < need {
                let rest = &blk_line.text[lead.len()..];
                blk_line.text = format!("{lead}{}{rest}", " ".repeat(need - have));
            }
        }
    }

    let mut at = spot.at;
    let block_len = block.len();
    lines.drain(start..start + block_len);
    if at > start {
        at -= block_len;
    }
    lines.splice(at..at, block);
    finish(&scan, lines, Some(at))
}

pub fn indent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    scan.entries.get(i)?;
    let level = siblings(&scan, i);
    let at = level.iter().position(|&x| x == i)?;
    if at > 0 {
        move_entry(text, i, level[at - 1], Place::Into)
    } else {
        None
    }
}

pub fn outdent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let parent = entry.parent?;
    move_entry(text, i, parent, Place::After)
}

pub fn shift_entry(text: &str, i: usize, step: isize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    scan.entries.get(i)?;
    let level = siblings(&scan, i);
    let pos = level.iter().position(|&x| x == i)? as isize;
    let target_pos = pos + if step < 0 { -1 } else { 1 };
    if target_pos < 0 || (target_pos as usize) >= level.len() {
        return None;
    }
    let other = level[target_pos as usize];
    move_entry(
        text,
        i,
        other,
        if step < 0 { Place::Before } else { Place::After },
    )
}

pub fn insert_entry(
    text: &str,
    title: &str,
    href: &str,
    target: Option<usize>,
    place: Place,
) -> Option<IndexEdit> {
    insert_entry_impl(text, title, href, target, place, None)
}

pub fn insert_entry_in_run(
    text: &str,
    title: &str,
    href: &str,
    run_idx: usize,
) -> Option<IndexEdit> {
    insert_entry_impl(text, title, href, None, Place::After, Some(run_idx))
}

fn insert_entry_impl(
    text: &str,
    title: &str,
    href: &str,
    target: Option<usize>,
    mut place: Place,
    run_idx: Option<usize>,
) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let link = format!("[{}]({})", escape_label(title), href);
    let mut lines = copy_lines(&scan);
    let mut goal = target.and_then(|t| scan.entries.get(t));
    if goal.is_none() {
        let chosen_run = match run_idx {
            Some(ri) => {
                if scan.runs.is_empty() && ri == 0 {
                    None
                } else {
                    Some(scan.runs.get(ri)?)
                }
            }
            None => scan.runs.last(),
        };
        if let Some(run) = chosen_run {
            if let Some(&last_root) = run.roots.last() {
                goal = scan.entries.get(last_root);
                place = Place::After;
            }
        }
    }
    let Some(goal) = goal else {
        if let Some(last) = lines.last() {
            if !last.text.trim().is_empty() {
                lines.push(LineBuf {
                    text: String::new(),
                    eol: String::new(),
                });
                lines.push(LineBuf {
                    text: String::new(),
                    eol: String::new(),
                });
            } else if lines.len() > 1 && !lines[lines.len() - 2].text.trim().is_empty() {
                let pos = lines.len() - 1;
                lines.insert(
                    pos,
                    LineBuf {
                        text: String::new(),
                        eol: String::new(),
                    },
                );
            }
        }
        let at = lines.len().saturating_sub(1);
        lines.insert(
            at,
            LineBuf {
                text: format!("- {link}"),
                eol: String::new(),
            },
        );
        return finish(&scan, lines, Some(at));
    };
    let spot = placement(&scan, goal, place);
    lines.insert(
        spot.at,
        LineBuf {
            text: format!("{}{}{}{}", spot.lead, spot.marker, spot.gap, link),
            eol: String::new(),
        },
    );
    finish(&scan, lines, Some(spot.at))
}

pub fn remove_entry(text: &str, i: usize) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let mut lines = copy_lines(&scan);
    let end = scan.entries[last_under(&scan, i)].line;
    if let Some(&first_child) = entry.children.first() {
        let width = scan.entries[first_child].indent;
        for line in lines.iter_mut().take(end + 1).skip(entry.line + 1) {
            if !line.text.trim().is_empty() {
                line.text = reindent(&line.text, width, &entry.lead);
            }
        }
    }
    lines.remove(entry.line);
    let next = if !entry.children.is_empty() {
        Some(entry.line)
    } else if i > 0 {
        Some(scan.entries[i - 1].line)
    } else {
        None
    };
    finish(&scan, lines, next)
}

pub fn retitle_entry(text: &str, i: usize, title: &str) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let mut clean = String::with_capacity(title.len());
    let mut prev_br = false;
    for ch in title.chars() {
        if ch == '\r' || ch == '\n' {
            if !prev_br {
                clean.push(' ');
                prev_br = true;
            }
        } else {
            prev_br = false;
            clean.push(ch);
        }
    }
    let clean = clean.trim();
    if clean.is_empty() || clean == entry.title {
        return None;
    }
    let mut lines = copy_lines(&scan);
    let own = &lines[entry.line].text;
    lines[entry.line].text = format!(
        "{}{}{}",
        &own[..entry.label_from],
        escape_label(clean),
        &own[entry.label_to..]
    );
    finish(&scan, lines, Some(entry.line))
}

pub fn relink_entry(text: &str, i: usize, href: &str) -> Option<IndexEdit> {
    let scan = scan_index(text);
    let entry = scan.entries.get(i)?;
    let raw = &entry.href;
    let lead_ws = raw.bytes().take_while(|b| b.is_ascii_whitespace()).count();
    let ws = &raw[..lead_ws];
    let after_ws = &raw[lead_ws..];
    let (target_tok, rest) = if let Some(inner) = after_ws.strip_prefix('<') {
        if let Some(gt) = inner.find('>') {
            (&after_ws[..gt + 2], &inner[gt + 1..])
        } else {
            ("", after_ws)
        }
    } else {
        let tok_len = after_ws.bytes().take_while(|b| !b.is_ascii_whitespace()).count();
        (&after_ws[..tok_len], &after_ws[tok_len..])
    };
    // In angle brackets a space may stand as it is; the rest keeps the form
    // the writer of addresses gave it.
    let replacement = if target_tok.starts_with('<') {
        format!("<{}>", href.replace("%20", " "))
    } else {
        href.to_string()
    };
    let mut lines = copy_lines(&scan);
    let own = &lines[entry.line].text;
    lines[entry.line].text = format!(
        "{}{}{}{}{}",
        &own[..entry.href_from],
        ws,
        replacement,
        rest,
        &own[entry.href_to..]
    );
    finish(&scan, lines, Some(entry.line))
}

pub fn comment_blocks(scan: &IndexScan) -> Vec<CommentBlock> {
    let lines = &scan.lines;
    let mut out = Vec::new();
    let mut i = front_lines(&scan.source);
    let mut fence: Option<(char, usize)> = None;
    while i < lines.len() {
        let text = &lines[i].text;
        if let Some((fch, flen)) = fence {
            if let Some((ch, len, rest)) = is_fence_open(text) {
                if ch == fch && len >= flen && rest.trim().is_empty() {
                    fence = None;
                }
            }
            i += 1;
            continue;
        }
        if let Some((ch, len, _)) = is_fence_open(text) {
            fence = Some((ch, len));
            i += 1;
            continue;
        }
        let spaces = text.bytes().take_while(|&b| b == b' ').count();
        if spaces > 3 || !text[spaces..].starts_with("<!--") {
            i += 1;
            continue;
        }
        let open_at = spaces;
        let mut end = i;
        if !text[open_at + 4..].contains("-->") {
            end = i + 1;
            while end < lines.len() && !lines[end].text.contains("-->") {
                end += 1;
            }
            end = end.min(lines.len().saturating_sub(1));
        }
        let from = lines[i].start;
        let to = line_end(scan, end);
        out.push(CommentBlock {
            from,
            to,
            text: scan.source[from..to].to_string(),
        });
        i = end + 1;
    }
    out
}

pub fn note_excerpt(text: &str, title: &str) -> String {
    let body = behind_front(text);
    let mut fence = false;
    let mut comment = false;
    let mut heading: Option<String> = None;

    for raw in body.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw).trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if comment {
            if line.contains("-->") {
                comment = false;
            }
            continue;
        }
        if fence || line.is_empty() {
            continue;
        }
        if line.starts_with("<!--") {
            if !line.contains("-->") {
                comment = true;
            }
            continue;
        }
        if let Some(h) = parse_atx_heading(line) {
            if heading.is_none() {
                heading = Some(h.to_string());
            }
            continue;
        }
        if is_skipped_excerpt_line(line) {
            continue;
        }
        let stripped = strip_quote_and_list_prefix(line);
        let plain = plain_text(stripped);
        if !plain.is_empty() {
            return sentence(&plain);
        }
    }

    if let Some(h) = heading {
        let fallback = plain_text(&h);
        if !fallback.is_empty() && fallback != title.trim() {
            return sentence(&fallback);
        }
    }
    String::new()
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &line[hashes..];
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    Some(after.trim_matches([' ', '\t', '#']))
}

fn is_skipped_excerpt_line(line: &str) -> bool {
    if line.starts_with('|')
        || line.starts_with("![")
        || line.starts_with("$$")
        || line.starts_with("[^")
    {
        return true;
    }
    if line.len() >= 3 && line.bytes().all(|b| matches!(b, b'-' | b'*' | b'_' | b'=')) {
        return true;
    }
    if line.starts_with('<') && line.ends_with('>') {
        let rest = line.strip_prefix("</").unwrap_or(&line[1..]);
        if rest.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()) {
            return true;
        }
    }
    false
}

fn strip_quote_and_list_prefix(mut line: &str) -> &str {
    while let Some(rest) = line.strip_prefix('>') {
        line = rest.strip_prefix([' ', '\t']).unwrap_or(rest);
    }
    let b = line.as_bytes();
    let mut i = 0usize;
    if b.first().is_some_and(|&c| matches!(c, b'-' | b'*' | b'+')) {
        i = 1;
    } else if b.first().is_some_and(u8::is_ascii_digit) {
        while i < b.len() && b[i].is_ascii_digit() && i < 9 {
            i += 1;
        }
        if i > 0 && matches!(b.get(i), Some(b'.' | b')')) {
            i += 1;
        } else {
            return line;
        }
    } else {
        return line;
    }
    let ws = b[i..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
    if ws == 0 {
        return line;
    }
    let mut after = &line[i + ws..];
    if let Some(rest) = after
        .strip_prefix("[ ]")
        .or_else(|| after.strip_prefix("[x]"))
        .or_else(|| after.strip_prefix("[X]"))
    {
        let tws = rest.bytes().take_while(|&c| c == b' ' || c == b'\t').count();
        if tws > 0 {
            after = &rest[tws..];
        }
    }
    after
}

pub fn plain_excerpt_text(text: &str) -> String {
    plain_text(text)
}

const MAX_EXCERPT_INPUT_BYTES: usize = 4096;
const MAX_TEX_INPUT_BYTES: usize = 2048;
const MAX_TEX_DEPTH: usize = 32;

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn plain_text(text: &str) -> String {
    let text = truncate_utf8(text, MAX_EXCERPT_INPUT_BYTES);
    // 1. Protect code spans (`...`) and math spans ($...$ / $$...$$) before
    // stripping Markdown/HTML so math like `$x<y>z$` or `$a*b$` is never mangled.
    let (masked, protected) = extract_protected_spans(text);

    // 2. Strip `![alt](url)`, `[^footnote]`, and unwrap `[label](url)`, `[label][ref]`, and `[[page|label]]` / `[[page]]`
    let mut s = String::with_capacity(masked.len());
    let b = masked.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'!' && b.get(i + 1) == Some(&b'[') {
            if let Some(close_br) = find_byte(b, i + 2, b']') {
                if b.get(close_br + 1) == Some(&b'(') {
                    if let Some(close_pa) = find_byte(b, close_br + 2, b')') {
                        i = close_pa + 1;
                        continue;
                    }
                }
            }
        }
        if b[i] == b'[' && b.get(i + 1) == Some(&b'^') {
            if let Some(close_br) = find_byte_excluding(b, i + 2, b']', b'[') {
                i = close_br + 1;
                continue;
            }
        }
        if b[i] == b'[' && b.get(i + 1) == Some(&b'[') {
            if let Some(end) = masked[i + 2..].find("]]") {
                let inner = &masked[i + 2..i + 2 + end];
                if !inner.contains(['[', ']']) {
                    let shown = inner.split_once('|').map(|(_, lbl)| lbl).unwrap_or(inner);
                    s.push_str(shown);
                    i = i + 2 + end + 2;
                    continue;
                }
            }
        }
        if b[i] == b'[' {
            if let Some(close_br) = find_byte_excluding(b, i + 1, b']', b'[') {
                if b.get(close_br + 1) == Some(&b'(') {
                    if let Some(close_pa) = find_byte(b, close_br + 2, b')') {
                        s.push_str(&masked[i + 1..close_br]);
                        i = close_pa + 1;
                        continue;
                    }
                } else if b.get(close_br + 1) == Some(&b'[') {
                    if let Some(close_ref) = find_byte_excluding(b, close_br + 2, b']', b'[') {
                        s.push_str(&masked[i + 1..close_br]);
                        i = close_ref + 1;
                        continue;
                    }
                }
            }
        }
        let ch = masked[i..].chars().next().unwrap();
        s.push(ch);
        i += ch.len_utf8();
    }

    // 3. Strip real HTML tags/comments and decode common entities
    let s = decode_html_entities(&strip_html_tags(&s));
    // 4. Unwrap paired `***` / `**`, `__`, `~~`, `==` and single `*` / `_` (two passes for nested emphasis)
    let mut s = unwrap_triple_star(&s);
    for _ in 0..2 {
        s = unwrap_double_delims(&s);
        s = unwrap_single_star(&s);
        s = unwrap_single_underscore(&s);
    }
    // 5. Unescape markdown backslash punctuation
    let s = unescape_md(&s);
    // 6. Restore protected code/math spans
    let s = restore_protected_spans(&s, &protected);
    // 7. Collapse whitespace
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

const SENTINEL_START: char = '\u{FDD0}';
const SENTINEL_END: char = '\u{FDD1}';

fn extract_protected_spans(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut protected = Vec::new();
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            if let Some(next_ch) = text[i + 1..].chars().next() {
                if next_ch == '\\' || next_ch == '`' || next_ch == '$' {
                    out.push('\\');
                    out.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                    continue;
                }
            }
        }
        if b[i] == b'`' {
            let ticks = b[i..].iter().take_while(|&&x| x == b'`').count();
            if let Some(close) = find_matching_backticks(text, i + ticks, ticks) {
                let mut inner = &text[i + ticks..close];
                if inner.len() >= 2
                    && inner.starts_with(' ')
                    && inner.ends_with(' ')
                    && inner.bytes().any(|c| c != b' ')
                {
                    inner = &inner[1..inner.len() - 1];
                }
                let idx = protected.len();
                protected.push(inner.to_string());
                out.push(SENTINEL_START);
                out.push_str(&idx.to_string());
                out.push(SENTINEL_END);
                i = close + ticks;
                continue;
            }
            out.push_str(&text[i..i + ticks]);
            i += ticks;
            continue;
        }
        if b[i] == b'$' {
            let dollars = if b.get(i + 1) == Some(&b'$') { 2 } else { 1 };
            if let Some(close) = find_closing_math(text, i + dollars, dollars) {
                let inner = text[i + dollars..close].trim();
                if !inner.is_empty() {
                    let idx = protected.len();
                    protected.push(render_tex_plain(inner));
                    out.push(SENTINEL_START);
                    out.push_str(&idx.to_string());
                    out.push(SENTINEL_END);
                    i = close + dollars;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        if ch == SENTINEL_START || ch == SENTINEL_END {
            let idx = protected.len();
            protected.push(ch.to_string());
            out.push(SENTINEL_START);
            out.push_str(&idx.to_string());
            out.push(SENTINEL_END);
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    (out, protected)
}

fn find_matching_backticks(text: &str, mut pos: usize, ticks: usize) -> Option<usize> {
    let b = text.as_bytes();
    while pos < b.len() {
        if b[pos] == b'`' {
            let count = b[pos..].iter().take_while(|&&x| x == b'`').count();
            if count == ticks {
                return Some(pos);
            }
            pos += count;
        } else {
            pos += 1;
        }
    }
    None
}

fn find_closing_math(text: &str, start: usize, dollars: usize) -> Option<usize> {
    let b = text.as_bytes();
    if dollars == 1 {
        let first = text[start..].chars().next()?;
        if first.is_whitespace() || first == '$' {
            return None;
        }
    }
    let mut i = start;
    while i < b.len() {
        if b[i] == b'\\' {
            if let Some(next_ch) = text[i + 1..].chars().next() {
                i += 1 + next_ch.len_utf8();
                continue;
            }
        }
        if b[i] == b'$' {
            if dollars == 2 {
                if b.get(i + 1) == Some(&b'$') {
                    return Some(i);
                }
            } else {
                let prev_ws = text[start..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
                if !prev_ws && b.get(i + 1) != Some(&b'$') {
                    return Some(i);
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    None
}

fn restore_protected_spans(text: &str, protected: &[String]) -> String {
    if protected.is_empty() || !text.contains(SENTINEL_START) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(SENTINEL_START) {
        out.push_str(&rest[..start]);
        let after = &rest[start + SENTINEL_START.len_utf8()..];
        if let Some(end) = after.find(SENTINEL_END) {
            if let Ok(idx) = after[..end].parse::<usize>() {
                if let Some(val) = protected.get(idx) {
                    out.push_str(val);
                    rest = &after[end + SENTINEL_END.len_utf8()..];
                    continue;
                }
            }
        }
        out.push(SENTINEL_START);
        rest = after;
    }
    out.push_str(rest);
    out
}

fn find_byte(b: &[u8], start: usize, target: u8) -> Option<usize> {
    (start..b.len()).find(|&idx| b[idx] == target)
}

fn find_byte_excluding(b: &[u8], start: usize, target: u8, forbid: u8) -> Option<usize> {
    for idx in start..b.len() {
        if b[idx] == forbid {
            return None;
        }
        if b[idx] == target {
            return Some(idx);
        }
    }
    None
}

fn strip_html_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after = &rest[lt + 1..];
        if let Some(after_comment) = after.strip_prefix("!--") {
            if let Some(end) = after_comment.find("-->") {
                rest = &after_comment[end + 3..];
                continue;
            }
        }
        if let Some(gt) = after.find('>') {
            let tag_body = &after[..gt];
            let name_part = tag_body.strip_prefix('/').unwrap_or(tag_body);
            let is_real_tag = name_part
                .bytes()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && name_part
                    .split_whitespace()
                    .next()
                    .map(|n| n.trim_end_matches('/'))
                    .is_some_and(|n| {
                        !n.is_empty()
                            && n.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':'))
                    })
                && (name_part.len() == name_part.split_whitespace().next().unwrap_or("").len()
                    || name_part
                        .as_bytes()
                        .get(name_part.split_whitespace().next().unwrap_or("").len())
                        .is_some_and(|c| c.is_ascii_whitespace()));
            if is_real_tag {
                rest = &after[gt + 1..];
                continue;
            }
        }
        out.push('<');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&i| i > 0 && i <= 10) {
            let ent = &after[..semi];
            let decoded = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ if ent.starts_with('#') => {
                    let num = &ent[1..];
                    let code = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    code.and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn unwrap_triple_star(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text[i..].starts_with("***")
            && text[i + 3..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '*')
        {
            if let Some(close) = text[i + 3..].find("***") {
                let inner = &text[i + 3..i + 3 + close];
                if !inner.is_empty() && inner.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                    out.push_str(inner);
                    i += 3 + close + 3;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_double_delims(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if i + 2 <= b.len() && matches!(&b[i..i + 2], b"**" | b"__" | b"~~" | b"==") {
            let delim = &text[i..i + 2];
            if text[i + 2..].chars().next().is_some_and(|c| !c.is_whitespace()) {
                if let Some(close) = text[i + 2..].find(delim) {
                    if close > 0 && text[i + 2..i + 2 + close].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                        out.push_str(&text[i + 2..i + 2 + close]);
                        i += 2 + close + 2;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_single_star(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'*' {
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap();
                !(prev.is_ascii_alphanumeric() || prev == '_' || prev == '*')
            };
            if prev_ok && text[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '*') {
                if let Some(close) = text[i + 1..].find('*') {
                    let inner = &text[i + 1..i + 1 + close];
                    if !inner.is_empty() && inner.chars().next_back().is_some_and(|c| !c.is_whitespace()) {
                        out.push_str(inner);
                        i += 1 + close + 1;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unwrap_single_underscore(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'_' {
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap();
                !(prev.is_ascii_alphanumeric() || prev == '_')
            };
            if prev_ok && text[i + 1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '_') {
                if let Some(close) = text[i + 1..].find('_') {
                    let after_close = i + 1 + close + 1;
                    let next_ok = after_close >= text.len() || {
                        let next = text[after_close..].chars().next().unwrap();
                        !(next.is_ascii_alphanumeric() || next == '_')
                    };
                    let inner = &text[i + 1..i + 1 + close];
                    if next_ok
                        && !inner.is_empty()
                        && inner.chars().next_back().is_some_and(|c| !c.is_whitespace())
                    {
                        out.push_str(inner);
                        i = after_close;
                        continue;
                    }
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn tex_superscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰', '1' => '¹', '2' => '²', '3' => '³', '4' => '⁴',
        '5' => '⁵', '6' => '⁶', '7' => '⁷', '8' => '⁸', '9' => '⁹',
        '+' => '⁺', '-' => '⁻', '=' => '⁼', '(' => '⁽', ')' => '⁾',
        'a' => 'ᵃ', 'b' => 'ᵇ', 'c' => 'ᶜ', 'd' => 'ᵈ', 'e' => 'ᵉ',
        'f' => 'ᶠ', 'g' => 'ᵍ', 'h' => 'ʰ', 'i' => 'ⁱ', 'j' => 'ʲ',
        'k' => 'ᵏ', 'l' => 'ˡ', 'm' => 'ᵐ', 'n' => 'ⁿ', 'o' => 'ᵒ',
        'p' => 'ᵖ', 'r' => 'ʳ', 's' => 'ˢ', 't' => 'ᵗ', 'u' => 'ᵘ',
        'v' => 'ᵛ', 'w' => 'ʷ', 'x' => 'ˣ', 'y' => 'ʸ', 'z' => 'ᶻ',
        _ => return None,
    })
}

fn tex_subscript(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀', '1' => '₁', '2' => '₂', '3' => '₃', '4' => '₄',
        '5' => '₅', '6' => '₆', '7' => '₇', '8' => '₈', '9' => '₉',
        '+' => '₊', '-' => '₋', '=' => '₌', '(' => '₍', ')' => '₎',
        'a' => 'ₐ', 'e' => 'ₑ', 'h' => 'ₕ', 'i' => 'ᵢ', 'j' => 'ⱼ',
        'k' => 'ₖ', 'l' => 'ₗ', 'm' => 'ₘ', 'n' => 'ₙ', 'o' => 'ₒ',
        'p' => 'ₚ', 'r' => 'ᵣ', 's' => 'ₛ', 't' => 'ₜ', 'u' => 'ᵤ',
        'v' => 'ᵥ', 'x' => 'ₓ',
        _ => return None,
    })
}

fn tex_symbol(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ",
        "epsilon" | "varepsilon" => "ε", "zeta" => "ζ", "eta" => "η",
        "theta" | "vartheta" => "θ", "iota" => "ι", "kappa" => "κ",
        "lambda" => "λ", "mu" => "μ", "nu" => "ν", "xi" => "ξ",
        "pi" | "varpi" => "π", "rho" | "varrho" => "ρ",
        "sigma" | "varsigma" => "σ", "tau" => "τ", "upsilon" => "υ",
        "phi" | "varphi" => "φ", "chi" => "χ", "psi" => "ψ", "omega" => "ω",
        "Gamma" => "Γ", "Delta" => "Δ", "Theta" => "Θ", "Lambda" => "Λ",
        "Xi" => "Ξ", "Pi" => "Π", "Sigma" => "Σ", "Upsilon" => "Υ",
        "Phi" => "Φ", "Psi" => "Ψ", "Omega" => "Ω",
        "times" => "×", "cdot" => "·", "pm" => "±", "mp" => "∓", "div" => "÷",
        "le" | "leq" => "≤", "ge" | "geq" => "≥", "ne" | "neq" => "≠",
        "approx" => "≈", "equiv" => "≡", "sim" => "∼", "propto" => "∝",
        "infty" => "∞", "to" | "rightarrow" => "→", "leftarrow" => "←",
        "leftrightarrow" => "↔", "Rightarrow" => "⇒", "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔", "mapsto" => "↦",
        "sum" => "∑", "prod" => "∏", "int" => "∫", "partial" => "∂", "nabla" => "∇",
        "in" => "∈", "notin" => "∉", "subset" => "⊂", "subseteq" => "⊆",
        "supset" => "⊃", "supseteq" => "⊇", "cup" => "∪", "cap" => "∩",
        "emptyset" | "varnothing" => "∅", "forall" => "∀", "exists" => "∃",
        "neg" | "lnot" => "¬", "land" => "∧", "lor" => "∨",
        "dots" | "ldots" | "cdots" => "…", "ell" => "ℓ", "Re" => "ℜ", "Im" => "ℑ",
        "quad" | "qquad" => " ",
        "left" | "right" | "big" | "Big" | "bigg" | "Bigg"
        | "bigl" | "bigr" | "Bigl" | "Bigr" | "displaystyle" => "",
        _ => return None,
    })
}

fn take_tex_group(s: &str) -> (&str, &str) {
    let trimmed = s.trim_start();
    if let Some(after) = trimmed.strip_prefix('{') {
        let mut depth = 1usize;
        let mut i = 0usize;
        let mut escaped = false;
        for (idx, ch) in after.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if depth == 0 {
                    return (&after[..idx], &after[idx + 1..]);
                }
            }
            i = idx + ch.len_utf8();
        }
        let _ = i;
        return (after, "");
    }
    if let Some(ch) = trimmed.chars().next() {
        if ch == '\\' {
            let cmd_len = trimmed[1..]
                .bytes()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            if cmd_len > 0 {
                return (&trimmed[..1 + cmd_len], &trimmed[1 + cmd_len..]);
            }
        }
        return (&trimmed[..ch.len_utf8()], &trimmed[ch.len_utf8()..]);
    }
    ("", "")
}

fn render_tex_plain(src: &str) -> String {
    render_tex_plain_depth(truncate_utf8(src, MAX_TEX_INPUT_BYTES), 0)
}

fn render_tex_plain_fallback(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for ch in src.chars() {
        if ch != '{' && ch != '}' {
            out.push(ch);
        }
    }
    out
}

fn render_tex_plain_depth(src: &str, depth: usize) -> String {
    if depth >= MAX_TEX_DEPTH {
        return render_tex_plain_fallback(src);
    }
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while !rest.is_empty() {
        let b = rest.as_bytes();
        if b[0] == b'\\' {
            if let Some(next_ch) = rest[1..].chars().next() {
                if !next_ch.is_ascii_alphabetic() {
                    match next_ch {
                        '{' | '}' | '%' | '$' | '_' | '&' | '#' => out.push(next_ch),
                        '\\' | ',' | ';' | ':' | '!' | ' ' => out.push(' '),
                        _ => out.push(next_ch),
                    }
                    rest = &rest[1 + next_ch.len_utf8()..];
                    continue;
                }
            }
            let cmd_len = rest[1..]
                .bytes()
                .take_while(|c| c.is_ascii_alphabetic())
                .count();
            let cmd = &rest[1..1 + cmd_len];
            rest = &rest[1 + cmd_len..];
            match cmd {
                "frac" | "dfrac" | "tfrac" => {
                    let (num, r1) = take_tex_group(rest);
                    let (den, r2) = take_tex_group(r1);
                    rest = r2;
                    let n = render_tex_plain_depth(num, depth + 1);
                    let d = render_tex_plain_depth(den, depth + 1);
                    out.push_str(&n);
                    out.push('/');
                    out.push_str(&d);
                }
                "sqrt" => {
                    if rest.trim_start().starts_with('[') {
                        if let Some(end) = rest.find(']') {
                            rest = &rest[end + 1..];
                        }
                    }
                    let (arg, r1) = take_tex_group(rest);
                    rest = r1;
                    let inner = render_tex_plain_depth(arg, depth + 1);
                    out.push('√');
                    if inner.chars().count() > 1 {
                        out.push('(');
                        out.push_str(&inner);
                        out.push(')');
                    } else {
                        out.push_str(&inner);
                    }
                }
                "text" | "mathrm" | "mathbf" | "mathit" | "mathcal" | "mathbb" | "mathsf"
                | "mathtt" | "operatorname" | "hat" | "bar" | "vec" | "tilde" | "dot"
                | "overline" | "underline" => {
                    let (arg, r1) = take_tex_group(rest);
                    rest = r1;
                    out.push_str(&render_tex_plain_depth(arg, depth + 1));
                }
                _ => {
                    if let Some(sym) = tex_symbol(cmd) {
                        out.push_str(sym);
                    } else {
                        out.push_str(cmd);
                    }
                }
            }
            continue;
        }
        if b[0] == b'^' || b[0] == b'_' {
            let is_sup = b[0] == b'^';
            let (arg, r1) = take_tex_group(&rest[1..]);
            rest = r1;
            let inner = render_tex_plain_depth(arg, depth + 1);
            for ch in inner.chars() {
                if let Some(mapped) = if is_sup { tex_superscript(ch) } else { tex_subscript(ch) } {
                    out.push(mapped);
                } else {
                    out.push(ch);
                }
            }
            continue;
        }
        if b[0] == b'{' || b[0] == b'}' {
            rest = &rest[1..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

fn unescape_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&n) = chars.peek() {
                if matches!(
                    n,
                    '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.' | '!' | '|' | '~' | '$'
                ) {
                    out.push(n);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

fn sentence(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut end = chars.len();
    for (i, &c) in chars.iter().enumerate() {
        let is_cjk_end = matches!(c, '。' | '！' | '？' | '!' | '?');
        let is_period_end = c == '.'
            && i > 2
            && (i + 1 == chars.len() || chars[i + 1] == ' ');
        if is_cjk_end || is_period_end {
            end = i + 1;
            break;
        }
    }
    let limit = 60usize;
    if end > limit {
        let truncated: String = chars[..limit].iter().collect();
        format!("{}…", truncated.trim_end())
    } else {
        chars[..end].iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_folder_resolves_index_links_at_any_depth() {
        let f = |href: &str| link_folder(href).map(|l| (l.parts.join("/"), l.explicit));
        assert_eq!(f("sub/"), Some(("sub".into(), true)));
        assert_eq!(f("a/b/_目录.md"), Some(("a/b".into(), true)));
        assert_eq!(f("<a/My Part/SUMMARY.md>"), Some(("a/My Part".into(), true)));
        assert_eq!(f("a/My%20Part/_%E7%9B%AE%E5%BD%95.md#top"), Some(("a/My Part".into(), true)));
        assert_eq!(f("./a/b"), Some(("a/b".into(), false)));
        assert_eq!(link_folder("a/b/_目录.md").unwrap().name(), "b");
        for none in ["a/b.md", "a/pic.png", "_目录.md", "../x/", "a/../b/", "/abs/", "https://x.org/a/", "#h", ""] {
            assert_eq!(f(none), None, "{none}");
        }
        // Any depth of explicit index link is a folder entry; a bare child asks the disk.
        assert!(folder_entry("a/b/_目录.md", |_| false));
        assert!(folder_entry("sub/SUMMARY.md", |_| false));
        assert!(!folder_entry("a/b.md", |_| true));
        assert!(folder_entry("sub", |n| n == "sub"));
        for site in ["https://x.org/a/", "https://x.org/SUMMARY.md", "#h", ""] {
            assert!(!folder_entry(site, |_| true), "{site}");
        }
        // A backslash separates folders on Windows only.
        assert_eq!(folder_entry(r"a%5C", |_| false), cfg!(windows));
        assert_eq!(folder_entry(r"a%5CSUMMARY.md", |_| false), cfg!(windows));
        assert_eq!(f(r"a%5Cb%5C"), cfg!(windows).then(|| ("a/b".into(), true)));
    }

    #[test]
    fn the_address_of_an_entry_is_decoded_once() {
        for (written, address) in [
            ("a&amp;b.md", "a&b.md"),
            ("a&amp;amp;b.md", "a&amp;b.md"),
            (r"a\&amp;b.md", "a&amp;b.md"),
            ("<a b.md> \"t\"", "a b.md"),
            ("a%20b.md#top 'x'", "a%20b.md#top"),
            ("https://x.org/?a=1&amp;b=2", "https://x.org/?a=1&b=2"),
            ("My notes.md", "My"),
        ] {
            assert_eq!(link_target(written), address, "{written}");
            assert_eq!(LinkTarget::read(&link_target(written)), LinkTarget::written(written), "{written}");
        }
        assert!(is_local_href("<a b.md>"));
        assert!(is_local_href("a&amp;b.md"));
        assert!(!is_local_href("https&#58;//x.org"));
    }

    #[test]
    fn a_new_address_in_angle_brackets_reads_as_the_file_it_was_written_for() {
        for name in ["a&amp;b.md", "100%.md", "a%20b.md", "a#b.md", "a <b> (1).md", "a b.md"] {
            let href = href_for(name, false);
            for text in ["- [A](<Old name.md> \"tip\")\n", "- [A](old.md)\n"] {
                let edited = relink_entry(text, 0, &href).unwrap().text;
                assert_eq!(scan_index(&edited).entries[0].name.as_deref(), Some(name), "{edited}");
            }
        }
        let angled = "- [A](<Old name.md>)\n";
        assert_eq!(relink_entry(angled, 0, &href_for("a&amp;b.md", false)).unwrap().text, "- [A](<a%26amp;b.md>)\n");
    }

    fn sample_index() -> String {
        [
            "---",
            "title: 课程笔记",
            "- [Not](an-entry.md)",
            "---",
            "# 课程笔记",
            "",
            "Intro text with a [link](Elsewhere.md).",
            "",
            "<!-- - [Commented](Out.md) -->",
            "",
            "- [第一章](第一章.md)",
            "  - [1.1 概念](1.1%20概念.md)",
            "    - [细节](细节.md)",
            "  - [1.2 练习](练习.md)",
            "- [第二章](第二章.md)",
            "",
            "```",
            "- [Code](code.md)",
            "```",
            "",
            "## 附录",
            "",
            "* [附录 A](A.md)",
            "* [附录 B](B.md)",
            "",
        ]
        .join("\n")
    }

    fn applied(text: &str, result: &IndexEdit) -> String {
        let c = &result.change;
        format!("{}{}{}", &text[..c.from], c.insert, &text[c.to..])
    }

    fn line_title(result: &IndexEdit) -> String {
        let line = result.line.unwrap();
        scan_index(&result.text)
            .entries
            .into_iter()
            .find(|e| e.line == line)
            .unwrap()
            .title
    }

    fn at(text: &str, title: &str) -> usize {
        scan_index(text)
            .entries
            .into_iter()
            .find(|e| e.title == title)
            .unwrap()
            .index
    }

    fn nesting(text: &str) -> Vec<(String, usize)> {
        scan_index(text)
            .entries
            .into_iter()
            .map(|e| (e.title, e.depth))
            .collect()
    }

    #[test]
    fn only_list_items_starting_with_a_link_outside_frontmatter_comments_and_code_are_entries() {
        let index = sample_index();
        let scan = scan_index(&index);
        let got: Vec<(&str, usize, Option<&str>)> = scan
            .entries
            .iter()
            .map(|e| (e.title.as_str(), e.depth, e.name.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("第一章", 0, Some("第一章.md")),
                ("1.1 概念", 1, Some("1.1 概念.md")),
                ("细节", 2, Some("细节.md")),
                ("1.2 练习", 1, Some("练习.md")),
                ("第二章", 0, Some("第二章.md")),
                ("附录 A", 0, Some("A.md")),
                ("附录 B", 0, Some("B.md")),
            ]
        );
        assert_eq!(scan.runs.len(), 2);
        assert_eq!(scan.runs[0].roots, vec![0, 4]);
    }

    #[test]
    fn move_takes_sublist_with_it_and_changes_nothing_else() {
        let index = sample_index();
        let result = move_entry(&index, at(&index, "第一章"), at(&index, "第二章"), Place::After).unwrap();
        assert_eq!(applied(&index, &result), result.text);
        assert_eq!(
            result.text,
            index.replace(
                "- [第一章](第一章.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节](细节.md)\n  - [1.2 练习](练习.md)\n- [第二章](第二章.md)\n",
                "- [第二章](第二章.md)\n- [第一章](第一章.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节](细节.md)\n  - [1.2 练习](练习.md)\n",
            )
        );
        assert_eq!(line_title(&result), "第一章");
        assert!(move_entry(&index, at(&index, "第一章"), at(&index, "细节"), Place::Into).is_none());
    }

    #[test]
    fn indent_and_outdent_nest_under_previous_and_come_back() {
        let index = sample_index();
        let indented = indent_entry(&index, at(&index, "第二章")).unwrap();
        assert!(indented.text.contains("\n  - [1.2 练习](练习.md)\n  - [第二章]"));
        let back = outdent_entry(&indented.text, at(&indented.text, "第二章")).unwrap();
        assert_eq!(back.text, index);
        assert!(indent_entry(&index, at(&index, "第一章")).is_none());
        assert!(outdent_entry(&index, at(&index, "第一章")).is_none());
    }

    #[test]
    fn first_sub_item_is_indented_as_index_nests_spaces_or_tabs() {
        let index = sample_index();
        let spaces = indent_entry(&index, at(&index, "附录 B")).unwrap();
        assert!(spaces.text.contains("* [附录 A](A.md)\n  * [附录 B]"));
        let tabbed = "- [A](A.md)\n\t- [A1](A1.md)\n- [B](B.md)\n- [C](C.md)\n";
        let result = indent_entry(tabbed, at(tabbed, "C")).unwrap();
        assert_eq!(result.text, "- [A](A.md)\n\t- [A1](A1.md)\n- [B](B.md)\n\t- [C](C.md)\n");
        let four = "- [A](A.md)\n    - [A1](A1.md)\n- [B](B.md)\n- [C](C.md)\n";
        assert_eq!(
            indent_entry(four, at(four, "C")).unwrap().text,
            "- [A](A.md)\n    - [A1](A1.md)\n- [B](B.md)\n    - [C](C.md)\n"
        );
    }

    #[test]
    fn alt_arrows_swap_with_same_level_neighbour_only() {
        let index = sample_index();
        let up = shift_entry(&index, at(&index, "1.2 练习"), -1).unwrap();
        assert!(up.text.contains("- [第一章](第一章.md)\n  - [1.2 练习](练习.md)\n  - [1.1 概念](1.1%20概念.md)\n    - [细节]"));
        assert!(shift_entry(&index, at(&index, "1.1 概念"), -1).is_none());
        assert!(shift_entry(&index, at(&index, "第二章"), 1).is_none());
    }

    #[test]
    fn crlf_line_endings_and_bom_stay_byte_for_byte() {
        let index = sample_index();
        let crlf = format!("\u{feff}{}", index.replace('\n', "\r\n"));
        let result = move_entry(&crlf, at(&crlf, "附录 B"), at(&crlf, "附录 A"), Place::Before).unwrap();
        assert!(!result.text.starts_with("\u{feff}# "));
        assert!(result.text.starts_with("\u{feff}---\r\n"));
        assert_eq!(
            result.text,
            crlf.replace("* [附录 A](A.md)\r\n* [附录 B](B.md)\r\n", "* [附录 B](B.md)\r\n* [附录 A](A.md)\r\n")
        );
        assert_eq!(applied(&crlf, &result), result.text);
        let back = move_entry(&result.text, at(&result.text, "附录 B"), at(&result.text, "附录 A"), Place::After).unwrap();
        assert_eq!(back.text, crlf);
        let mixed = "- [A](A.md)\r\n- [B](B.md)\n- [C](C.md)\r\n";
        let swapped = shift_entry(mixed, at(mixed, "A"), 1).unwrap();
        assert_eq!(swapped.text, "- [B](B.md)\n- [A](A.md)\r\n- [C](C.md)\r\n");
    }

    #[test]
    fn last_line_without_eol_stays_without_one() {
        let text = "- [A](A.md)\n- [B](B.md)";
        let result = shift_entry(text, at(text, "B"), -1).unwrap();
        assert_eq!(result.text, "- [B](B.md)\n- [A](A.md)");
        assert_eq!(shift_entry(&result.text, 1, -1).unwrap().text, text);
    }

    #[test]
    fn numbered_lists_keep_numbers_and_moved_entry_takes_neighbours_kind() {
        let numbered = "1. [A](A.md)\n2. [B](B.md)\n3. [C](C.md)\n";
        assert_eq!(
            shift_entry(numbered, at(numbered, "C"), -1).unwrap().text,
            "1. [A](A.md)\n3. [C](C.md)\n2. [B](B.md)\n"
        );
        let added = insert_entry(numbered, "D", "D.md", None, Place::After).unwrap();
        assert_eq!(added.text, format!("{numbered}4. [D](D.md)\n"));
        let mixed = "- [A](A.md)\n\n1. [X](X.md)\n";
        let into = move_entry(mixed, at(mixed, "X"), at(mixed, "A"), Place::After).unwrap();
        assert_eq!(into.text, "- [A](A.md)\n- [X](X.md)\n\n");
        let star = "* [A](A.md)\n\n- [X](X.md)\n";
        assert_eq!(
            move_entry(star, at(star, "X"), at(star, "A"), Place::Before).unwrap().text,
            "* [X](X.md)\n* [A](A.md)\n\n"
        );
    }

    #[test]
    fn insert_child_sibling_at_end_or_into_text_without_list() {
        let index = sample_index();
        let child = insert_entry(&index, "细节 [2]", "细节%202.md", Some(at(&index, "细节")), Place::Into).unwrap();
        assert!(child.text.contains("\n    - [细节](细节.md)\n      - [细节 \\[2\\]](细节%202.md)\n"));
        assert_eq!(line_title(&child), "细节 [2]");
        let end = insert_entry(&index, "附录 C", "C.md", None, Place::After).unwrap();
        assert!(end.text.ends_with("* [附录 B](B.md)\n* [附录 C](C.md)\n"));
        assert_eq!(
            insert_entry("# Title\n\nIntro", "A", "A.md", None, Place::After).unwrap().text,
            "# Title\n\nIntro\n\n- [A](A.md)\n"
        );
        assert_eq!(
            insert_entry("# Title\n", "A", "A.md", None, Place::After).unwrap().text,
            "# Title\n\n- [A](A.md)\n"
        );
        assert_eq!(
            insert_entry("", "A", "A.md", None, Place::After).unwrap().text,
            "- [A](A.md)\n"
        );
    }

    #[test]
    fn remove_takes_one_line_and_promotes_children() {
        let index = sample_index();
        let result = remove_entry(&index, at(&index, "第一章")).unwrap();
        assert!(result.text.contains("\n- [1.1 概念](1.1%20概念.md)\n  - [细节](细节.md)\n- [1.2 练习](练习.md)\n- [第二章]"));
        let tabs = "- [A](A.md)\n\t- [A1](A1.md)\n\t\t- [A2](A2.md)\n";
        assert_eq!(remove_entry(tabs, 0).unwrap().text, "- [A1](A1.md)\n\t- [A2](A2.md)\n");
        let leaf = remove_entry(&index, at(&index, "附录 B")).unwrap();
        assert_eq!(leaf.text, index.replace("* [附录 B](B.md)\n", ""));
    }

    #[test]
    fn retitle_changes_link_text_only_and_relink_changes_target_only() {
        let index = sample_index();
        let titled = retitle_entry(&index, at(&index, "第二章"), "第二章 ] 新").unwrap();
        assert_eq!(titled.text, index.replace("- [第二章](第二章.md)", "- [第二章 \\] 新](第二章.md)"));
        assert_eq!(titled.change.insert, " \\] 新");
        assert!(retitle_entry(&index, at(&index, "第二章"), "第二章").is_none());
        assert!(retitle_entry(&index, at(&index, "第二章"), "  ").is_none());
        let angled = "- [A](<Old name.md> \"tip\") and more\n";
        assert_eq!(relink_entry(angled, 0, "New%20name.md").unwrap().text, "- [A](<New name.md> \"tip\") and more\n");
        assert_eq!(relink_entry(&index, at(&index, "附录 A"), "A2.md").unwrap().text, index.replace("(A.md)", "(A2.md)"));
    }

    #[test]
    fn one_change_from_first_to_last_differing_character() {
        assert_eq!(
            difference("abcXdef", "abcYYdef"),
            Some(TextChange { from: 3, to: 4, insert: "YY".to_string() })
        );
        assert!(difference("same", "same").is_none());
    }

    #[test]
    fn excerpt_is_notes_first_sentence_in_plain_text() {
        assert_eq!(
            note_excerpt(
                "---\nonenote_id: 1\n---\n# 第一章\n\n![图](a.png)\n\n本章介绍**基本概念**和[术语](t.md)。后面还有。\n",
                "第一章"
            ),
            "本章介绍基本概念和术语。"
        );
        assert_eq!(note_excerpt("# Only a heading\n", "Other"), "Only a heading");
        assert_eq!(note_excerpt("# Same\n", "Same"), "");
        assert_eq!(note_excerpt("```\ncode\n```\n> Quoted `text` here. And more.\n", ""), "Quoted text here.");
        let long = note_excerpt(&"x".repeat(100), "");
        assert_eq!(long.chars().count(), 61);
        assert!(long.ends_with('…'));
        assert_eq!(note_excerpt("<!--\nhidden\n-->\n- [ ] task item", ""), "task item");
        assert_eq!(note_excerpt("求集合 $\\{1-1/n\\}$ 的上确界。", ""), "求集合 {1-1/n} 的上确界。");
    }

    #[test]
    fn excerpt_strips_raw_markdown_and_renders_inline_math_plainly() {
        assert_eq!(
            note_excerpt("# Section 1.1\n\n**Bold** and $x^2$ math excerpt! Extra.", "Section 1.1"),
            "Bold and x² math excerpt!"
        );
        assert_eq!(
            note_excerpt("计算 $x^{n+1} + a_i$ 与 $\\alpha + \\beta \\le \\frac{1}{2}$。", ""),
            "计算 xⁿ⁺¹ + aᵢ 与 α + β ≤ 1/2。"
        );
        assert_eq!(
            note_excerpt("***重点***与 _斜体_ 以及 `snake_case_name` [^1]。", ""),
            "重点与 斜体 以及 snake_case_name 。"
        );
        assert_eq!(
            note_excerpt("<span>A &amp; B</span> and [ref link][1]!", ""),
            "A & B and ref link!"
        );
        assert_eq!(plain_excerpt_text(" (**draft** $y^3$)"), "(draft y³)");
        assert_eq!(note_excerpt("Compare $x<y>z$.", ""), "Compare x<y>z.");
        assert_eq!(
            note_excerpt("Use `Vec<T>` and $a*b + c*d$.", ""),
            "Use Vec<T> and a*b + c*d."
        );
        assert_eq!(
            plain_excerpt_text("**bold $x<y>z$** and <span>A &amp; B</span>"),
            "bold x<y>z and A & B"
        );
        assert_eq!(
            note_excerpt("Price is \\$5 and \\$10.", ""),
            "Price is $5 and $10."
        );
    }

    #[test]
    fn sub_pages_stay_under_entry_whose_marker_gets_wider() {
        let text = "1. [B](b.md)\n- [A](a.md)\n  - [A1](a1.md)\n";
        assert_eq!(
            nesting(&indent_entry(text, 1).unwrap().text),
            vec![("B".into(), 0), ("A".into(), 1), ("A1".into(), 2)]
        );
        let after = move_entry(text, 1, 0, Place::After).unwrap();
        assert_eq!(
            nesting(&after.text),
            vec![("B".into(), 0), ("A".into(), 0), ("A1".into(), 1)]
        );
        assert_eq!(after.text, "1. [B](b.md)\n2. [A](a.md)\n   - [A1](a1.md)\n");
    }

    #[test]
    fn tab_stepping_past_removed_width_keeps_rest_as_spaces() {
        let text = "- [P](p.md)\n  - [C](c.md)\n\t- [G](g.md)\n";
        assert_eq!(nesting(&remove_entry(text, 0).unwrap().text), vec![("C".into(), 0), ("G".into(), 1)]);
        assert_eq!(
            nesting(&outdent_entry(text, 1).unwrap().text),
            vec![("P".into(), 0), ("C".into(), 0), ("G".into(), 1)]
        );
    }

    #[test]
    fn first_sub_item_in_tab_nested_index_reaches_entry_text() {
        let text = "- [A](a.md)\n\t- [A1](a1.md)\n100. [X](x.md)\n";
        let result = insert_entry(text, "Y", "y.md", Some(2), Place::Into).unwrap();
        assert_eq!(nesting(&result.text).last().unwrap(), &("Y".into(), 1));
    }

    #[test]
    fn link_destinations_in_angle_brackets_with_parens_or_title() {
        let text = [
            "- [Lecture](<Lecture (1).md>)",
            "- [Notes](notes.md \"see (v2)\")",
            "- [Paren](a(b).md)",
            "",
        ]
        .join("\n");
        let got: Vec<(String, Option<String>)> = scan_index(&text)
            .entries
            .into_iter()
            .map(|e| (e.href, e.name))
            .collect();
        assert_eq!(
            got,
            vec![
                ("<Lecture (1).md>".into(), Some("Lecture (1).md".into())),
                ("notes.md \"see (v2)\"".into(), Some("notes.md".into())),
                ("a(b).md".into(), Some("a(b).md".into())),
            ]
        );
        assert_eq!(scan_index("- [A](a.md) (draft)\n").entries[0].rest, " (draft)");
        assert_eq!(
            relink_entry(&text, 0, "Other.md").unwrap().text.lines().next().unwrap(),
            "- [Lecture](<Other.md>)"
        );
        assert_eq!(
            relink_entry(&text, 1, "Other.md").unwrap().text.lines().nth(1).unwrap(),
            "- [Notes](Other.md \"see (v2)\")"
        );
    }

    #[test]
    fn deeply_nested_tex_and_huge_annotations_are_bounded() {
        let deep_sqrt = format!("{}x{}", "\\sqrt{".repeat(5000), "}".repeat(5000));
        let rendered_sqrt = render_tex_plain(&deep_sqrt);
        assert!(rendered_sqrt.starts_with('√'));
        assert!(rendered_sqrt.len() <= MAX_TEX_INPUT_BYTES * 4);

        let deep_frac = format!("{}1{}", "\\frac{1}{".repeat(5000), "}".repeat(5000));
        let rendered_frac = render_tex_plain(&deep_frac);
        assert!(rendered_frac.contains('/'));

        let deep_sup = format!("a{}2{}", "^{".repeat(5000), "}".repeat(5000));
        let rendered_sup = render_tex_plain(&deep_sup);
        assert!(rendered_sup.starts_with('a'));

        let nested_in_math = format!("${}x{}$", "\\sqrt{".repeat(120), "}".repeat(120));
        let ex_nested = plain_excerpt_text(&nested_in_math);
        assert!(ex_nested.starts_with('√'));

        let huge_ann = format!("${deep_sqrt}$ {}", "word ".repeat(40_000));
        let ex_huge = plain_excerpt_text(&huge_ann);
        assert!(!ex_huge.is_empty());
        assert!(ex_huge.len() <= MAX_EXCERPT_INPUT_BYTES);
    }

    #[test]
    fn insert_entry_in_run_preserves_bom_eol_and_targets_exact_run() {
        // 0-run empty note
        let empty = insert_entry_in_run("", "First", "First.md", 0).unwrap();
        assert_eq!(empty.text, "- [First](First.md)\n");

        // 0-run note with BOM + CRLF + prose
        let zero = "\u{feff}# Home\r\n\r\nIntro prose.\r\n";
        let zero_ed = insert_entry_in_run(zero, "Alpha", "Alpha.md", 0).unwrap();
        assert_eq!(
            zero_ed.text,
            "\u{feff}# Home\r\n\r\nIntro prose.\r\n\r\n- [Alpha](Alpha.md)\r\n"
        );
        assert!(insert_entry_in_run(zero, "Alpha", "Alpha.md", 1).is_none());

        // 1-run note with trailing prose, BOM, and CRLF
        let one = "\u{feff}# Guide\r\n\r\n- [A](A.md)\r\n  - [A1](A1.md)\r\n\r\n## Notes\r\n\r\nTail.\r\n";
        let one_ed = insert_entry_in_run(one, "B", "B.md", 0).unwrap();
        assert_eq!(
            one_ed.text,
            "\u{feff}# Guide\r\n\r\n- [A](A.md)\r\n  - [A1](A1.md)\r\n- [B](B.md)\r\n\r\n## Notes\r\n\r\nTail.\r\n"
        );
        assert_eq!(one_ed.line, Some(4));

        // 2-run note with BOM and mixed CRLF/LF
        let two = "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n\n## End\r\n";
        let r0 = insert_entry_in_run(two, "OneB", "oneb.md", 0).unwrap();
        assert_eq!(
            r0.text,
            "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n- [OneB](oneb.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n\n## End\r\n"
        );
        let r1 = insert_entry_in_run(two, "TwoB", "twob.md", 1).unwrap();
        assert_eq!(
            r1.text,
            "\u{feff}# Summary\r\n\r\n## Part 1\r\n\r\n- [One](one.md)\r\n\r\n## Part 2\n\n* [Two](two.md)\n* [TwoB](twob.md)\r\n\n## End\r\n"
        );
        // Pure LF 2-run note stays pure LF byte-for-byte
        let two_lf = "# Summary\n\n## Part 1\n\n- [One](one.md)\n\n## Part 2\n\n- [Two](two.md)\n";
        let r0_lf = insert_entry_in_run(two_lf, "OneB", "oneb.md", 0).unwrap();
        assert_eq!(
            r0_lf.text,
            "# Summary\n\n## Part 1\n\n- [One](one.md)\n- [OneB](oneb.md)\n\n## Part 2\n\n- [Two](two.md)\n"
        );
        // Out-of-bounds run index returns None instead of appending to last run
        assert!(insert_entry_in_run(two, "Nope", "nope.md", 2).is_none());
    }

    #[test]
    fn comment_open_in_label_roundtrips_and_does_not_swallow_following_entries() {
        for raw in ["Notes <!--", r"Notes <\!--", r"Notes \<!--", "a <!--- b", r"a \! b"] {
            let escaped = escape_label(raw);
            assert!(!escaped.contains("<!--"), "{raw} -> {escaped}");
            assert_eq!(unescape_label(&escaped), raw);
        }
        assert_eq!(unescape_label(r"a \! b"), r"a \! b");
        assert_eq!(escape_label("Notes <!--"), r"Notes <\!--");

        let index = [
            "# Notes `<!--`",
            "",
            "Prose with `<!--` inline code and \\<!-- escaped.",
            "",
            "- [Escaped <\\!--](escaped/_目录.md)",
            "- [Literal <!--](literal/_目录.md)",
            "<!-- - [Commented](Out.md) -->",
            "<!--",
            "- [Hidden](Hidden.md)",
            "-->",
            "- [After](After.md)",
            "",
        ]
        .join("\n");
        let scan = scan_index(&index);
        let got: Vec<(&str, Option<&str>)> = scan
            .entries
            .iter()
            .map(|e| (e.title.as_str(), e.href.as_str().into()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Escaped <!--", Some("escaped/_目录.md")),
                ("Literal <!--", Some("literal/_目录.md")),
                ("After", Some("After.md")),
            ]
        );
    }

    #[test]
    fn contents_and_excerpt_leave_front_matter_out_and_rules_in() {
        for (note, _, inner) in crate::properties::front_samples() {
            let scan = scan_index(&note);
            assert_eq!(scan.entries.iter().any(|e| e.title == "In"), inner, "{note:?}");
            assert_eq!(comment_blocks(&scan).len(), usize::from(inner), "{note:?}");
            assert_eq!(note_excerpt(&note, "").contains("Front"), inner, "{note:?}");
        }
    }
}
