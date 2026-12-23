use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::backlinks::has_uri_scheme;
use crate::i18n::t;
use crate::library;
use super::*;

// ---- Folder index (`desktop/folder-index.mjs`) ----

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

pub fn find_index_name<'a>(names: &[&'a str]) -> Option<&'a str> {
    for wanted in INDEX_NAMES {
        if let Some(hit) = names.iter().find(|n| n.eq_ignore_ascii_case(wanted)) {
            return Some(hit);
        }
    }
    None
}

pub fn find_index_file(folder: &Path) -> Option<PathBuf> {
    find_index_with(folder, |path| path)
}

/// The index found as `find_index_file` finds it, selected through the handle
/// `SelectedIndex::open` checks it with: the look at its name only picks it.
pub(super) fn find_index_for_rewrite(folder: &Path) -> Option<SelectedIndex> {
    find_index_with(folder, SelectedIndex::open)
}

pub(super) fn find_index_with<T>(folder: &Path, mut select: impl FnMut(PathBuf) -> T) -> Option<T> {
    let mut check = |path: PathBuf| {
        let meta = fs::symlink_metadata(&path).ok()?;
        (meta.is_file() && !library::link(&meta)).then(|| select(path))
    };
    // The usual name, which comes first anyway, without listing the folder.
    if let Some(index) = check(folder.join(INDEX_NAMES[0])) {
        return Some(index);
    }
    let entries = fs::read_dir(folder).ok()?;
    let mut found: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && is_index_name(name)
        {
            found.push(name.to_string());
        }
    }
    for wanted in INDEX_NAMES {
        for name in &found {
            if name.eq_ignore_ascii_case(wanted)
                && let Some(index) = check(folder.join(name))
            {
                return Some(index);
            }
        }
    }
    None
}

pub(super) fn columns(indent: &str) -> usize {
    let mut width = 0;
    for c in indent.chars() {
        width = if c == '\t' { width + 4 - (width % 4) } else { width + 1 };
    }
    width
}

#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub line: usize,
    pub indent: usize,
    pub lead: String,
    pub content: usize,
    pub marker: String,
    pub text: String,
    pub href: String,
    pub parent: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ParsedIndex {
    pub bom: &'static str,
    pub eol: &'static str,
    pub lines: Vec<String>,
    pub entries: Vec<IndexEntry>,
}

pub(super) fn parse_index_item(line: &str) -> Option<(String, String, String, String, String)> {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    let lead = line[..i].to_string();
    let marker_start = i;
    if i >= b.len() {
        return None;
    }
    if matches!(b[i], b'-' | b'*' | b'+') {
        i += 1;
    } else if b[i].is_ascii_digit() {
        let mut digits = 0;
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
    let marker = line[marker_start..i].to_string();
    let space_start = i;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i == space_start {
        return None;
    }
    let space = line[space_start..i].to_string();
    if b.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    let text_start = i;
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
    let text = line[text_start..i].to_string();
    i += 2;
    let href_start = i;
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
    let href = line[href_start..i].to_string();
    Some((lead, marker, space, text, href))
}

pub fn parse_index(text: &str) -> ParsedIndex {
    let bom = if text.starts_with('\u{feff}') { "\u{feff}" } else { "" };
    let body = &text[bom.len()..];
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<String> = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    let line_refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let skip = crate::index_list::index_skips(&line_refs);
    let mut entries: Vec<IndexEntry> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let parsed = if skip[at] { None } else { parse_index_item(line) };
        let Some((lead, marker, space, link_text, href)) = parsed else {
            if skip[at] || !line.trim().is_empty() {
                stack.clear();
            }
            continue;
        };
        let indent = columns(&lead);
        let content = indent + marker.len() + columns(&space);
        while let Some(&top) = stack.last() {
            if indent < entries[top].content {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().copied();
        entries.push(IndexEntry {
            line: at,
            indent,
            lead,
            content,
            marker,
            text: link_text,
            href,
            parent,
        });
        stack.push(entries.len() - 1);
    }
    ParsedIndex { bom, eol, lines, entries }
}

pub fn percent_decode(s: &str) -> Option<String> {
    crate::backlinks::percent_decode(s).ok()
}

pub fn child_name(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let mut target = if let Some(rest) = trimmed.strip_prefix('<') {
        rest.split('>').next()?
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    if let Some(cut) = target.find(['#', '?']) {
        target = &target[..cut];
    }
    if target.is_empty() || has_uri_scheme(target) || target.starts_with(['/', '\\']) {
        return None;
    }
    let decoded = percent_decode(target)?;
    if decoded.is_empty() || decoded.starts_with(['/', '\\']) || has_uri_scheme(&decoded) {
        return None;
    }
    let parts: Vec<&str> = decoded
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.contains(&"..") {
        return None;
    }
    if parts.len() == 1 {
        Some(parts[0].to_string())
    } else if parts.len() == 2 && is_index_name(parts[1]) {
        Some(parts[0].to_string())
    } else {
        None
    }
}

pub(super) fn entry_of(parsed: &ParsedIndex, name: &str) -> Option<usize> {
    let lower = name.to_lowercase();
    parsed
        .entries
        .iter()
        .position(|e| child_name(&e.href).is_some_and(|c| c.to_lowercase() == lower))
}

pub(super) fn last_line(parsed: &ParsedIndex, i: usize) -> usize {
    let mut end = parsed.entries[i].line;
    for k in (i + 1)..parsed.entries.len() {
        let mut up = parsed.entries[k].parent;
        while let Some(u) = up {
            if u == i {
                break;
            }
            up = parsed.entries[u].parent;
        }
        if up != Some(i) {
            break;
        }
        end = parsed.entries[k].line;
    }
    end
}

pub fn href_for(name: &str, folder: bool) -> String {
    let mut out = String::with_capacity(name.len() + 1);
    for c in name.chars() {
        if c.is_whitespace() || matches!(c, '%' | '(' | ')' | '<' | '>' | '[' | ']' | '#' | '?') {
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

pub(super) fn escape_index_title(title: &str) -> String {
    crate::index_list::escape_label(title)
}

pub(super) fn unescape_index_title(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub fn title_for(name: &str, folder: bool) -> &str {
    if folder {
        return name;
    }
    for ext in [".md", ".markdown", ".txt"] {
        let end = name.len().saturating_sub(ext.len());
        if end > 0 && name.get(end..).is_some_and(|tail| tail.eq_ignore_ascii_case(ext)) {
            return &name[..end];
        }
    }
    name
}

pub(super) fn marker_beside(entry: &IndexEntry, step: usize) -> String {
    let m = &entry.marker;
    if let Some(last) = m.bytes().last() {
        if (last == b'.' || last == b')') && m[..m.len() - 1].bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = m[..m.len() - 1].parse::<usize>() {
                return format!("{}{}", num + step, last as char);
            }
        }
    }
    m.clone()
}

pub(super) fn new_index_entry_line(marker: &str, name: &str, folder: bool, title: Option<&str>) -> String {
    let label = match title {
        Some(t) => escape_index_title(t),
        None => escape_index_title(title_for(name, folder)),
    };
    format!("{marker} [{label}]({})", href_for(name, folder))
}

pub(super) fn reindent(block: &[String], from: usize, lead: &str) -> Vec<String> {
    block
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                return line.clone();
            }
            let mut i = 0;
            let mut width = 0;
            let bytes = line.as_bytes();
            while i < bytes.len() && width < from && (bytes[i] == b' ' || bytes[i] == b'\t') {
                width = if bytes[i] == b'\t' {
                    width + 4 - (width % 4)
                } else {
                    width + 1
                };
                i += 1;
            }
            let extra = " ".repeat(width.saturating_sub(from));
            format!("{lead}{extra}{}", &line[i..])
        })
        .collect()
}

pub(super) fn finish_index(parsed: &ParsedIndex, out: &[String], orig: &str) -> Option<String> {
    let result = format!("{}{}", parsed.bom, out.join(parsed.eol));
    (result != orig).then_some(result)
}

pub(super) fn move_block_in_index(
    orig: &str,
    parsed: &ParsedIndex,
    from: Option<usize>,
    to: usize,
    place: &str,
    line: Option<String>,
) -> Option<String> {
    let (block, from_indent, start): (Vec<String>, usize, Option<usize>) = match from {
        Some(f) => {
            if f == to {
                return None;
            }
            let mut up = parsed.entries[to].parent;
            while let Some(u) = up {
                if u == f {
                    return None;
                }
                up = parsed.entries[u].parent;
            }
            let s = parsed.entries[f].line;
            let e = last_line(parsed, f);
            (parsed.lines[s..=e].to_vec(), parsed.entries[f].indent, Some(s))
        }
        None => (vec![line?], 0, None),
    };
    let goal = &parsed.entries[to];
    let lead = if place == "into" {
        if let Some(child) = parsed.entries.iter().find(|e| e.parent == Some(to)) {
            child.lead.clone()
        } else {
            let tabbed = goal.lead.contains('\t')
                || parsed
                    .entries
                    .iter()
                    .any(|e| e.parent.is_some() && e.lead.contains('\t'));
            if tabbed {
                let with_tab = format!("{}\t", goal.lead);
                let pad = goal.content.saturating_sub(columns(&with_tab));
                format!("{with_tab}{}", " ".repeat(pad))
            } else {
                " ".repeat(goal.content)
            }
        }
    } else {
        goal.lead.clone()
    };

    let moved = reindent(&block, from_indent, &lead);
    let mut at = if place == "before" {
        goal.line
    } else {
        last_line(parsed, to) + 1
    };
    let mut out = parsed.lines.clone();
    if let Some(s) = start {
        out.drain(s..s + block.len());
        if at > s {
            at -= block.len();
        }
    }
    out.splice(at..at, moved);
    finish_index(parsed, &out, orig)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropPlace {
    Before,
    After,
    Into,
}

impl DropPlace {
    fn name(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
            Self::Into => "into",
        }
    }
}

pub(super) fn child_marker(parsed: &ParsedIndex, parent: usize) -> String {
    if let Some(last) = parsed.entries.iter().rfind(|e| e.parent == Some(parent)) {
        return marker_beside(last, 1);
    }
    let marker = &parsed.entries[parent].marker;
    let digits = marker.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 { format!("1{}", &marker[digits..]) } else { marker.clone() }
}

#[derive(Clone, Debug)]
pub enum IndexEdit {
    Drop { target: String, place: DropPlace },
    Shift { up: bool },
    Indent,
    Outdent,
}

pub(super) fn folder_entry(entry: &IndexEntry, is_folder: &impl Fn(&str) -> bool) -> bool {
    let raw = entry.href.trim().trim_matches(['<', '>']);
    let target = raw.split(|c: char| c.is_whitespace() || c == '#' || c == '?').next().unwrap_or("");
    let parts: Vec<_> = target.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    target.ends_with(['/', '\\'])
        || matches!(parts.as_slice(), [_, index] if is_index_name(&percent_decode(index).unwrap_or_else(|| (*index).into())))
        || child_name(&entry.href).is_some_and(|name| is_folder(&name))
}

/// Reorder an entry block or insert an unlisted entry, just as the tree's
/// `editIndex` does. Moving a block also moves its child pages and markers.
pub(super) fn edit_index_text(
    text: &str,
    name: &str,
    edit: &IndexEdit,
    is_folder: impl Fn(&str) -> bool,
) -> Option<String> {
    let parsed = parse_index(text);
    let from = entry_of(&parsed, name);
    let (to, place) = match edit {
        IndexEdit::Drop { target, place } => {
            let to = entry_of(&parsed, target)?;
            if *place == DropPlace::Into && (is_folder(name) || is_folder(target)) {
                return None;
            }
            (to, *place)
        }
        IndexEdit::Outdent => (parsed.entries[from?].parent?, DropPlace::After),
        IndexEdit::Indent | IndexEdit::Shift { .. } => {
            let from = from?;
            let down = matches!(edit, IndexEdit::Shift { up: false });
            let parent = parsed.entries[from].parent;
            let mut siblings = parsed.entries.iter().enumerate().filter(|(_, e)| e.parent == parent);
            let (to, _) = if down {
                siblings.find(|(i, _)| *i > from)?
            } else {
                siblings.rfind(|(i, _)| *i < from)?
            };
            let place = if matches!(edit, IndexEdit::Indent) {
                if folder_entry(&parsed.entries[from], &is_folder)
                    || folder_entry(&parsed.entries[to], &is_folder)
                {
                    return None;
                }
                DropPlace::Into
            } else if down {
                DropPlace::After
            } else {
                DropPlace::Before
            };
            (to, place)
        }
    };
    let new_line = from.is_none().then(|| {
        let marker = match place {
            DropPlace::Into => child_marker(&parsed, to),
            DropPlace::Before => marker_beside(&parsed.entries[to], 0),
            DropPlace::After => marker_beside(&parsed.entries[to], 1),
        };
        new_index_entry_line(&marker, name, is_folder(name), None)
    });
    move_block_in_index(text, &parsed, from, to, place.name(), new_line)
}

pub fn insert_entry(
    text: &str,
    name: &str,
    folder: bool,
    title: Option<&str>,
    under: Option<&str>,
) -> Option<String> {
    let parsed = parse_index(text);
    if entry_of(&parsed, name).is_some() {
        return None;
    }
    if let Some(u) = under {
        let to = entry_of(&parsed, u)?;
        let marker = child_marker(&parsed, to);
        let line = new_index_entry_line(&marker, name, folder, title);
        return move_block_in_index(text, &parsed, None, to, "into", Some(line));
    }

    let tops: Vec<usize> = (0..parsed.entries.len())
        .filter(|&k| parsed.entries[k].parent.is_none())
        .collect();
    if let Some(&last) = tops.last() {
        let marker = marker_beside(&parsed.entries[last], 1);
        let line = new_index_entry_line(&marker, name, folder, title);
        return move_block_in_index(text, &parsed, None, last, "after", Some(line));
    }
    let mut out = parsed.lines.clone();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(new_index_entry_line("-", name, folder, title));
    out.push(String::new());
    finish_index(&parsed, &out, text)
}

pub(super) fn remove_entry_at_index(text: &str, i: usize, subtree: bool) -> Option<String> {
    let parsed = parse_index(text);
    if i >= parsed.entries.len() {
        return None;
    }
    let start = parsed.entries[i].line;
    let end = last_line(&parsed, i);
    let mut out = parsed.lines.clone();
    if subtree || end == start {
        out.drain(start..=end);
    } else {
        let child = parsed.entries.iter().find(|e| e.parent == Some(i))?;
        let rest = reindent(&out[start + 1..=end], child.indent, &parsed.entries[i].lead);
        out.splice(start..=end, rest);
    }
    finish_index(&parsed, &out, text)
}

pub fn remove_entry(text: &str, name: &str, subtree: bool) -> Option<String> {
    let parsed = parse_index(text);
    let i = entry_of(&parsed, name)?;
    remove_entry_at_index(text, i, subtree)
}

pub fn remove_entries_to(text: &str, index_file: &str, target: &str) -> Option<String> {
    let want = path_key(target);
    let lines: Vec<usize> = parse_index(text)
        .entries
        .iter()
        .filter(|entry| {
            resolve_index_link_target(&entry.href, index_file)
                .is_some_and(|to| path_key(&to) == want)
        })
        .map(|entry| entry.line)
        .collect();
    let mut out = text.to_string();
    for line in lines.into_iter().rev() {
        let parsed = parse_index(&out);
        if let Some(i) = parsed.entries.iter().position(|e| e.line == line) {
            if let Some(next) = remove_entry_at_index(&out, i, false) {
                out = next;
            }
        }
    }
    (out != text).then_some(out)
}

pub fn retitle_entry_line(text: &str, line_num: usize, title: &str) -> Option<String> {
    if title.trim().is_empty() {
        return None;
    }
    let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped = escape_index_title(collapsed.trim());
    let scan = crate::index_list::scan_index(text);
    let entry = scan.entries.iter().find(|e| e.line == line_num)?;
    let line_start = scan.lines.get(entry.line)?.start;
    let from = line_start + entry.label_from;
    let to = line_start + entry.label_to;
    let next = format!("{}{}{}", &text[..from], escaped, &text[to..]);
    (next != text).then_some(next)
}

/// `text` with the `(from, to, insert)` edits, sorted by `from`, applied;
/// None when two of them overlap.
pub(crate) fn splice_byte_edits(text: &str, edits: Vec<(usize, usize, String)>) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for (from, to, insert) in edits {
        out.push_str(text.get(at..from)?);
        out.push_str(&insert);
        at = to;
    }
    out.push_str(&text[at..]);
    Some(out)
}

/// Destinations outside the links that list the folder's children. A second
/// link on an entry line is still a reference.
pub(super) fn index_references(text: &str) -> Vec<&str> {
    let scan = crate::index_list::scan_index(text);
    let labels: HashSet<usize> = scan.entries.iter()
        .filter(|entry| entry.name.is_some())
        .map(|entry| scan.lines[entry.line].start + entry.label_from)
        .collect();
    find_destinations(text).into_iter()
        .filter(|d| d.inline.as_ref().is_none_or(|span| !labels.contains(&span.label_from)))
        .map(|d| &text[d.from..d.to])
        .collect()
}

pub fn rename_in_index(text: &str, from: &str, to: &str, title: Option<&str>) -> Option<String> {
    rename_in_index_inner(text, from, to, None, title)
}

pub(super) fn rename_in_index_for_kind(
    text: &str,
    from: &str,
    to: &str,
    directory: bool,
    title: Option<&str>,
) -> Option<String> {
    rename_in_index_inner(text, from, to, Some(directory), title)
}

fn rename_in_index_inner(
    text: &str,
    from: &str,
    to: &str,
    directory: Option<bool>,
    title: Option<&str>,
) -> Option<String> {
    let custom_title = title
        .filter(|s| !s.trim().is_empty())
        .map(|t| escape_index_title(t.split_whitespace().collect::<Vec<_>>().join(" ").trim()));

    let mut next = if from == to {
        text.to_string()
    } else {
        let folder = "/index-folder";
        let file = format!("{folder}/_index.md");
        let moves = vec![(format!("{folder}/{from}"), format!("{folder}/{to}"))];
        rewrite_links(text, &file, &file, &moves, &[]).text
    };

    let lower_to = to.to_lowercase();
    let scan = crate::index_list::scan_index(&next);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for entry in &scan.entries {
        if child_name(&entry.href).is_none_or(|c| c.to_lowercase() != lower_to) {
            continue;
        }
        let Some(line_start) = scan.lines.get(entry.line).map(|l| l.start) else {
            continue;
        };
        let is_folder = directory
            .unwrap_or_else(|| crate::index_list::folder_entry(&entry.href, |_| false));
        let old_title = escape_index_title(title_for(from, is_folder));
        let new_title = escape_index_title(title_for(to, is_folder));
        let replacement = match &custom_title {
            Some(wanted) if entry.label != *wanted => wanted.clone(),
            None if entry.label == old_title && new_title != old_title => new_title,
            _ => continue,
        };
        edits.push((line_start + entry.label_from, line_start + entry.label_to, replacement));
    }
    next = splice_byte_edits(&next, edits)?;
    (next != text).then_some(next)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtreeItem {
    pub name: String,
    pub title: String,
    pub parent: Option<String>,
}

pub fn subtree_of(text: &str, name: &str) -> Vec<SubtreeItem> {
    let parsed = parse_index(text);
    let Some(i) = entry_of(&parsed, name) else {
        return Vec::new();
    };
    let end = last_line(&parsed, i);
    let mut out = Vec::new();
    let mut name_of: HashMap<usize, String> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for k in i..parsed.entries.len() {
        let entry = &parsed.entries[k];
        if entry.line > end {
            break;
        }
        let Some(child) = child_name(&entry.href) else {
            continue;
        };
        if !seen.insert(child.to_lowercase()) {
            continue;
        }
        let mut up = entry.parent;
        while let Some(u) = up {
            if name_of.contains_key(&u) {
                break;
            }
            up = parsed.entries[u].parent;
        }
        let parent = if k == i {
            None
        } else {
            up.and_then(|u| name_of.get(&u).cloned())
        };
        name_of.insert(k, child.clone());
        out.push(SubtreeItem {
            name: child,
            title: unescape_index_title(&entry.text),
            parent,
        });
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
        lines.push(format!("- [{}]({href})", escape_index_title(shown.unwrap_or_else(|| title_for(&child.name, child.folder)))));
    }
    lines.push(String::new());
    lines.join("\n")
}
