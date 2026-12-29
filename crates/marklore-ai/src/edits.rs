//! Exact-text edits and the ranges used to review them. Offsets are UTF-8
//! byte offsets into the source or result, as in the gate's document core.

use std::{borrow::Cow, ops::Range, sync::LazyLock};

use regex::Regex;

pub const MAX_EDITS: usize = 50;

pub fn unix(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// A note's text prepared once for locating and applying exact-text AI edits,
/// keeping its leading UTF-8 BOM and each untouched line's original line ending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedNote {
    bom: bool,
    body: String,
    text: String,
    /// Maps each byte offset `0..=text.len()` in `text` to its byte offset in
    /// `body`. Empty when `body` has no `\r` (identity mapping).
    raw_offsets: Vec<usize>,
    crlf: bool,
}

impl PreparedNote {
    pub fn new(raw: &str) -> Self {
        let (bom, body) = match raw.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, raw),
        };
        let crlf = body.contains("\r\n");
        if !body.contains('\r') {
            return Self {
                bom,
                body: body.to_owned(),
                text: body.to_owned(),
                raw_offsets: Vec::new(),
                crlf,
            };
        }
        let bytes = body.as_bytes();
        let mut text = String::with_capacity(body.len());
        let mut raw_offsets = Vec::with_capacity(body.len() + 1);
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' {
                raw_offsets.push(i);
                text.push('\n');
                i += if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            } else {
                let ch = body[i..].chars().next().unwrap();
                let len = ch.len_utf8();
                for k in 0..len {
                    raw_offsets.push(i + k);
                }
                text.push(ch);
                i += len;
            }
        }
        raw_offsets.push(body.len());
        Self { bom, body: body.to_owned(), text, raw_offsets, crlf }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn locate(&self, edits: &[Edit]) -> Result<Vec<Change>, EditError> {
        locate(&self.text, edits)
    }

    /// Locates the edits listed in `waiting` (indices into `edits`), returning
    /// `(changes, proposal_indexes)` in note order or `(err, proposal_index)`.
    pub fn locate_waiting(
        &self,
        edits: &[Edit],
        waiting: &[usize],
    ) -> Result<(Vec<Change>, Vec<usize>), (EditError, usize)> {
        let pending: Vec<Edit> = waiting.iter().map(|&ix| edits[ix].clone()).collect();
        match locate(&self.text, &pending) {
            Ok(changes) => {
                let indexes = changes.iter().map(|c| waiting[c.edit]).collect();
                Ok((changes, indexes))
            }
            Err(err) => {
                let proposal_ix = waiting.get(err.edit).copied().unwrap_or(err.edit);
                Err((err, proposal_ix))
            }
        }
    }

    pub fn apply_unix(&self, changes: &[Change]) -> String {
        apply(&self.text, changes)
    }

    /// Applies sorted, non-overlapping `changes` back onto the original raw text,
    /// keeping the leading BOM and every untouched line's original line ending.
    pub fn apply_raw(&self, changes: &[Change]) -> String {
        let mut out = String::with_capacity(self.body.len() + usize::from(self.bom) * 3);
        if self.bom {
            out.push('\u{feff}');
        }
        if changes.is_empty() {
            out.push_str(&self.body);
            return out;
        }
        let fallback = if self.crlf { "\r\n" } else { "\n" };
        let mut at = 0;
        for change in changes {
            let start = self.raw_offset(change.range.start);
            let end = self.raw_offset(change.range.end);
            out.push_str(&self.body[at..start]);
            out.push_str(&restore_eol(&self.body[start..end], &change.insert, fallback));
            at = end;
        }
        out.push_str(&self.body[at..]);
        out
    }

    fn raw_offset(&self, at: usize) -> usize {
        if self.raw_offsets.is_empty() {
            at
        } else {
            self.raw_offsets[at]
        }
    }
}

fn restore_eol(raw_span: &str, updated: &str, fallback: &str) -> String {
    if !updated.contains('\n') {
        return updated.to_owned();
    }
    let bytes = raw_span.as_bytes();
    let eols: Vec<&str> = raw_span
        .match_indices(['\r', '\n'])
        .filter(|&(i, s)| s == "\r" || i == 0 || bytes[i - 1] != b'\r')
        .map(|(i, s)| if s == "\r" && bytes.get(i + 1) == Some(&b'\n') { "\r\n" } else { s })
        .collect();
    if updated.matches('\n').count() != eols.len() {
        let eol = if eols.is_empty() {
            fallback
        } else if raw_span.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        return updated.replace('\n', eol);
    }
    let mut out = String::with_capacity(updated.len() + eols.len());
    for (line, eol) in updated.split('\n').zip(eols.into_iter().chain([""])) {
        out.push_str(line);
        out.push_str(eol);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old_text: String,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub range: Range<usize>,
    pub insert: String,
    pub edit: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Empty,
    Unchanged,
    Missing,
    Ambiguous(usize),
    Overlap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditError {
    pub edit: usize,
    pub reason: Reason,
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.reason {
            Reason::Empty => "its old_text is empty".into(),
            Reason::Unchanged => "its new_text is the same as its old_text".into(),
            Reason::Missing => "its old_text is not in the note (read_note gives the current text; copy it exactly)".into(),
            Reason::Ambiguous(count) => format!("its old_text occurs {count} times; include more of the text around it so it occurs once"),
            Reason::Overlap => "it overlaps another edit; join the two into one".into(),
        };
        write!(f, "Edit {}: {reason}. Nothing was proposed.", self.edit + 1)
    }
}

impl std::error::Error for EditError {}

pub fn locate(text: &str, edits: &[Edit]) -> Result<Vec<Change>, EditError> {
    let mut changes = Vec::with_capacity(edits.len());
    for (edit, item) in edits.iter().enumerate() {
        let old = unix(&item.old_text);
        let insert = unix(&item.new_text);
        let fail = |reason| EditError { edit, reason };
        if old.is_empty() {
            return Err(fail(Reason::Empty));
        }
        if old == insert {
            return Err(fail(Reason::Unchanged));
        }
        let Some(from) = text.find(old.as_ref()) else {
            return Err(fail(Reason::Missing));
        };
        // Start the next search one character later, so overlaps count too.
        let step = old.chars().next().unwrap().len_utf8();
        let mut count = 1;
        let mut rest = &text[from + step..];
        while let Some(at) = rest.find(old.as_ref()) {
            count += 1;
            rest = &rest[at + step..];
        }
        if count > 1 {
            return Err(fail(Reason::Ambiguous(count)));
        }
        changes.push(Change {
            range: from..from + old.len(),
            insert: insert.into_owned(),
            edit,
        });
    }
    changes.sort_by_key(|change| change.range.start);
    for pair in changes.windows(2) {
        if pair[1].range.start < pair[0].range.end {
            return Err(EditError {
                edit: pair[1].edit,
                reason: Reason::Overlap,
            });
        }
    }
    Ok(changes)
}

pub fn apply(text: &str, changes: &[Change]) -> String {
    let mut out = String::new();
    let mut at = 0;
    for change in changes {
        out.push_str(&text[at..change.range.start]);
        out.push_str(&change.insert);
        at = change.range.end;
    }
    out.push_str(&text[at..]);
    out
}

fn shared(a: &str, b: &str, whole_words: bool) -> (usize, usize) {
    let mut head = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    while whole_words
        && head > 0
        && letter(a[..head].chars().next_back())
        && (letter(a[head..].chars().next()) || letter(b[head..].chars().next()))
    {
        head -= a[..head].chars().next_back().unwrap().len_utf8();
    }
    let mut tail = a[head..]
        .chars()
        .rev()
        .zip(b[head..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    while whole_words
        && tail > 0
        && letter(a[a.len() - tail..].chars().next())
        && (letter(a[head..a.len() - tail].chars().next_back())
            || letter(b[head..b.len() - tail].chars().next_back()))
    {
        tail -= a[a.len() - tail..].chars().next().unwrap().len_utf8();
    }
    (head, tail)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

fn ranges(text: &str, changes: &[Change], whole_words: bool) -> Vec<Piece> {
    let mut shift = 0isize;
    changes
        .iter()
        .map(|change| {
            let old = &text[change.range.clone()];
            let (head, tail) = shared(old, &change.insert, whole_words);
            let start = change.range.start.checked_add_signed(shift).unwrap();
            shift += change.insert.len() as isize - old.len() as isize;
            Piece {
                old: change.range.start + head..change.range.end - tail,
                new: start + head..start + change.insert.len() - tail,
            }
        })
        .collect()
}

pub fn changed_ranges(text: &str, changes: &[Change]) -> Vec<Piece> {
    ranges(text, changes, false)
}

const LETTERS: &str = r"[\p{L}\p{N}_&&[^\p{sc=Han}\p{sc=Hiragana}\p{sc=Katakana}\p{sc=Hangul}]]";
static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(LETTERS).unwrap());
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\s+|{LETTERS}+|(?s:.)")).unwrap());

fn letter(c: Option<char>) -> bool {
    c.is_some_and(|c| LETTER.is_match(c.encode_utf8(&mut [0; 4])))
}

pub fn words(text: &str) -> Vec<&str> {
    WORD.find_iter(text).map(|word| word.as_str()).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Same,
    Remove,
    Add,
}

// Myers' shortest edit script, using the same tie break as Electron.
fn sequence<T: PartialEq + Copy>(a: &[T], b: &[T]) -> Vec<(Op, T)> {
    let max = (a.len() + b.len()) as isize;
    let mut trace = Vec::new();
    let mut previous = vec![0];
    for d in 0..=max {
        let mut diagonal = Vec::with_capacity(d as usize + 1);
        for k in (-d..=d).step_by(2) {
            let (mut x, _) = previous_step(&previous, d, k);
            let mut y = x as isize - k;
            while x < a.len() && y < b.len() as isize && a[x] == b[y as usize] {
                x += 1;
                y += 1;
            }
            if x >= a.len() && y >= b.len() as isize {
                return backtrack(&trace, a, b);
            }
            diagonal.push(x);
        }
        previous.clone_from(&diagonal);
        trace.push(diagonal);
    }
    unreachable!("a finite edit script exists")
}

fn previous_step(diagonal: &[usize], depth: isize, k: isize) -> (usize, bool) {
    if depth == 0 {
        return (0, true);
    }
    let right = ((k + depth) / 2) as usize;
    let add = k == -depth || (k != depth && diagonal[right - 1] < diagonal[right]);
    if add {
        (diagonal[right], true)
    } else {
        (diagonal[right - 1] + 1, false)
    }
}

fn backtrack<T: Copy>(trace: &[Vec<usize>], a: &[T], b: &[T]) -> Vec<(Op, T)> {
    let mut out = Vec::new();
    let (mut x, mut y) = (a.len(), b.len());
    for (d, diagonal) in trace.iter().enumerate().rev() {
        let depth = d as isize + 1;
        let k = x as isize - y as isize;
        let (from, add) = previous_step(diagonal, depth, k);
        while x > from {
            x -= 1;
            y -= 1;
            out.push((Op::Same, a[x]));
        }
        if add {
            y -= 1;
            out.push((Op::Add, b[y]));
        } else {
            x -= 1;
            out.push((Op::Remove, a[x]));
        }
    }
    out.extend(a[..x].iter().rev().map(|&item| (Op::Same, item)));
    out.reverse();
    out
}

/// The words of `a` and `b` in order, each `'='` (in both), `'-'` (only in
/// `a`) or `'+'` (only in `b`): Electron's `diffSequence(words(a), words(b))`.
pub fn word_diff<'a>(a: &'a str, b: &'a str) -> Vec<(char, &'a str)> {
    sequence(&words(a), &words(b))
        .into_iter()
        .map(|(op, word)| {
            let kind = match op {
                Op::Same => '=',
                Op::Remove => '-',
                Op::Add => '+',
            };
            (kind, word)
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub span: Piece,
    pub pieces: Vec<Piece>,
}

pub fn revisions(before: &str, changes: &[Change]) -> Vec<Revision> {
    ranges(before, changes, true)
        .into_iter()
        .zip(changes)
        .map(|(span, change)| {
            let old_start = span.old.start - change.range.start;
            let old = &before[span.old.clone()];
            let new = &change.insert[old_start..old_start + span.new.len()];
            let pieces = word_pieces(old, new, &span);
            Revision { span, pieces }
        })
        .collect()
}

fn word_pieces(old: &str, new: &str, span: &Piece) -> Vec<Piece> {
    if old.is_empty() || new.is_empty() {
        return vec![span.clone()];
    }
    let (a, b) = (words(old), words(new));
    if a.len() + b.len() > 1200 {
        return vec![span.clone()];
    }
    let (mut x, mut y) = (span.old.start, span.new.start);
    let mut pieces = Vec::new();
    let mut current: Option<Piece> = None;
    let mut gap = false;
    for (op, word) in sequence(&a, &b) {
        match op {
            Op::Same => {
                if current.is_some() && !gap && word.trim().is_empty() {
                    gap = true;
                } else if let Some(piece) = current.take() {
                    pieces.push(piece);
                    gap = false;
                }
                x += word.len();
                y += word.len();
            }
            Op::Remove | Op::Add => {
                let piece = current.get_or_insert(Piece {
                    old: x..x,
                    new: y..y,
                });
                gap = false;
                if op == Op::Remove {
                    x += word.len();
                } else {
                    y += word.len();
                }
                piece.old.end = x;
                piece.new.end = y;
            }
        }
    }
    pieces.extend(current);
    for piece in &mut pieces {
        let (head, tail) = shared(
            &old[piece.old.start - span.old.start..piece.old.end - span.old.start],
            &new[piece.new.start - span.new.start..piece.new.end - span.new.start],
            true,
        );
        piece.old.start += head;
        piece.new.start += head;
        piece.old.end -= tail;
        piece.new.end -= tail;
    }
    pieces.retain(|p| !p.old.is_empty() || !p.new.is_empty());
    pieces
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow<'a> {
    pub kind: char,
    pub line: &'a str,
    pub old: Option<usize>,
    pub new: Option<usize>,
}

fn rows<'a>(
    ops: impl IntoIterator<Item = (Op, &'a str)>,
    mut old: usize,
    mut new: usize,
) -> Vec<DiffRow<'a>> {
    ops.into_iter()
        .map(|(op, line)| {
            let row = DiffRow {
                kind: match op {
                    Op::Same => '=',
                    Op::Remove => '-',
                    Op::Add => '+',
                },
                line,
                old: (op != Op::Add).then_some(old),
                new: (op != Op::Remove).then_some(new),
            };
            old += usize::from(row.old.is_some());
            new += usize::from(row.new.is_some());
            row
        })
        .collect()
}

pub fn unified_diff(before: &str, after: &str, name: &str) -> String {
    use std::fmt::Write;

    let (a, b): (Vec<_>, Vec<_>) = (before.split('\n').collect(), after.split('\n').collect());
    let head = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let rows = rows(
        a[..head]
            .iter()
            .map(|&line| (Op::Same, line))
            .chain(sequence(&a[head..a.len() - tail], &b[head..b.len() - tail]))
            .chain(a[a.len() - tail..].iter().map(|&line| (Op::Same, line))),
        1,
        1,
    );
    let mut groups: Vec<Range<usize>> = Vec::new();
    for (i, _) in rows.iter().enumerate().filter(|(_, row)| row.kind != '=') {
        if let Some(group) = groups.last_mut().filter(|group| i - group.end < 6) {
            group.end = i + 1;
        } else {
            groups.push(i..i + 1);
        }
    }
    if groups.is_empty() {
        return String::new();
    }
    let mut old_line = 1;
    let mut new_line = 1;
    let mut at = 0;
    let mut out = format!("--- a/{name}\n+++ b/{name}\n");
    for group in groups {
        let start = group.start.saturating_sub(3);
        let shown = &rows[start..(group.end + 3).min(rows.len())];
        for row in &rows[at..start] {
            old_line += usize::from(row.old.is_some());
            new_line += usize::from(row.new.is_some());
        }
        at = start;
        let range = |line, count| match count {
            0 => format!("{},0", line - 1),
            1 => format!("{line}"),
            _ => format!("{line},{count}"),
        };
        let old = range(
            old_line,
            shown.iter().filter(|row| row.old.is_some()).count(),
        );
        let new = range(
            new_line,
            shown.iter().filter(|row| row.new.is_some()).count(),
        );
        writeln!(out, "@@ -{old} +{new} @@").unwrap();
        for row in shown {
            let kind = if row.kind == '=' { ' ' } else { row.kind };
            writeln!(out, "{kind}{}", row.line).unwrap();
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk<'a> {
    pub changes: Vec<usize>,
    pub old_lines: Range<usize>,
    pub new_lines: Range<usize>,
    pub rows: Vec<DiffRow<'a>>,
}

pub fn source_hunks<'a>(before: &'a str, after: &'a str, revisions: &[Revision]) -> Vec<Hunk<'a>> {
    let line_starts = |text: &str| {
        std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect::<Vec<_>>()
    };
    let old_starts = line_starts(before);
    let new_starts = line_starts(after);
    let line = |starts: &[usize], at| starts.partition_point(|&start| start <= at) - 1;
    let mut hunks: Vec<Hunk<'_>> = Vec::new();
    for (i, revision) in revisions.iter().enumerate() {
        let old = line(&old_starts, revision.span.old.start)
            ..line(&old_starts, revision.span.old.end) + 1;
        let new = line(&new_starts, revision.span.new.start)
            ..line(&new_starts, revision.span.new.end) + 1;
        if let Some(h) = hunks.last_mut().filter(|h| old.start < h.old_lines.end) {
            h.changes.push(i);
            h.old_lines.end = h.old_lines.end.max(old.end);
            h.new_lines.end = h.new_lines.end.max(new.end);
        } else {
            hunks.push(Hunk {
                changes: vec![i],
                old_lines: old,
                new_lines: new,
                rows: Vec::new(),
            });
        }
    }
    let old: Vec<_> = before.split('\n').collect();
    let new: Vec<_> = after.split('\n').collect();
    for hunk in &mut hunks {
        hunk.rows = rows(
            sequence(&old[hunk.old_lines.clone()], &new[hunk.new_lines.clone()]),
            hunk.old_lines.start + 1,
            hunk.new_lines.start + 1,
        );
    }
    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "# Title\n\nFirst paragraph.\n\nSecond paragraph.\n";

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old_text: old.into(),
            new_text: new.into(),
        }
    }

    #[test]
    fn finds_exact_edits_and_applies_them_in_note_order() {
        let changes = locate(
            NOTE,
            &[
                edit("Second", "Last"),
                edit("First paragraph.", "First paragraph, longer."),
            ],
        )
        .unwrap();
        assert_eq!(
            changes
                .iter()
                .map(|c| (c.range.start, c.edit))
                .collect::<Vec<_>>(),
            [(9, 1), (27, 0)]
        );
        assert_eq!(
            apply(NOTE, &changes),
            "# Title\n\nFirst paragraph, longer.\n\nLast paragraph.\n"
        );
        let changes = locate(NOTE, &[edit("Title\r\n\r\nFirst", "Name\r\n\r\nFirst")]).unwrap();
        assert!(apply(NOTE, &changes).starts_with("# Name\n\nFirst"));
        for (old, new, reason) in [
            ("Third", "x", Reason::Missing),
            ("paragraph", "x", Reason::Ambiguous(2)),
            ("", "x", Reason::Empty),
            ("Title", "Title", Reason::Unchanged),
        ] {
            assert_eq!(
                locate(NOTE, &[edit(old, new)]).unwrap_err(),
                EditError { edit: 0, reason }
            );
        }
        assert_eq!(
            locate("aaaa", &[edit("aa", "x")]).unwrap_err().reason,
            Reason::Ambiguous(3)
        );
        assert_eq!(
            locate(
                NOTE,
                &[
                    edit("First paragraph", "A"),
                    edit("paragraph.\n\nSecond", "B")
                ]
            )
            .unwrap_err(),
            EditError {
                edit: 1,
                reason: Reason::Overlap
            },
        );
    }

    #[test]
    fn ranges_exclude_preserved_text_and_show_deletions() {
        let changes = locate(
            NOTE,
            &[
                edit("First paragraph.", "First short paragraph."),
                edit("Second paragraph.\n", ""),
            ],
        )
        .unwrap();
        let after = apply(NOTE, &changes);
        let ranges = changed_ranges(NOTE, &changes);
        assert_eq!(&after[ranges[0].new.clone()], "short ");
        assert!(ranges[0].old.is_empty());
        assert!(ranges[1].new.is_empty());
        assert_eq!(&NOTE[ranges[1].old.clone()], "Second paragraph.\n");
        assert_eq!(&after[ranges[1].new.start - 2..], "\n\n");
    }

    #[test]
    fn unified_diff_matches_electron_hunks() {
        let before = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let after = before
            .replace("line 3", "line three")
            .replace("line 15\n", "");
        assert_eq!(
            unified_diff(&before, &after, "a.md"),
            [
                "--- a/a.md",
                "+++ b/a.md",
                "@@ -1,6 +1,6 @@",
                " line 1",
                " line 2",
                "-line 3",
                "+line three",
                " line 4",
                " line 5",
                " line 6",
                "@@ -12,7 +12,6 @@",
                " line 12",
                " line 13",
                " line 14",
                "-line 15",
                " line 16",
                " line 17",
                " line 18",
                "",
            ]
            .join("\n")
        );
        assert_eq!(unified_diff("same", "same", "note.md"), "");
        assert_eq!(
            unified_diff("", "new\n", "n.md"),
            "--- a/n.md\n+++ b/n.md\n@@ -1 +1,2 @@\n+new\n \n"
        );
        let near = unified_diff(
            "a\nb\nc\nd\ne\nf\ng\nh\ni\n",
            "A\nb\nc\nd\ne\nf\nG\nh\ni\n",
            "note.md",
        );
        assert_eq!(near.lines().filter(|l| l.starts_with("@@")).count(), 1);
        assert!(near.contains("-a\n+A\n") && near.contains("-g\n+G\n"));
    }

    #[test]
    fn random_line_edits_round_trip() {
        let mut seed = 7_u32;
        let mut random = |n| {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
            (seed as usize) % n
        };
        for _ in 0..300 {
            let before: Vec<_> = (0..random(30))
                .map(|_| ["a", "b", "c", "d", "e"][random(5)])
                .collect();
            let mut after = before.clone();
            for _ in 0..random(6) {
                let at = random(after.len() + 1);
                if random(2) == 1 && at < after.len() {
                    after.remove(at);
                } else {
                    after.insert(at, ["x", "y", "z"][random(3)]);
                }
            }
            let a = before.join("\n");
            let b = after.join("\n");
            let diff = unified_diff(&a, &b, "note.md");
            if a == b {
                assert!(diff.is_empty());
                continue;
            }
            let lines: Vec<_> = a.split('\n').collect();
            let mut out = Vec::new();
            let mut at = 0;
            for line in diff.lines().skip(2) {
                if let Some(header) = line.strip_prefix("@@ -") {
                    let range = header.split_whitespace().next().unwrap();
                    let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                    let start = start.parse::<usize>().unwrap() - usize::from(count != "0");
                    out.extend_from_slice(&lines[at..start]);
                    at = start;
                    continue;
                }
                let (kind, text) = line.split_at(1);
                if kind != "+" {
                    assert_eq!(lines[at], text);
                    at += 1;
                }
                if kind != "-" {
                    out.push(text);
                }
            }
            out.extend_from_slice(&lines[at..]);
            assert_eq!(out.join("\n"), b);
        }
    }

    #[test]
    fn revision_pieces_pair_word_changes_and_cjk() {
        let before = "Matrix A is invertible when its rank is below n.\n\n秩小于 n。\n";
        let changes = locate(
            before,
            &[
                edit("秩小于 n", "秩等于 n"),
                edit(
                    "when its rank is below n",
                    "when, as shown, its rank equals n",
                ),
            ],
        )
        .unwrap();
        assert_eq!(changes.iter().map(|c| c.edit).collect::<Vec<_>>(), [1, 0]);
        let after = apply(before, &changes);
        let revisions = revisions(before, &changes);
        let pairs: Vec<Vec<_>> = revisions
            .iter()
            .map(|r| {
                r.pieces
                    .iter()
                    .map(|p| (&before[p.old.clone()], &after[p.new.clone()]))
                    .collect()
            })
            .collect();
        assert_eq!(
            pairs,
            [
                vec![("", ", as shown,"), ("is below", "equals")],
                vec![("小", "等")]
            ]
        );
        assert_eq!(
            words("ab 中文, x1"),
            ["ab", " ", "中", "文", ",", " ", "x1"]
        );
        let before = "Send it on Friday.\n";
        let changes = locate(before, &[edit("on Friday", "on Thursday")]).unwrap();
        let after = apply(before, &changes);
        let change = &super::revisions(before, &changes)[0].pieces[0];
        assert_eq!(
            (&before[change.old.clone()], &after[change.new.clone()]),
            ("Friday", "Thursday")
        );
    }

    #[test]
    fn source_hunks_pair_changed_lines() {
        let before = "# Plan\n\nWrite the draft.\n\nSend it on Friday.\nThen rest.\n";
        let changes = locate(
            before,
            &[
                edit("draft", "first draft"),
                edit("Send it on Friday.\n", ""),
                edit("Then rest", "Then rest a while"),
            ],
        )
        .unwrap();
        let after = apply(before, &changes);
        let hunks = source_hunks(before, &after, &revisions(before, &changes));
        assert_eq!(
            hunks.iter().map(|h| h.changes.clone()).collect::<Vec<_>>(),
            [vec![0], vec![1, 2]]
        );
        let rows = |i: usize| {
            hunks[i]
                .rows
                .iter()
                .map(|r| (r.kind, r.line, r.old, r.new))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(0),
            [
                ('-', "Write the draft.", Some(3), None),
                ('+', "Write the first draft.", None, Some(3))
            ]
        );
        assert_eq!(
            rows(1),
            [
                ('-', "Send it on Friday.", Some(5), None),
                ('-', "Then rest.", Some(6), None),
                ('+', "Then rest a while.", None, Some(5))
            ]
        );
    }

    #[test]
    fn prepared_note_preserves_bom_first_line_and_mixed_line_endings() {
        let raw = "\u{feff}# Title\r\n\nSecond line.\nThird line.\rFourth line.\r\n";
        let prepared = PreparedNote::new(raw);
        assert_eq!(prepared.text(), "# Title\n\nSecond line.\nThird line.\nFourth line.\n");
        let edits = [
            Edit { old_text: "# Title".into(), new_text: "# Heading".into() },
            Edit { old_text: "Third line.".into(), new_text: "3rd line.".into() },
        ];
        let (changes, indexes) = prepared.locate_waiting(&edits, &[0, 1]).unwrap();
        assert_eq!(indexes, [0, 1]);
        assert_eq!(
            prepared.apply_raw(&changes),
            "\u{feff}# Heading\r\n\nSecond line.\n3rd line.\rFourth line.\r\n"
        );
        assert_eq!(PreparedNote::new("\u{feff}").apply_raw(&[]), "\u{feff}");
        let multi = PreparedNote::new("a\r\nb\nc\r\nd\n");
        let changes = multi
            .locate(&[Edit { old_text: "b\nc".into(), new_text: "B\nC".into() }])
            .unwrap();
        assert_eq!(multi.apply_raw(&changes), "a\r\nB\nC\r\nd\n");
    }
}
