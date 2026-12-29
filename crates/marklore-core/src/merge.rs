//! Carrying an edit onto a block's own text (ARCHITECTURE.md L2), ported from the
//! Electron editor (`src/rich/markdown.js`: `merge`, `splices`, `alignment`,
//! `mapOffset`). The change between two writings of the block ("as read" and
//! "as now") is put into the source where the two line up, so a touched block
//! changes only at the edited spot; the result must read back as the edited
//! block, else the caller writes the block from the tree.

use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::edit::{Step, block_at, block_at_mut};
use crate::model::{Block, RawKind};
use crate::write::{reads_as, write_block, write_with};

#[cfg(test)]
thread_local! {
    static SIBLING_CMPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn items_eq<T: PartialEq>(a: &T, b: &T) -> bool {
    #[cfg(test)]
    SIBLING_CMPS.set(SIBLING_CMPS.get() + 1);
    a == b
}

/// The pairs of `m` and `n` things in order with the highest score together, then as many as can
/// be, then the highest second score, the first ones first. `score` is `None` for two that may
/// not meet.
pub fn best_pairs(m: usize, n: usize, score: impl Fn(usize, usize) -> Option<(usize, usize)>) -> Vec<(usize, usize)> {
    // The score, the number of pairs, and the second score made from `r..` and `c..`.
    let mut best = vec![vec![(0usize, 0usize, 0usize); n + 1]; m + 1];
    let paired = |best: &[Vec<(usize, usize, usize)>], r: usize, c: usize| {
        let (total, pairs, tie) = best[r + 1][c + 1];
        score(r, c).map(|(score, extra)| (total + score, pairs + 1, tie + extra))
    };
    for r in (0..m).rev() {
        for c in (0..n).rev() {
            let both = paired(&best, r, c).unwrap_or_default();
            best[r][c] = both.max(best[r + 1][c]).max(best[r][c + 1]);
        }
    }
    let mut out = Vec::new();
    let (mut r, mut c) = (0, 0);
    while r < m && c < n {
        if paired(&best, r, c) == Some(best[r][c]) {
            out.push((r, c));
            r += 1;
            c += 1;
        } else if best[r + 1][c] >= best[r][c + 1] {
            r += 1;
        } else {
            c += 1;
        }
    }
    out
}

/// `shared` when it is at least half of the shorter of `a` and `b`, else `0`.
pub fn enough_overlap(shared: usize, a: usize, b: usize) -> usize {
    let min = a.min(b);
    if min > 0 && shared * 2 >= min { shared } else { 0 }
}

/// Runs of equal text between `a` and `b` as `(a_from, a_to, b_from)`, by
/// Myers' diff; `None` when they differ by more than `limit` edits.
pub(crate) fn alignment<T: PartialEq>(a: &[T], b: &[T], limit: usize) -> Option<Vec<(usize, usize, usize)>> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let off = limit as isize + 1;
    let mut v = vec![0isize; 2 * limit + 3];
    // What each step `d` reached on its diagonals `-d, -d + 2, …, d`, one step after the other.
    let mut trace: Vec<isize> = Vec::new();
    let mut found: Option<isize> = None;
    'outer: for d in 0..=limit as isize {
        let mut k = -d;
        while k <= d {
            let down = k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]);
            let mut x = if down { v[(off + k + 1) as usize] } else { v[(off + k - 1) as usize] + 1 };
            let mut y = x - k;
            while x < n && y < m && items_eq(&a[x as usize], &b[y as usize]) {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
        trace.extend((0..=d).map(|i| v[(off - d + 2 * i) as usize]));
    }
    let found = found?;
    let mut runs = Vec::new();
    let (mut x, mut y) = (n, m);
    let mut d = found;
    while d > 0 {
        let before = |k: isize| trace[(d * (d - 1) / 2 + (k + d - 1) / 2) as usize];
        let k = x - y;
        let down = k == -d || (k != d && before(k - 1) < before(k + 1));
        let pk = if down { k + 1 } else { k - 1 };
        let px = before(pk);
        let py = px - pk;
        let sx = if down { px } else { px + 1 };
        let sy = if down { py + 1 } else { py };
        if x > sx {
            runs.push((sx as usize, x as usize, sy as usize));
        }
        x = px;
        y = py;
        d -= 1;
    }
    if x > 0 {
        runs.push((0, x as usize, 0));
    }
    runs.reverse();
    Some(runs)
}

/// An offset in `a`, in `b`: only where a run of equal text holds it.
fn map_offset(runs: &[(usize, usize, usize)], i: usize, start: bool) -> Option<usize> {
    for &(af, at, bf) in runs {
        if if start { af <= i && i < at } else { af < i && i <= at } {
            return Some(bf + (i - af));
        }
    }
    for &(af, at, bf) in runs {
        if af <= i && i <= at {
            return Some(bf + (i - af));
        }
    }
    None
}

/// The end `to` of a change of `a[from..i]`, when the kept text after it starts with text `b`
/// lacks (a blank line the writer adds). The same text may stand once more right before that
/// gap: it is kept rather than replaced, so a line break stays one.
fn before_gap<T: PartialEq>(runs: &[(usize, usize, usize)], a: &[T], from: usize, i: usize, to: usize) -> usize {
    let Some(gap) = runs.windows(2).find(|w| w[0].1 == i && w[1].0 > i && w[1].2 == w[0].2 + i - w[0].0) else {
        return to;
    };
    let (start, next) = (gap[0].0.max(from), gap[1].0);
    let len = next - i;
    if i - start >= len && a[i - len..i] == a[i..next] { to - len } else { to }
}

fn map_span(
    runs: &[(usize, usize, usize)],
    bef: &[char],
    src: &[char],
    b_from: usize,
    b_to: usize,
) -> Option<(usize, usize)> {
    let (mut from, mut to) = (map_offset(runs, b_from, true)?, map_offset(runs, b_to, false)?);
    if b_to > b_from {
        to = before_gap(runs, bef, b_from, b_to, to);
        if from <= to && to > 0 && src[to - 1] == '\r' && src.get(to) == Some(&'\n') {
            to -= 1;
            from = from.min(to);
        }
    }
    // Never split an existing `\r\n` pair when aligning LF writings onto CRLF source.
    if from < to {
        if from > 0 && src[from - 1] == '\r' && src[from] == '\n' {
            from -= 1;
        }
    } else if from > 0 && src[from - 1] == '\r' && src.get(from) == Some(&'\n') {
        // Text put in at a line's end: it goes before the whole pair.
        from -= 1;
        to = to.min(from);
    }
    Some((from, to))
}

struct PairedSpan {
    src: Range<usize>,
    bef: Range<usize>,
    aft: Range<usize>,
}

fn pair_at(paired: &[PairedSpan], idx: usize, in_bef: bool) -> Option<usize> {
    let k = paired.partition_point(|p| {
        let r = if in_bef { &p.bef } else { &p.aft };
        r.end <= idx
    });
    let r = paired.get(k).map(|p| if in_bef { &p.bef } else { &p.aft })?;
    (r.start <= idx && idx < r.end).then_some(k)
}

fn can_pair_chars(paired: &[PairedSpan], bi: usize, ai: usize) -> bool {
    paired.is_empty() || pair_at(paired, bi, true) == pair_at(paired, ai, false)
}

fn clamp_span_paired(
    paired: &[PairedSpan],
    b_from: usize,
    b_to: usize,
    s_from: usize,
    s_to: usize,
) -> (usize, usize) {
    if paired.is_empty() {
        return (s_from, s_to);
    }
    let min_from = paired
        .iter()
        .rev()
        .find(|p| p.bef.end <= b_from)
        .map_or(0, |p| p.src.end);
    let max_to = paired
        .iter()
        .find(|p| p.bef.start >= b_to)
        .map_or(usize::MAX, |p| p.src.start);
    if b_from == b_to {
        (s_from.clamp(min_from, max_to), s_to.clamp(min_from, max_to))
    } else {
        (s_from.max(min_from), s_to.min(max_to))
    }
}

#[allow(clippy::too_many_arguments)]
fn multi_splice(
    source: &str,
    runs: &[(usize, usize, usize)],
    src: &[char],
    bef: &[char],
    aft: &[char],
    p: usize,
    s: usize,
    paired: &[PairedSpan],
) -> Option<String> {
    let bef_end = bef.len() - s;
    let aft_end = aft.len() - s;
    if bef_end <= p || aft_end <= p {
        return None;
    }
    let anchors: Vec<&PairedSpan> = paired
        .iter()
        .filter(|pair| {
            p <= pair.bef.start
                && pair.bef.end <= bef_end
                && p <= pair.aft.start
                && pair.aft.end <= aft_end
        })
        .collect();
    let mut hunks: Vec<(usize, usize, usize, usize, Option<(usize, usize)>)> = Vec::new();
    let push_gap = |bp: usize,
                    b_end: usize,
                    ap: usize,
                    a_end: usize,
                    hunks: &mut Vec<(usize, usize, usize, usize, Option<(usize, usize)>)>|
     -> bool {
        if bp >= b_end && ap >= a_end {
            return true;
        }
        if bp < b_end && ap < a_end {
            if let Some(inner) = alignment(&bef[bp..b_end], &aft[ap..a_end], 1500) {
                let (mut gb, mut ga) = (bp, ap);
                for (bf, bt, af) in inner {
                    let (nb, na) = (bp + bf, ap + af);
                    if nb > gb || na > ga {
                        hunks.push((gb, nb, ga, na, None));
                    }
                    gb = bp + bt;
                    ga = na + (bt - bf);
                }
                if gb < b_end || ga < a_end {
                    hunks.push((gb, b_end, ga, a_end, None));
                }
                return true;
            }
            if anchors.is_empty() {
                return false;
            }
        }
        hunks.push((bp, b_end, ap, a_end, None));
        true
    };
    let (mut bp, mut ap) = (p, p);
    for anchor in &anchors {
        if !push_gap(bp, anchor.bef.start, ap, anchor.aft.start, &mut hunks) {
            return None;
        }
        if bef[anchor.bef.clone()] != aft[anchor.aft.clone()] {
            hunks.push((
                anchor.bef.start,
                anchor.bef.end,
                anchor.aft.start,
                anchor.aft.end,
                Some((anchor.src.start, anchor.src.end)),
            ));
        }
        bp = anchor.bef.end;
        ap = anchor.aft.end;
    }
    if !push_gap(bp, bef_end, ap, aft_end, &mut hunks) {
        return None;
    }
    if hunks.is_empty() || (hunks.len() < 2 && anchors.is_empty()) {
        return None;
    }
    let mut out = String::new();
    let mut cursor = 0usize;
    for (b_from, b_to, a_from, a_to, exact_src) in hunks {
        let (s_from, s_to) = match exact_src {
            Some(span) => span,
            None => {
                let (f, t) = map_span(runs, bef, src, b_from, b_to)?;
                clamp_span_paired(paired, b_from, b_to, f, t)
            }
        };
        if s_from > s_to || s_from < cursor {
            return None;
        }
        out.extend(src[cursor..s_from].iter().copied());
        if a_to > a_from {
            let chunk: String = aft[a_from..a_to].iter().collect();
            out.push_str(&crate::match_crlf(source, &chunk));
        }
        cursor = s_to;
    }
    out.extend(src[cursor..].iter().copied());
    Some(out)
}

/// The source with the change from `before` to `after` carried over where
/// they line up: the ways it can be done (none where they do not).
pub fn splices(source: &str, before: &str, after: &str) -> Vec<String> {
    carried_over(source, before, after, Splice::Single, None)
}

/// A quote tries separate edits first. In a list this could retain text
/// repeated in another item, so only try it to save hidden definitions.
enum Splice {
    Single,
    KeepDefinitions,
    Separate,
}

pub(crate) fn splices_apart_paired(
    source: &str,
    before: &str,
    after: &str,
    pairing: Option<&ListPairing<'_>>,
) -> Vec<String> {
    carried_over(source, before, after, Splice::Separate, pairing)
}

fn carried_over(
    source: &str,
    before: &str,
    after: &str,
    mode: Splice,
    pairing: Option<&ListPairing<'_>>,
) -> Vec<String> {
    if before == after {
        return vec![source.to_string()];
    }
    if before == source {
        return vec![after.to_string()];
    }
    let (src, bef, aft): (Vec<char>, Vec<char>, Vec<char>) =
        (source.chars().collect(), before.chars().collect(), after.chars().collect());
    let paired = pairing.map(|p| p.char_spans(source, before, after)).unwrap_or_default();
    let max = bef.len().min(aft.len());
    let mut p = 0;
    while p < max && bef[p] == aft[p] && can_pair_chars(&paired, p, p) {
        p += 1;
    }
    let mut s = 0;
    while s < max - p
        && bef[bef.len() - 1 - s] == aft[aft.len() - 1 - s]
        && can_pair_chars(&paired, bef.len() - 1 - s, aft.len() - 1 - s)
    {
        s += 1;
    }
    let put = crate::match_crlf(source, &aft[p..aft.len() - s].iter().collect::<String>());
    let text = |v: &[char]| v.iter().collect::<String>();
    let edge = if bef.len() - s != p {
        vec![]
    } else if p == bef.len() {
        vec![format!("{source}{put}")]
    } else if p == 0 {
        vec![format!("{put}{source}")]
    } else {
        vec![]
    };
    let Some(runs) = alignment(&bef, &src, 1500) else { return edge };
    let Some((from, to)) = map_span(&runs, &bef, &src, p, bef.len() - s) else {
        return edge;
    };
    let (from, to) = clamp_span_paired(&paired, p, bef.len() - s, from, to);
    let at = |a: usize, b: usize| format!("{}{}{}", text(&src[..a]), put, text(&src[b..]));
    if from <= to {
        let single = at(from, to);
        let mut out = Vec::new();
        // Separate edits can straddle definitions even when both items
        // themselves changed. Prefer the usual splice if it kept them all.
        let lost_defs = matches!(mode, Splice::KeepDefinitions)
            && bef[p..bef.len() - s].contains(&'\n')
            && !crate::refdefs::same_definitions(source, &single);
        if (matches!(mode, Splice::Separate) || lost_defs)
            && let Some(multi) = multi_splice(source, &runs, &src, &bef, &aft, p, s, &paired)
            && multi != single
            && (!lost_defs || crate::refdefs::same_definitions(source, &multi))
        {
            out.push(multi);
        }
        out.push(single);
        // When `before` has a separator line right before `p`'s line that `source`
        // lacked (e.g. a nested quote right after a tight list in a quote), an edit
        // on that line may need that separator restored so it does not join the list.
        if let Some(w) = runs.windows(2).find(|w| {
            w[0].1 < w[1].0
                && w[1].2 == w[0].2 + (w[0].1 - w[0].0)
                && w[1].0 <= p
                && p <= w[1].1
                && bef[w[0].1..w[1].0].contains(&'\n')
                && !bef[(w[1].0 + usize::from(bef.get(w[1].0) == Some(&'\n'))).min(p)..p].contains(&'\n')
        }) {
            let mut gap_at = w[1].2;
            if gap_at > 0 && src[gap_at - 1] == '\r' && src.get(gap_at) == Some(&'\n') {
                gap_at -= 1;
            }
            if gap_at <= from {
                let gap = crate::match_crlf(source, &text(&bef[w[0].1..w[1].0]));
                out.push(format!(
                    "{}{}{}{}{}",
                    text(&src[..gap_at]),
                    gap,
                    text(&src[gap_at..from]),
                    put,
                    text(&src[to..]),
                ));
            }
        }
        return out;
    }
    if bef.len() - s == p { vec![at(from, from), at(to, to)] } else { vec![] }
}

/// Map a paragraph's detached tail back onto its source. Anchor at the end
/// so a repeated phrase earlier in the paragraph cannot supply the tail.
pub(crate) fn paragraph_suffix(source: &str, origin: &Block, tail: &Block) -> Option<String> {
    let Block::Paragraph(after) = tail else { return None };
    if crate::edit::Flat::from_inlines(after).text.is_empty() {
        return None;
    }
    paragraph_merged_suffix(source, origin, tail, tail)
}

/// Map a paragraph's detached `tail` back onto `source` when `tail` has been
/// appended onto a pasted prose block to form `merged`.
pub(crate) fn paragraph_merged_suffix(
    source: &str, origin: &Block, tail: &Block, merged: &Block,
) -> Option<String> {
    let (Block::Paragraph(before), Block::Paragraph(tail_inlines)) = (origin, tail) else { return None };
    let mut flat = crate::edit::Flat::from_inlines(before);
    let right = crate::edit::Flat::from_inlines(tail_inlines);
    let cut = flat.text.len().checked_sub(right.text.len())?;
    if !flat.text.is_char_boundary(cut) || flat.split_off(cut) != right {
        return None;
    }
    if right.text.is_empty() {
        if cut > 0 || source.is_empty() {
            return None;
        }
        if merged == tail {
            return reads_as(source, merged).then(|| source.to_owned());
        }
        for escape in [false, true] {
            let after = write_with(merged, escape);
            for candidate in [format!("{after}{source}"), format!("{source}{after}")] {
                if reads_as(&candidate, merged) {
                    return Some(candidate);
                }
            }
        }
        return None;
    }
    if cut == 0 {
        if merged == tail {
            return Some(source.to_owned());
        }
        for escape in [false, true] {
            let before_str = write_with(origin, escape);
            let after = write_with(merged, escape);
            if let Some(added) = after.strip_suffix(&before_str) {
                let candidate = format!("{added}{source}");
                if reads_as(&candidate, merged) {
                    return Some(candidate);
                }
            }
        }
    }

    let raw: Vec<_> = source.chars().collect();
    let mut repaired = None;
    for escape in [false, true] {
        let before = write_with(origin, escape);
        let tail_written = write_with(tail, escape);
        let after = write_with(merged, escape);
        let kept = before.chars().rev()
            .zip(tail_written.chars().rev())
            .zip(after.chars().rev())
            .take_while(|((b, t), a)| b == t && t == a)
            .count();
        if kept == 0 {
            continue;
        }
        let before_chars: Vec<_> = before.chars().collect();
        let from = before_chars.len() - kept;
        let offsets = if before_chars == raw {
            [Some(from), None]
        } else {
            let Some(runs) = alignment(&before_chars, &raw, 1500) else { continue };
            [map_offset(&runs, from, true), map_offset(&runs, from, false)]
        };
        let added_chars = after.chars().count() - kept;
        let added_byte = after.char_indices().nth(added_chars).map_or(after.len(), |(b, _)| b);
        let added = &after[..added_byte];
        for offset in offsets.into_iter().flatten() {
            let byte = source.char_indices().nth(offset).map_or(source.len(), |(b, _)| b);
            let candidate = format!("{added}{}", &source[byte..]);
            if reads_as(&candidate, merged) {
                return Some(candidate);
            }
            if repaired.is_none() {
                repaired = reclose_split_delimiters(candidate, source, byte, &after, added.len())
                    .filter(|candidate| reads_as(candidate, merged));
            }
        }
    }
    repaired
}

/// Returns raw Markdown spans of links whose label has no visible inline content.
pub(crate) fn empty_label_links(md: &str, defs: &crate::refdefs::RefDefs) -> Vec<String> {
    if !md.contains('[') {
        return Vec::new();
    }
    let events: Vec<(Event<'_>, Range<usize>)> = if !defs.is_empty() {
        let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
            defs.get(&broken.reference).map(|(dest, title)| {
                (
                    pulldown_cmark::CowStr::from(dest.to_string()),
                    pulldown_cmark::CowStr::from(title.to_string()),
                )
            })
        };
        Parser::new_with_broken_link_callback(md, crate::read::options(), Some(&mut cb))
            .into_offset_iter()
            .collect()
    } else {
        Parser::new_ext(md, crate::read::options()).into_offset_iter().collect()
    };
    let mut out = Vec::new();
    let mut stack: Vec<(Range<usize>, bool)> = Vec::new();
    for (event, range) in events {
        match event {
            Event::Start(Tag::Link { .. }) => stack.push((range, false)),
            Event::End(TagEnd::Link) => {
                if let Some((r, has_content)) = stack.pop() {
                    if !has_content {
                        if let Some(raw) = md.get(r) {
                            out.push(raw.to_owned());
                        }
                    } else if let Some((_, parent)) = stack.last_mut() {
                        *parent = true;
                    }
                }
            }
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
            | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {}
            Event::Text(ref t) if t.is_empty() => {}
            _ => {
                if let Some((_, has)) = stack.last_mut() {
                    *has = true;
                }
            }
        }
    }
    out
}

/// A split can introduce an opening delimiter in the writer's spelling.
/// Use its matching closer for the split span and carry the rest from source.
fn reclose_split_delimiters(
    mut candidate: String, source: &str, source_cut: usize, written: &str, written_cut: usize,
) -> Option<String> {
    let original = split_delimiter_closers(source, source_cut);
    let reopened = split_delimiter_closers(written, written_cut);
    if original.is_empty() || original.len() != reopened.len() {
        return None;
    }
    for ((old_tag, old), (new_tag, new)) in original.into_iter().zip(reopened).rev() {
        if old_tag != new_tag {
            return None;
        }
        let start = written_cut + (old.start - source_cut);
        let end = written_cut + (old.end - source_cut);
        candidate.replace_range(start..end, &written[new]);
    }
    Some(candidate)
}

fn split_delimiter_closers(text: &str, cut: usize) -> Vec<(TagEnd, Range<usize>)> {
    let mut events = Parser::new_ext(text, crate::read::options()).into_offset_iter();
    if !matches!(events.next(), Some((Event::Start(Tag::Paragraph), _))) {
        return Vec::new();
    }
    let mut closers = Vec::new();
    let mut content_end = 0;
    for (event, range) in events {
        match event {
            Event::Start(_) => continue,
            Event::End(TagEnd::Paragraph) => break,
            Event::End(tag) if range.start < cut && cut <= content_end && content_end < range.end => {
                let close = content_end..range.end;
                if text[range.start..cut].starts_with(&text[close.clone()]) {
                    closers.push((tag, close));
                }
            }
            _ => {}
        }
        content_end = range.end;
    }
    closers
}

struct TableRun {
    path: Vec<Step>,
    len: usize,
    anchor: TableAnchor,
}

#[derive(Clone, Copy)]
enum TableAnchor {
    AfterFence,
    AfterTable,
    BeforeSibling,
    /// Last in its container, below any other block.
    AfterSibling,
}

fn is_fence(block: &Block) -> bool {
    matches!(block, Block::Raw { source, kind: RawKind::Code }
        if crate::codeblock::fence_markup(source).is_some())
}

/// The runs of `old` that are still there in `new`, as `alignment` gives them.
pub(crate) fn sibling_matches<T: PartialEq>(old: &[T], new: &[T]) -> Option<Vec<(usize, usize, usize)>> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| items_eq(a, b)).count();
    let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| items_eq(a, b)).count();
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let mut matches = vec![(0, prefix, 0)];
    // A contiguous insertion or deletion needs no diff trace.
    if prefix < old_end && prefix < new_end {
        let old = &old[prefix..old_end];
        let new = &new[prefix..new_end];
        matches.extend(alignment(old, new, (old.len() + new.len()).min(1500))?
            .into_iter().map(|(a, b, c)| (a + prefix, b + prefix, c + prefix)));
    }
    matches.push((old_end, old.len(), new_end));
    Some(matches)
}

/// Find new tables between siblings that survived the edit, keeping existing
/// tables in place. Descend into the changed containers between those matches.
fn table_runs(origin: &Block, node: &Block, path: &mut Vec<Step>, runs: &mut Vec<TableRun>) -> bool {
    fn in_children(
        old: &[Block], new: &[Block], path: &mut Vec<Step>, runs: &mut Vec<TableRun>,
        step: impl Fn(usize) -> Step,
    ) -> bool {
        let Some(matches) = sibling_matches(old, new) else {
            return false;
        };
        let mut has_table_after_fence = new.windows(2)
            .any(|pair| is_fence(&pair[0]) && raw_table(&pair[1]).is_some());
        let (mut i, mut j) = (0, 0);
        for (start, end, next) in matches {
            let mut old_siblings = old[i..start].iter().filter(|block| raw_table(block).is_none());
            while j < next {
                let len = new[j..next].iter().take_while(|block| raw_table(block).is_some()).count();
                if len > 0 {
                    let previous = j.checked_sub(1).and_then(|p| new.get(p));
                    let anchor = if previous.is_some_and(is_fence) {
                        Some(TableAnchor::AfterFence)
                    } else if previous.and_then(raw_table).is_some() {
                        Some(TableAnchor::AfterTable)
                    } else if j + len < new.len() {
                        Some(TableAnchor::BeforeSibling)
                    } else {
                        previous.map(|_| TableAnchor::AfterSibling)
                    };
                    if let Some(anchor) = anchor {
                        path.push(step(j));
                        runs.push(TableRun { path: path.clone(), len, anchor });
                        path.pop();
                    }
                    j += len;
                } else {
                    if let Some(old) = old_siblings.next() {
                        path.push(step(j));
                        has_table_after_fence |= table_runs(old, &new[j], path, runs);
                        path.pop();
                    }
                    j += 1;
                }
            }
            i = end;
            j = next + end - start;
        }
        has_table_after_fence
    }

    match (origin, node) {
        (Block::List { items: old, .. }, Block::List { items: new, .. }) => {
            let mut has_table_after_fence = false;
            for (i, (old, new)) in old.iter().zip(new).enumerate() {
                has_table_after_fence |= in_children(&old.blocks, &new.blocks, path, runs, |child| Step::List(i, child));
            }
            has_table_after_fence
        }
        (Block::Quote(old), Block::Quote(new)) => in_children(old, new, path, runs, Step::Quote),
        _ => false,
    }
}

fn remove_run(block: &mut Block, run: &TableRun) -> Option<Vec<Block>> {
    let (&step, parent) = run.path.split_last()?;
    let (children, i) = match (block_at_mut(block, parent)?, step) {
        (Block::List { items, .. }, Step::List(item, i)) => (&mut items.get_mut(item)?.blocks, i),
        (Block::Quote(children), Step::Quote(i)) => (children, i),
        _ => return None,
    };
    let end = i + run.len;
    (end <= children.len()).then(|| children.drain(i..end).collect())
}

type OffsetEvent<'a> = (Event<'a>, Range<usize>);

/// Builds indentation up to `target_col` from `line`, keeping `>` markers
/// and replacing other bytes with spaces.
fn indent_to_col(line: &str, target_col: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for ch in line.chars() {
        if col >= target_col || matches!(ch, '\r' | '\n') {
            break;
        }
        if ch == '\t' {
            let next = col + (4 - (col % 4));
            if next > target_col {
                break;
            }
            out.push('\t');
            col = next;
        } else {
            out.push(if ch == '>' { '>' } else { ' ' });
            col += 1;
        }
    }
    while col < target_col {
        out.push(' ');
        col += 1;
    }
    out
}

/// Finds a sibling's event and source range, and its enclosing item or quote
/// (`(end, start, item_col)` where `item_col` is the list item's CommonMark
/// §5.2 continuation column and `start` is that item's line start, or the
/// quote's first child start when `item_col` is `None`).
/// Tight list items emit their paragraph's inline events directly under the item.
fn sibling_event<'s>(source: &'s str, path: &[Step]) -> Option<(Event<'s>, Range<usize>, (usize, usize, Option<usize>))> {
    fn child<'a, 's>(mut events: &'a [OffsetEvent<'s>], index: usize, item: bool) -> Option<&'a [OffsetEvent<'s>]> {
        let mut count = 0;
        let mut inlines = false;
        while let Some((event, _)) = events.first() {
            if matches!(event, Event::End(_)) {
                return None;
            }
            let inline = item && !matches!(event, Event::Start(
                Tag::Paragraph | Tag::Heading { .. } | Tag::BlockQuote(_) | Tag::CodeBlock(_)
                | Tag::HtmlBlock | Tag::List(_) | Tag::Table(_) | Tag::FootnoteDefinition(_)
                | Tag::MetadataBlock(_) | Tag::DefinitionList
            ) | Event::Rule);
            if !matches!(event, Event::TaskListMarker(_)) && (!inline || !inlines) {
                if count == index {
                    return Some(events);
                }
                count += 1;
                inlines = inline;
            }
            let mut depth = 0;
            loop {
                let ((event, _), rest) = events.split_first()?;
                events = rest;
                match event {
                    Event::Start(_) => depth += 1,
                    Event::End(_) => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
            }
        }
        None
    }
    let events: Vec<_> = Parser::new_ext(source, crate::read::options()).into_offset_iter().collect();
    let mut at = events.as_slice();
    let mut container = (source.len(), 0, None);
    for step in path {
        at = match (step, at.split_first()?) {
            (Step::List(item, i), ((Event::Start(Tag::List(_)), _), rest)) => {
                let ((Event::Start(Tag::Item), range), blocks) = child(rest, *item, false)?.split_first()? else { return None };
                // A task's box can come after its paragraph's start.
                let task = blocks.iter().take(2)
                    .find(|(event, _)| matches!(event, Event::TaskListMarker(_)))
                    .map(|(_, r)| r.start);
                let line_start = source[..range.start].rfind('\n').map_or(0, |k| k + 1);
                let col = crate::read::list_item_indent(source, range.start, task);
                container = (range.end, line_start, Some(col));
                child(blocks, *i, true)?
            }
            (Step::Quote(i), ((Event::Start(Tag::BlockQuote(_)), range), rest)) => {
                container = (range.end, rest.first()?.1.start, None);
                child(rest, *i, false)?
            }
            _ => return None,
        };
    }
    let (event, range) = at.first()?.clone();
    Some((event, range, container))
}

pub(crate) fn sibling_fence_range(source: &str, path: &[Step]) -> Option<Range<usize>> {
    let (event, range, _) = sibling_event(source, path)?;
    matches!(event, Event::Start(Tag::CodeBlock(_))).then(|| range.start..range.start + 1)
}

fn raw_table(block: &Block) -> Option<&str> {
    match block {
        Block::Raw { source, kind: RawKind::Table } => Some(source),
        _ => None,
    }
}

fn splice_table_run(source: &str, node: &Block, run: &TableRun, tables: &[Block]) -> Option<String> {
    let (&step, parent) = run.path.split_last()?;
    let indent: String;
    let (offset, prefix_line, ending, leading_blank) = if matches!(run.anchor, TableAnchor::BeforeSibling) {
        let start = sibling_event(source, &run.path)?.1.start;
        let (prev_line, _) = source[..start].rsplit_once('\n')?;
        let offset = prev_line.len() - usize::from(prev_line.ends_with('\r'));
        let leading_blank = !source[..offset].rsplit('\n').next()?.trim_matches([' ', '\t', '>']).is_empty();
        (offset, &source[prev_line.len() + 1..start], &source[offset..prev_line.len() + 1], leading_blank)
    } else {
        let prev = match step {
            Step::List(item, i) => Step::List(item, i.checked_sub(1)?),
            Step::Quote(i) => Step::Quote(i.checked_sub(1)?),
            _ => return None,
        };
        let prev_path = [&run.path[..parent.len()], &[prev]].concat();
        let (event, range, container) = sibling_event(source, &prev_path)?;
        match (run.anchor, event) {
            (TableAnchor::AfterFence, Event::Start(Tag::CodeBlock(_))) => {
                let Block::Raw { source: code, kind: RawKind::Code } = block_at(node, &prev_path)? else { return None };
                let quote_depth = prev_path.iter().filter(|step| matches!(step, Step::Quote(_))).count();
                let fence = crate::codeblock::fence_source(source, &(range.start..range.start + 1), code, quote_depth)?;
                let (line, ending) = fence.closer?;
                (fence.start + fence.before_closer.len() + line.len(), line, ending, false)
            }
            (TableAnchor::AfterTable, Event::Start(Tag::Table(_))) => {
                let line_start = source[..range.start].rfind('\n').map_or(0, |i| i + 1);
                let offset = range.start + source[range.clone()].trim_end_matches(['\r', '\n']).len();
                (offset, &source[line_start..range.start], crate::codeblock::line_ending(&source[offset..]), true)
            }
            (TableAnchor::AfterSibling, _) => {
                let (end, start, item_col) = container;
                let last = source[..end].trim_end_matches([' ', '\t', '\r', '\n', '>']).len();
                let offset = last + source[last..].find(['\r', '\n']).unwrap_or(source.len() - last);
                // Below an item's marker its content is indented to the same column.
                indent = match item_col {
                    Some(col) => indent_to_col(&source[start..], col),
                    None => {
                        let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
                        source[line_start..start].replace(|c: char| !matches!(c, ' ' | '\t' | '>'), " ")
                    }
                };
                (offset, indent.as_str(), crate::codeblock::line_ending(&source[offset..]), true)
            }
            _ => return None,
        }
    };
    let eol = if !ending.is_empty() {
        ending
    } else if raw_table(tables.first()?)?.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let prefix = &prefix_line[..prefix_line.len() - prefix_line.trim_start_matches([' ', '\t', '>']).len()];
    let blank = format!("{eol}{}", prefix.trim_end_matches([' ', '\t']));
    let mut inserted = String::new();
    let mut expected = Vec::with_capacity(tables.len());
    for (i, table) in tables.iter().enumerate() {
        let table = raw_table(table)?;
        expected.push(crate::table::Table::parse(table)?);
        if i > 0 || leading_blank {
            inserted.push_str(&blank);
        }
        for row in table.lines() {
            inserted.push_str(eol);
            inserted.push_str(prefix);
            inserted.push_str(row);
        }
    }

    let parsed = crate::read::parse_blocks(source);
    let [original] = parsed.as_slice() else { return None };
    let suffixes = if matches!(run.anchor, TableAnchor::BeforeSibling) {
        [blank.as_str(), ""]
    } else {
        ["", blank.as_str()]
    };
    for suffix in suffixes {
        let candidate = format!("{}{inserted}{suffix}{}", &source[..offset], &source[offset..]);
        if let [back] = crate::read::parse_blocks(&candidate).as_mut_slice()
            && let Some(added) = remove_run(back, run)
            && added.iter().zip(&expected).all(|(block, table)| {
                raw_table(block).and_then(crate::table::Table::parse).as_ref() == Some(table)
            })
        {
            // Blanks between blocks can make an enclosing list loose.
            for depth in 0..=parent.len() {
                let ancestor = &parent[..depth];
                if let (Some(Block::List { tight: was, .. }), Some(Block::List { tight: now, .. })) =
                    (block_at(original, ancestor), block_at_mut(back, ancestor))
                {
                    *now = *was;
                }
            }
            if *back == *original {
                return Some(candidate);
            }
        }
    }
    None
}

/// Strips new table runs once, then replays them in source order. The same
/// paths locate each run on replay because its preceding runs are back in place.
/// `any_gap` also takes tables that follow no fence and those last in their
/// container, and merges the other edits item by item where one splice over
/// them would lose hidden text.
fn merge_table_after_code(source: &str, origin: &Block, node: &Block, any_gap: bool) -> Option<String> {
    let mut runs = Vec::new();
    let after_fence = table_runs(origin, node, &mut Vec::new(), &mut runs);
    if !any_gap {
        runs.retain(|run| !matches!(run.anchor, TableAnchor::AfterSibling));
    }
    if !(after_fence || any_gap) || runs.is_empty() {
        return None;
    }
    let mut before = node.clone();
    let mut tables = Vec::with_capacity(runs.len());
    for run in runs.iter().rev() {
        tables.push(remove_run(&mut before, run)?);
    }
    let mut source = if &before == origin {
        source.to_owned()
    } else {
        merge_keeping_lines(source, origin, &before).or_else(|| {
            let merged = any_gap.then(|| merge_with_defs(source, origin, &before, false))?;
            (reads_as(&merged, &before) && keeps_hidden_text(source, origin, &merged, &before)).then_some(merged)
        })?
    };
    for (run, tables) in runs.iter().zip(tables.iter().rev()) {
        source = splice_table_run(&source, node, run, tables)?;
    }
    let back = crate::read::parse_blocks(&source);
    matches!(back.as_slice(), [block] if same_table_edit(node, block)).then_some(source)
}

/// Compare the intended tree to the parsed result. The parser includes the
/// enclosing list's indentation in table source and can make a list loose.
pub(crate) fn same_table_edit(expected: &Block, parsed: &Block) -> bool {
    same_table_edit_with(expected, parsed, &|a, b| {
        crate::table::Table::parse(a).is_some_and(|table| crate::table::reads_as(b, &table))
    })
}

/// Let document-level checks compare the live cell trees as well as the blocks.
pub(crate) fn same_table_edit_with(
    expected: &Block, parsed: &Block, same_table: &impl Fn(&str, &str) -> bool,
) -> bool {
    same_writing(expected, parsed, Some(same_table))
}

/// Blank lines needed to separate blocks determine list tightness on read.
/// Only table edits also allow table source and task spacing to differ.
pub(crate) fn same_writing(
    expected: &Block, parsed: &Block, same_table: Option<&dyn Fn(&str, &str) -> bool>,
) -> bool {
    let same_children = |expected: &[Block], parsed: &[Block]| {
        expected.len() == parsed.len()
            && expected.iter().zip(parsed).all(|(a, b)| same_writing(a, b, same_table))
    };
    match (expected, parsed) {
        (Block::List { start, marker, items, .. }, Block::List { start: n, marker: m, items: other, .. }) => {
            start == n && marker == m && items.len() == other.len()
                && items.iter().zip(other).all(|(a, b)| {
                    a.task == b.task && (same_table.is_some() || a.task_gap_removed == b.task_gap_removed)
                        && same_children(&a.blocks, &b.blocks)
                })
        }
        (Block::Quote(a), Block::Quote(b)) => same_children(a, b),
        (Block::Details { fold: a, children }, Block::Details { fold: b, children: other }) => {
            a == b && same_children(children, other)
        }
        (Block::Columns(a), Block::Columns(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.width == b.width && same_children(&a.blocks, &b.blocks))
        }
        _ => match (same_table, raw_table(expected), raw_table(parsed)) {
            (Some(compare), Some(a), Some(b)) => compare(a, b),
            _ => expected == parsed,
        },
    }
}

/// Whether this block is a table or contains one in a nested block.
pub fn contains_table(block: &Block) -> bool {
    match block {
        Block::List { items, .. } => items.iter().flat_map(|item| &item.blocks).any(contains_table),
        Block::Quote(children) | Block::Details { children, .. } => children.iter().any(contains_table),
        Block::Columns(cols) => cols.iter().flat_map(|col| &col.blocks).any(contains_table),
        _ => raw_table(block).is_some(),
    }
}

/// A table can be inserted in one gap between surviving siblings while a
/// different table is deleted in another. Compare the source slots in each
/// gap separately. A table still occupying the same slot can have cell edits.
fn has_inserted_table(origin: &Block, node: &Block) -> bool {
    fn changed<T: PartialEq>(
        old: &[T],
        new: &[T],
        inserted: impl Fn(Option<&T>, &T) -> bool,
    ) -> bool {
        let Some(matches) = sibling_matches(old, new) else {
            return new.iter().any(|node| inserted(None, node));
        };
        let (mut i, mut j) = (0, 0);
        for (start, end, next) in matches {
            let old_gap = &old[i..start];
            if new[j..next].iter().enumerate().any(|(k, node)| inserted(old_gap.get(k), node)) {
                return true;
            }
            i = end;
            j = next + end - start;
        }
        false
    }

    fn children(old: &[Block], new: &[Block]) -> bool {
        changed(old, new, |old, node| match old {
            Some(old) => has_inserted_table(old, node),
            None => contains_table(node),
        })
    }

    match (origin, node) {
        (Block::List { items: old, .. }, Block::List { items: new, .. }) => changed(old, new, |old, node| {
            children(old.map(|item| item.blocks.as_slice()).unwrap_or_default(), &node.blocks)
        }),
        (Block::Quote(old), Block::Quote(new))
        | (Block::Details { children: old, .. }, Block::Details { children: new, .. }) => children(old, new),
        (Block::Columns(old), Block::Columns(new)) => changed(old, new, |old, node| {
            children(old.map(|col| col.blocks.as_slice()).unwrap_or_default(), &node.blocks)
        }),
        (_, Block::Raw { kind: RawKind::Table, .. }) => raw_table(origin).is_none(),
        _ => contains_table(node),
    }
}

/// Whether every table of `node` is one of `origin`: an item with a table can move without changing it.
fn only_moves_tables(origin: &Block, node: &Block) -> bool {
    fn tables<'a>(block: &'a Block, out: &mut Vec<&'a str>) {
        match block {
            Block::List { items, .. } => items.iter().flat_map(|item| &item.blocks).for_each(|b| tables(b, out)),
            Block::Quote(children) | Block::Details { children, .. } => children.iter().for_each(|b| tables(b, out)),
            Block::Columns(cols) => cols.iter().flat_map(|col| &col.blocks).for_each(|b| tables(b, out)),
            _ => out.extend(raw_table(block)),
        }
    }
    let (mut old, mut new) = (Vec::new(), Vec::new());
    tables(origin, &mut old);
    tables(node, &mut new);
    new.into_iter().all(|table| {
        let found = old.iter().position(|t| *t == table);
        found.map(|i| old.swap_remove(i)).is_some()
    })
}

fn list_items<'a>(block: &'a Block, quotes: usize, out: &mut Vec<(char, usize, &'a crate::model::ListItem)>) {
    match block {
        Block::List { marker, items: list, .. } => {
            for item in list {
                out.push((*marker, quotes, item));
                for child in &item.blocks {
                    list_items(child, quotes, out);
                }
            }
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            let depth = quotes + usize::from(matches!(block, Block::Quote(_)));
            for child in children {
                list_items(child, depth, out);
            }
        }
        _ => {}
    }
}

fn item_spans(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, crate::read::options()).into_offset_iter()
        .filter_map(|(event, range)| matches!(event, Event::Start(Tag::Item)).then_some(range))
        .collect()
}

/// How many children of the container `origin` a block split off from it holds.
pub(crate) fn split_len(origin: &Block, block: &Block) -> usize {
    match (origin, block) {
        (Block::List { .. }, Block::List { items, .. }) => items.len(),
        (Block::Quote(_), Block::Quote(children)) => children.len(),
        _ => 1,
    }
}

/// Which children of the container `origin` each of `parts`, split off from
/// it in this order, still holds. No child is in two ranges.
pub(crate) fn split_ranges(origin: &Block, parts: &[&Block]) -> Vec<Option<Range<usize>>> {
    fn leaves<'a>(block: &'a Block, tag: usize, out: &mut Vec<(usize, &'a Block)>) {
        match block {
            Block::List { items, .. } => {
                items.iter().flat_map(|item| &item.blocks).for_each(|b| leaves(b, tag, out));
            }
            Block::Quote(children) | Block::Details { children, .. } => {
                children.iter().for_each(|b| leaves(b, tag, out));
            }
            Block::Columns(cols) => {
                cols.iter().flat_map(|col| &col.blocks).for_each(|b| leaves(b, tag, out));
            }
            _ => out.push((tag, block)),
        }
    }
    fn leaf_text(block: &Block) -> String {
        match block {
            Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => crate::model::plain(inlines),
            Block::MathDisplay { tex } => tex.clone(),
            Block::Raw { source, .. } => source.clone(),
            _ => String::new(),
        }
    }
    fn words(text: &str) -> Vec<&str> {
        // Scripts without spaces are compared by character.
        let joins = |c: char| c.is_alphanumeric() && c < '\u{2E80}';
        let mut out = Vec::new();
        let mut rest = text.trim_start();
        while let Some(first) = rest.chars().next() {
            let end = if joins(first) { rest.find(|c: char| !joins(c)).unwrap_or(rest.len()) } else { first.len_utf8() };
            out.push(&rest[..end]);
            rest = rest[end..].trim_start();
        }
        out
    }
    /// How many characters of `old` are still in `new`, 0 when that is less
    /// than half of the shorter one.
    fn edit_overlap(old: &Block, new: &Block) -> usize {
        if std::mem::discriminant(old) != std::mem::discriminant(new) {
            return 0;
        }
        if let (Block::Raw { kind: a, .. }, Block::Raw { kind: b, .. }) = (old, new)
            && a != b
        {
            return 0;
        }
        let (was, now) = (leaf_text(old), leaf_text(new));
        let a: Vec<char> = was.chars().collect();
        let b: Vec<char> = now.chars().collect();
        let min = a.len().min(b.len());
        if min == 0 {
            return 0;
        }
        let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let mut shared = prefix + suffix;
        if shared < min {
            // Edits at both ends leave the words between them.
            let (a, b) = (words(&was), words(&now));
            let kept = alignment(&a, &b, (a.len() + b.len()).min(100)).unwrap_or_default();
            let kept = kept.into_iter().flat_map(|(from, to, _)| &a[from..to]).map(|w| w.chars().count()).sum();
            shared = shared.max(kept);
        }
        enough_overlap(shared, a.len(), b.len())
    }
    fn match_edited(old: &[(usize, &Block)], new: &[(usize, &Block)]) -> Vec<(usize, usize)> {
        let (m, n) = (old.len(), new.len());
        if m == 0 || n == 0 || m > 32 || n > 32 {
            return Vec::new();
        }
        let weights: Vec<Vec<usize>> = old.iter()
            .map(|&(_, a)| new.iter().map(|&(_, b)| edit_overlap(a, b)).collect())
            .collect();
        best_pairs(m, n, |r, c| (weights[r][c] > 0).then_some((weights[r][c], 0)))
    }
    let (mut old, mut new) = (Vec::new(), Vec::new());
    match origin {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                item.blocks.iter().for_each(|b| leaves(b, i, &mut old));
            }
        }
        Block::Quote(children) => {
            children.iter().enumerate().for_each(|(i, b)| leaves(b, i, &mut old));
        }
        _ => leaves(origin, 0, &mut old),
    }
    for (i, &part) in parts.iter().enumerate() {
        leaves(part, i, &mut new);
    }
    let was: Vec<&Block> = old.iter().map(|&(_, b)| b).collect();
    let now: Vec<&Block> = new.iter().map(|&(_, b)| b).collect();
    let mut ranges: Vec<Option<Range<usize>>> = vec![None; parts.len()];
    let first_end = new.partition_point(|&(p, _)| p == 0);
    let last_start = new.partition_point(|&(p, _)| p + 1 < parts.len());
    let matches = (|| -> Option<Vec<(usize, usize, usize)>> {
        // Anchor the equal prefix to the first part and the equal suffix to the last part
        // so identical items stay on their own side when a separator between them is deleted.
        let prefix = was.iter().zip(&now[..first_end]).take_while(|(a, b)| items_eq(a, b)).count();
        let suffix = was[prefix..].iter().rev().zip(now[last_start.max(prefix)..].iter().rev())
            .take_while(|(a, b)| items_eq(a, b))
            .count();
        let (old_end, new_end) = (was.len() - suffix, now.len() - suffix);
        let mut runs = vec![(0, prefix, 0)];
        if prefix < old_end && prefix < new_end {
            let mid_old = &was[prefix..old_end];
            let mid_new = &now[prefix..new_end];
            runs.extend(alignment(mid_old, mid_new, (mid_old.len() + mid_new.len()).min(1500))?
                .into_iter().map(|(a, b, c)| (a + prefix, b + prefix, c + prefix)));
        }
        runs.push((old_end, was.len(), new_end));
        Some(runs)
    })().unwrap_or_default();
    let mut record = |a: usize, b: usize| {
        let child = old[a].0;
        ranges[new[b].0].get_or_insert(child..child).end = child + 1;
    };
    let (mut i, mut j) = (0, 0);
    for (from, to, next) in matches {
        if from - i == next - j {
            // Text changed between two equal runs is taken to have kept its place.
            for (a, b) in (i..from).zip(j..next) {
                record(a, b);
            }
        } else if i < from && j < next {
            for (a, b) in match_edited(&old[i..from], &new[j..next]) {
                record(i + a, j + b);
            }
        }
        for (a, b) in (from..to).zip(next..) {
            record(a, b);
        }
        (i, j) = (to, next + (to - from));
    }
    let mut taken = 0;
    for slot in &mut ranges {
        // The blocks of one item can be in several parts: the first has its source.
        *slot = slot.take().map(|r| r.start.max(taken)..r.end).filter(|r| !r.is_empty());
        taken = slot.as_ref().map_or(taken, |r| r.end);
    }
    // Replaced or moved children stand beside the ones found. Unplaced parts between get one child
    // each only when more are left: with fewer, the text of some part is new and has none.
    let found = ranges.clone();
    let left_out = |from: usize, to: usize, parts: usize| if to - from > parts { parts } else { 0 };
    for (i, part) in parts.iter().enumerate() {
        let Some(own) = &found[i] else { continue };
        let len = split_len(origin, part);
        let prev_idx = found[..i].iter().rposition(Option::is_some);
        let before = prev_idx.map_or(0, |k| found[k].as_ref().unwrap().end);
        let prev = prev_idx.map_or(0, |k| ranges[k].as_ref().unwrap().end)
            + left_out(before, own.start, i - prev_idx.map_or(0, |k| k + 1));
        let next_idx = found[i + 1..].iter().position(Option::is_some).map(|k| i + 1 + k);
        let after = next_idx.map_or(split_len(origin, origin), |k| found[k].as_ref().unwrap().start);
        let next = after - left_out(own.end, after, next_idx.unwrap_or(parts.len()) - (i + 1));
        if let Some(r) = &mut ranges[i] {
            r.end = r.end.max(next.min(r.start + len));
            r.start = r.start.min(prev.max(r.end.saturating_sub(len)));
        }
    }
    ranges
}

/// Lifted children leave the rest of their container in separate entries.
/// Merge the entry that holds the children `at..end` with its own part of
/// the source, even when children of two entries read alike.
pub(crate) fn merge_split_part(
    source: &str, origin: &Block, node: &Block, Range { start: at, end }: Range<usize>,
) -> Option<String> {
    let quotes = match (origin, node) {
        (Block::List { .. }, Block::List { .. }) => 0,
        (Block::Quote(_), Block::Quote(_)) => 1,
        _ => return None,
    };
    let old = split_len(origin, origin);
    if at == end || end > old || end - at == old {
        return None;
    }
    let mut depth = 0usize;
    let mut spans = Vec::new();
    for (event, range) in Parser::new_ext(source, crate::read::options()).into_offset_iter() {
        match event {
            Event::Start(_) => {
                if depth == 1 {
                    spans.push(range);
                }
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            Event::Rule if depth == 1 => spans.push(range),
            _ => {}
        }
    }
    if spans.len() != old {
        return None;
    }
    let body_end = |i: usize| item_body(&source[..spans[i].end], quotes).len();
    let mut from = 0;
    if at > 0 {
        // A definition above a quoted paragraph stands before its span.
        from = body_end(at - 1);
        from += source[from..].find('\n')? + 1;
        while let Some(len) = source[from..].find('\n').filter(|&len| is_blank_in(&source[from..from + len], quotes)) {
            from += len + 1;
        }
    }
    let to = if end == old { source.len() } else { body_end(end - 1) };
    let part = source.get(from..to)?;
    let parsed = crate::read::parse_blocks(part);
    let [base] = parsed.as_slice() else { return None };
    // Moved or replaced children do not come from this part.
    let shares = |with: &Block| match (with, node) {
        (Block::List { items: a, .. }, Block::List { items: b, .. }) => a.iter().any(|x| b.contains(x)),
        (Block::Quote(a), Block::Quote(b)) => a.iter().any(|x| b.contains(x)),
        _ => false,
    };
    if !shares(base) && shares(origin) {
        return None;
    }
    // The blank line that made the whole list loose can stand in another part.
    let mut node = node.clone();
    if let (Block::List { tight, .. }, Block::List { tight: true, items, .. }) = (&mut node, base)
        && items.len() > 1
    {
        *tight = true;
    }
    Some(merge_with_defs(part, base, &node, false))
}

fn is_blank_in(line: &str, quotes: usize) -> bool {
    line.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'>')) && line.matches('>').count() <= quotes
}

/// An item without the blank lines under it, which belong to the gap. In a quote they hold `>`.
fn item_body(text: &str, quotes: usize) -> &str {
    let mut text = text.trim_end_matches(['\r', '\n']);
    while let Some(at) = text.rfind('\n')
        && is_blank_in(&text[at + 1..], quotes)
    {
        text = text[..at].trim_end_matches(['\r', '\n']);
    }
    text
}

/// Whether a quote opens the item and a list opens the quote: the writer puts both on one line.
fn starts_with_quoted_list(blocks: &[Block]) -> bool {
    match blocks.first() {
        Some(Block::Quote(children)) => {
            matches!(children.first(), Some(Block::List { .. })) || starts_with_quoted_list(children)
        }
        _ => false,
    }
}

/// The text of item `i`, or with `own` (that item) only what stands above its nested lists.
fn item_body_range(
    text: &str, spans: &[Range<usize>], i: usize, quotes: usize, own: Option<&crate::model::ListItem>,
) -> Option<Range<usize>> {
    let span = spans.get(i)?;
    let mut end = span.end;
    if let Some(item) = own && let Some(child) = spans.get(i + 1).filter(|c| c.start < end) {
        let head = text.get(span.start..child.start)?;
        // The next item starts the nested list. Its indent belongs to it.
        end = span.start + if starts_with_quoted_list(&item.blocks) { head.len() } else { head.rfind('\n')? };
    }
    let slice = text.get(span.start..end)?;
    let trimmed = item_body(slice, quotes);
    Some(span.start..span.start + trimmed.len())
}

struct ByteToChar<'a> {
    text: &'a str,
    byte: usize,
    ch: usize,
}

impl<'a> ByteToChar<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, byte: 0, ch: 0 }
    }

    fn at(&mut self, byte: usize) -> Option<usize> {
        if byte < self.byte || !self.text.is_char_boundary(byte) {
            return None;
        }
        self.ch += self.text[self.byte..byte].chars().count();
        self.byte = byte;
        Some(self.ch)
    }

    fn range(&mut self, r: Range<usize>) -> Option<Range<usize>> {
        let start = self.at(r.start)?;
        let end = self.at(r.end)?;
        Some(start..end)
    }
}

type Item<'a> = (char, usize, &'a crate::model::ListItem);

/// An item without its nested lists, which only leave their place.
fn own_text<'a>(items: &[Item<'a>]) -> Vec<(char, usize, Option<bool>, bool, Vec<Option<&'a Block>>)> {
    items.iter().map(|&(marker, quotes, item)| {
        let own = item.blocks.iter().map(|b| (!matches!(b, Block::List { .. })).then_some(b)).collect();
        (marker, quotes, item.task, item.task_gap_removed, own)
    }).collect()
}

/// Between the items that are equal as a whole, pair those whose own text is
/// equal and only a nested list changed.
fn with_own_text_matches(
    old: &[Item<'_>], new: &[Item<'_>], equal: Vec<(usize, usize, usize)>,
) -> Option<Vec<(usize, usize, usize)>> {
    let (was, now) = (own_text(old), own_text(new));
    let (mut i, mut j) = (0, 0);
    let mut all = Vec::new();
    for (from, to, next) in equal {
        let own = sibling_matches(&was[i..from], &now[j..next])?;
        all.extend(own.into_iter().map(|(a, b, c)| (a + i, b + i, c + j)));
        all.push((from, to, next));
        (i, j) = (to, next + (to - from));
    }
    Some(all)
}

pub(crate) struct ListPairing<'a> {
    old: Vec<Item<'a>>,
    new: Vec<Item<'a>>,
    src_spans: Vec<Range<usize>>,
    pairs: Vec<(usize, usize)>,
}

impl<'a> ListPairing<'a> {
    fn new(source: &str, origin: &'a Block, node: &'a Block) -> Option<Self> {
        if !matches!(origin, Block::List { .. } | Block::Quote(_) | Block::Details { .. } | Block::Columns(_)) {
            return None;
        }
        let (mut old, mut new) = (Vec::new(), Vec::new());
        list_items(origin, 0, &mut old);
        list_items(node, 0, &mut new);
        if old.is_empty() || new.is_empty() {
            return None;
        }
        let src_spans = item_spans(source);
        if src_spans.len() != old.len() {
            return None;
        }
        let mut pairs = Vec::new();
        let mut src_end = 0;
        let mut matches = sibling_matches(&old, &new)?;
        if source.contains("]:") {
            matches = with_own_text_matches(&old, &new, matches)?;
        }
        for (from, to, next) in matches {
            for i in from..to {
                let j = next + (i - from);
                if src_spans[i].start < src_end {
                    continue; // Already covered by its enclosing item.
                }
                let own = (old[i] != new[j]).then_some(old[i].2);
                if own.is_some_and(|item| matches!(item.blocks.first(), Some(Block::List { .. }))) {
                    continue; // No text of its own on a line of its own.
                }
                let Some(body) = item_body_range(source, &src_spans, i, old[i].1, own) else {
                    continue;
                };
                src_end = body.end;
                pairs.push((i, j));
            }
        }
        (!pairs.is_empty()).then_some(Self { old, new, src_spans, pairs })
    }

    fn char_spans(&self, source: &str, before: &str, after: &str) -> Vec<PairedSpan> {
        let bef_spans = item_spans(before);
        let aft_spans = item_spans(after);
        if bef_spans.len() != self.old.len() || aft_spans.len() != self.new.len() {
            return Vec::new();
        }
        let (mut src_bc, mut bef_bc, mut aft_bc) =
            (ByteToChar::new(source), ByteToChar::new(before), ByteToChar::new(after));
        let (mut src_end, mut bef_end, mut aft_end) = (0usize, 0usize, 0usize);
        let mut out = Vec::with_capacity(self.pairs.len());
        for &(i, j) in &self.pairs {
            let own = (self.old[i] != self.new[j]).then_some(self.old[i].2);
            let (Some(sr), Some(br), Some(ar)) = (
                item_body_range(source, &self.src_spans, i, self.old[i].1, own),
                item_body_range(before, &bef_spans, i, self.old[i].1, own),
                item_body_range(after, &aft_spans, j, self.new[j].1, own),
            ) else {
                return Vec::new();
            };
            if sr.start < src_end || br.start < bef_end || ar.start < aft_end {
                continue;
            }
            let (Some(src), Some(bef), Some(aft)) =
                (src_bc.range(sr.clone()), bef_bc.range(br.clone()), aft_bc.range(ar.clone()))
            else {
                return Vec::new();
            };
            src_end = sr.end;
            bef_end = br.end;
            aft_end = ar.end;
            out.push(PairedSpan { src, bef, aft });
        }
        out
    }
}

/// One splice can span several edits. Put matching items between them back
/// verbatim, including definitions with no node. Keep automatic renumbering.
fn keep_list_items(source: &str, written: &str, node: &Block, pairing: &ListPairing<'_>) -> Option<String> {

    /// Past `quotes` blockquote prefixes (`>` plus optional space or tab),
    /// tracking 4-column tab stops. Returns `(last_gt_end, pos, tab_rem, col)`.
    fn strip_quotes(line: &str, quotes: usize) -> Option<(usize, usize, usize, usize)> {
        if quotes == 0 {
            return Some((0, 0, 0, 0));
        }
        let bytes = line.as_bytes();
        let (mut pos, mut col, mut tab_rem, mut last_gt_end) = (0, 0, 0, 0);
        for _ in 0..quotes {
            if tab_rem > 0 {
                col += tab_rem;
                tab_rem = 0;
            }
            while let Some(&b) = bytes.get(pos) {
                match b {
                    b' ' => {
                        col += 1;
                        pos += 1;
                    }
                    b'\t' => {
                        col += 4 - (col % 4);
                        pos += 1;
                    }
                    _ => break,
                }
            }
            if bytes.get(pos) != Some(&b'>') {
                return None;
            }
            pos += 1;
            col += 1;
            last_gt_end = pos;
            match bytes.get(pos) {
                Some(b' ') => {
                    pos += 1;
                    col += 1;
                }
                Some(b'\t') => {
                    let width = 4 - (col % 4);
                    pos += 1;
                    col += 1;
                    tab_rem = width - 1;
                }
                _ => {}
            }
        }
        Some((last_gt_end, pos, tab_rem, col))
    }

    fn cols_after_quotes(line: &str, quotes: usize) -> Option<usize> {
        let (_, pos, tab_rem, base_col) = strip_quotes(line, quotes)?;
        let mut col = base_col + tab_rem;
        for ch in line[pos..].chars() {
            if ch == '\t' {
                col += 4 - (col % 4);
            } else {
                col += 1;
            }
        }
        Some(col - base_col)
    }

    // Padding for a right-aligned number can stand before the item span.
    fn marker_info(
        text: &str,
        start: usize,
        item: &str,
        marker: char,
        quotes: usize,
    ) -> Option<(Option<u64>, usize, usize)> {
        let trimmed = item.trim_start_matches([' ', '\t']);
        let lead = item.len() - trimmed.len();
        let (num, end) = if matches!(marker, '.' | ')') {
            let len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            if trimmed.as_bytes().get(len) != Some(&(marker as u8)) {
                return None;
            }
            (Some(trimmed[..len].parse::<u64>().ok()?), lead + len)
        } else {
            if !trimmed.starts_with(marker) {
                return None;
            }
            (None, lead + marker.len_utf8())
        };
        let line = text[..start + end].rsplit('\n').next()?;
        let col = cols_after_quotes(line, quotes)?;
        Some((num, end, col))
    }

    fn continuation(out: &mut String, line: &str, quotes: usize, from: usize, to: usize) {
        out.push('\n');
        if from == to || line.trim().is_empty() {
            out.push_str(line);
            return;
        }
        // Leave lazy continuation lines with fewer `>` markers unchanged.
        let Some((last_gt_end, pos, tab_rem, base_col)) = strip_quotes(line, quotes) else {
            out.push_str(line);
            return;
        };
        let rest = &line[pos..];
        if rest.trim().is_empty() {
            out.push_str(line);
            return;
        }
        let mut col = base_col + tab_rem;
        let mut ws_end = rest.len();
        for (i, ch) in rest.char_indices() {
            match ch {
                ' ' => col += 1,
                '\t' => col += 4 - (col % 4),
                _ => {
                    ws_end = i;
                    break;
                }
            }
        }
        let old_ws = col - base_col;
        let new_ws = if to > from {
            old_ws + (to - from)
        } else {
            old_ws.saturating_sub(from - to)
        };
        out.push_str(&line[..last_gt_end]);
        if quotes > 0 && (pos > last_gt_end || new_ws > 0) {
            out.push(' ');
        }
        for _ in 0..new_ws {
            out.push(' ');
        }
        out.push_str(&rest[ws_end..]);
    }

    // A change confined to one source line cannot cross another item.
    let left = source.bytes().zip(written.bytes()).take_while(|(a, b)| a == b).count();
    let right = source.bytes().rev().zip(written.bytes().rev()).take_while(|(a, b)| a == b).count();
    if !source.as_bytes().get(left..source.len() - right)?.contains(&b'\n') {
        return None;
    }
    let (old, new, before) = (&pairing.old, &pairing.new, &pairing.src_spans);
    let after = item_spans(written);
    if after.len() != new.len() {
        return None;
    }
    let mut result = String::new();
    let mut cursor = 0;
    for &(i, j) in &pairing.pairs {
        let range = &after[j];
        if range.start < cursor {
            continue; // Already kept with its enclosing item.
        }
        let own = (old[i] != new[j]).then_some(old[i].2);
        let was = source.get(item_body_range(source, before, i, old[i].1, own)?)?;
        let now = written.get(item_body_range(written, &after, j, new[j].1, own)?)?;
        let moved = marker_info(source, before[i].start, was, old[i].0, old[i].1)
            .zip(marker_info(written, range.start, now, new[j].0, new[j].1))
            .filter(|((prev, _, left), (next, _, right))| prev != next || left != right);
        // The same text behind a wider number still needs its lines moved.
        if was == now && moved.is_none() {
            continue;
        }
        result.push_str(&written[cursor..range.start]);
        if let Some(((_, a, left), (_, b, right))) = moved {
            result.push_str(&now[..b]);
            let mut lines = was[a..].split('\n');
            result.push_str(lines.next()?);
            for line in lines {
                continuation(&mut result, line, old[i].1, left, right);
            }
        } else {
            result.push_str(was);
        }
        cursor = range.start + now.len();
    }
    if cursor == 0 {
        return None;
    }
    result.push_str(&written[cursor..]);
    reads_as(&result, node).then_some(result)
}

/// When a table insertion needs the writer, accept its output only if the
/// edited tree round-trips and the original lines survive byte for byte.
/// The slot can end mid-line (its final line ending belongs to the gap).
fn checked_table_rewrite(source: &str, node: &Block, written: String) -> Option<String> {
    let parsed = crate::read::parse_blocks(&written);
    let mut lines = written.split_inclusive('\n');
    (matches!(parsed.as_slice(), [back] if same_table_edit(node, back))
        && source.split_inclusive('\n').all(|line| {
            lines.any(|candidate| line == candidate
                || (!line.ends_with('\n') && crate::strip_eol(candidate) == line))
        }))
        .then_some(written)
}

/// A splice may include earlier edits (including a deleted table). The tree
/// holds neither hidden definitions nor links without text, so reads_as does
/// not notice their loss.
fn keeps_hidden_text(source: &str, origin: &Block, spliced: &str, node: &Block) -> bool {
    if !crate::refdefs::keeps_hidden_defs(source, origin, spliced, node) {
        return false;
    }
    if !source.contains('[') {
        return true;
    }
    let defs = crate::refdefs::extract(source);
    let links = empty_label_links(source, &defs);
    if links.is_empty() {
        return true;
    }
    let mut saved = empty_label_links(spliced, &defs).into_iter();
    links.into_iter().all(|link| saved.any(|s| s == link))
}

/// `origin` rewritten into `node` with its other lines intact: spliced into
/// the source, or written whole when every source line survives. A whole
/// rewrite can drop what the tree does not hold, such as link definitions.
fn merge_keeping_lines(source: &str, origin: &Block, node: &Block) -> Option<String> {
    let written = match (origin, node) {
        (Block::Quote(_), Block::Quote(_)) | (Block::Columns(_), Block::Columns(_)) => {
            merge_regular(source, origin, node, None)
        }
        _ => match splice_regular(source, origin, node, None) {
            Some(spliced) => return keeps_hidden_text(source, origin, &spliced, node).then_some(spliced),
            None => crate::match_crlf(source, &write_block(node)),
        },
    };
    checked_table_rewrite(source, node, written)
}

/// Whether inserting a table turns `origin` into `node` only by a rewrite
/// that can lose source text. The insertion preflight refuses such an edit;
/// `merge` itself writes it and never returns stale source.
pub(crate) fn is_lossy_table_rewrite(source: &str, origin: &Block, node: &Block) -> bool {
    contains_table(node)
        && has_inserted_table(origin, node)
        && merge_table_after_code(source, origin, node, false).is_none()
        && merge_keeping_lines(source, origin, node).is_none()
}

/// `node` with the lists loose again that are tight now and were loose in `origin`, `None` when
/// there are none. An edit that takes a list's only blank line leaves the list tight, and the tight
/// writing differs from the loose one at every item; written like this the two differ at the edit
/// alone. Blocks and items are paired by matching equal siblings so moving, adding or removing
/// items never pairs unrelated sublists by index.
pub(crate) fn spaced_as(origin: &[Block], node: &[Block]) -> Option<Vec<Block>> {
    fn copy_block(old: &Block, new: &mut Block) -> bool {
        match (old, new) {
            (
                Block::List { start: s0, marker: m0, tight: was, items: old },
                Block::List { start: s1, marker: m1, tight, items },
            ) if s0.is_some() == s1.is_some() && *m0 == *m1 => {
                let Some(matches) = sibling_matches(old, items) else {
                    return false;
                };
                let mut has_match = matches.iter().any(|&(start, end, _)| start < end);
                let mut differs = false;
                let (mut i, mut j) = (0, 0);
                for (start, end, next) in matches {
                    if start - i == 1 && next - j == 1 {
                        let (child_changed, child_matched) =
                            copy_blocks(&old[i].blocks, &mut items[j].blocks);
                        differs |= child_changed;
                        if old.len() == 1 && items.len() == 1 {
                            has_match |= child_matched;
                        }
                    }
                    i = end;
                    j = next + end - start;
                }
                if *tight && !*was && old.len() == items.len() && has_match {
                    *tight = false;
                    differs = true;
                }
                differs
            }
            (Block::Quote(old), Block::Quote(children))
            | (Block::Details { children: old, .. }, Block::Details { children, .. }) => {
                copy_blocks(old, children).0
            }
            _ => false,
        }
    }
    fn copy_blocks(origin: &[Block], node: &mut [Block]) -> (bool, bool) {
        let Some(matches) = sibling_matches(origin, node) else {
            return (false, false);
        };
        let matched = matches.iter().any(|&(start, end, _)| start < end);
        let mut changed = false;
        let (mut i, mut j) = (0, 0);
        for (start, end, next) in matches {
            if start - i == 1 && next - j == 1 {
                changed |= copy_block(&origin[i], &mut node[j]);
            }
            i = end;
            j = next + end - start;
        }
        (changed, matched)
    }
    let mut spaced = node.to_vec();
    copy_blocks(origin, &mut spaced).0.then_some(spaced)
}

/// Every list `spaced_as` loosened (`node` tight, `spaced` loose) must read back tight in `parsed`.
pub(crate) fn keeps_tight(node: &[Block], spaced: &[Block], parsed: &[Block]) -> bool {
    node.len() == spaced.len()
        && node.len() == parsed.len()
        && node.iter().zip(spaced).zip(parsed).all(|((n, s), p)| match (n, s, p) {
            (
                Block::List { tight: nt, items: ni, .. },
                Block::List { tight: st, items: si, .. },
                Block::List { tight: pt, items: pi, .. },
            ) => {
                (!(*nt && !*st) || *pt)
                    && ni.len() == si.len()
                    && ni.len() == pi.len()
                    && ni.iter().zip(si).zip(pi).all(|((a, b), c)| {
                        keeps_tight(&a.blocks, &b.blocks, &c.blocks)
                    })
            }
            (Block::Quote(a), Block::Quote(b), Block::Quote(c))
            | (
                Block::Details { children: a, .. },
                Block::Details { children: b, .. },
                Block::Details { children: c, .. },
            ) => keeps_tight(a, b, c),
            (Block::Columns(a), Block::Columns(b), Block::Columns(c)) => {
                a.len() == b.len()
                    && a.len() == c.len()
                    && a.iter().zip(b).zip(c).all(|((a, b), c)| {
                        keeps_tight(&a.blocks, &b.blocks, &c.blocks)
                    })
            }
            _ => true,
        })
}

/// Whether a list that is tight in `node` reads back loose in `parsed`, the same blocks otherwise.
fn loosens(node: &[Block], parsed: &[Block]) -> bool {
    node.iter().zip(parsed).any(|pair| match pair {
        (Block::List { tight: was, items: a, .. }, Block::List { tight: now, items: b, .. }) => {
            (*was && !*now) || a.iter().zip(b).any(|(a, b)| loosens(&a.blocks, &b.blocks))
        }
        (Block::Quote(a), Block::Quote(b))
        | (Block::Details { children: a, .. }, Block::Details { children: b, .. }) => loosens(a, b),
        (Block::Columns(a), Block::Columns(b)) => a.iter().zip(b).any(|(a, b)| loosens(&a.blocks, &b.blocks)),
        _ => false,
    })
}

/// The edited block's text: its own source with only the edit carried over
/// when that reads back as the block, or the block written from the tree.
pub fn merge(source: &str, origin: &Block, node: &Block) -> String {
    merge_with_defs(source, origin, node, true)
}

pub(crate) fn merge_with_defs(source: &str, origin: &Block, node: &Block, keep_defs: bool) -> String {
    if let Block::Raw { kind: crate::model::RawKind::IndexRun, source } = node {
        return source.clone();
    }
    if let (Block::MathDisplay { .. }, Block::MathDisplay { tex }) = (origin, node) {
        return crate::mathblock::merge_math(source, tex);
    }
    let container = matches!(origin, Block::List { .. } | Block::Quote(_) | Block::Details { .. } | Block::Columns(_));
    let inserting_table = contains_table(node) && has_inserted_table(origin, node);
    if inserting_table && let Some(mut merged) = merge_table_after_code(source, origin, node, false) {
        // Edits made before the table went in can have taken definitions with them.
        if container && keep_defs {
            crate::refdefs::keep_missing_with(source, origin, &mut merged, None, false);
        }
        return merged;
    }
    let same_kind = std::mem::discriminant(origin) == std::mem::discriminant(node);
    if container && !same_kind {
        let mut written = crate::match_crlf(source, &write_block(node));
        if keep_defs {
            let prefer_before =
                !matches!(node, Block::List { .. } | Block::Quote(_) | Block::Details { .. } | Block::Columns(_));
            crate::refdefs::keep_missing_with(source, origin, &mut written, None, prefer_before);
        }
        return written;
    }
    let pairing = (container && (!inserting_table || only_moves_tables(origin, node)))
        .then(|| ListPairing::new(source, origin, node))
        .flatten();
    let mut written = merge_regular(source, origin, node, pairing.as_ref());
    if container && inserting_table && !keeps_hidden_text(source, origin, &written, node)
        && let Some(merged) = merge_table_after_code(source, origin, node, true)
    {
        written = merged;
    }
    if container {
        if let Some(pairing) = pairing.as_ref()
            && let Some(kept) = keep_list_items(source, &written, node, pairing)
        {
            written = kept;
        }
        if keep_defs {
            crate::refdefs::keep_missing_with(source, origin, &mut written, None, false);
        }
    }
    written
}

fn merge_regular(
    source: &str,
    origin: &Block,
    node: &Block,
    pairing: Option<&ListPairing<'_>>,
) -> String {
    if let (Block::Quote(orig), Block::Quote(now)) = (origin, node) {
        return crate::quote::merge_quote_paired(source, orig, now, pairing);
    }
    if let (Block::Columns(orig), Block::Columns(now)) = (origin, node) {
        return crate::columns::merge_columns(source, orig, now);
    }
    if let (Block::Details { .. }, Block::Details { .. }) = (origin, node) {
        return crate::details::merge_details(source, origin, node, pairing);
    }
    splice_regular(source, origin, node, pairing)
        .unwrap_or_else(|| crate::match_crlf(source, &write_block(node)))
}

/// The source with only the edit carried over, when that reads back as `node`.
pub(crate) fn splice_regular(
    source: &str,
    origin: &Block,
    node: &Block,
    pairing: Option<&ListPairing<'_>>,
) -> Option<String> {
    let keep_defs = source.contains("]:") && (pairing.is_some() || !contains_table(node))
        && match (origin, node) {
            (Block::List { marker: a, .. }, Block::List { marker: b, .. }) => a == b,
            (Block::Details { .. }, Block::Details { .. }) => true,
            _ => false,
        };
    let candidates = |before: &str, after: &str| {
        let mode = if keep_defs {
            Splice::KeepDefinitions
        } else {
            Splice::Single
        };
        carried_over(source, before, after, mode, pairing)
    };
    if let Some(spaced) = spaced_as(std::slice::from_ref(origin), std::slice::from_ref(node)) {
        for merged in candidates(&write_with(origin, false), &write_with(&spaced[0], false)) {
            let parsed = crate::read::parse_blocks(&merged);
            if crate::write::same_blocks(std::slice::from_ref(node), &parsed)
                && keeps_tight(std::slice::from_ref(node), &spaced, &parsed)
            {
                return Some(merged);
            }
        }
    }
    // One splice over two edits takes along the blank lines the writer puts between the blocks
    // of an item, which make a tight list loose.
    let kept_tight = |merged: String, before: &str, after: &str| {
        let exact = |text: &str| matches!(crate::read::parse_blocks(text).as_slice(), [back] if back == node);
        if !matches!(node, Block::List { .. } | Block::Details { .. })
            || !loosens(std::slice::from_ref(node), &crate::read::parse_blocks(&merged))
        {
            return merged;
        }
        carried_over(source, before, after, Splice::Separate, pairing).into_iter()
            .find(|apart| exact(apart) && crate::refdefs::same_definitions(&merged, apart))
            .unwrap_or(merged)
    };
    let (before, after) = (write_with(origin, false), write_with(node, false));
    for plain in candidates(&before, &after) {
        if reads_as(&plain, node) {
            return Some(kept_tight(plain, &before, &after));
        }
    }
    let (before, after) = (write_block(origin), write_block(node));
    for merged in candidates(&before, &after) {
        if reads_as(&merged, node) {
            return Some(kept_tight(merged, &before, &after));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_saved_link(doc: &crate::Document, want: &str, dest: &str) {
        let saved = doc.save();
        assert_eq!(saved, want);
        let back = crate::Document::open(&saved);
        let path = crate::edit::TextPath::top(back.blocks.len() - 1);
        assert_eq!(back.flat(&path).unwrap().link_ranges()[0].1.dest, dest);
    }

    #[test]
    fn the_best_pairs_have_the_highest_score_then_the_most_then_the_first() {
        let of = |scores: [[Option<usize>; 2]; 2]| best_pairs(2, 2, |r, c| scores[r][c].map(|s| (s, 0)));
        assert_eq!(of([[Some(1), Some(3)], [Some(1), Some(1)]]), [(0, 1)]);
        assert_eq!(of([[Some(1), Some(2)], [None, Some(1)]]), [(0, 0), (1, 1)]);
        assert_eq!(of([[Some(0), None], [Some(0), None]]), [(0, 0)]);
        assert_eq!(of([[None, None], [None, Some(0)]]), [(1, 1)]);
        assert!(of([[None; 2]; 2]).is_empty());
        // The second score breaks ties only after the primary score and pair count.
        let tied = |scores: [[Option<(usize, usize)>; 2]; 2]| best_pairs(2, 2, |r, c| scores[r][c]);
        assert_eq!(tied([[Some((1, 0)), Some((1, 1))], [Some((1, 1)), None]]), [(1, 0)]);
        assert_eq!(tied([[Some((1, 0)), Some((1, 0))], [None, Some((1, 1))]]), [(0, 0), (1, 1)]);
        assert_eq!(tied([[Some((1, 0)), None], [Some((1, 1)), None]]), [(1, 0)]);
    }

    #[test]
    fn enough_overlap_requires_half_of_the_shorter() {
        assert_eq!(enough_overlap(0, 0, 3), 0);
        assert_eq!(enough_overlap(1, 3, 5), 0);
        assert_eq!(enough_overlap(2, 3, 5), 2);
        assert_eq!(enough_overlap(1, 2, 5), 1);
        assert_eq!(enough_overlap(1, 5, 2), 1);
    }

    #[test]
    fn edits_across_items_keep_both_definitions_in_order() {
        for eol in ["\n", "\r\n"] {
            let src = "- A\n- [r]: /one\n  B\n- [r]: /two\n  C\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            for i in [0, 1] {
                let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(i, 0)], cell: None };
                doc.insert_text(&crate::edit::Caret { path, at: 1 }, "!");
            }
            let want = "- A!\n- [r]: /one\n  B!\n- [r]: /two\n  C\n\n[go][r]";
            assert_saved_link(&doc, &want.replace('\n', eol), "/one");
        }
    }

    #[test]
    fn lifting_the_first_definition_keeps_it_ahead_of_the_second() {
        for other in ["/two", "/one"] {
            let src = format!("- [r]: /one\n  A\n- [r]: {other}\n  B\n\n[go][r]");
            let mut doc = crate::Document::open(&src);
            let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            doc.outdent(&crate::edit::Caret { path, at: 0 }).unwrap();
            let want = format!("[r]: /one\n\nA\n\n- [r]: {other}\n  B\n\n[go][r]");
            assert_saved_link(&doc, &want, "/one");
        }
    }

    #[test]
    fn replacing_a_list_recovers_every_definition_in_source_order() {
        let src = "- [R]: /one\n  A\n- [r]: /two\n  B\n- [r]: /two\n  C\n\n[go][r]";
        let mut doc = crate::Document::open(src);
        doc.blocks[0].block = crate::read::parse_blocks("+ new").remove(0);
        assert_saved_link(&doc, "+ new\n\n[R]: /one\n\n[r]: /two\n\n[r]: /two\n\n[go][r]", "/one");
    }

    #[test]
    fn changing_children_keeps_their_parents_definitions_in_order() {
        for eol in ["\n", "\r\n"] {
            for second in ["", "- [r]: /two\n  B\n  - other\n"] {
                let src = format!("- [r]: /url\n  B\n  - sub\n{second}- Z\n\n[go][r]").replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let steps = vec![Step::List(0, 1), Step::List(0, 0)];
                let path = crate::edit::TextPath { block: 0, steps, cell: None };
                doc.insert_text(&crate::edit::Caret { path, at: 3 }, "!");
                let Block::List { items, .. } = &mut doc.blocks[0].block else { panic!() };
                items.insert(0, crate::model::ListItem::new(None, crate::read::parse_blocks("Bnew")));
                let want = format!("- Bnew\n- [r]: /url\n  B\n  - sub!\n{second}- Z\n\n[go][r]");
                assert_saved_link(&doc, &want.replace('\n', eol), "/url");
            }
        }
    }

    #[test]
    fn splitting_equal_items_keeps_each_ends_own_source() {
        use crate::block_edit::Structure;
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            for (src, i, want) in [
                ("- [r]: /one\n  X\n- Mid\n- X", 1, "- [r]: /one\n  X\n\nMid\n\n- X"),
                ("- [r]: /one\n  X\n- Mid\n- [r]: /two\n  X", 1,
                 "- [r]: /one\n  X\n\nMid\n\n- [r]: /two\n  X"),
                ("- [r]: /one\n  X\n- X", 0, "[r]: /one\n\nX\n\n- X"),
            ] {
                let src = format!("{src}\n\n[go][r]").replace('\n', eol);
                let want = format!("{want}\n\n[go][r]").replace('\n', eol);
                for toolbar in [false, true] {
                    let mut doc = crate::Document::open(&src);
                    let path = TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
                    let c = Caret { path, at: 0 };
                    if toolbar {
                        doc.toggle_structure(&c, &c, Structure::Bullet).unwrap();
                    } else {
                        doc.outdent(&c).unwrap();
                    }
                    assert_saved_link(&doc, &want, "/one");
                }
            }
        }
    }

    #[test]
    fn splitting_a_list_twice_keeps_every_parts_own_source() {
        use crate::edit::{Caret, TextPath};
        let src = "- [a]: /one\n  X\n- M1\n- [r]: /two\n  X\n- M2\n- [c]: /three\n  X\n\n[go][r]";
        let mut doc = crate::Document::open(src);
        for block in [0, 2] {
            let path = TextPath { steps: vec![Step::List(1, 0)], ..TextPath::top(block) };
            doc.outdent(&Caret { path, at: 0 }).unwrap();
        }
        let want = "- [a]: /one\n  X\n\nM1\n\n- [r]: /two\n  X\n\nM2\n\n- [c]: /three\n  X\n\n[go][r]";
        assert_saved_link(&doc, want, "/two");
    }

    #[test]
    fn deleting_an_item_after_a_split_keeps_the_next_items_definition() {
        use crate::edit::{Caret, TextPath};
        let mut doc = crate::Document::open("- [a]: /one\n  A\n- [r]: /two\n  B\n- C\n\n[go][r]");
        let path = TextPath { steps: vec![Step::List(2, 0)], ..TextPath::top(0) };
        doc.outdent(&Caret { path, at: 0 }).unwrap();
        let Block::List { items, .. } = &mut doc.blocks[0].block else { panic!() };
        items.remove(0);
        assert_saved_link(&doc, "- [r]: /two\n  B\n\n[a]: /one\n\nC\n\n[go][r]", "/two");
    }

    #[test]
    fn a_split_list_keeps_each_definition_when_items_come_or_hold_several_blocks() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            for (src, item, added, want) in [
                (
                    "- [a]: /one\n  X\n- M\n- [r]: /two\n  X", 1, true,
                    "- [a]: /one\n  X\n- N\n\nM\n\n- [r]: /two\n  X",
                ),
                (
                    "- A\n- [a]: /one\n  X\n- M\n\n  M2\n- [r]: /two\n  X", 2, false,
                    "- A\n- [a]: /one\n  X\n\nM\n\nM2\n\n- [r]: /two\n  X",
                ),
            ] {
                let src = format!("{src}\n\n[go][r]").replace('\n', eol);
                let want = format!("{want}\n\n[go][r]").replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let at = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
                doc.outdent(&Caret { path: at(item), at: 0 }).unwrap();
                if added {
                    let new = doc.enter(&Caret { path: at(0), at: 1 });
                    doc.insert_text(&new, "N");
                }
                assert_saved_link(&doc, &want, "/two");
            }
        }
    }

    #[test]
    fn a_split_list_keeps_edited_neighbours_when_another_part_gains_an_item() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- [a]: /one\n  A\n- [m]: /m\n  M\n- [c]: /two\n  _C_ [](/u) x\n- D\n\n[go][a] [go][m] [go][c]".replace('\n', eol);
            let want = "- [a]: /one\n  A\n- N\n\n[m]: /m\n\nM!\n\n- [c]: /two\n  _C!_ [](/u) x\n- D\n\n[go][a] [go][m] [go][c]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let at = |block, i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(block) };
            doc.outdent(&Caret { path: at(0, 1), at: 0 }).unwrap();
            let new = doc.enter(&Caret { path: at(0, 0), at: 1 });
            doc.insert_text(&new, "N");
            doc.insert_text(&Caret { path: TextPath::top(1), at: 1 }, "!");
            doc.insert_text(&Caret { path: at(2, 0), at: 1 }, "!");
            let saved = doc.save();
            assert_eq!(saved, want);
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs().get("a"), Some(("/one", "")));
            assert_eq!(back.ref_defs().get("m"), Some(("/m", "")));
            assert_eq!(back.ref_defs().get("c"), Some(("/two", "")));
            assert_eq!(back.save(), saved);

            let src = "- A\n- [b]: /one\n  _B_\n- [m]: /m\n  M\n- [d]: /two\n  D\n\n[go][b] [go][m] [go][d]".replace('\n', eol);
            let want = "- A\n- [b]: /one\n  _B!_\n\n[m]: /m\n\nM!\n\n- N\n- [d]: /two\n  D\n\n[go][b] [go][m] [go][d]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            doc.outdent(&Caret { path: at(0, 2), at: 0 }).unwrap();
            doc.insert_text(&Caret { path: at(0, 1), at: 1 }, "!");
            doc.insert_text(&Caret { path: TextPath::top(1), at: 1 }, "!");
            let Block::List { items, .. } = &mut doc.blocks[2].block else { panic!() };
            items.insert(0, crate::model::ListItem::new(None, crate::read::parse_blocks("N")));
            let saved = doc.save();
            assert_eq!(saved, want);
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs().get("b"), Some(("/one", "")));
            assert_eq!(back.ref_defs().get("m"), Some(("/m", "")));
            assert_eq!(back.ref_defs().get("d"), Some(("/two", "")));
            assert_eq!(back.save(), saved);
        }
    }

    #[test]
    fn an_item_edited_at_both_ends_keeps_its_definition_beside_a_new_paragraph() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- A\n- [b]: /one\n  see the plan\n\n[go][b]".replace('\n', eol);
            let want = "- A\n- [b]: /one\n  See the plan.\n\nNew\n\n[go][b]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let item = TextPath { steps: vec![Step::List(1, 0)], ..TextPath::top(0) };
            let empty = doc.enter(&Caret { path: item.clone(), at: 12 });
            let below = doc.enter(&empty);
            assert_eq!(below.path, TextPath::top(1));
            doc.insert_text(&below, "New");
            doc.insert_text(&Caret { path: item.clone(), at: 12 }, ".");
            let start = doc.delete_range(&item, 0, 1);
            doc.insert_text(&start, "S");
            let saved = doc.save();
            assert_eq!(saved, want);
            assert_eq!(crate::Document::open(&saved).ref_defs().get("b"), Some(("/one", "")));
        }
    }

    #[test]
    fn a_rewritten_item_keeps_its_place_unless_a_lifted_one_may_have_it() {
        let ranges = |old: &str, parts: &[&str]| {
            let origin = crate::read::parse_blocks(old).remove(0);
            let parts: Vec<Block> = parts.iter().map(|p| crate::read::parse_blocks(p).remove(0)).collect();
            split_ranges(&origin, &parts.iter().collect::<Vec<_>>())
        };
        // One child left and one part without any: the paragraph is the new text.
        assert_eq!(ranges("- A\n- alpha", &["- A\n- one two", "New"]), [Some(0..2), None]);
        // Two children left: the first is the lifted one.
        assert_eq!(
            ranges("- A\n- alpha\n- beta\n- D", &["- A", "one", "- two\n- N\n- D"]),
            [Some(0..1), None, Some(2..4)]
        );
        // Both paragraphs come from the one lifted item.
        assert_eq!(
            ranges("- A\n- lifted\n\n  other\n- beta\n- D", &["- A", "lifted", "other", "- two\n- N\n- D"]),
            [Some(0..1), Some(1..2), None, Some(2..4)]
        );
    }

    #[test]
    fn splitting_equal_items_and_deleting_the_separator_keeps_each_ends_source() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- [a]: /one\n  _X_\n- [b]: /two\n  *X*\n- M\n- [r]: /three\n  _X_\n\n[go][a] [go][b] [go][r]".replace('\n', eol);
            let want = "- [a]: /one\n  _X_\n\n[b]: /two\n\n- [r]: /three\n  _X_\n\n[go][a] [go][b] [go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let path = TextPath { steps: vec![Step::List(2, 0)], ..TextPath::top(0) };
            doc.outdent(&Caret { path, at: 0 }).unwrap();
            doc.delete_node(&TextPath::top(1)).unwrap();
            let Block::List { items, .. } = &mut doc.blocks[0].block else { panic!() };
            items.remove(1);
            let saved = doc.save();
            assert_eq!(saved, want);
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs().get("a"), Some(("/one", "")));
            assert_eq!(back.ref_defs().get("b"), Some(("/two", "")));
            assert_eq!(back.ref_defs().get("r"), Some(("/three", "")));
            assert_eq!(back.save(), saved);
        }
    }

    #[test]
    fn an_item_that_opens_with_a_quoted_list_does_not_stop_the_pairing() {
        for eol in ["\n", "\r\n"] {
            let src = "- [r]: /url\n  > - q\n  - sub\n- _b_\n- Z\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            for (steps, at) in [(vec![Step::List(0, 1), Step::List(0, 0)], 3), (vec![Step::List(2, 0)], 1)] {
                let path = crate::edit::TextPath { block: 0, steps, cell: None };
                doc.insert_text(&crate::edit::Caret { path, at }, "!");
            }
            let Block::List { items, .. } = &mut doc.blocks[0].block else { panic!() };
            items.insert(0, crate::model::ListItem::new(None, crate::read::parse_blocks("N")));
            let want = "- N\n- [r]: /url\n  > - q\n  - sub!\n- _b_\n- Z!\n\n[go][r]";
            assert_saved_link(&doc, &want.replace('\n', eol), "/url");
        }
    }

    #[test]
    fn indenting_an_item_with_a_table_keeps_the_other_items() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- A\n\n- B\n\n  | H |\n  | --- |\n\n- [r]: /url\n  _C_\n\n- D\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let at = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
            doc.insert_text(&Caret { path: at(3), at: 1 }, "!");
            doc.indent(&Caret { path: at(1), at: 0 }).unwrap();
            let want = "- A\n\n  - B\n\n    | H |\n    | --- |\n\n- [r]: /url\n  _C_\n\n- D!\n\n[go][r]";
            assert_saved_link(&doc, &want.replace('\n', eol), "/url");
        }
    }

    #[test]
    fn a_definition_put_back_after_a_split_does_not_change_the_target() {
        use crate::edit::{Caret, TextPath};
        for (src, lifted, (block, deleted), want) in [
            (
                "- [r]: /one\n  A\n- [r]: /two\n  B\n- M", 2, (0, 0),
                "[r]: /one\n\n- [r]: /two\n  B\n\nM",
            ),
            (
                "- M\n- [r]: /one\n  B\n- [r]: /two\n  C", 0, (1, 1),
                "M\n\n- [r]: /one\n  B\n\n[r]: /two",
            ),
        ] {
            for eol in ["\n", "\r\n"] {
                let mut doc = crate::Document::open(&format!("{src}\n\n[go][r]").replace('\n', eol));
                let path = TextPath { steps: vec![Step::List(lifted, 0)], ..TextPath::top(0) };
                doc.outdent(&Caret { path, at: 0 }).unwrap();
                let list: &mut Block = &mut doc.blocks[block].block;
                let Block::List { items, .. } = list else { panic!() };
                items.remove(deleted);
                assert_saved_link(&doc, &format!("{want}\n\n[go][r]").replace('\n', eol), "/one");
            }
        }
    }

    #[test]
    fn edits_in_two_items_keep_a_list_with_code_right_under_text_tight() {
        for eol in ["\n", "\r\n"] {
            for (first, last) in [("- A", "- [r]: /url\n  _C_"), ("- [r]: /url\n  A", "- _C_")] {
                let src = format!("{first}\n  ```\n  x\n  ```\n- B\n{last}\n\n[go][r]").replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                for item in [0, 1] {
                    let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(item, 0)], cell: None };
                    doc.insert_text(&crate::edit::Caret { path, at: 1 }, "!");
                }
                assert_saved_link(&doc, &src.replace('A', "A!").replace('B', "B!"), "/url");
                assert_eq!(crate::Document::open(&doc.save()).blocks[0].block, doc.blocks[0].block);
            }
        }
    }

    #[test]
    fn deleting_an_item_keeps_the_source_of_one_with_equal_text() {
        let src = "- [a]: /one\n  _B_\n  - sub1\n- [r]: /two\n  *B*\n  - sub2\n\n[go][r]";
        let mut doc = crate::Document::open(src);
        let Block::List { items, .. } = &mut doc.blocks[0].block else { panic!() };
        items.remove(0);
        assert_saved_link(&doc, "- [r]: /two\n  *B*\n  - sub2\n\n[a]: /one\n\n[go][r]", "/two");
    }

    #[test]
    fn a_table_goes_into_an_item_the_writer_spells_differently() {
        for (src, want) in [
            ("- _Hello_ world", "- _Hello_\n\n  | H |\n  | --- |\n\n  world"),
            ("- a &amp; b world", "- a &amp; b\n\n  | H |\n  | --- |\n\n  world"),
        ] {
            let origin = crate::read::parse_blocks(src).remove(0);
            let node = crate::read::parse_blocks(want).remove(0);
            assert!(!is_lossy_table_rewrite(src, &origin, &node), "{src}");
            assert_eq!(merge(src, &origin, &node), want);
        }
    }

    #[test]
    fn splitting_a_quote_keeps_the_definition_above_a_paragraph() {
        use crate::block_edit::Structure;
        use crate::edit::{Caret, TextPath};
        let mut doc = crate::Document::open("> X\n>\n> Mid\n>\n> [r]: /two\n> X\n\n[go][r]");
        let path = TextPath { steps: vec![Step::Quote(1)], ..TextPath::top(0) };
        let c = Caret { path, at: 0 };
        doc.toggle_structure(&c, &c, Structure::Quote).unwrap();
        // Both paragraphs read the same, so the definition is put back on its own.
        assert_saved_link(&doc, "> X\n\nMid\n\n> [r]: /two\n>\n> X\n\n[go][r]", "/two");
    }

    #[test]
    fn splitting_a_quote_keeps_each_lists_own_definition() {
        use crate::block_edit::Structure;
        use crate::edit::{Caret, TextPath};
        let src = "> - [r]: /one\n>   X\n>\n> Mid\n>\n> - [r]: /two\n>   X\n\n[go][r]";
        let mut doc = crate::Document::open(src);
        let path = TextPath { steps: vec![Step::Quote(1)], ..TextPath::top(0) };
        let c = Caret { path, at: 0 };
        doc.toggle_structure(&c, &c, Structure::Quote).unwrap();
        let want = "> - [r]: /one\n>   X\n\nMid\n\n> - [r]: /two\n>   X\n\n[go][r]";
        assert_saved_link(&doc, want, "/one");
    }

    #[test]
    fn edits_on_both_sides_of_an_item_keep_its_source() {
        for eol in ["\n", "\r\n"] {
            let src = "- first\n- [r]: /url\n  _b_\n-   foo_bar\n- last\n\n[go][r]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            for item in [0, 3] {
                let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(item, 0)], cell: None };
                doc.insert_text(&crate::edit::Caret { path, at: 0 }, "x");
            }
            let saved = doc.save();
            assert_eq!(saved, src.replace("first", "xfirst").replace("last", "xlast"));
            let back = crate::Document::open(&saved);
            assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn quote_and_code_lines_at_the_end_of_an_item_stay_with_it() {
        for eol in ["\n", "\r\n"] {
            for (prefix, middle, gap) in [
                ("", "- keep _b_\n  >", "\n"),
                ("", "- >\n  >", "\n"),
                ("", "- > _a_\n  > >", "\n"),
                ("", "- keep _b_\n  >\n  [r]: /url", "\n"),
                ("", "- [r]: /url\n  >", "\n"),
                ("", "- keep _b_\n\n  > q\n  >", "\n\n"),
                ("", "- keep _b_\n\n  >     a\n  >     >", "\n\n"),
                ("", "-   keep _b_\n\n        x\n        >", "\n\n"),
                ("> ", "- keep _b_\n>   >", "\n"),
                ("> > ", "- keep _b_\n> >   >", "\n> >\n"),
            ] {
                let src = format!("{prefix}- first{gap}{prefix}{middle}{gap}{prefix}- last\n").replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                for item in [0, 2] {
                    let mut steps = vec![Step::Quote(0); prefix.matches('>').count()];
                    steps.push(Step::List(item, 0));
                    let path = crate::edit::TextPath { block: 0, steps, cell: None };
                    doc.insert_text(&crate::edit::Caret { path, at: 0 }, "x");
                }
                assert_eq!(doc.save(), src.replace("first", "xfirst").replace("last", "xlast"), "{src:?}");
            }
        }
    }

    #[test]
    fn removing_a_sublist_and_splitting_its_parent_renumbers_the_following_items() {
        for eol in ["\n", "\r\n"] {
            let src = "1. xy\n   - sub\n2. [r]: /url\n   _b_\n3. last\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let path = |child| crate::edit::TextPath { block: 0, steps: vec![Step::List(0, child)], cell: None };
            doc.delete_node(&path(1)).unwrap();
            doc.enter(&crate::edit::Caret { path: path(0), at: 1 });
            assert_eq!(doc.save(), "1. x\n2. y\n3. [r]: /url\n   _b_\n4. last\n".replace('\n', eol));
        }
    }

    #[test]
    fn wider_numbers_indent_the_rest_of_the_item_including_its_definition() {
        for eol in ["\n", "\r\n"] {
            let src = "1. xy\n2. [r]: /url\n   _b_\n3. c\n4. d\n5. e\n6. f\n7. g\n8. h\n9. [s]: /end\n   _i_\n";
            let want = " 1. x\n 2. y\n 3. [r]: /url\n    _b_\n 4. c\n 5. d\n 6. e\n 7. f\n 8. g\n 9. h\n10. [s]: /end\n    _i_\n";
            let src = src.replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, want.replace('\n', eol));
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs(), doc.ref_defs());
            assert_eq!(back.blocks[0].block, doc.blocks[0].block);
        }
    }

    #[test]
    fn wider_numbers_reindent_unordered_sublists_and_keep_definitions() {
        for eol in ["\n", "\r\n"] {
            let src = "1. xy\n2. parent\n   - [r]: /url\n     _sub_\n3. c\n4. d\n5. e\n6. f\n7. g\n8. h\n9. i\n\n[go][r]\n";
            let want = " 1. x\n 2. y\n 3. parent!\n    - [r]: /url\n      _sub_\n 4. c\n 5. d\n 6. e\n 7. f\n 8. g\n 9. h\n10. i\n\n[go][r]\n";
            let src = src.replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let parent = crate::edit::TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
            doc.insert_text(&crate::edit::Caret { path: parent, at: "parent".len() }, "!");
            let first = crate::edit::TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path: first, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, want.replace('\n', eol));
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs(), doc.ref_defs());
            assert_eq!(back.blocks[0].block, doc.blocks[0].block);
            assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn tab_indented_ordered_lists_use_display_columns() {
        for eol in ["\n", "\r\n"] {
            for (src, want, steps) in [
                (
                    "- parent\n\t1. xy\n\t2. [r]: /url\n\t   _b_\n\n[go][r]\n",
                    "- parent\n\t1. x\n  2. y\n  3. [r]: /url\n     _b_\n\n[go][r]\n",
                    vec![Step::List(0, 1), Step::List(0, 0)],
                ),
                (
                    ">\t1. xy\n>\t2. [r]: /url\n>\t   _b_\n\n[go][r]\n",
                    ">\t1. x\n>\t2. y\n> 3. [r]: /url\n>    _b_\n\n[go][r]\n",
                    vec![Step::Quote(0), Step::List(0, 0)],
                ),
            ] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                let path = crate::edit::TextPath { block: 0, steps, cell: None };
                doc.enter(&crate::edit::Caret { path, at: 1 });
                let saved = doc.save();
                assert_eq!(saved, want.replace('\n', eol));
                let back = crate::Document::open(&saved);
                assert_eq!(back.ref_defs(), doc.ref_defs());
                assert_eq!(back.blocks[0].block, doc.blocks[0].block);
                assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
            }
        }
    }

    #[test]
    fn inserting_after_a_fence_keeps_the_middle_item_verbatim() {
        use crate::edit::{Caret, TextPath};
        for def in ["[//]: # (note)", "[r]: /unused"] {
            let src = format!("- First\n- {def}\n  Middle\n- ```\n  code\n  ```\n- Last\n");
            let mut doc = crate::Document::open(&src);
            for (i, at) in [(0, 5), (3, 4)] {
                let path = TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
                doc.insert_text(&Caret { path, at }, "!");
            }
            let code = TextPath { steps: vec![Step::List(2, 0)], ..TextPath::top(0) };
            let table = Block::Raw { source: "| H |\n| --- |".into(), kind: RawKind::Table };
            doc.place_block_after(&code, table).unwrap();
            let want = format!("- First!\n- {def}\n  Middle\n- ```\n  code\n  ```\n  | H |\n  | --- |\n- Last!\n");
            assert_eq!(doc.save(), want);
        }
    }

    #[test]
    fn a_table_splice_in_details_cannot_erase_an_empty_link() {
        use crate::edit::{Caret, TextPath};
        let src = "<details open>\n<summary>Summary</summary>\n\n123. Item\n\n     | Existing |\n     | --- |\n\n     Middle [](agenda.md)\n\n     ```text\n     sample\n     ```\n\n     After\n\n</details>\n";
        let child = |i| TextPath { steps: vec![Step::Details(1), Step::List(0, i)], ..TextPath::top(0) };
        let mut doc = crate::Document::open(src);
        doc.delete_table(&child(1)).unwrap();
        let caret = Caret { path: child(3), at: 0 };
        let clip = "| Replacement |\n| --- |";
        let mut candidate = doc.clone();
        candidate.insert_blocks_at(&caret.path, true, crate::read::parse_blocks(clip));
        assert!(!candidate.table_insert_round_trips(&doc));
        assert_eq!(doc.paste(&caret, clip), caret);
        let want = src.replace("     | Existing |\n     | --- |\n\n", "");
        assert_eq!(doc.save(), want);
        let saved = doc.save();
        let back = crate::Document::open(&saved);
        assert_eq!(empty_label_links(&saved, back.ref_defs()), vec!["[](agenda.md)"]);
        assert!(Parser::new_ext(&saved, crate::read::options()).any(|event| {
            matches!(event, Event::Start(Tag::Link { dest_url, .. }) if &*dest_url == "agenda.md")
        }));

        let mut plain = crate::Document::open(src);
        let caret = Caret { path: child(4), at: 0 };
        plain.paste(&caret, clip);
        let want = src.replace("     After", "     | Replacement |\n     | --- |\n\n     After");
        assert_eq!(plain.save(), want);
    }

    #[test]
    fn a_table_splice_in_details_cannot_remove_the_first_target() {
        use crate::edit::{Caret, TextPath};
        let src = "<details open>\n<summary>Summary</summary>\n\n123. Item\n\n     | Existing |\n     | --- |\n\n     Keep\n\n     [r]: /one\n     Middle\n\n     ```text\n     sample\n     ```\n\n     After\n\n124. [r]: /two\n     Tail\n\n</details>\n\n[go][r]";
        let child = |i| TextPath { steps: vec![Step::Details(1), Step::List(0, i)], ..TextPath::top(0) };
        let mut doc = crate::Document::open(src);
        doc.delete_table(&child(1)).unwrap();
        let caret = Caret { path: child(4), at: 0 };
        let clip = "| Replacement |\n| --- |";
        let mut candidate = doc.clone();
        candidate.insert_blocks_at(&caret.path, true, crate::read::parse_blocks(clip));
        assert!(!candidate.table_insert_round_trips(&doc));
        assert_eq!(doc.paste(&caret, clip), caret);
        let want = src.replace("     | Existing |\n     | --- |\n\n", "");
        assert_saved_link(&doc, &want, "/one");
    }

    #[test]
    fn a_table_after_a_fence_keeps_definitions_between_earlier_edits() {
        for eol in ["\n", "\r\n"] {
            let src = "- First\n- [//]: # (comment)\n  Middle\n- ```\n  code\n  ```\n- Last\n".replace('\n', eol);
            let origin = crate::read::parse_blocks(&src).remove(0);
            let mut node = origin.clone();
            let Block::List { items, .. } = &mut node else { panic!("{node:?}") };
            for (item, text) in [(0, "- First!"), (3, "- Last!")] {
                let Block::List { items: edited, .. } = crate::read::parse_blocks(text).remove(0) else { panic!() };
                items[item].blocks = edited[0].blocks.clone();
            }
            items[2].blocks.push(Block::Raw { source: "| H |\n| --- |".into(), kind: RawKind::Table });
            let merged = merge(&src, &origin, &node);
            assert!(merged.contains("[//]: # (comment)"), "{merged:?}");
            for text in ["First!", "Middle", "Last!", "| H |"] {
                assert!(merged.contains(text), "{merged:?}");
            }
        }
    }

    #[test]
    fn quoted_list_with_lazy_continuation_reindents_and_keeps_definition() {
        for eol in ["\n", "\r\n"] {
            let src = "> 1. xy\n> 2. [r]: /url\n>    first line\nlazy _b_\n> 3. c\n> 4. d\n> 5. e\n> 6. f\n> 7. g\n> 8. h\n> 9. i\n\n[go][r]\n";
            let want = ">  1. x\n>  2. y\n>  3. [r]: /url\n>     first line\nlazy _b_\n>  4. c\n>  5. d\n>  6. e\n>  7. f\n>  8. g\n>  9. h\n> 10. i\n\n[go][r]\n";
            let src = src.replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let path = crate::edit::TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, want.replace('\n', eol));
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs(), doc.ref_defs());
            assert_eq!(back.blocks[0].block, doc.blocks[0].block);
            assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn renumbering_keeps_an_items_definition_and_emphasis() {
        for eol in ["\n", "\r\n"] {
            let src = "1. xy\n2. [r]: /url\n   _b_\n3. last\n\n[go][r]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let path = crate::edit::TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            doc.enter(&crate::edit::Caret { path, at: 1 });
            let saved = doc.save();
            assert_eq!(saved, "1. x\n2. y\n3. [r]: /url\n   _b_\n4. last\n\n[go][r]\n".replace('\n', eol));
            let back = crate::Document::open(&saved);
            assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
        }
    }

    #[test]
    fn replacing_a_list_keeps_definitions_missing_from_the_new_writing() {
        for eol in ["\n", "\r\n"] {
            let src = "- [r]: /url \"title\"\n  old\n\n[go][r]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            doc.blocks[0].block = crate::read::parse_blocks("+ new").remove(0);
            let saved = doc.save();
            assert_eq!(saved, "+ new\n\n[r]: /url \"title\"\n\n[go][r]\n".replace('\n', eol));
            let back = crate::Document::open(&saved);
            let links = back.flat(&crate::edit::TextPath::top(2)).unwrap().link_ranges();
            assert_eq!(links[0].1.dest, "/url");
            assert_eq!(links[0].1.title, "title");
        }
    }

    #[test]
    fn recovered_definitions_read_alone_without_their_container_prefixes() {
        for eol in ["\n", "\r\n"] {
            for (src, label) in [
                ("> - [r]:\n>   /url\n>   old", "r"),
                ("> - [r]: /url\n>   \"Title\"\n>   old", "r"),
                ("> - [my\n>   ref]: /url\n>   old", "my ref"),
                ("- [r]: /url \"a\n  b\"\n  old", "r"),
                ("- > - [r]:\n  >   <a b>\n  >   old", "r"),
            ] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                assert!(doc.ref_defs().get(label).is_some(), "{src:?}");
                doc.blocks[0].block = crate::read::parse_blocks("+ new").remove(0);
                let saved = doc.save();
                let definition = saved.strip_prefix(&format!("+ new{eol}{eol}")).unwrap();
                assert!(crate::refdefs::is_link_ref_def_source(definition), "{saved:?}");
                assert_eq!(&crate::refdefs::extract(definition), doc.ref_defs(), "{src:?}");
                assert_eq!(crate::Document::open(&saved).ref_defs(), doc.ref_defs());
            }
            let src = "a\n\n- [r]: /url\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            doc.blocks[1].block = crate::read::parse_blocks("+ new").remove(0);
            assert_eq!(doc.save(), "a\n\n+ new\n\n[r]: /url\n".replace('\n', eol));
        }
    }

    #[test]
    fn recovered_definitions_prepend_before_unclosed_blocks_when_safe() {
        for eol in ["\n", "\r\n"] {
            for raw in ["```\ncode", "~~~\ncode", "<!-- unclosed", "<pre>\nunclosed"] {
                let src = "- [r]: /url \"title\"\n  old\n\n[go][r]\n".replace('\n', eol);
                let raw = raw.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                doc.blocks[0].block = crate::read::parse_blocks(&raw).remove(0);
                let saved = doc.save();
                assert_eq!(saved, format!("[r]: /url \"title\"{eol}{eol}{raw}{eol}{eol}[go][r]{eol}"));
                let back = crate::Document::open(&saved);
                assert_eq!(back.ref_defs().get("r"), Some(("/url", "title")));
            }

            // Prepending must not break leading front matter.
            let src = "- [r]: /url\n  old".replace('\n', eol);
            let origin = crate::read::parse_blocks(&src).remove(0);
            let fm = "---\ntitle: x\n---\n\n```\ncode".replace('\n', eol);
            let mut written = fm.clone();
            crate::refdefs::keep_missing_with(&src, &origin, &mut written, None, false);
            assert_eq!(written, fm);
            assert!(crate::Document::open(&written).is_frontmatter(&crate::edit::TextPath::top(0)));

            // Prepending keeps a definition already written in the new block.
            let src = "- [r]: /old\n- [s]: /kept\n  old\n\n[old][r] [kept][s]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            doc.blocks[0].block = Block::Raw {
                kind: RawKind::Other,
                source: "[r]: /new\n\n```\ncode".replace('\n', eol),
            };
            let saved = doc.save();
            assert_eq!(
                saved,
                format!("[s]: /kept{eol}{eol}[r]: /new{eol}{eol}```{eol}code{eol}{eol}[old][r] [kept][s]{eol}")
            );
            let back = crate::Document::open(&saved);
            assert_eq!(back.ref_defs().get("r"), Some(("/new", "")));
            assert_eq!(back.ref_defs().get("s"), Some(("/kept", "")));
        }
    }

    #[test]
    fn deleting_or_renaming_a_definition_block_inside_a_quote_removes_the_old_label() {
        for eol in ["\n", "\r\n"] {
            for (src, steps) in [
                ("> Text\n>\n> [r]: /url", vec![Step::Quote(1)]),
                ("- > Text\n  >\n  > [r]: /url", vec![Step::List(0, 0), Step::Quote(1)]),
                ("<details open>\n<summary>S</summary>\n\n> Text\n>\n> [r]: /url\n\n</details>",
                    vec![Step::Details(1), Step::Quote(1)]),
                ("<div class=\"columns\">\n<div class=\"column\">\n\n> Text\n>\n> [r]: /url\n\n</div>\n<div class=\"column\">\n\nOther\n\n</div>\n</div>",
                    vec![Step::Column(0, 0), Step::Quote(1)]),
            ] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                let path = crate::edit::TextPath { block: 0, steps, cell: None };
                let Some(Block::Raw { kind: RawKind::Other, source }) = doc.node_mut(&path) else {
                    panic!("missing definition block in {src:?}");
                };
                *source = "[new]: /url".to_string();
                assert_eq!(doc.save(), src.replace("[r]", "[new]"));
                doc.delete_node(&path).unwrap();
                let saved = doc.save();
                assert!(saved.contains("Text") && !saved.contains("/url"), "{saved:?}");
                assert!(crate::refdefs::extract(&saved).is_empty());
            }
        }
    }

    #[test]
    fn splices_carry_an_edit_into_differently_written_source() {
        // Source writes emphasis with underscores; the writer uses stars.
        let out = splices("a _b_ c", "a *b* c", "a *b* cd");
        assert_eq!(out, vec!["a _b_ cd".to_string()]);
    }

    #[test]
    fn text_added_at_a_crlf_line_end_stays_on_its_line() {
        let out = splices("- one\r\n- two", "- one\n- two", "- one!\n- two");
        assert_eq!(out, vec!["- one!\r\n- two".to_string()]);
        // Also where the text before it is written differently.
        let out = splices("- a _b_\r\n- c", "- a *b*\n- c", "- a *b*!\n- c");
        assert_eq!(out, vec!["- a _b_!\r\n- c".to_string()]);
    }

    #[test]
    fn text_removed_above_a_blank_line_the_source_lacks_keeps_its_line_break() {
        let (before, after) = ("> - text\n>\n>   > Quote", "> - \n>   > Quote");
        assert_eq!(splices("> - text\n>   > Quote", before, after), vec![after.to_string()]);
        let crlf = splices("> - text\r\n>   > Quote", before, after);
        assert_eq!(crlf, vec!["> - \r\n>   > Quote".to_string()]);
        // Text added there stays on its line.
        let added = splices("> - text\r\n>   > Quote", before, "> - textfoo\n>   > Quote");
        assert_eq!(added, vec!["> - textfoo\r\n>   > Quote".to_string()]);
        // Only the text of the gap is kept, not what repeats before it.
        assert_eq!(splices("x1\n\ny", "x1\n\n\ny", "x2\ny"), vec!["x2\ny".to_string()]);
    }

    /// The list under or after what is deleted is loose, the one that stood in its place tight, or
    /// the other way round.
    #[test]
    fn a_deletion_leaves_the_spacing_and_spelling_of_the_lists_after_it() {
        let loose = "- loose 1 _a_\n\n- loose 2 _b_\n\n  para 2 _c_\n";
        let tight = "- tight 1 _x_\n- tight 2\n";
        let under = |prefix: &str, text: &str| -> String {
            text.lines().map(|l| if l.is_empty() { format!("{}\n", prefix.trim_end()) } else { format!("{prefix}{l}\n") }).collect()
        };
        for (first, second) in [(tight, loose), (loose, tight), ("- sub\n", loose)] {
            let kept = format!("- second\n{}", under("  ", second));
            let list = (format!("- first\n{}{kept}", under("  ", first)), kept);
            let kept = under("> ", &second.replace("- ", "* "));
            let quote = (format!("{}>\n{kept}", under("> ", first)), kept);
            for (src, want) in [list, quote] {
                let block = |text: &str| crate::read::parse_blocks(text).remove(0);
                let src = src.trim_end();
                assert_eq!(merge(src, &block(src), &block(&want)), want.trim_end(), "from {src:?}");
            }
        }
    }

    #[test]
    fn moving_adding_or_removing_items_never_pairs_unrelated_sublists_in_spaced_as() {
        let block = |text: &str| crate::read::parse_blocks(text).remove(0);
        for eol in ["\n", "\r\n"] {
            // Reordering an item with a loose sublist past an edited tight sublist keeps the tight one tight.
            let src = "- first\n  - a\n\n  - b\n- second\n  - c\n  - d".replace('\n', eol);
            let want = "- second\n  - c!\n  - d\n- first\n  - a\n\n  - b".replace('\n', eol);
            let (orig, next) = (block(&src), block(&want));
            assert!(spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next)).is_none(), "{src:?}");
            let saved = merge(&src, &orig, &next);
            let Block::List { items, .. } = block(&saved) else { panic!("{saved:?}") };
            let Some(Block::List { tight: first_tight, .. }) = items[0].blocks.get(1) else { panic!("{saved:?}") };
            let Some(Block::List { tight: second_tight, .. }) = items[1].blocks.get(1) else { panic!("{saved:?}") };
            assert!(*first_tight && !*second_tight, "{saved:?}");

            // Removing one item before and adding one after (same total length) keeps the tight sublist tight.
            let src = "- first\n  - a\n\n  - b\n- second\n  - c\n  - d".replace('\n', eol);
            let want = "- second\n  - c!\n  - d\n- third".replace('\n', eol);
            let (orig, next) = (block(&src), block(&want));
            assert!(spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next)).is_none(), "{src:?}");
            let saved = merge(&src, &orig, &next);
            let Block::List { items, .. } = block(&saved) else { panic!("{saved:?}") };
            let Some(Block::List { tight, .. }) = items[0].blocks.get(1) else { panic!("{saved:?}") };
            assert!(*tight, "{saved:?}");

            // Swapping two lists in a quote and editing the tight one keeps it tight.
            let qsrc = "> - a\n>\n> - b\n>\n> sep\n>\n> - c\n> - d".replace('\n', eol);
            let qwant = "> - c!\n> - d\n>\n> sep\n>\n> - a\n>\n> - b".replace('\n', eol);
            let (qorig, qnext) = (block(&qsrc), block(&qwant));
            assert!(spaced_as(std::slice::from_ref(&qorig), std::slice::from_ref(&qnext)).is_none(), "{qsrc:?}");
            let qsaved = merge(&qsrc, &qorig, &qnext);
            let Block::Quote(qchildren) = block(&qsaved) else { panic!("{qsaved:?}") };
            let Block::List { tight: qfirst_tight, .. } = &qchildren[0] else { panic!("{qsaved:?}") };
            let Block::List { tight: qlast_tight, .. } = &qchildren[2] else { panic!("{qsaved:?}") };
            assert!(*qfirst_tight && !*qlast_tight, "{qsaved:?}");

            // Adding an item before an untouched item still lets spaced_as loosen a surviving later item's sublist.
            let src = "- keep\n- target\n  - ![A](a.png)\n\n  - sub\n  - _b_".replace('\n', eol);
            let orig = block(&src);
            let mut next = orig.clone();
            if let Block::List { items, .. } = &mut next {
                {
                    let Some(Block::List { tight, items: sub, .. }) = items[1].blocks.get_mut(1) else {
                        panic!("expected sublist in {items:?}");
                    };
                    sub[0].blocks = vec![Block::empty_paragraph()];
                    *tight = true;
                }
                items.insert(0, crate::model::ListItem::new(None, vec![block("added")]));
            }
            let Some(spaced) = spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next)) else {
                panic!("expected spaced_as to loosen surviving sublist in {next:?}");
            };
            let Block::List { items, .. } = &spaced[0] else { panic!("{spaced:?}") };
            let Some(Block::List { tight, .. }) = items[2].blocks.get(1) else { panic!("{spaced:?}") };
            assert!(!*tight, "{spaced:?}");

            // Same when the surviving item's first sublist item keeps text after image removal.
            let src = "- keep\n- target\n  - ![A](a.png)\n\n    first\n  - sub\n  - _b_".replace('\n', eol);
            let want = "- added\n- keep\n- target\n  - first\n  - sub\n  - _b_".replace('\n', eol);
            let (orig, next) = (block(&src), block(&want));
            let Some(spaced) = spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next)) else {
                panic!("expected spaced_as to loosen surviving sublist in {want:?}");
            };
            let Block::List { items, .. } = &spaced[0] else { panic!("{spaced:?}") };
            let Some(Block::List { tight, .. }) = items[2].blocks.get(1) else { panic!("{spaced:?}") };
            assert!(!*tight, "{spaced:?}");
        }
    }

    #[test]
    fn list_definitions_stay_once_in_their_own_item_when_splicing_inserts_before_them() {
        let para = |text: &str| crate::read::parse_blocks(text).remove(0);
        let item = |text: &str| crate::model::ListItem::new(None, vec![para(text)]);
        for eol in ["\n", "\r\n"] {
            let cases: Vec<(&str, &str, bool, usize, &str, Vec<(usize, &str)>)> = vec![
                // Quoted example: edit A -> A!, insert Bnew before B, edit Z -> Z!.
                (
                    "> - A\n> - [r]: /url\n>   B\n> - Z\n\n[go][r]\n",
                    "> - A!\n> - Bnew\n> - [r]: /url\n>   B\n> - Z!\n\n[go][r]\n",
                    true, 1, "Bnew", vec![(0, "A!"), (2, "Z!")],
                ),
                // Same list outside a quote, with and without outer edits.
                (
                    "- A\n- [r]: /url\n  B\n- Z\n\n[go][r]\n",
                    "- A!\n- Bnew\n- [r]: /url\n  B\n- Z!\n\n[go][r]\n",
                    false, 1, "Bnew", vec![(0, "A!"), (2, "Z!")],
                ),
                (
                    "- A\n- [r]: /url\n  B\n- Z\n\n[go][r]\n",
                    "- A\n- Bnew\n- [r]: /url\n  B\n- Z\n\n[go][r]\n",
                    false, 1, "Bnew", vec![],
                ),
                // Definition in the first item (unquoted and quoted).
                (
                    "- [r]: /url\n  A\n- Z\n\n[go][r]\n",
                    "- Anew\n- [r]: /url\n  A\n- Z!\n\n[go][r]\n",
                    false, 0, "Anew", vec![(1, "Z!")],
                ),
                (
                    "- [r]: /url\n  A\n- Z\n\n[go][r]\n",
                    "- Anew\n- [r]: /url\n  A\n- Z\n\n[go][r]\n",
                    false, 0, "Anew", vec![],
                ),
                (
                    "> - [r]: /url\n>   A\n> - Z\n\n[go][r]\n",
                    "> - Anew\n> - [r]: /url\n>   A\n> - Z!\n\n[go][r]\n",
                    true, 0, "Anew", vec![(1, "Z!")],
                ),
                (
                    "> - [r]: /url\n>   A\n> - Z\n\n[go][r]\n",
                    "> - Anew\n> - [r]: /url\n>   A\n> - Z\n\n[go][r]\n",
                    true, 0, "Anew", vec![],
                ),
                // Definition in the last item (unquoted and quoted).
                (
                    "- A\n- [r]: /url\n  Z\n\n[go][r]\n",
                    "- A!\n- Znew\n- [r]: /url\n  Z\n\n[go][r]\n",
                    false, 1, "Znew", vec![(0, "A!")],
                ),
                (
                    "- A\n- [r]: /url\n  Z\n\n[go][r]\n",
                    "- A\n- Znew\n- [r]: /url\n  Z\n\n[go][r]\n",
                    false, 1, "Znew", vec![],
                ),
                (
                    "> - A\n> - [r]: /url\n>   Z\n\n[go][r]\n",
                    "> - A!\n> - Znew\n> - [r]: /url\n>   Z\n\n[go][r]\n",
                    true, 1, "Znew", vec![(0, "A!")],
                ),
                (
                    "> - A\n> - [r]: /url\n>   Z\n\n[go][r]\n",
                    "> - A\n> - Znew\n> - [r]: /url\n>   Z\n\n[go][r]\n",
                    true, 1, "Znew", vec![],
                ),
            ];
            for (src, want, quoted, insert_at, inserted, edits) in cases {
                let src = src.replace('\n', eol);
                let want = want.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                assert_eq!(doc.save(), src);
                let list = if quoted {
                    let Block::Quote(children) = &mut doc.blocks[0].block else { panic!("{src:?}") };
                    &mut children[0]
                } else {
                    &mut doc.blocks[0].block
                };
                let Block::List { items, .. } = list else { panic!("{src:?}") };
                for (idx, text) in edits {
                    items[idx].blocks[0] = para(text);
                }
                items.insert(insert_at, item(inserted));
                let saved = doc.save();
                assert_eq!(saved, want, "src={src:?}");
                assert_eq!(saved.matches("[r]: /url").count(), 1, "saved={saved:?}");
                let back = crate::Document::open(&saved);
                assert_eq!(back.blocks[0].block, doc.blocks[0].block, "saved={saved:?}");
                assert_eq!(back.flat(&crate::edit::TextPath::top(1)).unwrap().link_ranges()[0].1.dest, "/url");
            }
        }
    }

    #[test]
    fn spaced_as_reuses_sibling_matches_without_quadratic_scan() {
        let make_list = |n: usize, prefix: &str, tight: bool| -> Block {
            let items = (0..n)
                .map(|i| {
                    crate::model::ListItem::new(
                        None,
                        vec![Block::Paragraph(vec![crate::model::Inline::Text {
                            text: format!("{prefix}{i}"),
                            marks: Default::default(),
                        }])],
                    )
                })
                .collect();
            Block::List { start: None, marker: '-', tight, items }
        };

        let measure_all_changed = |n: usize| {
            let orig = make_list(n, "old-", false);
            let next = make_list(n, "new-", true);
            SIBLING_CMPS.set(0);
            let got = spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next));
            (got, SIBLING_CMPS.get())
        };
        let (got_2000, cmps_2000) = measure_all_changed(2000);
        let (got_5000, cmps_5000) = measure_all_changed(5000);
        assert!(got_2000.is_none() && got_5000.is_none());
        assert!(cmps_2000 > 0);
        assert_eq!(cmps_5000, cmps_2000);
        assert!(cmps_5000 < 2_000_000, "cmps_5000={cmps_5000}");

        // One changed item with surviving siblings still loosens in linear comparisons.
        let orig = make_list(2000, "item-", false);
        let mut next = make_list(2000, "item-", true);
        if let Block::List { items, .. } = &mut next {
            items[0].blocks[0] = crate::read::parse_blocks("edited").remove(0);
        }
        SIBLING_CMPS.set(0);
        let Some(spaced) = spaced_as(std::slice::from_ref(&orig), std::slice::from_ref(&next)) else {
            panic!("expected loose list");
        };
        let cmps = SIBLING_CMPS.get();
        let Block::List { tight, .. } = &spaced[0] else { panic!("{spaced:?}") };
        assert!(!*tight);
        assert!(cmps < 3 * 2000, "cmps={cmps}");

        // Single-item loose list with one surviving child block still loosens.
        let p = |t: &str| crate::read::parse_blocks(t).remove(0);
        let orig_one = Block::List {
            start: None,
            marker: '-',
            tight: false,
            items: vec![crate::model::ListItem::new(None, vec![p("gone"), p("keep")])],
        };
        let next_one = Block::List {
            start: None,
            marker: '-',
            tight: true,
            items: vec![crate::model::ListItem::new(None, vec![p("keep")])],
        };
        let Some(spaced_one) = spaced_as(std::slice::from_ref(&orig_one), std::slice::from_ref(&next_one)) else {
            panic!("expected single-item list to loosen");
        };
        let Block::List { tight, .. } = &spaced_one[0] else { panic!("{spaced_one:?}") };
        assert!(!*tight);
    }

    #[test]
    fn identical_writings_keep_the_source() {
        assert_eq!(splices("x  y", "x y", "x y"), vec!["x  y".to_string()]);
    }

    #[test]
    fn outdenting_top_level_list_items_keeps_hidden_link_definitions_once() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let cases: &[(&str, usize, &str)] = &[
                // Only item.
                (
                    "- [r]: /url\n  B\n\n[go][r]\n",
                    0,
                    "[r]: /url\n\nB\n\n[go][r]\n",
                ),
                // First item with definition in first item.
                (
                    "- [r]: /url\n  B\n- C\n\n[go][r]\n",
                    0,
                    "[r]: /url\n\nB\n\n- C\n\n[go][r]\n",
                ),
                // First item moved while definition stays in last item.
                (
                    "- A\n- [r]: /url\n  C\n\n[go][r]\n",
                    0,
                    "A\n\n- [r]: /url\n  C\n\n[go][r]\n",
                ),
                // Middle item with definition in middle item.
                (
                    "- A\n- [r]: /url\n  B\n- C\n\n[go][r]\n",
                    1,
                    "- A\n\n[r]: /url\n\nB\n\n- C\n\n[go][r]\n",
                ),
                // Middle item moved while definitions stay in first and last items.
                (
                    "- [a]: /a\n  A\n- B\n- [c]: /c\n  C\n\n[ga][a] [gc][c]\n",
                    1,
                    "- [a]: /a\n  A\n\nB\n\n- [c]: /c\n  C\n\n[ga][a] [gc][c]\n",
                ),
                // Last item with definition in last item.
                (
                    "- A\n- [r]: /url\n  B\n\n[go][r]\n",
                    1,
                    "- A\n\n[r]: /url\n\nB\n\n[go][r]\n",
                ),
                // Last item moved while definition stays in first item.
                (
                    "- [r]: /url\n  A\n- B\n\n[go][r]\n",
                    1,
                    "- [r]: /url\n  A\n\nB\n\n[go][r]\n",
                ),
            ];
            for (src, item_ix, want) in cases {
                let src = src.replace('\n', eol);
                let want = want.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let undo_blocks = doc.blocks.clone();
                assert_eq!(doc.save(), src);
                let caret = Caret {
                    path: TextPath { block: 0, steps: vec![Step::List(*item_ix, 0)], cell: None },
                    at: 0,
                };
                assert!(doc.outdent(&caret).is_some(), "src={src:?}");
                let saved = doc.save();
                assert_eq!(saved, want, "src={src:?}");
                let back = crate::Document::open(&saved);
                assert_eq!(back.save(), saved, "saved={saved:?}");
                assert_eq!(back.ref_defs(), doc.ref_defs(), "saved={saved:?}");
                let link_ix = back.blocks.len() - 1;
                assert!(!back.flat(&TextPath::top(link_ix)).unwrap().link_ranges().is_empty(), "saved={saved:?}");
                // Undo restores the exact original bytes.
                doc.blocks = undo_blocks;
                assert_eq!(doc.save(), src, "undo failed for src={src:?}");
            }
        }
    }

    #[test]
    fn deleting_a_lifted_paragraph_beside_a_rule_keeps_its_definition() {
        use crate::edit::{Caret, Landing, TextPath};
        for (src, block, want, forward) in [
            ("---\n\n- [r]: /url\n  Hello\n\n[go][r]", 1, "---\n\n[r]: /url\n\n[go][r]", false),
            ("- [r]: /url\n  Hello\n\n---\n\n[go][r]", 0, "[r]: /url\n\n---\n\n[go][r]", true),
        ] {
            let mut doc = crate::Document::open(src);
            let path = TextPath { block, steps: vec![Step::List(0, 0)], cell: None };
            let lifted = doc.outdent(&Caret { path, at: 0 }).unwrap();
            let empty = doc.delete_range(&lifted.path, 0, 5);
            let (landing, changed) = doc.delete_at_boundary(&empty, forward).unwrap();
            assert!(changed);
            assert_eq!(landing, Landing::Node(TextPath::top(1 - block)));
            assert_saved_link(&doc, want, "/url");
        }
    }

    #[test]
    fn deleting_a_whole_block_keeps_the_hidden_definitions_still_in_use() {
        use crate::edit::TextPath;
        for (src, block, want) in [
            ("Above\n\n- [r]: /url\n  A\n\n[go][r]", 1, "Above\n\n[r]: /url\n\n[go][r]"),
            ("Above\n\n> - [r]: /url\n>   A\n\n[go][r]", 1, "Above\n\n[r]: /url\n\n[go][r]"),
            ("Above\n\n- [r]: /url\n  A\n\n![go][r]", 1, "Above\n\n[r]: /url\n\n![go][r]"),
            // Only the definition a link means comes back.
            ("Above\n\n- [r]: /url\n  A\n- [s]: /two\n  B\n\n[go][r]", 1, "Above\n\n[r]: /url\n\n[go][r]"),
            ("Above\n\n- [r]: /url\n  A\n\nBelow", 1, "Above\n\nBelow"),
            ("[r]: /one\n\n- [r]: /two\n  A\n\n[go][r]", 1, "[r]: /one\n\n[go][r]"),
        ] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let undo = doc.blocks.clone();
                doc.delete_node(&TextPath::top(block)).unwrap();
                assert_eq!(doc.save(), want.replace('\n', eol), "{src:?}");
                doc.blocks = undo;
                assert_eq!(doc.save(), src);
            }
        }
    }

    #[test]
    fn a_definition_two_deleted_lists_held_comes_back_once() {
        use crate::edit::{Caret, TextPath};
        let mut doc = crate::Document::open("Top\n\n- [r]: /url\n  A\n\nMid\n\n- [r]: /url\n  B\n\n[go][r]");
        doc.delete_node(&TextPath::top(1)).unwrap();
        assert_saved_link(&doc, "Top\n\nMid\n\n- [r]: /url\n  B\n\n[go][r]", "/url");
        doc.delete_node(&TextPath::top(2)).unwrap();
        assert_saved_link(&doc, "Top\n\nMid\n\n[r]: /url\n\n[go][r]", "/url");

        let mut doc = crate::Document::open("Top\n\n- [r]: /url\n  A\n\n1. [r]: /url\n   B\n\nEnd\n\n[go][r]");
        let start = Caret { path: TextPath::top(0), at: 3 };
        doc.delete_between(&start, &Caret { path: TextPath::top(3), at: 0 });
        assert_saved_link(&doc, "TopEnd\n\n[r]: /url\n\n[go][r]", "/url");
    }

    #[test]
    fn definitions_go_back_in_a_note_with_front_matter_or_a_byte_order_mark() {
        use crate::edit::TextPath;
        for (src, want) in [
            // A tag is no link, whatever stands before the front matter.
            ("---\ntags: [r]\n---\n\n- [r]: /url\n  A\n\nBelow", "---\ntags: [r]\n---\n\nBelow"),
            // Nor does a fence in it hide the link below.
            (
                "---\nnote: |\n  ```\n---\n\n- [r]: /url\n  A\n\n[go][r]",
                "---\nnote: |\n  ```\n---\n\n[r]: /url\n\n[go][r]",
            ),
            ("```\n[r]\n```\n\n- [r]: /url\n  A\n\nBelow", "```\n[r]\n```\n\nBelow"),
        ] {
            for bom in ["", "\u{feff}"] {
                for eol in ["\n", "\r\n"] {
                    let src = format!("{bom}{src}").replace('\n', eol);
                    let mut doc = crate::Document::open(&src);
                    doc.delete_node(&TextPath::top(1)).unwrap();
                    assert_eq!(doc.save(), format!("{bom}{want}").replace('\n', eol), "{src:?}");
                }
            }
        }
    }

    #[test]
    fn definitions_of_blocks_deleted_together_keep_their_order() {
        use crate::edit::{Caret, TextPath};
        for (src, want, dest) in [
            (
                "Top\n\n- [r]: /one\n  A\n\n1. [s]: /two\n   B\n\nEnd\n\n[go][r] [go][s]",
                "TopEnd\n\n[r]: /one\n\n[s]: /two\n\n[go][r] [go][s]",
                "/one",
            ),
            // The same definition written twice comes back as the first one was.
            (
                "Top\n\n- [R]: /url\n  A\n\n1. [r]: </url>\n   B\n\nEnd\n\n[go][r]",
                "TopEnd\n\n[R]: /url\n\n[go][r]",
                "/url",
            ),
        ] {
            for eol in ["\n", "\r\n"] {
                let mut doc = crate::Document::open(&src.replace('\n', eol));
                let start = Caret { path: TextPath::top(0), at: 3 };
                doc.delete_between(&start, &Caret { path: TextPath::top(3), at: 0 });
                assert_saved_link(&doc, &want.replace('\n', eol), dest);
            }
        }
    }

    #[test]
    fn a_definition_block_neither_hides_a_deleted_one_nor_comes_back_itself() {
        use crate::edit::TextPath;
        for eol in ["\n", "\r\n"] {
            // The hidden one came first, so the link means it.
            let src = "- [r]: /one\n  A\n\n[r]: /two\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            doc.delete_node(&TextPath::top(0)).unwrap();
            assert_saved_link(&doc, &"[r]: /one\n\n[r]: /two\n\n[go][r]".replace('\n', eol), "/one");

            let src = "Above\n\n[r]: /url\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            doc.delete_node(&TextPath::top(1)).unwrap();
            assert_eq!(doc.save(), "Above\n\n[go][r]".replace('\n', eol));
        }
    }

    #[test]
    fn a_link_joined_out_of_a_deleted_list_keeps_its_definition() {
        use crate::edit::{Caret, TextPath};
        let mut doc = crate::Document::open("Top\n\n- [r]: /url\n  A\n- B [go][r]\n\nEnd");
        let start = Caret { path: TextPath::top(0), at: 3 };
        let end = Caret { path: TextPath { steps: vec![Step::List(1, 0)], ..TextPath::top(1) }, at: 0 };
        assert_eq!(doc.delete_between(&start, &end), start);
        let back = crate::Document::open(&doc.save());
        let first = back.flat(&TextPath::top(0)).unwrap();
        assert_eq!(first.text, "TopB go");
        assert_eq!(first.link_ranges()[0].1.dest, "/url");
    }

    #[test]
    fn the_caret_skips_the_definitions_a_deletion_puts_back() {
        use crate::edit::{Caret, Landing, TextPath};
        let mut doc = crate::Document::open("Above\n\n- [r]: /url\n  A\n\n[go][r]");
        let caret = doc.clear_node(&TextPath::top(1));
        assert_eq!(caret, Caret { path: TextPath::top(2), at: 0 });
        doc.insert_text(&caret, "New");
        assert_saved_link(&doc, "Above\n\n[r]: /url\n\nNew\n\n[go][r]", "/url");

        let mut doc = crate::Document::open("[go][r]\n\n- [r]: /url\n  A");
        let landing = doc.delete_node(&TextPath::top(1)).unwrap();
        assert_eq!(landing, Landing::Caret(Caret { path: TextPath::top(0), at: 2 }));
        assert_eq!(doc.save(), "[go][r]\n\n[r]: /url");

        let mut doc = crate::Document::open("- [r]: /url\n  A");
        doc.delete_node(&TextPath::top(0)).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].block, Block::empty_paragraph());
    }

    #[test]
    fn the_caret_skips_definitions_put_back_first_or_after_a_partly_deleted_list() {
        use crate::edit::{Caret, Landing, TextPath};
        use crate::select::{SelectionRange, TaskSel};
        let mut doc = crate::Document::open("- [r]: /url\n  A\n\n[go][r]");
        doc.blocks[0].block = Block::MathDisplay { tex: String::new() };
        let (landing, changed) = doc.delete_at_boundary(&Caret { path: TextPath::top(0), at: 0 }, false).unwrap();
        assert!(changed);
        assert_eq!(landing, Landing::Caret(Caret { path: TextPath::top(1), at: 0 }));
        assert_saved_link(&doc, "[r]: /url\n\n[go][r]", "/url");

        let mut doc = crate::Document::open("- A\n- B\n\n* [r]: /url\n  C\n\n[go][r]");
        let item = |block, i| TextPath { block, steps: vec![Step::List(i, 0)], cell: None };
        let landing = doc.delete_selection(&SelectionRange {
            start: Caret { path: item(0, 1), at: 0 },
            end: Caret { path: item(1, 0), at: 1 },
            start_before: true,
            end_after: true,
            task: TaskSel::None,
            end_task: TaskSel::None,
        });
        assert_eq!(landing, Landing::Caret(Caret { path: TextPath::top(2), at: 0 }));
        assert_saved_link(&doc, "- A\n\n[r]: /url\n\n[go][r]", "/url");
    }

    #[test]
    fn turning_a_lifted_paragraph_into_a_formula_and_back_keeps_its_definition() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- [r]: /url\n  A\n\n[go][r]".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            let path = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            let lifted = doc.outdent(&Caret { path, at: 0 }).unwrap();
            let empty = doc.delete_range(&lifted.path, 0, 1);
            let typed = doc.insert_text(&empty, "$$ ");
            let rule = crate::rules::apply_input_rule(&mut doc, &typed, 1).unwrap();
            assert_eq!(rule.caret, Caret { path: TextPath::top(0), at: 0 });
            doc.insert_text(&rule.caret, "x");
            assert_eq!(doc.save().replace("\r\n", "\n"), "$$\nx\n$$\n\n[r]: /url\n\n[go][r]");

            let mut doc = crate::Document::open(&src);
            doc.blocks[0].block = Block::MathDisplay { tex: String::new() };
            assert!(doc.empty_math_display(&TextPath::top(0)));
            doc.insert_text(&Caret { path: TextPath::top(0), at: 0 }, "B");
            assert_saved_link(&doc, &"B\n\n[r]: /url\n\n[go][r]".replace('\n', eol), "/url");
        }
    }

    #[test]
    fn a_table_between_edited_items_keeps_a_link_without_text() {
        use crate::edit::{Caret, TextPath};
        for (src, after, want) in [
            (
                "- A\n\n  ```\n  x\n  ```\n\n- see [](/u) here\n\n- C\n",
                1,
                "- A!\n\n  ```\n  x\n  ```\n  | H |\n  | --- |\n\n- see [](/u) here\n\n- C!\n",
            ),
            (
                "- A\n\n  B\n\n- see [](/u) here\n\n- C\n",
                0,
                "- A!\n\n  | H |\n  | --- |\n\n  B\n\n- see [](/u) here\n\n- C!\n",
            ),
            // Last in its item, with no block after it to stand before.
            (
                "- A\n\n- see [](/u) here\n\n- C\n",
                0,
                "- A!\n\n  | H |\n  | --- |\n\n- see [](/u) here\n\n- C!\n",
            ),
            (
                "1. A\n\n2. see [](/u) here\n\n3. C\n",
                0,
                "1. A!\n\n   | H |\n   | --- |\n\n2. see [](/u) here\n\n3. C!\n",
            ),
            (
                "- [ ] A\n\n- [ ] see [](/u) here\n\n- [ ] C\n",
                0,
                "- [ ] A!\n\n  | H |\n  | --- |\n\n- [ ] see [](/u) here\n\n- [ ] C!\n",
            ),
        ] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let at = |item, child| TextPath { steps: vec![Step::List(item, child)], ..TextPath::top(0) };
                // One edit and the table beside it are one splice, which the check before an
                // insertion lets through; the edit past the link comes after it.
                doc.insert_text(&Caret { path: at(0, 0), at: 1 }, "!");
                let table = Block::Raw { source: "| H |\n| --- |".into(), kind: RawKind::Table };
                doc.place_block_after(&at(0, after), table).unwrap();
                doc.insert_text(&Caret { path: at(2, 0), at: 1 }, "!");
                assert_eq!(doc.save(), want.replace('\n', eol));
            }
        }
    }

    #[test]
    fn a_table_after_indented_code_at_item_start_uses_the_items_indent() {
        use crate::edit::{Caret, TextPath};
        for (src, want) in [
            (
                "-     code\n\n- see [](/u) here\n\n- C\n",
                "-     code\n\n  | H |\n  | --- |\n\n- see [](/u) here\n\n- C!\n",
            ),
            (
                "-\n      code\n\n- see [](/u) here\n\n- C\n",
                "-\n      code\n\n  | H |\n  | --- |\n\n- see [](/u) here\n\n- C!\n",
            ),
            (
                "1.     code\n\n2. see [](/u) here\n\n3. C\n",
                "1.     code\n\n   | H |\n   | --- |\n\n2. see [](/u) here\n\n3. C!\n",
            ),
        ] {
            for eol in ["\n", "\r\n"] {
                let src = src.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let at = |item, child| TextPath { steps: vec![Step::List(item, child)], ..TextPath::top(0) };
                let table = Block::Raw { source: "| H |\n| --- |".into(), kind: RawKind::Table };
                doc.place_block_after(&at(0, 0), table).unwrap();
                doc.insert_text(&Caret { path: at(2, 0), at: 1 }, "!");
                assert_eq!(doc.save(), want.replace('\n', eol));
            }
        }
        for eol in ["\n", "\r\n"] {
            let src = "> -     code\n>\n> - see [](/u) here\n>\n> - C".replace('\n', eol);
            let want = "> -     code\n>\n>   | H |\n>   | --- |\n>\n> - see [](/u) here\n>\n> - C!".replace('\n', eol);
            let origin = crate::read::parse_blocks(&src).remove(0);
            let node = crate::read::parse_blocks(&want).remove(0);
            assert_eq!(merge_table_after_code(&src, &origin, &node, true), Some(want));
        }
    }

    #[test]
    fn deleting_across_a_lifted_paragraph_keeps_its_definition() {
        use crate::edit::{Caret, TextPath};
        let mut doc = crate::Document::open("Left\n\n- [r]: /url\n  Hello\n\nRight\n\n[go][r]");
        let path = TextPath { steps: vec![Step::List(0, 0)], ..TextPath::top(1) };
        doc.outdent(&Caret { path, at: 0 }).unwrap();
        let start = Caret { path: TextPath::top(0), at: 4 };
        let end = Caret { path: TextPath::top(2), at: 0 };
        assert_eq!(doc.delete_between(&start, &end), start);
        assert_saved_link(&doc, "LeftRight\n\n[r]: /url\n\n[go][r]", "/url");
    }

    #[test]
    fn other_container_exits_and_joins_preserve_hidden_link_definitions() {
        use crate::block_edit::Structure;
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            // Outdent inside a quote keeps definition, then lifting out of the quote keeps it too.
            let qsrc = "> - [r]: /url\n>   B\n\n[go][r]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&qsrc);
            let undo_blocks = doc.blocks.clone();
            let list_b = Caret {
                path: TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None },
                at: 0,
            };
            let lifted = doc.outdent(&list_b).unwrap();
            let after_outdent = doc.save();
            assert_eq!(after_outdent, "> B\n\n[r]: /url\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(after_outdent.matches("[r]: /url").count(), 1, "{after_outdent:?}");
            assert_eq!(crate::Document::open(&after_outdent).ref_defs().get("r"), Some(("/url", "")));
            doc.join_backward(&lifted).unwrap();
            let after_lift = doc.save();
            assert_eq!(after_lift, "[r]: /url\n\nB\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(after_lift.matches("[r]: /url").count(), 1, "{after_lift:?}");
            assert_eq!(crate::Document::open(&after_lift).ref_defs().get("r"), Some(("/url", "")));
            assert_eq!(crate::Document::open(&after_lift).save(), after_lift);
            doc.blocks = undo_blocks;
            assert_eq!(doc.save(), qsrc);

            // Unwrapping a top-level list via toggle_structure.
            for (src, item_ix, want) in [
                ("- [r]: /url\n  B\n\n[go][r]\n", 0, "[r]: /url\n\nB\n\n[go][r]\n"),
                ("- A\n- [r]: /url\n  B\n- C\n\n[go][r]\n", 1, "- A\n\n[r]: /url\n\nB\n\n- C\n\n[go][r]\n"),
                ("- [r]: /url\n  A\n- B\n\n[go][r]\n", 1, "- [r]: /url\n  A\n\nB\n\n[go][r]\n"),
            ] {
                let src = src.replace('\n', eol);
                let want = want.replace('\n', eol);
                let mut doc = crate::Document::open(&src);
                let c = Caret {
                    path: TextPath { block: 0, steps: vec![Step::List(item_ix, 0)], cell: None },
                    at: 0,
                };
                doc.toggle_structure(&c, &c, Structure::Bullet).unwrap();
                let saved = doc.save();
                assert_eq!(saved, want, "unwrap list src={src:?}");
                assert_eq!(crate::Document::open(&saved).ref_defs().get("r"), Some(("/url", "")));
                assert_eq!(crate::Document::open(&saved).save(), saved);
            }

            // Unwrapping a top-level quote via toggle_structure.
            let q2 = "> - [r]: /url\n>   B\n\n[go][r]\n".replace('\n', eol);
            let mut doc = crate::Document::open(&q2);
            let undo_q2 = doc.blocks.clone();
            let qc = Caret {
                path: TextPath { block: 0, steps: vec![Step::Quote(0), Step::List(0, 0)], cell: None },
                at: 0,
            };
            doc.toggle_structure(&qc, &qc, Structure::Quote).unwrap();
            let saved = doc.save();
            assert_eq!(saved, "- B\n\n[r]: /url\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(saved.matches("[r]: /url").count(), 1, "{saved:?}");
            let back_q2 = crate::Document::open(&saved);
            assert_eq!(back_q2.ref_defs().get("r"), Some(("/url", "")));
            assert_eq!(back_q2.save(), saved);
            doc.blocks = undo_q2;
            assert_eq!(doc.save(), q2);

            // Joining a lifted item with the paragraph above (Backspace and Delete).
            let jsrc = "Above\n\n- [r]: /url\n  B\n\n[go][r]\n".replace('\n', eol);
            let mut doc_bs = crate::Document::open(&jsrc);
            let undo_bs = doc_bs.blocks.clone();
            let b_caret = Caret {
                path: TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None },
                at: 0,
            };
            let after_first_bs = doc_bs.join_backward(&b_caret).unwrap();
            let after_second_bs = doc_bs.join_backward(&after_first_bs).unwrap();
            let saved_bs = doc_bs.save();
            assert_eq!(saved_bs, "[r]: /url\n\nAboveB\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(saved_bs.matches("[r]: /url").count(), 1);
            assert_eq!(crate::Document::open(&saved_bs).ref_defs().get("r"), Some(("/url", "")));
            assert_eq!(crate::Document::open(&saved_bs).save(), saved_bs);
            assert_eq!(doc_bs.flat(&after_second_bs.path).unwrap().text, "AboveB");
            doc_bs.blocks = undo_bs;
            assert_eq!(doc_bs.save(), jsrc);

            let mut doc_del = crate::Document::open(&jsrc);
            let above_end = Caret { path: TextPath::top(0), at: 5 };
            let _ = doc_del.delete_at_boundary(&above_end, true).unwrap();
            let _ = doc_del.delete_at_boundary(&above_end, true).unwrap();
            let saved_del = doc_del.save();
            assert_eq!(saved_del, "[r]: /url\n\nAboveB\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(saved_del.matches("[r]: /url").count(), 1, "{saved_del:?}");
            assert_eq!(crate::Document::open(&saved_del).ref_defs().get("r"), Some(("/url", "")));
            assert_eq!(crate::Document::open(&saved_del).save(), saved_del);

            // Joining two top-level lists where the second holds a hidden definition.
            let lsrc = "- A\n\n+ [r]: /url\n  B\n\n[go][r]\n".replace('\n', eol);
            let mut doc_jl = crate::Document::open(&lsrc);
            let b_in_second = Caret {
                path: TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None },
                at: 0,
            };
            doc_jl.join_backward(&b_in_second).unwrap();
            let saved_jl = doc_jl.save();
            assert_eq!(saved_jl, "[r]: /url\n\n- A\n- B\n\n[go][r]\n".replace('\n', eol));
            assert_eq!(saved_jl.matches("[r]: /url").count(), 1, "{saved_jl:?}");
            assert_eq!(crate::Document::open(&saved_jl).ref_defs().get("r"), Some(("/url", "")));
            assert_eq!(crate::Document::open(&saved_jl).save(), saved_jl);
        }
    }

    #[test]
    fn indenting_list_item_with_table_keeps_typed_text_and_table_rows() {
        use crate::edit::{Caret, TextPath};
        for eol in ["\n", "\r\n"] {
            let src = "- A\n- B\n\n  | H |\n  | --- |\n  | V |\n".replace('\n', eol);
            let want = "- A\n  - B!\n\n    | H |\n    | --- |\n    | V |\n".replace('\n', eol);
            let mut doc = crate::Document::open(&src);
            assert_eq!(doc.save(), src);
            let b_path = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
            let indented = doc.indent(&Caret { path: b_path, at: 1 }).unwrap();
            doc.insert_text(&indented, "!");
            let saved = doc.save();
            assert_eq!(saved, want, "src={src:?}");
            let back = crate::Document::open(&saved);
            assert!(same_writing(&doc.blocks[0].block, &back.blocks[0].block, None), "saved={saved:?}");
            assert_eq!(back.save(), saved);

            // Aligned/padded table keeps its rows byte-for-byte except for the new indent.
            let padded_src = "- A\n- B\n\n  | Col   | Val |\n  | :---- | --: |\n  | alpha |  10 |\n".replace('\n', eol);
            let padded_want = "- A\n  - B!\n\n    | Col   | Val |\n    | :---- | --: |\n    | alpha |  10 |\n".replace('\n', eol);
            let mut doc_p = crate::Document::open(&padded_src);
            let b_p = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
            let ind_p = doc_p.indent(&Caret { path: b_p, at: 1 }).unwrap();
            doc_p.insert_text(&ind_p, "!");
            let saved_p = doc_p.save();
            assert_eq!(saved_p, padded_want, "padded_src={padded_src:?}");
            let back_p = crate::Document::open(&saved_p);
            assert!(same_writing(&doc_p.blocks[0].block, &back_p.blocks[0].block, None), "saved_p={saved_p:?}");
            assert_eq!(back_p.save(), saved_p);

            // Forced rewrite (changing marker + indent + edits on both items) never drops edits.
            let mut doc_rw = crate::Document::open(&src);
            let a_p = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
            doc_rw.insert_text(&Caret { path: a_p, at: 1 }, "!");
            let b_rw = TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None };
            let ind_rw = doc_rw.indent(&Caret { path: b_rw, at: 1 }).unwrap();
            doc_rw.insert_text(&ind_rw, "!");
            if let Block::List { marker, .. } = &mut doc_rw.blocks[0].block {
                *marker = '*';
            }
            let saved_rw = doc_rw.save();
            assert!(saved_rw.contains("A!") && saved_rw.contains("B!"), "{saved_rw:?}");
            assert!(saved_rw.contains("    | H |"), "{saved_rw:?}");
            let back_rw = crate::Document::open(&saved_rw);
            assert!(same_writing(&doc_rw.blocks[0].block, &back_rw.blocks[0].block, None), "saved_rw={saved_rw:?}");
            assert_eq!(back_rw.save(), saved_rw);
        }
    }
}
