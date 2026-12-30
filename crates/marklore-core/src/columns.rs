//! Blocks side by side, as Electron keeps them in a note
//! (`src/image-layout.js` `columnsRule`):
//!
//! ```text
//! <div class="columns">
//! <div class="column" data-width="60%">
//!
//! Markdown…
//!
//! </div>
//! <div class="column" data-width="40%">
//!
//! ![b](b.png)
//!
//! </div>
//! </div>
//! ```
//!
//! The container is read as one block kept byte for byte; each column's
//! Markdown is read on its own for drawing.

use std::ops::Range;

use crate::model::{Block, ColumnBlock};
use crate::read::parse_blocks;
use crate::write::write_with;

/// One column: its share (`data-width`, a percentage) and its Markdown.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub width: Option<f32>,
    pub body: String,
}

/// A line without up to three spaces of indent (markdown-it's `tShift`);
/// `None` for a line indented as code.
fn unindent(line: &str) -> Option<&str> {
    let spaces = line.len() - line.trim_start_matches(' ').len();
    (spaces < 4).then(|| &line[spaces..])
}

/// Whether the first line of `text` opens a container: `<div class="columns">`
/// alone on it, after up to three spaces. Reads no further than the tag and
/// the spaces after it, so asking at every block of a text with no line
/// feeds (bare CR line ends) reads no line to its end.
fn opens_container(text: &str) -> bool {
    let spaces = text.bytes().take(4).take_while(|&b| b == b' ').count();
    spaces < 4
        && text[spaces..]
            .strip_prefix("<div class=\"columns\">")
            .is_some_and(|rest| rest.chars().take_while(|&c| c != '\n').all(char::is_whitespace))
}

/// `<div class="column">` or `<div class="column" data-width="NN%">`: its raw width attribute.
fn column_open_raw(line: &str) -> Option<Option<String>> {
    let rest = unindent(line)?.strip_prefix("<div class=\"column\"")?;
    let (width, rest) = match rest.strip_prefix(" data-width=\"") {
        Some(w) => {
            let end = w.find("%\"")?;
            let num = &w[..end];
            let (int, frac) = num.split_once('.').map_or((num, None), |(a, b)| (a, Some(b)));
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            if !digits(int) || int.len() > 3 || frac.is_some_and(|f| !digits(f)) {
                return None;
            }
            num.parse::<f32>().ok()?;
            (Some(format!("{num}%")), &w[end + 2..])
        }
        None => (None, rest),
    };
    rest.strip_prefix('>').filter(|r| r.trim().is_empty()).map(|_| width)
}

/// `<div class="column">` or `<div class="column" data-width="NN%">`: its share.
fn column_open(line: &str) -> Option<Option<f32>> {
    column_open_raw(line).map(|w| w.and_then(|s| s.strip_suffix('%')?.parse::<f32>().ok()))
}

fn is_div_open(line: &str) -> bool {
    let Some(l) = unindent(line) else { return false };
    let Some(rest) = l.get(..4).filter(|h| h.eq_ignore_ascii_case("<div")).map(|_| &l[4..]) else {
        return false;
    };
    let rest = rest.trim_end();
    if rest == ">" {
        return true;
    }
    rest.starts_with(char::is_whitespace) && rest.ends_with('>') && !rest[..rest.len() - 1].contains('>')
}

fn is_div_close(line: &str) -> bool {
    unindent(line).and_then(|l| l.get(..6).filter(|h| h.eq_ignore_ascii_case("</div>")).map(|_| &l[6..])).is_some_and(|r| r.trim().is_empty())
}

fn fence_of(line: &str) -> Option<(u8, usize)> {
    let t = unindent(line)?;
    let c = *t.as_bytes().first()?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let n = t.bytes().take_while(|&b| b == c).count();
    (n >= 3).then_some((c, n))
}

/// What a line is to a container, sorted out once per line.
#[derive(Clone, Copy)]
struct Kind {
    blank: bool,
    fence: Option<(u8, usize)>,
    /// 1 for a `<div …>` line, -1 for a `</div>` line, else 0.
    div: i8,
    /// A column's opening line, with its share.
    column: Option<Option<f32>>,
}

impl Kind {
    fn of(line: &str) -> Kind {
        Kind {
            blank: line.trim().is_empty(),
            fence: fence_of(line),
            div: if is_div_open(line) {
                1
            } else if is_div_close(line) {
                -1
            } else {
                0
            },
            column: column_open(line),
        }
    }
}

/// `Scan::closes` of a line not read as a `<div …>` line yet.
const UNREAD: usize = usize::MAX;
/// `Scan::closes` of a `<div …>` line that no `</div>` line closes.
const UNCLOSED: usize = usize::MAX - 1;

#[cfg(test)]
thread_local! {
    /// Lines looked at by container reads on this thread, for tests of their cost.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_steps() {
    STEPS.set(0);
}

#[cfg(test)]
pub(crate) fn step_count() -> usize {
    STEPS.get()
}

fn count_step() {
    #[cfg(test)]
    STEPS.set(STEPS.get() + 1);
}

/// The lines of a text, split and sorted out only as far as asked (at `\n`,
/// a CR before it left out), and the `</div>` line closing each `<div …>`
/// line asked about.
struct Scan<'a> {
    src: &'a str,
    /// Where the next line not read yet starts; `None` past the last line.
    next: Option<usize>,
    /// Each line read: the byte offset it starts at, and its text.
    lines: Vec<(usize, &'a str)>,
    kinds: Vec<Kind>,
    closes: Vec<usize>,
}

impl<'a> Scan<'a> {
    fn new(src: &'a str) -> Self {
        Scan { src, next: Some(0), lines: Vec::new(), kinds: Vec::new(), closes: Vec::new() }
    }

    /// Whether line `n` exists, reading the lines up to it.
    fn has(&mut self, n: usize) -> bool {
        while self.lines.len() <= n {
            let Some(start) = self.next else { return false };
            let end = self.src[start..].find('\n').map_or(self.src.len(), |k| start + k);
            self.next = (end < self.src.len()).then_some(end + 1);
            let raw = &self.src[start..end];
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            self.lines.push((start, line));
            self.kinds.push(Kind::of(line));
            self.closes.push(UNREAD);
        }
        true
    }

    /// The line holding byte `at`.
    fn line_at(&mut self, at: usize) -> usize {
        while self.next.is_some_and(|next| next <= at) {
            self.has(self.lines.len());
        }
        self.lines.partition_point(|&(start, _)| start <= at) - 1
    }

    /// The container opening at byte `from`, read as `&src[from..]`: its
    /// columns (open and close lines, share), the line of its own `</div>`
    /// and the byte offset that line ends at. Reads no line past that one,
    /// and none to its end when `from` opens no container.
    fn container(&mut self, from: usize) -> Option<(Vec<(usize, usize, Option<f32>)>, usize, usize)> {
        if !opens_container(&self.src[from..]) {
            return None;
        }
        let mut columns = Vec::new();
        let mut n = self.line_at(from) + 1;
        while self.has(n) {
            count_step();
            let kind = self.kinds[n];
            if let Some(width) = kind.column {
                let close = self.close_of(n)?;
                columns.push((n, close, width));
                n = close + 1;
            } else if kind.div < 0 && !columns.is_empty() {
                let (at, text) = self.lines[n];
                return Some((columns, n, at + text.len()));
            } else if kind.blank {
                n += 1;
            } else {
                return None;
            }
        }
        None
    }

    /// The `</div>` line closing the `<div …>` line `open`: the first one
    /// outside code fences (as opened and closed from the next line on) with
    /// as many `<div …>` lines as `</div>` lines before it. A `<div …>` line
    /// met outside a fence is closed by the same rule from there, so its
    /// close is found once, kept and jumped over: every line is looked at
    /// once however many containers ask, nested or never closed.
    fn close_of(&mut self, open: usize) -> Option<usize> {
        // Reads under way, innermost last: the `<div …>` line, the next line
        // to look at, the fence open there.
        let mut reads: Vec<(usize, usize, Option<(u8, usize)>)> =
            if self.closes[open] == UNREAD { vec![(open, open + 1, None)] } else { Vec::new() };
        while let Some(&(div, at, fence)) = reads.last() {
            let top = reads.len() - 1;
            if !self.has(at) {
                for (div, _, _) in reads.drain(..) {
                    self.closes[div] = UNCLOSED;
                }
                break;
            }
            count_step();
            let kind = self.kinds[at];
            if let Some(f) = kind.fence {
                reads[top].2 = match fence {
                    None => Some(f),
                    Some(o) if f.0 == o.0 && f.1 >= o.1 => None,
                    kept => kept,
                };
                reads[top].1 += 1;
            } else if fence.is_some() || kind.div == 0 {
                reads[top].1 += 1;
            } else if kind.div < 0 {
                self.closes[div] = at;
                reads.pop();
                if let Some(outer) = reads.last_mut() {
                    outer.1 = at + 1;
                }
            } else {
                match self.closes[at] {
                    UNREAD => reads.push((at, at + 1, None)),
                    UNCLOSED => {
                        for (div, _, _) in reads.drain(..) {
                            self.closes[div] = UNCLOSED;
                        }
                    }
                    close => reads[top].1 = close + 1,
                }
            }
        }
        Some(self.closes[open]).filter(|&close| close != UNCLOSED)
    }

    /// The columns of a container that is the whole text (blank lines after
    /// its `</div>` aside), as `container` gives them.
    fn whole(&mut self) -> Option<Vec<(usize, usize, Option<f32>)>> {
        let (columns, end, _) = self.container(0)?;
        let mut k = end + 1;
        while self.has(k) {
            if !self.kinds[k].blank {
                return None;
            }
            k += 1;
        }
        Some(columns)
    }

    /// The bytes of a column's body, from its open and close lines.
    fn body(&self, open: usize, close: usize) -> std::ops::Range<usize> {
        let ls = &self.lines;
        let start = ls[open + 1].0;
        if open + 1 == close {
            return start..start;
        }
        start..ls[close - 1].0 + ls[close - 1].1.len()
    }

    /// Extracts the `Column` bodies and shares for ranges returned by `container`.
    fn extract_columns(&self, columns: Vec<(usize, usize, Option<f32>)>) -> Vec<Column> {
        columns
            .into_iter()
            .map(|(open, close, width)| Column { width, body: self.src[self.body(open, close)].to_owned() })
            .collect()
    }
}

/// The column containers of one text, for asking at many of its blocks:
/// `container_len` of each rest of the text, every line looked at once in
/// all (the lines of a container are not read again for each container
/// opening inside it, closed or not).
pub struct Containers<'a>(std::cell::RefCell<Scan<'a>>);

impl<'a> Containers<'a> {
    pub fn new(src: &'a str) -> Self {
        Containers(std::cell::RefCell::new(Scan::new(src)))
    }

    /// The bytes of each column's body in the container opening at `from`,
    /// and the offset the container ends at.
    pub fn bodies_at(&self, from: usize) -> Option<(Vec<std::ops::Range<usize>>, usize)> {
        let mut scan = self.0.borrow_mut();
        let (columns, _, end) = scan.container(from)?;
        Some((columns.into_iter().map(|(open, close, _)| scan.body(open, close)).collect(), end))
    }

    /// The bytes of each column's body in a container that is the whole text,
    /// as [`parse`] reads one.
    pub(crate) fn whole(&self) -> Option<Vec<std::ops::Range<usize>>> {
        let mut scan = self.0.borrow_mut();
        let columns = scan.whole()?;
        Some(columns.into_iter().map(|(open, close, _)| scan.body(open, close)).collect())
    }

    /// `container_len(&src[from..])`.
    pub(crate) fn len_at(&self, from: usize) -> Option<usize> {
        self.0.borrow_mut().container(from).map(|(_, _, end)| end - from)
    }

    /// `parse(&body_src[from..from + len])` locating the container on this
    /// scan's text and slicing each column body from `body_src` (which must
    /// share byte offsets with the scanned text).
    pub(crate) fn parse_at(&self, from: usize, body_src: &str) -> Option<Vec<Column>> {
        let mut scan = self.0.borrow_mut();
        let (columns, _, _) = scan.container(from)?;
        columns
            .into_iter()
            .map(|(open, close, width)| {
                let body = body_src.get(scan.body(open, close))?.to_owned();
                Some(Column { width, body })
            })
            .collect()
    }

    /// `parse_at`, also returning each column body's start byte offset in the scanned text.
    pub(crate) fn parse_at_with_offsets(&self, from: usize, body_src: &str) -> Option<Vec<(Column, usize)>> {
        let mut scan = self.0.borrow_mut();
        let (columns, _, _) = scan.container(from)?;
        columns
            .into_iter()
            .map(|(open, close, width)| {
                let range = scan.body(open, close);
                let start = range.start;
                let body = body_src.get(range)?.to_owned();
                Some((Column { width, body }, start))
            })
            .collect()
    }
}

/// The columns of a container that is the whole of `source` (blank lines
/// after its `</div>` aside), else `None`.
pub fn parse(source: &str) -> Option<Vec<Column>> {
    let mut scan = Scan::new(source);
    let columns = scan.whole()?;
    Some(scan.extract_columns(columns))
}

/// The byte length of the columns container at the start of `text`
/// (through the end of its closing `</div>` line, line break excluded).
pub fn container_len(text: &str) -> Option<usize> {
    Scan::new(text).container(0).map(|(_, _, end)| end)
}

/// A column's blocks, as drawn.
pub fn blocks(column: &Column) -> Vec<Block> {
    parse_body_inner(&column.body, None)
        .into_iter()
        .map(|(b, _)| b)
        .collect()
}

/// A column's parsed leaves paired with each leaf's byte range in
/// `column.body` when a single split span produced exactly that one block.
/// Spans that produce no block (such as link reference definitions) emit no
/// entry.
pub(crate) fn blocks_with_spans(column: &Column) -> Vec<(Block, Option<Range<usize>>)> {
    parse_body_inner(&column.body, None)
}

fn parse_body_inner(
    body: &str,
    mut heading_spans: Option<&mut Vec<Option<Range<usize>>>>,
) -> Vec<(Block, Option<Range<usize>>)> {
    let local_defs = (!crate::read::has_active_ref_defs() && body.contains("]:"))
        .then(|| crate::refdefs::extract(body))
        .filter(|d| !d.is_empty());
    let mut run = || {
        let mut out = Vec::new();
        for sp in crate::read::split(body) {
            let slice = &body[sp.from..sp.to];
            let parsed = if let Some(hspans) = heading_spans.as_deref_mut() {
                let (b, hs) = crate::read::parse_blocks_with_heading_spans(slice);
                hspans.extend(
                    hs.into_iter()
                        .map(|opt| opt.map(|r| sp.from + r.start..sp.from + r.end)),
                );
                b
            } else {
                parse_blocks(slice)
            };
            if parsed.len() == 1 {
                out.push((parsed.into_iter().next().unwrap(), Some(sp.from..sp.to)));
            } else {
                for b in parsed {
                    out.push((b, None));
                }
            }
        }
        out
    };
    match local_defs {
        Some(defs) => crate::read::with_ref_defs(&defs, run),
        None => run(),
    }
}

/// Update the two headers while preserving everything else in the container.
pub(crate) fn with_shares(source: &str, left: usize, shares: [f32; 2]) -> Option<String> {
    let mut scan = Scan::new(source);
    let (cols, _, _) = scan.container(0)?;
    let ls = &scan.lines;
    let pair = cols.get(left..)?.get(..2)?;
    let mut out = source.to_owned();
    for (&(open, _, _), share) in pair.iter().zip(shares).rev() {
        let (at, line) = ls[open];
        let start = at + line.find("<div class=\"column\"")? + "<div class=\"column\"".len();
        let end = at + line.find('>')?;
        out.replace_range(start..end, &format!(" data-width=\"{}\"", crate::imglayout::percent(share)));
    }
    (out != source).then_some(out)
}

pub const MAX_COL_DEPTH: usize = 16;

thread_local! {
    static COL_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Parses a complete `<div class="columns">` source into an editable `Block::Columns`.
pub fn parse_block(source: &str) -> Option<Block> {
    parse_block_inner(source, false).map(|(b, _)| b)
}

/// Parses a complete `<div class="columns">` source into `Block::Columns` and
/// returns the source byte span in `source` of each nested `Block::Heading`.
pub(crate) fn parse_block_with_heading_spans(source: &str) -> Option<(Block, Vec<Option<Range<usize>>>)> {
    parse_block_inner(source, true)
}

fn parse_block_inner(
    source: &str,
    want_headings: bool,
) -> Option<(Block, Vec<Option<Range<usize>>>)> {
    if COL_DEPTH.get() >= MAX_COL_DEPTH {
        return None;
    }
    struct DepthGuard(usize);
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            COL_DEPTH.set(self.0);
        }
    }
    let prev = COL_DEPTH.replace(COL_DEPTH.get() + 1);
    let _guard = DepthGuard(prev);

    let mut scan = Scan::new(source);
    let columns = scan.whole()?;
    let mut heading_spans = Vec::new();
    let out = columns
        .into_iter()
        .map(|(open, close, _)| {
            let width = column_open_raw(scan.lines[open].1).flatten();
            let body_range = scan.body(open, close);
            let mut body_headings = Vec::new();
            let mut blocks: Vec<Block> = parse_body_inner(
                &source[body_range.clone()],
                want_headings.then_some(&mut body_headings),
            )
            .into_iter()
            .map(|(b, _)| b)
            .collect();
            if want_headings {
                heading_spans.extend(body_headings.into_iter().map(|opt| {
                    opt.map(|r| body_range.start + r.start..body_range.start + r.end)
                }));
            }
            if blocks.is_empty() {
                blocks.push(Block::empty_paragraph());
            }
            ColumnBlock { width, blocks }
        })
        .collect();
    Some((Block::Columns(out), heading_spans))
}

fn serialize_column_body(blocks: &[Block], escaping: bool) -> String {
    if blocks.is_empty() || blocks == [Block::empty_paragraph()] {
        return String::new();
    }
    let md = blocks
        .iter()
        .map(|b| write_with(b, escaping))
        .collect::<Vec<_>>()
        .join("\n\n");
    let trimmed = md.trim_end_matches('\n');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("\n{trimmed}\n")
    }
}

pub(crate) fn serialize_columns(cols: &[ColumnBlock], escaping: bool) -> String {
    let mut out = String::from("<div class=\"columns\">\n");
    for col in cols {
        out.push_str("<div class=\"column\"");
        if let Some(w) = &col.width {
            out.push_str(&format!(" data-width=\"{w}\""));
        }
        out.push_str(">\n");
        let body = serialize_column_body(&col.blocks, escaping);
        if !body.is_empty() {
            out.push_str(&body);
            out.push('\n');
        }
        out.push_str("</div>\n");
    }
    out.push_str("</div>");
    out
}

/// Carries edits onto the original `<div class="columns">` source so untouched
/// columns (both header attributes and body bytes) remain byte-identical.
pub(crate) fn merge_columns(source: &str, orig: &[ColumnBlock], now: &[ColumnBlock]) -> String {
    if orig.len() != now.len() {
        return crate::match_crlf(source, &serialize_columns(now, true));
    }
    let mut scan = Scan::new(source);
    let Some((spans, end, _)) = scan.container(0) else {
        return crate::match_crlf(source, &serialize_columns(now, true));
    };
    if spans.len() != now.len() {
        return crate::match_crlf(source, &serialize_columns(now, true));
    }
    let ls = &scan.lines;
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for (k, &(open, close, _)) in spans.iter().enumerate() {
        let open_at = ls[open].0;
        out.push_str(&source[cursor..open_at]);
        if orig[k].width != now[k].width {
            let spaces = ls[open].1.len() - ls[open].1.trim_start_matches(' ').len();
            out.push_str(&ls[open].1[..spaces]);
            out.push_str("<div class=\"column\"");
            if let Some(w) = &now[k].width {
                out.push_str(&format!(" data-width=\"{w}\""));
            }
            out.push('>');
        } else {
            out.push_str(ls[open].1);
        }
        let close_at = ls[close].0;
        let open_eol_start = open_at + ls[open].1.len();
        if orig[k].blocks == now[k].blocks {
            out.push_str(&source[open_eol_start..close_at]);
        } else {
            let orig_col = &source[open_eol_start..close_at];
            let open_eol = &source[open_eol_start..ls.get(open + 1).map_or(close_at, |x| x.0)];
            let eol = if open_eol.contains("\r\n") || source.contains("\r\n") { "\r\n" } else { "\n" };
            let spliced = [false, true].into_iter().find_map(|esc| {
                let before = serialize_column_body(&orig[k].blocks, esc);
                let after = serialize_column_body(&now[k].blocks, esc);
                if before.is_empty() || after.is_empty() {
                    return None;
                }
                let before_full = format!("\n{before}\n");
                let after_full = format!("\n{after}\n");
                crate::merge::splices(orig_col, &before_full, &after_full)
                    .into_iter()
                    .find(|cand| crate::write::same_blocks(&now[k].blocks, &parse_blocks(cand)))
            });
            if let Some(cand) = spliced {
                out.push_str(&cand);
            } else {
                out.push_str(if open_eol.is_empty() { eol } else { open_eol });
                let body = serialize_column_body(&now[k].blocks, true);
                if !body.is_empty() {
                    out.push_str(&crate::match_crlf(eol, &body));
                    out.push_str(eol);
                }
            }
        }
        out.push_str(ls[close].1);
        cursor = close_at + ls[close].1.len();
    }
    let _ = end;
    out.push_str(&source[cursor..]);
    out
}

/// Whether `source` is a columns container.
pub fn is_columns(source: &str) -> bool {
    source.trim_start_matches(' ').starts_with("<div class=\"columns\">") && parse(source).is_some()
}

/// Widths of columns side by side in `room` (Electron's `.columns`: a gap
/// of 4% between them, each column `flex: share 1 0%`, a column without a
/// share counting 50), or each the whole width when `room` is 480 or less
/// (stacked).
pub fn widths(shares: &[Option<f32>], room: f32) -> (Vec<f32>, bool) {
    if room <= 480.0 {
        return (vec![room; shares.len()], true);
    }
    let gap = room * 0.04;
    let free = (room - gap * shares.len().saturating_sub(1) as f32).max(0.0);
    let grow: Vec<f32> = shares.iter().map(|s| s.unwrap_or(50.0).max(0.0)).collect();
    let sum: f32 = grow.iter().sum();
    let n = shares.len().max(1) as f32;
    (grow.iter().map(|g| if sum > 0.0 { free * g / sum } else { free / n }).collect(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n\nText **bold**.\n\n</div>\n<div class=\"column\" data-width=\"40%\">\n\n![b](b.png)\n\n</div>\n</div>";

    #[test]
    fn reads_columns_and_their_shares() {
        let cols = parse(NOTE).expect("columns");
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].width, Some(60.0));
        assert_eq!(cols[1].width, Some(40.0));
        assert_eq!(cols[0].body, "\nText **bold**.\n");
        assert!(matches!(blocks(&cols[1]).as_slice(), [Block::Paragraph(_)]));
        assert_eq!(container_len(&format!("{NOTE}\n\nEnd.")), Some(NOTE.len()));
    }

    #[test]
    fn nested_divs_fences_and_columns_without_share() {
        let src = "<div class=\"columns\">\n<div class=\"column\">\n\n<div>\ninner\n</div>\n\n```\n</div>\n```\n\n</div>\n<div class=\"column\">\n\nb\n\n</div>\n</div>";
        let cols = parse(src).expect("columns");
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].width, None);
        assert!(cols[0].body.contains("```\n</div>\n```"));
    }

    #[test]
    fn not_columns() {
        assert!(parse("<div class=\"columns\">\n</div>").is_none());
        assert!(parse("<div class=\"columns\">\ntext\n</div>").is_none());
        assert!(parse("<div class=\"columns\">\n<div class=\"column\">\n\nx\n\n</div>").is_none());
        assert!(parse("<div class=\"columns\">\n<div class=\"column\" data-width=\"1000%\">\n\nx\n\n</div>\n</div>").is_none());
        assert!(!is_columns("<div class=\"column\">\n</div>"));
    }

    #[test]
    fn a_note_reads_columns_as_editable_block_and_round_trips() {
        use crate::model::RawKind;
        let src = format!("# T\n\n{NOTE}\n\nEnd.\n");
        let doc = crate::Document::open(&src);
        let kinds: Vec<_> = doc.blocks.iter().map(|e| &e.block).collect();
        assert_eq!(kinds.len(), 3);
        assert!(matches!(kinds[1], Block::Columns(cols) if cols.len() == 2));
        assert!(doc.editable());
        assert_eq!(doc.save(), src);
        assert!(matches!(crate::rawview::parse(RawKind::Html, NOTE), crate::rawview::RawView::Columns(ref c) if c.len() == 2));
        // Not closed, or text right after its `</div>`: read as before.
        for odd in [format!("{}\n", &NOTE[..NOTE.len() - 6]), format!("{NOTE}\ntail\n")] {
            let doc = crate::Document::open(&odd);
            assert!(doc.blocks.len() > 1);
            assert_eq!(doc.save(), odd);
        }
    }

    #[test]
    fn editing_one_column_preserves_untouched_sibling_bytes() {
        use crate::edit::{Caret, Step, TextPath};
        let src = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n\nLeft **bold**.\n\n</div>\n<div class=\"column\" data-width=\"40%\">\n\n__untouched__   keep\n\n</div>\n</div>\n";
        let mut doc = crate::Document::open(src);
        let p = TextPath { block: 0, steps: vec![Step::Column(0, 0)], cell: None };
        let len = doc.flat(&p).unwrap().text.len();
        doc.insert_text(&Caret { path: p, at: len }, " More");
        let saved = doc.save();
        assert!(saved.contains("Left **bold**. More"), "saved={saved:?}");
        assert!(saved.contains("__untouched__   keep"), "untouched sibling changed: {saved:?}");
    }

    #[test]
    fn widths_follow_shares_and_stack_when_narrow() {
        let (w, stacked) = widths(&[Some(60.0), Some(40.0)], 1000.0);
        assert!(!stacked);
        assert!((w[0] - 576.0).abs() < 0.01 && (w[1] - 384.0).abs() < 0.01);
        let (w, stacked) = widths(&[None, None], 1000.0);
        assert!(!stacked && (w[0] - 480.0).abs() < 0.01);
        let (w, stacked) = widths(&[Some(60.0), Some(40.0)], 400.0);
        assert!(stacked && w == vec![400.0, 400.0]);
    }

    #[test]
    fn nested_columns_inside_columns_and_containers_round_trip() {
        use crate::edit::{Caret, Step, TextPath};
        let nested = concat!(
            "<div class=\"columns\">\n",
            "<div class=\"column\" data-width=\"60%\">\n\n",
            "Outer intro.\n\n",
            "<div class=\"columns\">\n",
            "<div class=\"column\" data-width=\"50%\">\n\n",
            "Inner left.\n\n",
            "</div>\n",
            "<div class=\"column\" data-width=\"50%\">\n\n",
            "Inner right.\n\n",
            "</div>\n",
            "</div>\n\n",
            "Outer outro.\n\n",
            "</div>\n",
            "<div class=\"column\" data-width=\"40%\">\n\n",
            "__untouched__   keep\n\n",
            "</div>\n",
            "</div>\n",
        );
        let mut doc = crate::Document::open(nested);
        assert_eq!(doc.save(), nested);
        let Block::Columns(outer) = &doc.blocks[0].block else { panic!("expected outer Columns") };
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0].blocks.len(), 3);
        assert!(matches!(outer[0].blocks[1], Block::Columns(ref inner) if inner.len() == 2));

        let inner_path = TextPath {
            block: 0,
            steps: vec![Step::Column(0, 1), Step::Column(0, 0)],
            cell: None,
        };
        let len = doc.flat(&inner_path).unwrap().text.len();
        doc.insert_text(&Caret { path: inner_path, at: len }, " Edited");
        let saved = doc.save();
        assert!(saved.contains("Inner left. Edited"), "saved={saved:?}");
        assert!(saved.contains("__untouched__   keep"), "untouched sibling changed: {saved:?}");

        let in_details = "<details open>\n<summary>S</summary>\n\n<div class=\"columns\">\n<div class=\"column\">\n\na\n\n</div>\n<div class=\"column\">\n\nb\n\n</div>\n</div>\n\n</details>\n";
        let d_doc = crate::Document::open(in_details);
        assert_eq!(d_doc.save(), in_details);
        let Block::Details { children, .. } = &d_doc.blocks[0].block else { panic!() };
        assert!(matches!(children[1], Block::Columns(_)));

        let in_quote = "> <div class=\"columns\">\n> <div class=\"column\">\n>\n> qa\n>\n> </div>\n> <div class=\"column\">\n>\n> qb\n>\n> </div>\n> </div>\n";
        let q_doc = crate::Document::open(in_quote);
        assert_eq!(q_doc.save(), in_quote);
        let Block::Quote(q_children) = &q_doc.blocks[0].block else { panic!() };
        assert!(matches!(q_children[0], Block::Columns(_)));
    }

    /// The former reading, one line after another from `lines` with no
    /// kept closes: the reference the scan must agree with.
    fn read_lines<'a>(lines: impl IntoIterator<Item = (usize, &'a str)>) -> Option<(Vec<(usize, usize, Option<f32>)>, usize, usize)> {
        let mut lines = lines.into_iter().enumerate();
        let first = lines.next()?.1.1;
        if !unindent(first).and_then(|l| l.strip_prefix("<div class=\"columns\">")).is_some_and(|r| r.trim().is_empty()) {
            return None;
        }
        let (mut columns, mut current, mut depth, mut fence) = (Vec::new(), None, 0usize, None::<(u8, usize)>);
        for (n, (at, text)) in lines {
            let Some((open, width)) = current else {
                if let Some(w) = column_open(text) {
                    (current, depth, fence) = (Some((n, w)), 0, None);
                } else if is_div_close(text) && !columns.is_empty() {
                    return Some((columns, n, at + text.len()));
                } else if !text.trim().is_empty() {
                    return None;
                }
                continue;
            };
            if let Some(f) = fence_of(text) {
                match fence {
                    None => fence = Some(f),
                    Some(o) if f.0 == o.0 && f.1 >= o.1 => fence = None,
                    _ => {}
                }
            } else if fence.is_none() && is_div_open(text) {
                depth += 1;
            } else if fence.is_none() && is_div_close(text) {
                if depth > 0 {
                    depth -= 1;
                } else {
                    columns.push((open, n, width));
                    current = None;
                }
            }
        }
        None
    }

    fn split_lines(src: &str) -> Vec<(usize, &str)> {
        let mut at = 0;
        src.split('\n')
            .map(|raw| {
                let start = at;
                at += raw.len() + 1;
                (start, raw.strip_suffix('\r').unwrap_or(raw))
            })
            .collect()
    }

    #[test]
    fn kept_closes_read_as_the_line_by_line_reading() {
        const LINES: &[&str] = &[
            "<div class=\"columns\">",
            "  <div class=\"columns\">  ",
            "<div class=\"column\">",
            "<div class=\"column\" data-width=\"30%\">",
            "</div>",
            " </DIV> ",
            "<div>",
            "<div id=\"x\">",
            "```",
            "````",
            "~~~",
            "",
            "   ",
            "text",
            "    </div>",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..400 {
            let count = 1 + next(40);
            let eol = if round % 3 == 0 { "\r\n" } else { "\n" };
            let src = (0..count).map(|_| LINES[next(LINES.len())]).collect::<Vec<_>>().join(eol);
            let mut starts: Vec<usize> = split_lines(&src).iter().flat_map(|&(at, _)| [at, at + 1, at + 2]).collect();
            starts.retain(|&at| src.is_char_boundary(at) && at <= src.len());
            // Asked in a shuffled order, so kept closes come from any earlier read.
            for k in (1..starts.len()).rev() {
                starts.swap(k, next(k + 1));
            }
            let containers = Containers::new(&src);
            for from in starts {
                let expected = read_lines(split_lines(&src[from..])).map(|(_, _, end)| end);
                assert_eq!(containers.len_at(from), expected, "{src:?} at {from}");
                assert_eq!(container_len(&src[from..]), expected, "{src:?} at {from}");
            }
            let ls = split_lines(&src);
            let expected = read_lines(ls.iter().copied()).filter(|&(_, end, _)| ls[end + 1..].iter().all(|(_, t)| t.trim().is_empty()));
            assert_eq!(parse(&src).map(|c| c.len()), expected.map(|(c, _, _)| c.len()), "{src:?}");
        }
    }

    #[test]
    fn many_containers_read_each_line_once() {
        let steps = |src: &str, f: &dyn Fn(&str)| {
            STEPS.set(0);
            f(src);
            let lines = src.split('\n').count();
            let steps = STEPS.get();
            assert!(steps <= 3 * lines, "{steps} steps for {lines} lines");
        };
        let each_opener = |src: &str| {
            let containers = Containers::new(src);
            for (at, _) in src.match_indices("<div class=\"columns\">") {
                let _ = containers.len_at(at);
            }
        };
        // Openers never closed: each read to the end before.
        let unclosed = "<div class=\"columns\">\n<div class=\"column\">\n\n".repeat(20_000);
        steps(&unclosed, &|src| each_opener(src));
        assert_eq!(Containers::new(&unclosed).len_at(0), None);
        // Nested containers, all closed by one block that runs on past them.
        let n = 20_000;
        let nested = format!(
            "{}{}after\n",
            "<div class=\"columns\">\n<div class=\"column\">\n\nx\n\n".repeat(n),
            "</div>\n</div>\n".repeat(n)
        );
        steps(&nested, &|src| each_opener(src));
        let containers = Containers::new(&nested);
        assert_eq!(containers.len_at(0), Some(nested.len() - "\nafter\n".len()));
        let inner = nested.rfind("<div class=\"columns\">").unwrap();
        assert_eq!(containers.len_at(inner), container_len(&nested[inner..]));
        // Bare CR line ends: one line, asked about at every block.
        let bare_cr = "<div class=\"columns\">\r<div class=\"column\">\r\rx\r\r</div>\r</div>\r".repeat(20_000);
        steps(&bare_cr, &|src| {
            for (at, _) in src.match_indices("<div class=\"columns\">") {
                assert_eq!(container_len(&src[at..]), None);
            }
        });
    }

    #[test]
    fn a_note_of_many_containers_reads_in_linear_time() {
        let n = 5_000;
        let opener = "<div class=\"columns\">\n<div class=\"column\">\n\nx\n\n";
        // Nested and closed by one block running on past them, or never closed.
        let nested = format!("{}{}after\n", opener.repeat(n), "</div>\n</div>\n".repeat(n));
        for src in [nested, opener.repeat(n)] {
            STEPS.set(0);
            let t0 = std::time::Instant::now();
            let doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let (steps, lines) = (STEPS.get(), src.split('\n').count());
            assert!(steps <= 8 * lines, "{steps} steps for {lines} lines");
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{:?}", t0.elapsed());
        }
    }
}
