//! The text of a note in Source mode: the file's bytes as they are, edited
//! verbatim (no parsing, no normalising), with lines, selection, and undo
//! and redo grouped as typing is. The view is `source.rs`.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// What an edit was: typing and deleting group with the edits before them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Typing,
    Deleting,
    Other,
}

/// Edits further apart than this start a new undo step.
const GROUP_MS: u64 = 1000;
const GROUP: Duration = Duration::from_millis(GROUP_MS);

#[derive(Clone, Debug)]
struct Step {
    at: usize,
    old: String,
    new: String,
    before: (usize, usize),
    after: (usize, usize),
    kind: Kind,
    when: Instant,
}

/// Lines `range` of the list were replaced by `count` lines.
pub type Splice = (Range<usize>, usize);

pub struct Buffer {
    pub text: String,
    /// Where each line starts; a line ends before its `\n` (or `\r\n`).
    pub starts: Vec<usize>,
    /// The line break new lines get: the note's own (`\r\n` when most of
    /// its breaks are).
    pub eol: &'static str,
    pub anchor: usize,
    pub head: usize,
    shared: Option<Rc<RefCell<String>>>,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

pub fn line_starts(text: &str) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
    v
}

pub(crate) fn clamp_char_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

pub(crate) fn clamp_range(s: &str, r: Range<usize>) -> Range<usize> {
    let start = clamp_char_boundary(s, r.start);
    let end = clamp_char_boundary(s, r.end).max(start);
    start..end
}

/// The note's line break: `\r\n` when more breaks are `\r\n` than `\n` alone.
pub fn eol_of(text: &str) -> &'static str {
    let b = text.as_bytes();
    let (mut crlf, mut lf) = (0usize, 0usize);
    for (i, &c) in b.iter().enumerate() {
        if c == b'\n' {
            if i > 0 && b[i - 1] == b'\r' {
                crlf += 1;
            } else {
                lf += 1;
            }
        }
    }
    if crlf > lf { "\r\n" } else { "\n" }
}

impl Buffer {
    pub fn new(text: String) -> Buffer {
        let starts = line_starts(&text);
        let eol = eol_of(&text);
        Buffer { text, starts, eol, anchor: 0, head: 0, shared: None, undo: Vec::new(), redo: Vec::new() }
    }

    pub fn with_shared(text: String, shared: Rc<RefCell<String>>) -> Buffer {
        *shared.borrow_mut() = text.clone();
        let starts = line_starts(&text);
        let eol = eol_of(&text);
        Buffer { text, starts, eol, anchor: 0, head: 0, shared: Some(shared), undo: Vec::new(), redo: Vec::new() }
    }

    pub fn lines(&self) -> usize {
        self.starts.len()
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&s| s <= at).saturating_sub(1)
    }

    /// Line `i` without its line break.
    pub fn line_range(&self, i: usize) -> Range<usize> {
        let start = self.starts[i];
        let end = match self.starts.get(i + 1) {
            Some(&next) => {
                let nl = next - 1;
                if nl > start && self.text.as_bytes()[nl - 1] == b'\r' { nl - 1 } else { nl }
            }
            None => self.text.len(),
        };
        start..end
    }

    pub fn line(&self, i: usize) -> &str {
        &self.text[self.line_range(i)]
    }

    pub fn sel(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn has_sel(&self) -> bool {
        self.anchor != self.head
    }

    #[cfg(test)]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The place before `at`: a character back, `\r\n` as one.
    pub fn prev(&self, at: usize) -> usize {
        let at = clamp_char_boundary(&self.text, at);
        if at == 0 {
            return 0;
        }
        let b = self.text.as_bytes();
        if b[at - 1] == b'\n' && at >= 2 && b[at - 2] == b'\r' {
            return at - 2;
        }
        let mut i = at - 1;
        while !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    /// The place after `at`.
    pub fn next(&self, at: usize) -> usize {
        let at = clamp_char_boundary(&self.text, at);
        let len = self.text.len();
        if at >= len {
            return len;
        }
        let b = self.text.as_bytes();
        if b[at] == b'\r' && at + 1 < len && b[at + 1] == b'\n' {
            return at + 2;
        }
        let mut i = at + 1;
        while i < len && !self.text.is_char_boundary(i) {
            i += 1;
        }
        i
    }

    /// Line breaks as the note writes them.
    pub fn normalize(&self, s: &str) -> String {
        if !s.contains(['\n', '\r']) {
            return s.to_string();
        }
        let unified = s.replace("\r\n", "\n").replace('\r', "\n");
        if self.eol == "\n" { unified } else { unified.replace('\n', self.eol) }
    }

    /// Replaces `r` with `s` without recording it (an input method's
    /// composition; `record` keeps the whole of it as one step).
    pub fn replace_raw(&mut self, r: Range<usize>, s: &str) -> Splice {
        let r = clamp_range(&self.text, r);
        let lo = self.line_of(r.start);
        let hi = self.line_of(r.end);
        self.text.replace_range(r.clone(), s);
        if let Some(shared) = &self.shared {
            shared.borrow_mut().replace_range(r.clone(), s);
        }
        let delta = s.len() as isize - (r.end - r.start) as isize;
        let new_hi = if lo == hi && !s.contains('\n') {
            if delta != 0 {
                for st in &mut self.starts[lo + 1..] {
                    *st = (*st as isize + delta) as usize;
                }
            }
            lo
        } else {
            let inserted: Vec<usize> = s
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| r.start + i + 1)
                .collect();
            let added = inserted.len();
            if delta != 0 {
                for st in &mut self.starts[hi + 1..] {
                    *st = (*st as isize + delta) as usize;
                }
            }
            self.starts.splice(lo + 1..hi + 1, inserted);
            lo + added
        };
        let at = r.start + s.len();
        self.anchor = at;
        self.head = at;
        (lo..hi + 1, new_hi - lo + 1)
    }

    /// Replaces changed bytes from the rich editor without recording an undo step
    /// (matching Electron's `Transaction.addToHistory.of(false)`), remapping the
    /// source caret/selection through the splice.
    pub fn sync_from_rich(&mut self, text: &str) -> Option<Splice> {
        if self.text == text {
            return None;
        }
        let old_len = self.text.len();
        let new_len = text.len();
        let mut lo = self
            .text
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        while lo > 0 && (!self.text.is_char_boundary(lo) || !text.is_char_boundary(lo)) {
            lo -= 1;
        }
        let max_tail = (old_len - lo).min(new_len - lo);
        let mut tail = self.text[lo..]
            .bytes()
            .rev()
            .zip(text[lo..].bytes().rev())
            .take(max_tail)
            .take_while(|(a, b)| a == b)
            .count();
        while tail > 0
            && (!self.text.is_char_boundary(old_len - tail)
                || !text.is_char_boundary(new_len - tail))
        {
            tail -= 1;
        }
        let old_end = old_len - tail;
        let new_end = new_len - tail;
        let clamp_boundary = |mut p: usize, s: &str| {
            p = p.min(s.len());
            while p > 0 && !s.is_char_boundary(p) {
                p -= 1;
            }
            p
        };
        let remap_pos = |pos: usize, r_lo: usize, r_hi: usize, r_ins: usize| -> usize {
            if pos <= r_lo {
                pos
            } else if pos >= r_hi {
                pos - r_hi + r_lo + r_ins
            } else {
                r_lo + r_ins
            }
        };
        let next_anchor = remap_pos(self.anchor, lo, old_end, new_end - lo);
        let next_head = remap_pos(self.head, lo, old_end, new_end - lo);

        let ins_len = new_end - lo;
        let (mut u_e_lo, mut u_e_hi) = (lo, old_end);
        let mut i = self.undo.len();
        while i > 0 {
            i -= 1;
            let step = &mut self.undo[i];
            let u_lo = step.at;
            let u_hi = step.at + step.new.len();
            if u_lo == u_hi && u_e_lo == u_e_hi && u_lo == u_e_lo {
                self.undo.drain(..=i);
                break;
            }
            if u_hi <= u_e_lo {
                step.after = (
                    remap_pos(step.after.0, u_e_lo, u_e_hi, ins_len),
                    remap_pos(step.after.1, u_e_lo, u_e_hi, ins_len),
                );
                let u_delta = step.new.len() as isize - step.old.len() as isize;
                let Some(prev_lo) = u_e_lo.checked_add_signed(-u_delta) else {
                    self.undo.drain(..=i);
                    break;
                };
                let Some(prev_hi) = u_e_hi.checked_add_signed(-u_delta) else {
                    self.undo.drain(..=i);
                    break;
                };
                u_e_lo = prev_lo;
                u_e_hi = prev_hi;
                step.before = (
                    remap_pos(step.before.0, u_e_lo, u_e_hi, ins_len),
                    remap_pos(step.before.1, u_e_lo, u_e_hi, ins_len),
                );
            } else if u_e_hi <= u_lo {
                step.after = (
                    remap_pos(step.after.0, u_e_lo, u_e_hi, ins_len),
                    remap_pos(step.after.1, u_e_lo, u_e_hi, ins_len),
                );
                step.at = step.at - u_e_hi + u_e_lo + ins_len;
                step.before = (
                    remap_pos(step.before.0, u_e_lo, u_e_hi, ins_len),
                    remap_pos(step.before.1, u_e_lo, u_e_hi, ins_len),
                );
            } else {
                self.undo.drain(..=i);
                break;
            }
        }

        let (mut r_e_lo, mut r_e_hi) = (lo, old_end);
        let mut j = self.redo.len();
        while j > 0 {
            j -= 1;
            let step = &mut self.redo[j];
            let r_lo = step.at;
            let r_hi = step.at + step.old.len();
            if r_lo == r_hi && r_e_lo == r_e_hi && r_lo == r_e_lo {
                self.redo.drain(..=j);
                break;
            }
            if r_hi <= r_e_lo {
                step.before = (
                    remap_pos(step.before.0, r_e_lo, r_e_hi, ins_len),
                    remap_pos(step.before.1, r_e_lo, r_e_hi, ins_len),
                );
                let r_delta = step.new.len() as isize - step.old.len() as isize;
                let Some(next_lo) = r_e_lo.checked_add_signed(r_delta) else {
                    self.redo.drain(..=j);
                    break;
                };
                let Some(next_hi) = r_e_hi.checked_add_signed(r_delta) else {
                    self.redo.drain(..=j);
                    break;
                };
                r_e_lo = next_lo;
                r_e_hi = next_hi;
                step.after = (
                    remap_pos(step.after.0, r_e_lo, r_e_hi, ins_len),
                    remap_pos(step.after.1, r_e_lo, r_e_hi, ins_len),
                );
            } else if r_e_hi <= r_lo {
                step.before = (
                    remap_pos(step.before.0, r_e_lo, r_e_hi, ins_len),
                    remap_pos(step.before.1, r_e_lo, r_e_hi, ins_len),
                );
                step.at = step.at - r_e_hi + r_e_lo + ins_len;
                step.after = (
                    remap_pos(step.after.0, r_e_lo, r_e_hi, ins_len),
                    remap_pos(step.after.1, r_e_lo, r_e_hi, ins_len),
                );
            } else {
                self.redo.drain(..=j);
                break;
            }
        }

        let splice = self.replace_raw(lo..old_end, &text[lo..new_end]);
        self.anchor = clamp_boundary(next_anchor, &self.text);
        self.head = clamp_boundary(next_head, &self.text);
        Some(splice)
    }

    fn record(&mut self, step: Step) {
        self.redo.clear();
        if let Some(last) = self.undo.last_mut() {
            let close = step.when.duration_since(last.when) < GROUP && step.kind == last.kind;
            if close && step.kind == Kind::Typing && step.old.is_empty() && step.at == last.at + last.new.len() {
                last.new.push_str(&step.new);
                last.after = step.after;
                last.when = step.when;
                return;
            }
            if close && step.kind == Kind::Deleting && step.new.is_empty() && last.new.is_empty() {
                if step.at + step.old.len() == last.at {
                    last.at = step.at;
                    last.old = format!("{}{}", step.old, last.old);
                    last.after = step.after;
                    last.when = step.when;
                    return;
                }
                if step.at == last.at {
                    last.old.push_str(&step.old);
                    last.after = step.after;
                    last.when = step.when;
                    return;
                }
            }
        }
        self.undo.push(step);
    }

    /// An edit: `r` becomes `s`, the caret after it.
    pub fn replace(&mut self, r: Range<usize>, s: &str, kind: Kind, now: Instant) -> Splice {
        let r = clamp_range(&self.text, r);
        let before = (self.anchor, self.head);
        let old = self.text[r.clone()].to_string();
        let at = r.start;
        let splice = self.replace_raw(r, s);
        self.record(Step { at, old, new: s.to_string(), before, after: (self.anchor, self.head), kind, when: now });
        splice
    }

    /// An edit kept as a step of its own (a Markdown key's), the selection
    /// then `sel`.
    pub fn apply(&mut self, r: Range<usize>, s: &str, sel: (usize, usize), now: Instant) -> Splice {
        let r = clamp_range(&self.text, r);
        let before = (self.anchor, self.head);
        let old = self.text[r.clone()].to_string();
        let at = r.start;
        let splice = self.replace_raw(r, s);
        let sel = (clamp_char_boundary(&self.text, sel.0), clamp_char_boundary(&self.text, sel.1));
        (self.anchor, self.head) = sel;
        self.record(Step { at, old, new: s.to_string(), before, after: sel, kind: Kind::Other, when: now });
        splice
    }

    /// Keeps a composition, applied with `replace_raw`, as one typing step:
    /// at `at`, `old` became `new`.
    pub fn record_composition(&mut self, at: usize, old: String, new: String, before: (usize, usize), now: Instant) {
        if old == new {
            return;
        }
        let kind = if old.is_empty() { Kind::Typing } else { Kind::Other };
        self.record(Step { at, old, new, before, after: (self.anchor, self.head), kind, when: now });
    }

    pub fn undo(&mut self) -> Option<Splice> {
        let step = self.undo.pop()?;
        let Some(end) = step.at.checked_add(step.new.len()) else {
            self.undo.clear();
            return None;
        };
        if end > self.text.len()
            || !self.text.is_char_boundary(step.at)
            || !self.text.is_char_boundary(end)
            || self.text.get(step.at..end) != Some(step.new.as_str())
        {
            self.undo.clear();
            return None;
        }
        let splice = self.replace_raw(step.at..end, &step.old);
        self.anchor = clamp_char_boundary(&self.text, step.before.0);
        self.head = clamp_char_boundary(&self.text, step.before.1);
        self.redo.push(step);
        Some(splice)
    }

    pub fn redo(&mut self) -> Option<Splice> {
        let step = self.redo.pop()?;
        let Some(end) = step.at.checked_add(step.old.len()) else {
            self.redo.clear();
            return None;
        };
        if end > self.text.len()
            || !self.text.is_char_boundary(step.at)
            || !self.text.is_char_boundary(end)
            || self.text.get(step.at..end) != Some(step.old.as_str())
        {
            self.redo.clear();
            return None;
        }
        let splice = self.replace_raw(step.at..end, &step.new);
        self.anchor = clamp_char_boundary(&self.text, step.after.0);
        self.head = clamp_char_boundary(&self.text, step.after.1);
        self.undo.push(step);
        Some(splice)
    }

    /// Breaks the typing group (the caret moved).
    pub fn seal(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.kind = Kind::Other;
        }
    }

    /// Text typed at the selection.
    pub fn insert(&mut self, s: &str, now: Instant) -> Splice {
        let s = self.normalize(s);
        let kind = if s.contains('\n') { Kind::Other } else { Kind::Typing };
        self.replace(self.sel(), &s, kind, now)
    }

    /// Backspace: the selection, or the character (or line break) before.
    pub fn backspace(&mut self, now: Instant) -> Option<Splice> {
        let r = if self.has_sel() { self.sel() } else { self.prev(self.head)..self.head };
        (!r.is_empty()).then(|| self.replace(r, "", Kind::Deleting, now))
    }

    /// Delete: the selection, or the character (or line break) after.
    pub fn delete(&mut self, now: Instant) -> Option<Splice> {
        let r = if self.has_sel() { self.sel() } else { self.head..self.next(self.head) };
        (!r.is_empty()).then(|| self.replace(r, "", Kind::Deleting, now))
    }

    /// The word left or right of `at` within its line, or across the line
    /// break at the line's edge (Ctrl+Left / Ctrl+Right).
    pub fn word_edge(&self, at: usize, right: bool) -> usize {
        let at = clamp_char_boundary(&self.text, at);
        let line = self.line_of(at);
        let r = self.line_range(line);
        let rel = at.min(r.end) - r.start;
        let text = &self.text[r.clone()];
        if right {
            if at >= r.end {
                return self.next(at);
            }
            r.start + crate::words::word_right(text, rel)
        } else {
            if at <= r.start {
                return self.prev(at);
            }
            r.start + crate::words::word_left(text, rel)
        }
    }

    /// The word at `at` (a double click).
    pub fn word_at(&self, at: usize) -> Range<usize> {
        let at = clamp_char_boundary(&self.text, at);
        let r = self.line_range(self.line_of(at));
        let w = crate::words::word_at(&self.text[r.clone()], at.min(r.end) - r.start);
        r.start + w.start..r.start + w.end
    }

    /// Moves the caret; `select` keeps the anchor.
    pub fn move_to(&mut self, at: usize, select: bool) {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        // Never between the two bytes of a CRLF.
        if at > 0 && self.text.as_bytes()[at - 1] == b'\r' && self.text.as_bytes().get(at) == Some(&b'\n') {
            at -= 1;
        }
        self.head = at;
        if !select {
            self.anchor = at;
        }
        self.seal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Instant {
        Instant::now()
    }

    #[test]
    fn lines_end_before_their_break() {
        let b = Buffer::new("a\r\nbc\n\r\nd".to_string());
        assert_eq!(b.lines(), 4);
        assert_eq!((b.line(0), b.line(1), b.line(2), b.line(3)), ("a", "bc", "", "d"));
        assert_eq!(b.line_of(0), 0);
        assert_eq!(b.line_of(2), 0);
        assert_eq!(b.line_of(3), 1);
        assert_eq!(b.line_of(b.text.len()), 3);
        assert_eq!(Buffer::new(String::new()).lines(), 1);
        assert_eq!(Buffer::new("x\n".into()).line(1), "");
    }

    #[test]
    fn crlf_notes_keep_crlf() {
        assert_eq!(eol_of("a\r\nb\r\nc\n"), "\r\n");
        assert_eq!(eol_of("a\nb\r\n"), "\n");
        assert_eq!(eol_of("no breaks"), "\n");
        let mut b = Buffer::new("# T\r\n\r\nbody\r\n".to_string());
        b.move_to(b.line_range(2).end, false);
        b.insert("\n", now());
        b.insert("more", now());
        assert_eq!(b.text, "# T\r\n\r\nbody\r\nmore\r\n");
        b.insert("x\ny\r\nz", now());
        assert_eq!(b.text, "# T\r\n\r\nbody\r\nmorex\r\ny\r\nz\r\n");
    }

    #[test]
    fn steps_over_crlf_as_one() {
        let mut b = Buffer::new("a\r\nb".to_string());
        assert_eq!(b.next(1), 3);
        assert_eq!(b.prev(3), 1);
        b.move_to(3, false);
        b.backspace(now());
        assert_eq!(b.text, "ab");
        let mut b = Buffer::new("中文".to_string());
        assert_eq!(b.next(0), 3);
        assert_eq!(b.prev(6), 3);
        b.move_to(6, false);
        b.backspace(now());
        assert_eq!(b.text, "中");
    }

    #[test]
    fn typing_groups_and_undoes_byte_for_byte() {
        let src = "line one\r\n\r\n- item\r\n";
        let mut b = Buffer::new(src.to_string());
        let t = now();
        b.move_to(4, false);
        for c in ["X", "Y", "Z"] {
            b.insert(c, t);
        }
        assert_eq!(b.text, "lineXYZ one\r\n\r\n- item\r\n");
        b.backspace(t);
        b.backspace(t);
        assert_eq!(b.text, "lineX one\r\n\r\n- item\r\n");
        assert!(b.undo().is_some());
        assert_eq!(b.text, "lineXYZ one\r\n\r\n- item\r\n");
        assert!(b.undo().is_some());
        assert_eq!(b.text, src);
        assert_eq!((b.anchor, b.head), (4, 4));
        assert!(b.undo().is_none());
        b.redo();
        b.redo();
        assert_eq!(b.text, "lineX one\r\n\r\n- item\r\n");
    }

    #[test]
    fn moving_the_caret_breaks_a_group() {
        let mut b = Buffer::new(String::new());
        let t = now();
        b.insert("ab", t);
        b.move_to(1, false);
        b.move_to(2, false);
        b.insert("c", t);
        b.undo();
        assert_eq!(b.text, "ab");
    }

    #[test]
    fn splices_name_the_lines_replaced() {
        let mut b = Buffer::new("a\nb\nc".to_string());
        b.move_to(2, false);
        assert_eq!(b.insert("x\ny", now()), (1..2, 2));
        assert_eq!(b.text, "a\nx\nyb\nc");
        b.anchor = 0;
        b.head = b.text.len();
        assert_eq!(b.backspace(now()), Some((0..4, 1)));
        assert_eq!(b.text, "");
    }

    #[test]
    fn compositions_undo_as_one_step() {
        let mut b = Buffer::new("ab".to_string());
        b.move_to(1, false);
        let before = (b.anchor, b.head);
        b.replace_raw(1..1, "z");
        b.replace_raw(1..2, "zh");
        b.replace_raw(1..3, "中");
        b.record_composition(1, String::new(), "中".to_string(), before, now());
        assert_eq!(b.text, "a中b");
        b.undo();
        assert_eq!(b.text, "ab");
    }

    #[test]
    fn a_markdown_key_is_one_step() {
        let mut b = Buffer::new("- a".to_string());
        let t = now();
        b.move_to(3, false);
        b.insert("b", t);
        b.apply(4..4, "\n- ", (7, 7), t);
        b.insert("c", t);
        assert_eq!(b.text, "- ab\n- c");
        b.undo();
        assert_eq!(b.text, "- ab\n- ");
        b.undo();
        assert_eq!((b.text.as_str(), b.head), ("- ab", 4));
        b.redo();
        assert_eq!((b.text.as_str(), b.head), ("- ab\n- ", 7));
    }

    #[test]
    fn the_caret_lands_on_a_character_boundary() {
        let mut b = Buffer::new("中\r\nx".to_string());
        b.move_to(1, false);
        assert_eq!(b.head, 0);
        b.move_to(4, false);
        assert_eq!(b.head, 3);
        b.move_to(99, false);
        assert_eq!(b.head, 6);
    }

    #[test]
    fn words_stop_at_line_edges() {
        let b = Buffer::new("foo bar\nbaz".to_string());
        assert_eq!(b.word_edge(0, true), 4);
        assert_eq!(b.word_edge(7, true), 8);
        assert_eq!(b.word_edge(8, false), 7);
        assert_eq!(b.word_at(5), 4..7);
    }

    #[test]
    fn sync_from_rich_keeps_undo_independent_and_handles_cjk() {
        let mut b = Buffer::new("开头中文字\n结尾".to_string());
        let t = now();
        b.move_to(b.text.len(), false);
        b.insert("!", t);
        assert!(b.can_undo());

        b.move_to(0, false);
        assert!(b.sync_from_rich("开头中文字\n结尾!").is_none());
        let tail_pos = b.text.find("结尾").unwrap();
        b.move_to(tail_pos, false);

        assert!(b.sync_from_rich("开头中文新字\n结尾!").is_some());
        assert_eq!(b.text, "开头中文新字\n结尾!");
        assert_eq!(b.head, b.text.find("结尾").unwrap());
        assert!(b.undo().is_some());
        assert_eq!(b.text, "开头中文新字\n结尾");
    }

    #[test]
    fn sync_from_rich_rebases_undo_and_redo_across_multibyte_edits() {
        // Exact scenario from review-editsplit finding 3.
        let mut b = Buffer::new("abc".to_string());
        let t0 = now();
        let t1 = t0 + Duration::from_secs(2);
        b.move_to(3, false);
        b.insert("X", t0);
        b.move_to(0, false);
        b.insert("Y", t1);
        assert_eq!(b.text, "YabcX");

        assert!(b.sync_from_rich("YabcéX").is_some());
        assert!(b.undo().is_some());
        assert_eq!(b.text, "abcéX");
        assert!(b.undo().is_some());
        assert_eq!(b.text, "abcé");
        assert!(b.redo().is_some());
        assert_eq!(b.text, "abcéX");
        assert!(b.redo().is_some());
        assert_eq!(b.text, "YabcéX");

        // CJK insertion before and after steps, plus overlapping step truncation.
        let mut cjk = Buffer::new("甲乙丙".to_string());
        let a = now();
        let b_time = a + Duration::from_secs(2);
        let c_time = b_time + Duration::from_secs(2);
        cjk.move_to("甲".len(), false);
        cjk.insert("一", a);
        cjk.move_to(cjk.text.len(), false);
        cjk.insert("二", b_time);
        cjk.move_to(0, false);
        cjk.insert("零", c_time);
        assert_eq!(cjk.text, "零甲一乙丙二");

        // Rich edits the middle ("乙" -> "新乙字"), leaving "零", "一" before and "二" after.
        assert!(cjk.sync_from_rich("零甲一新乙字丙二").is_some());
        assert!(cjk.undo().is_some());
        assert_eq!(cjk.text, "甲一新乙字丙二");
        assert!(cjk.undo().is_some());
        assert_eq!(cjk.text, "甲一新乙字丙");
        assert!(cjk.undo().is_some());
        assert_eq!(cjk.text, "甲新乙字丙");
    }

    #[test]
    fn utf8_and_oob_offsets_snap_without_panicking() {
        let mut b = Buffer::new("a中😀b".to_string());
        // "a" (0..1), "中" (1..4), "😀" (4..8), "b" (8..9)
        assert_eq!(b.prev(2), 0);
        assert_eq!(b.prev(6), 1);
        assert_eq!(b.prev(99), 8);
        assert_eq!(b.next(2), 4);
        assert_eq!(b.next(6), 8);
        assert_eq!(b.next(99), 9);
        assert_eq!(b.word_at(2), 1..4);
        assert_eq!(b.word_edge(6, true), b.word_edge(4, true));
        assert_eq!(b.word_edge(6, false), b.word_edge(4, false));

        // Mid-UTF-8 and inverted/OOB ranges in replace_raw, replace, and apply.
        b.replace_raw(2..6, "X");
        assert_eq!(b.text, "aX😀b");
        b.replace(3..2, "Y", Kind::Other, now());
        assert_eq!(b.text, "aXY😀b");
        b.apply(4..99, "Z", (99, 2), now());
        assert_eq!(b.text, "aXYZ");
        assert_eq!((b.anchor, b.head), (4, 2));
    }

    #[test]
    fn incremental_starts_and_shared_mirror_stay_exact() {
        let shared = Rc::new(RefCell::new(String::new()));
        let mut b = Buffer::with_shared("alpha\r\nbeta\ngamma".to_string(), shared.clone());
        assert_eq!(*shared.borrow(), b.text);
        assert_eq!(b.starts, line_starts(&b.text));

        // Single-line edit in the middle.
        b.move_to(2, false);
        b.insert("XYZ", now());
        assert_eq!(*shared.borrow(), b.text);
        assert_eq!(b.starts, line_starts(&b.text));

        // Multi-line insert and CRLF delete across lines.
        b.insert("1\n2\n3", now());
        assert_eq!(*shared.borrow(), b.text);
        assert_eq!(b.starts, line_starts(&b.text));

        let crlf_start = b.text.find("\r\n").unwrap();
        b.replace(crlf_start..crlf_start + 5, "!", Kind::Other, now());
        assert_eq!(*shared.borrow(), b.text);
        assert_eq!(b.starts, line_starts(&b.text));

        // Edit at EOF and full-buffer clear.
        let end = b.text.len();
        b.replace(end..end, "\ntail", Kind::Other, now());
        assert_eq!(*shared.borrow(), b.text);
        assert_eq!(b.starts, line_starts(&b.text));

        b.replace(0..b.text.len(), "", Kind::Other, now());
        assert_eq!(*shared.borrow(), "");
        assert_eq!(b.starts, vec![0]);
    }
}
