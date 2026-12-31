//! Structural edits operate on rows of one reading. A row keeps its original
//! identity through a splice, so a continuation follows its actual list item
//! even when that item has no link.
use super::*;
use crate::codeblock::column_after;

fn indent(cols: usize, tabs: bool) -> String {
    if tabs {
        format!("{}{}", "\t".repeat(cols / 4), " ".repeat(cols % 4))
    } else {
        " ".repeat(cols)
    }
}

fn number(marker: &str) -> Option<usize> {
    marker[..marker.len() - 1].parse().ok()
}

fn numbered(marker: &str, n: usize) -> String {
    match number(marker) {
        Some(_) => format!("{n}{}", &marker[marker.len() - 1..]),
        None => marker.to_owned(),
    }
}

#[derive(Clone)]
struct Head {
    lead: String,
    marker: String,
    gap: String,
    content: usize,
}

impl Head {
    fn of(entry: &IndexListEntry) -> Self {
        Self {
            lead: entry.lead.clone(),
            marker: entry.marker.clone(),
            gap: entry.gap.clone(),
            content: entry.content,
        }
    }

    fn column(&self) -> usize {
        column_after(0, &self.lead)
    }

    fn place(&mut self, lead: String, marker: String, next_indent: Option<usize>) {
        let end = column_after(0, &lead) + marker.len();
        if column_after(end, &self.gap) > end + 4 {
            self.gap = " ".repeat(self.content - self.column() - self.marker.len());
        }
        // A wide sibling may begin several columns to the right. Keep its
        // marker outside this item's continuation column.
        if let Some(next) = next_indent
            && next >= column_after(end, &self.gap)
        {
            self.gap = " ".repeat(next + 1 - end);
        }
        self.lead = lead;
        self.marker = marker;
        self.content = if self.gap.is_empty() { end + 1 } else { column_after(end, &self.gap) };
    }
}

struct Row {
    id: usize,
    owner: Option<usize>,
    entry: Option<usize>,
    head: Option<Head>,
    original_content: usize,
    text: String,
    eol: String,
    paragraph: bool,
    html: bool,
    placed: bool,
}

impl Row {
    fn blank(id: usize) -> Self {
        Self {
            id, owner: None, entry: None, head: None, original_content: 0,
            text: String::new(), eol: String::new(), paragraph: false, html: false, placed: false,
        }
    }

    fn paragraph_owner(&self) -> Option<usize> {
        if self.head.is_some() { Some(self.id) } else { self.owner }
    }
}

fn rows(scan: &IndexScan) -> Vec<Row> {
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut entries = scan.entries.iter().peekable();
    scan.lines.iter().zip(&scan.layout).enumerate().map(|(k, (line, layout))| {
        while stack.last().is_some_and(|&(_, end)| end < k) {
            stack.pop();
        }
        let mut row = Row::blank(k);
        row.owner = stack.last().map(|&(id, _)| id);
        row.paragraph = layout.paragraph;
        row.html = layout.html;
        row.eol = line.eol.clone();
        let mut start = 0;
        if let Some(item) = &layout.item {
            row.original_content = item.content;
            let marker = &line.text[item.marker.clone()];
            if !marker.is_empty() {
                stack.push((row.id, item.end));
                let gap = &line.text[item.marker.end..item.gap_end];
                start = item.gap_end;
                row.head = Some(Head {
                    lead: line.text[..item.marker.start].to_owned(),
                    marker: marker.to_owned(), gap: gap.to_owned(), content: item.content,
                });
            }
        }
        if entries.peek().is_some_and(|e| e.line == k) {
            row.entry = entries.next().map(|e| e.index);
        }
        row.text = line.text[start..].to_owned();
        row
    }).collect()
}

struct Spot {
    at: usize,
    owner: Option<usize>,
    head: Head,
}

fn placement(scan: &IndexScan, goal: &IndexListEntry, place: Place) -> Spot {
    let owner = match place {
        Place::Into => Some(goal.line),
        _ => scan.layout[goal.line].item.as_ref().unwrap().parent,
    };
    let lead = if let Some(k) = owner {
        let parent = scan.layout[k].item.as_ref().unwrap();
        indent(parent.content, scan.lines[k].text[..parent.marker.start].contains('\t'))
    } else {
        goal.lead.clone()
    };
    let last_child = goal.children.iter().rev().map(|&i| &scan.entries[i])
        .find(|e| scan.layout[e.line].item.as_ref().unwrap().parent == Some(goal.line));
    let like = if place == Place::Into { last_child.unwrap_or(goal) } else { goal };
    let mut head = Head::of(like);
    let marker = match place {
        Place::Before => like.marker.clone(),
        Place::Into if last_child.is_none() => numbered(&like.marker, 1),
        _ => numbered(&like.marker, number(&like.marker).unwrap_or_default() + 1),
    };
    head.place(lead, marker, None);
    Spot {
        at: if place == Place::Before { goal.line } else { goal.end_line + 1 },
        owner,
        head,
    }
}

fn append_spot(scan: &IndexScan, lines: &mut Vec<Row>, run: Option<usize>) -> Option<Spot> {
    let chosen = match run {
        Some(0) if scan.runs.is_empty() => None,
        Some(i) => Some(scan.runs.get(i)?),
        None => scan.runs.last(),
    };
    if let Some(run) = chosen {
        let root = &scan.entries[*run.roots.last()?];
        return Some(placement(scan, root, Place::After));
    }
    if !lines.last()?.text.trim().is_empty() {
        lines.push(Row::blank(lines.len()));
    }
    if lines.len() > 1 && !lines[lines.len() - 2].text.trim().is_empty() {
        lines.push(Row::blank(lines.len()));
    }
    let marker = "-";
    let gap = " ";
    Some(Spot {
        at: lines.len() - 1,
        owner: None,
        head: Head { lead: String::new(), marker: marker.into(), gap: gap.into(), content: marker.len() + gap.len() },
    })
}

fn put(lines: &mut Vec<Row>, spot: Spot, mut block: Vec<Row>) -> usize {
    let root = &mut block[0];
    root.owner = spot.owner;
    root.placed = true;
    let head = root.head.as_mut().unwrap();
    let marker = if number(&head.marker).is_some() && number(&spot.head.marker).is_some() {
        head.marker.clone()
    } else {
        spot.head.marker
    };
    head.place(spot.head.lead, marker, None);
    let mut at = spot.at;
    if at > 0 && lines[at - 1].html && lines[at - 1].owner == spot.owner {
        let id = lines.iter().chain(&block).map(|r| r.id).max().unwrap() + 1;
        lines.insert(at, Row::blank(id));
        at += 1;
    }
    lines.splice(at..at, block);
    at
}

/// Only the list prefix moves. In particular tabs inside fenced code retain
/// their bytes, even if the column at which the code starts changes.
fn move_prefix(text: &mut String, old: usize, new: usize) {
    if old == new || text.trim().is_empty() {
        return;
    }
    let mut col = 0;
    let mut end = 0;
    for b in text.bytes() {
        if col >= old || !matches!(b, b' ' | b'\t') {
            break;
        }
        col += if b == b'\t' { 4 - col % 4 } else { 1 };
        end += 1;
    }
    if col >= old {
        let lead = indent(new + (col - old), text[..end].contains('\t'));
        text.replace_range(..end, &lead);
    }
}

fn finish(scan: &IndexScan, mut lines: Vec<Row>, focus: Option<usize>) -> Option<IndexEdit> {
    let mut forward = vec![None; scan.entries.len()];
    let mut after_len = 0;
    let mut out = String::from(scan.bom);
    let mut positions: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut next = HashMap::new();
    let mut siblings = HashMap::new();
    for (k, row) in lines.iter().enumerate().rev() {
        if row.head.is_none() && !row.text.trim().is_empty() {
            siblings.remove(&row.owner);
        }
        if let Some(head) = &row.head
            && let Some((indent, placed)) = siblings.insert(row.owner, (head.column(), row.placed))
            && !placed
        {
            next.insert(k, indent);
        }
    }
    let mut previous = None;
    let mut paragraph = None;
    let mut last_sibling = HashMap::new();
    let len = lines.len();
    for (k, row) in lines.iter_mut().enumerate() {
        let parent = match row.owner {
            Some(p) => Some(*positions.get(&p)?),
            None => None,
        };
        let joined = row.placed || previous.is_some_and(|id: usize| id.checked_add(1) != Some(row.id));
        let para_owner = row.paragraph_owner();
        if let Some(head) = &mut row.head {
            if row.entry.is_some() {
                if let Some(slot) = row.entry.and_then(|i| forward.get_mut(i)) {
                    *slot = Some(after_len);
                }
                after_len += 1;
            }
            let old = row.original_content;
            let mut lead = head.lead.clone();
            if !row.placed && let Some((before, now)) = parent && before != now {
                lead = indent(now + (head.column() - before), lead.contains('\t'));
            }
            if joined && last_sibling.get(&row.owner).is_some_and(|&c| column_after(0, &lead) >= c) {
                lead = indent(parent.map_or(0, |(_, now)| now), lead.contains('\t'));
            }
            let mut marker = head.marker.clone();
            if joined && paragraph == Some(row.owner) && number(&marker).is_some_and(|n| n != 1) {
                let width = marker.len() - 1;
                marker.replace_range(..width, &format!("{:0width$}", 1));
            }
            if row.placed || lead != head.lead || marker != head.marker {
                let next_column = next.get(&k).map(|&col| match parent {
                    Some((before, now)) => now + (col - before),
                    None => col,
                });
                head.place(lead, marker, next_column);
            }
            positions.insert(row.id, (old, head.content));
            last_sibling.insert(row.owner, head.content);
            out.push_str(&head.lead);
            out.push_str(&head.marker);
            out.push_str(&head.gap);
        } else {
            if let Some((old, now)) = parent {
                move_prefix(&mut row.text, old, now);
            }
            if !row.text.trim().is_empty() {
                last_sibling.remove(&row.owner);
            }
        }
        paragraph = row.paragraph.then_some(para_owner);
        previous = Some(row.id);
        treeops::append_fragment(&mut out, &row.text);
        let eol = if row.eol.is_empty() && k + 1 < len { scan.eol } else { &row.eol };
        treeops::append_fragment(&mut out, eol);
    }
    let change = difference(&scan.source, &out)?;
    let entry_map = EntryMap { forward, after_len };
    Some(IndexEdit { text: out, change, line: focus, entry_map })
}

/// Marks the lines owned by moving entries in the subtree rooted at `root`
/// (each moving entry's heading line and its continuations, never lines inside
/// an entry that stays behind). Blank lines that only separate staying children
/// remain unmarked. Own Markdown blocks between staying children move with all
/// their inner blank lines.
fn mark_subtree_lines(
    scan: &IndexScan,
    root: usize,
    moving: impl Fn(usize) -> bool,
    marked: &mut [bool],
) {
    let last = last_under(scan, root);
    for item in &scan.entries[root..=last] {
        if !moving(item.index) {
            continue;
        }
        marked[item.line] = true;
        let mut saw_kept = false;
        for (range, child) in scan.body_ranges(item.index) {
            let kept = child.is_some_and(|c| !moving(c));
            let between = saw_kept && kept;
            if !between {
                for k in range {
                    marked[k] = true;
                }
            } else if let Some((first_own, last_own)) = scan.own_block_span(&range) {
                let has_after_blank = last_own + 1 < range.end;
                let take_from = if has_after_blank { range.start } else { first_own };
                for k in take_from..=last_own {
                    marked[k] = true;
                }
            }
            if kept {
                saw_kept = true;
            }
        }
    }
}

impl IndexScan {
    fn own_block_span(&self, range: &Range<usize>) -> Option<(usize, usize)> {
        let mut span: Option<(usize, usize)> = None;
        for blk in &self.blocks {
            let s = blk.start.max(range.start);
            let e = blk.end.min(range.end);
            if s < e {
                span = Some(match span {
                    Some((lo, hi)) => (lo.min(s), hi.max(e - 1)),
                    None => (s, e - 1),
                });
            }
        }
        span
    }

    /// Continuations in source order, each before the indicated child (or
    /// after the last child). These are exactly the lines removed with the
    /// title. Blank separators between promoted children stay on the page.
    pub fn body_ranges(&self, i: usize) -> impl Iterator<Item = (Range<usize>, Option<usize>)> + '_ {
        let entry = &self.entries[i];
        let mut at = entry.line + 1;
        entry.children.iter().copied().map(Some).chain(std::iter::once(None)).map(move |child| {
            let end = child.map_or(entry.end_line + 1, |k| self.entries[k].line);
            let range = at..end;
            if let Some(k) = child {
                at = self.entries[k].end_line + 1;
            }
            (range, child)
        })
    }

    pub fn move_to(&self, i: usize, target: usize, place: Place) -> Option<IndexEdit> {
        let _ = self.entries.get(i)?;
        let goal = self.entries.get(target)?;
        if within(self, target, i) {
            return None;
        }
        let mut spot = placement(self, goal, place);
        let mut moving = vec![false; self.lines.len()];
        mark_subtree_lines(self, i, |_| true, &mut moving);
        let mut block = Vec::new();
        let mut kept = Vec::new();
        let mut removed_before = 0usize;
        for row in rows(self) {
            if moving[row.id] {
                if row.id < spot.at {
                    removed_before += 1;
                }
                block.push(row);
            } else {
                kept.push(row);
            }
        }
        spot.at -= removed_before;
        let at = put(&mut kept, spot, block);
        // A move keeps the page's final newline convention, even when the
        // former last line is now in the middle.
        if !self.source.ends_with(['\r', '\n']) {
            kept.last_mut()?.eol.clear();
        }
        finish(self, kept, Some(at))
    }

    pub fn insert_at(&self, title: &str, href: &str, target: Option<usize>, place: Place, run: Option<usize>) -> Option<IndexEdit> {
        let mut lines = rows(self);
        let spot = match target {
            Some(i) => placement(self, self.entries.get(i)?, place),
            None => append_spot(self, &mut lines, run)?,
        };
        let mut row = Row::blank(lines.len());
        row.entry = Some(self.entries.len());
        row.text = format!("[{}]({href})", escape_label(title));
        row.original_content = spot.head.content;
        row.head = Some(spot.head.clone());
        row.paragraph = true;
        let at = put(&mut lines, spot, vec![row]);
        finish(self, lines, Some(at))
    }

    pub fn remove_at(&self, i: usize) -> Option<IndexEdit> {
        let entry = self.entries.get(i)?;
        let parent = self.layout[entry.line].item.as_ref()?.parent;
        let mut lines = rows(self);
        let mut removed = vec![false; lines.len()];
        mark_subtree_lines(self, i, |k| k == i, &mut removed);
        for (range, child) in self.body_ranges(i) {
            for k in range {
                if !removed[k] {
                    lines[k].owner = parent;
                }
            }
            if let Some(child) = child {
                let row = &mut lines[self.entries[child].line];
                row.owner = parent;
                row.placed = true;
                let head = row.head.as_mut()?;
                head.place(entry.lead.clone(), head.marker.clone(), None);
            }
        }
        lines.retain(|row| !removed[row.id]);
        let focus = entry.children.first().map(|_| entry.line)
            .or_else(|| i.checked_sub(1).map(|p| self.entries[p].line));
        finish(self, lines, focus)
    }

    pub fn indent(&self, i: usize) -> Option<IndexEdit> {
        self.entries.get(i)?;
        self.move_to(i, beside(siblings(self, i), i, true)?, Place::Into)
    }

    pub fn shift(&self, i: usize, step: isize) -> Option<IndexEdit> {
        self.entries.get(i)?;
        let other = beside(siblings(self, i), i, step < 0)?;
        self.move_to(i, other, if step < 0 { Place::Before } else { Place::After })
    }

    pub fn outdent(&self, i: usize) -> Option<IndexEdit> {
        self.move_to(i, self.entries.get(i)?.parent?, Place::After)
    }
}

pub fn move_entry(text: &str, i: usize, target: usize, place: Place) -> Option<IndexEdit> {
    scan_index(text).move_to(i, target, place)
}

pub fn indent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    scan_index(text).indent(i)
}

pub fn outdent_entry(text: &str, i: usize) -> Option<IndexEdit> {
    scan_index(text).outdent(i)
}

pub fn shift_entry(text: &str, i: usize, step: isize) -> Option<IndexEdit> {
    scan_index(text).shift(i, step)
}

pub fn insert_entry(text: &str, title: &str, href: &str, target: Option<usize>, place: Place) -> Option<IndexEdit> {
    scan_index(text).insert_at(title, href, target, place, None)
}

pub fn insert_entry_in_run(text: &str, title: &str, href: &str, run_idx: usize) -> Option<IndexEdit> {
    scan_index(text).insert_at(title, href, None, Place::After, Some(run_idx))
}

pub fn remove_entry(text: &str, i: usize) -> Option<IndexEdit> {
    scan_index(text).remove_at(i)
}

/// Split the original rows once. An entry left in the source (including
/// a child the user chose not to move) brings its own body with it.
pub(crate) fn transfer_entry(
    source: &IndexScan,
    dest: &IndexScan,
    root: usize,
    source_names: &FolderNames,
    moving_files: &HashMap<usize, &str>,
    dest_names: &FolderNames,
    destinations: &[DestMatch],
    rewrite: impl Fn(&str, DestKind) -> Option<String>,
) -> Option<(String, String)> {
    if source_names.is_unreadable() || dest_names.is_unreadable() {
        return None;
    }
    let entry = &source.entries[root];
    let mut target = rows(dest);
    let spot = append_spot(dest, &mut target, None)?;
    let base = target.len();
    let mut from = rows(source);
    let last = last_under(source, root);
    let dest_listed = dest_names.listed_ids(&dest.entries);
    let mut move_entry = vec![false; source.entries.len()];
    let mut accepted = HashSet::new();
    for item in &source.entries[root..=last] {
        let moving = match item.name.as_deref() {
            Some(name) => source_names
                .find(name)
                .and_then(|src_id| moving_files.get(&src_id).copied().map(|file| (src_id, file)))
                .is_some_and(|(src_id, file)| {
                    dest_names.find(file).is_none_or(|id| !dest_listed.contains(&id))
                        && accepted.insert(src_id)
                }),
            None => move_entry[item.parent?],
        };
        if item.index == root && !moving {
            return None;
        }
        move_entry[item.index] = moving;
    }
    let mut take = vec![false; from.len()];
    mark_subtree_lines(source, root, |k| move_entry[k], &mut take);
    // Resolve relative images and other destinations at their original
    // offsets, before any change of indentation or line endings.
    for d in destinations.iter().rev() {
        let k = source.lines.partition_point(|l| l.start <= d.from) - 1;
        if take[k] && let Some(value) = rewrite(&source.source[d.from..d.to], d.kind) {
            let row = &mut from[k];
            let start = source.lines[k].start + row.head.as_ref()
                .map_or(0, |h| h.lead.len() + h.marker.len() + h.gap.len());
            row.text.get(d.from - start..d.to - start)?;
            row.text.replace_range(d.from - start..d.to - start, &value);
        }
    }
    let mut block = Vec::new();
    let mut kept = Vec::new();
    for mut row in from {
        let moving = take[row.id];
        let old_owner = row.owner;
        while let Some(p) = row.owner && take[p] != moving {
            row.owner = source.layout[p].item.as_ref()?.parent;
        }
        if row.owner != old_owner && row.id != entry.line && let Some(head) = &mut row.head {
            let lead = match row.owner {
                Some(k) => indent(source.layout[k].item.as_ref()?.content, head.lead.contains('\t')),
                None => String::new(),
            };
            head.place(lead, head.marker.clone(), None);
            row.placed = true;
        }
        if moving {
            row.id += base;
            row.owner = row.owner.map(|p| p + base);
            row.entry = row.entry.map(|i| i + dest.entries.len());
            row.eol = dest.eol.to_owned();
            block.push(row);
        } else {
            kept.push(row);
        }
    }
    while block.len() > 1 && block.last().is_some_and(|r| r.head.is_none() && r.text.trim().is_empty()) {
        block.pop();
    }
    put(&mut target, spot, block);
    if !dest.runs.is_empty() && !dest.source.ends_with(['\n', '\r']) {
        target.last_mut()?.eol.clear();
    }
    Some((finish(source, kept, None)?.text, finish(dest, target, None)?.text))
}
