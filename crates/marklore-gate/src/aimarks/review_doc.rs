//! Pure (no-GPUI) review document builders for all four views:
//! - Rendered + Full (`ReviseDoc`: inline `<span ...>`/`<del ...>` marks + rendered changed/deleted blocks)
//! - Rendered + Changes (`CompareDoc`: per-change rendered before/after cards)
//! - Source + Full / Source + Changes (`SourceDoc`: line-numbered diff with word highlights)

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use marklore_ai::edits::{self, Revision};
use marklore_core::edit::{Flat, LinkMeta, Step, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::htmlmark::HtmlMark;
use marklore_core::i18n::{t, tf};
use marklore_core::merge::{best_pairs, enough_overlap};
use marklore_core::refdefs::RefDefs;
use marklore_core::{Block, Document, Inline, ListItem, Marks, RawKind};

use super::positions::Positions;
use super::proposals::ChangeState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewColors {
    pub add_bg_hex: &'static str,
    pub add_ink_hex: &'static str,
    pub del_bg_hex: &'static str,
    pub del_ink_hex: &'static str,
    pub dropped_bg_hex: &'static str,
    pub dropped_ink_hex: &'static str,
    pub del_rejected_bg_hex: &'static str,
}

fn add_mark(colors: &ReviewColors, rejected: bool) -> HtmlMark {
    let (bg, ink, decor) = if rejected {
        (colors.dropped_bg_hex, colors.dropped_ink_hex, "line-through")
    } else {
        (colors.add_bg_hex, colors.add_ink_hex, "underline")
    };
    HtmlMark {
        tag: "span".into(),
        open: format!(r#"<span style="background-color: {bg}; color: {ink}; text-decoration: {decor}">"#),
        close: "</span>".into(),
    }
}

fn del_mark(colors: &ReviewColors, rejected: bool) -> HtmlMark {
    let (bg, ink, decor) = if rejected {
        (colors.del_rejected_bg_hex, colors.dropped_ink_hex, "none")
    } else {
        (colors.del_bg_hex, colors.del_ink_hex, "line-through")
    };
    HtmlMark {
        tag: "del".into(),
        open: format!(r#"<del style="background-color: {bg}; color: {ink}; text-decoration: {decor}">"#),
        close: "</del>".into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Add,
    Del,
    Mix,
}

fn combine_kind(has_add: bool, has_del: bool) -> ChangeKind {
    match (has_add, has_del) {
        (true, true) => ChangeKind::Mix,
        (true, false) => ChangeKind::Add,
        (false, true) => ChangeKind::Del,
        (false, false) => ChangeKind::Add,
    }
}

pub(crate) fn revision_kind(rev: &Revision) -> ChangeKind {
    let has_add = rev.pieces.iter().any(|p| !p.new.is_empty());
    let has_del = rev.pieces.iter().any(|p| !p.old.is_empty());
    combine_kind(has_add, has_del)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffOp {
    Same,
    Remove,
    Add,
}

/// The longest input, both sides together, that is compared piece by piece.
const DIFF_MAX: usize = 1200;

/// Myers shortest edit script over arbitrary slices (all replaced for huge inputs).
fn diff_seq<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(DiffOp, usize)> {
    if a.len() + b.len() > DIFF_MAX {
        let mut out = Vec::with_capacity(a.len() + b.len());
        out.extend((0..a.len()).map(|i| (DiffOp::Remove, i)));
        out.extend((0..b.len()).map(|j| (DiffOp::Add, j)));
        return out;
    }
    let max = (a.len() + b.len()) as isize;
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut previous = vec![0usize];
    let step_prev = |diag: &[usize], depth: isize, k: isize| -> (usize, bool) {
        if depth == 0 {
            return (0, true);
        }
        let right = ((k + depth) / 2) as usize;
        let add = k == -depth || (k != depth && diag[right - 1] < diag[right]);
        if add {
            (diag[right], true)
        } else {
            (diag[right - 1] + 1, false)
        }
    };
    for d in 0..=max {
        let mut diagonal = Vec::with_capacity(d as usize + 1);
        for k in (-d..=d).step_by(2) {
            let (mut x, _) = step_prev(&previous, d, k);
            let mut y = x as isize - k;
            while x < a.len() && y < b.len() as isize && a[x] == b[y as usize] {
                x += 1;
                y += 1;
            }
            if x >= a.len() && y >= b.len() as isize {
                let mut out = Vec::new();
                let (mut x, mut y) = (a.len(), b.len());
                for (di, diag) in trace.iter().enumerate().rev() {
                    let depth = di as isize + 1;
                    let kk = x as isize - y as isize;
                    let (from, add) = step_prev(diag, depth, kk);
                    while x > from {
                        x -= 1;
                        y -= 1;
                        out.push((DiffOp::Same, x));
                    }
                    if add {
                        y -= 1;
                        out.push((DiffOp::Add, y));
                    } else {
                        x -= 1;
                        out.push((DiffOp::Remove, x));
                    }
                }
                while x > 0 {
                    x -= 1;
                    out.push((DiffOp::Same, x));
                }
                out.reverse();
                return out;
            }
            diagonal.push(x);
        }
        previous = diagonal;
        trace.push(previous.clone());
    }
    Vec::new()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FlatToken {
    Text {
        text: String,
        marks: Marks,
        link: Option<LinkMeta>,
        html: Vec<HtmlMark>,
    },
    Atom {
        atom: Inline,
        link: Option<LinkMeta>,
        html: Vec<HtmlMark>,
    },
}

fn tokenize_flat(flat: &Flat) -> Vec<FlatToken> {
    let mut out = Vec::new();
    let mut atoms = flat.atoms.iter();
    let mut pos = 0usize;
    let mut mi = 0usize;
    let mut moff = 0usize;
    let mut li = 0usize;
    let mut loff = 0usize;
    let mut hi = 0usize;
    let mut hoff = 0usize;

    while pos < flat.text.len() && mi < flat.marks.len() {
        let (mlen, marks) = flat.marks[mi];
        let (llen, link) = flat
            .links
            .get(li)
            .map_or((flat.text.len() - pos, None), |(l, m)| (*l, m.as_ref()));
        let (hlen, html): (usize, &[HtmlMark]) = flat
            .html_marks
            .get(hi)
            .map_or((flat.text.len() - pos, &[]), |(l, h)| (*l, h.as_slice()));
        let is_obj = flat.objects().any(|(at, _)| at == pos);
        let avail_m = mlen - moff;
        let avail_l = llen - loff;
        let avail_h = hlen.saturating_sub(hoff).max(1);
        let take = if is_obj {
            marklore_core::edit::ATOM.len_utf8()
        } else {
            let next_obj = flat
                .objects()
                .find(|&(at, _)| at > pos)
                .map_or(flat.text.len() - pos, |(at, _)| at - pos);
            avail_m.min(avail_l).min(avail_h).min(next_obj)
        };
        let slice = &flat.text[pos..pos + take];
        if is_obj {
            if let Some(atom) = atoms.next() {
                out.push(FlatToken::Atom {
                    atom: atom.clone(),
                    link: link.cloned(),
                    html: html.to_vec(),
                });
            }
        } else {
            for word in edits::words(slice) {
                out.push(FlatToken::Text {
                    text: word.to_owned(),
                    marks,
                    link: link.cloned(),
                    html: html.to_vec(),
                });
            }
        }
        pos += take;
        moff += take;
        if moff == mlen {
            mi += 1;
            moff = 0;
        }
        if li < flat.links.len() {
            loff += take;
            if loff == llen {
                li += 1;
                loff = 0;
            }
        }
        if hi < flat.html_marks.len() {
            hoff += take;
            if hoff == hlen {
                hi += 1;
                hoff = 0;
            }
        }
    }
    out
}

fn push_token(flat: &mut Flat, tok: &FlatToken, extra_mark: Option<&HtmlMark>) {
    let with_mark = |base: &[HtmlMark]| -> Vec<HtmlMark> {
        let mut h = base.to_vec();
        if let Some(m) = extra_mark
            && !h.contains(m)
        {
            h.push(m.clone());
        }
        h
    };
    match tok {
        FlatToken::Text { text, marks, link, html } => {
            let piece = Flat::text_piece(text, *marks, link.clone(), with_mark(html));
            flat.append(&piece);
        }
        FlatToken::Atom { atom, link, html } => {
            let piece = Flat::object_piece(atom.clone(), link.clone(), with_mark(html));
            flat.append(&piece);
        }
    }
}

fn diff_flat_revise(before: &Flat, after: &Flat, del: &HtmlMark, add: &HtmlMark) -> Flat {
    let a = tokenize_flat(before);
    let b = tokenize_flat(after);
    let ops = diff_seq(&a, &b);
    let mut out = Flat::default();
    for (op, ix) in ops {
        match op {
            DiffOp::Same => push_token(&mut out, &a[ix], None),
            DiffOp::Remove => push_token(&mut out, &a[ix], Some(del)),
            DiffOp::Add => push_token(&mut out, &b[ix], Some(add)),
        }
    }
    out
}

fn diff_flat_sides(before: &Flat, after: &Flat, del: &HtmlMark, add: &HtmlMark) -> (Flat, Flat) {
    let a = tokenize_flat(before);
    let b = tokenize_flat(after);
    let ops = diff_seq(&a, &b);
    let mut out_a = Flat::default();
    let mut out_b = Flat::default();
    for (op, ix) in ops {
        match op {
            DiffOp::Same => {
                push_token(&mut out_a, &a[ix], None);
                push_token(&mut out_b, &a[ix], None);
            }
            DiffOp::Remove => push_token(&mut out_a, &a[ix], Some(del)),
            DiffOp::Add => push_token(&mut out_b, &b[ix], Some(add)),
        }
    }
    (out_a, out_b)
}

fn mark_flat_all(flat: &mut Flat, mark: &HtmlMark) {
    if flat.text.is_empty() {
        return;
    }
    flat.update_html_marks(0, flat.text.len(), |marks| {
        if !marks.contains(mark) {
            marks.push(mark.clone());
        }
    });
}

fn mark_block_all(doc: &mut Document, block_ix: usize, mark: &HtmlMark) {
    let Some(entry) = doc.blocks.get(block_ix) else {
        return;
    };
    if is_image_block(&entry.block) {
        return;
    }
    let paths = places_of(doc, block_ix);
    mark_places(doc, paths, mark);
}

fn mark_places(doc: &mut Document, paths: Vec<TextPath>, mark: &HtmlMark) {
    let mut table_updates: HashMap<TextPath, Vec<((usize, usize), Vec<Inline>)>> = HashMap::new();
    for path in paths {
        if let Some(cell) = path.cell {
            if let Some(mut flat) = doc.flat(&path) {
                mark_flat_all(&mut flat, mark);
                let table_path = TextPath { cell: None, ..path };
                table_updates
                    .entry(table_path)
                    .or_default()
                    .push((cell, flat.to_inlines()));
            }
        } else if !doc.is_code(&path)
            && !doc.is_frontmatter(&path)
            && !doc.is_math_display(&path)
            && !doc.is_html_image_line(&path)
            && let Some(mut flat) = doc.flat(&path)
        {
            mark_flat_all(&mut flat, mark);
            doc.set_flat(&path, &flat);
        }
    }
    for (table_path, edits) in table_updates {
        doc.set_cells(&table_path, edits);
    }
}

fn mark_doc_all(doc: &mut Document, mark: &HtmlMark) {
    for b in 0..doc.blocks.len() {
        mark_block_all(doc, b, mark);
    }
}

fn is_image_inline(inline: &Inline) -> bool {
    match inline {
        Inline::Raw { source } => {
            marklore_core::images::parse_inline_image(source).is_some()
                || marklore_core::imglayout::is_html_image_line(source)
        }
        Inline::Html { children, .. } | Inline::Link { children, .. } => {
            !children.is_empty() && children.iter().all(is_image_inline)
        }
        _ => false,
    }
}

fn is_image_block(block: &Block) -> bool {
    match block {
        Block::Raw { kind: RawKind::Html, source, .. } => {
            marklore_core::imglayout::is_html_image_line(source)
        }
        Block::Paragraph(inlines) => {
            let mut has_img = false;
            for i in inlines {
                match i {
                    Inline::Text { text, .. } if text.trim().is_empty() => {}
                    Inline::SoftBreak | Inline::HardBreak => {}
                    other if is_image_inline(other) => has_img = true,
                    _ => return false,
                }
            }
            has_img
        }
        _ => false,
    }
}

fn has_changed_image_atom(before: &Flat, after: &Flat) -> bool {
    let imgs = |f: &Flat| -> Vec<String> {
        f.atoms
            .iter()
            .filter_map(|a| match a {
                Inline::Raw { source } if is_image_inline(a) => Some(source.clone()),
                _ => None,
            })
            .collect()
    };
    let bi = imgs(before);
    let ai = imgs(after);
    (!bi.is_empty() || !ai.is_empty()) && bi != ai
}

fn is_special_block(block: &Block) -> bool {
    matches!(
        block,
        Block::Raw { .. } | Block::MathDisplay { .. } | Block::Details { .. } | Block::Columns(_)
    ) || is_image_block(block)
}

fn is_table_or_code(block: &Block) -> bool {
    match block {
        Block::Raw { kind: RawKind::Table, .. } => true,
        Block::Raw { kind: RawKind::Code, source, .. } => {
            !(crate::diagram::may_be_mermaid(source) && crate::diagram::mermaid_source(source).is_some())
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            children.iter().any(is_table_or_code)
        }
        Block::List { items, .. } => items.iter().any(|it| it.blocks.iter().any(is_table_or_code)),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Ordered,
    Task,
    Bullet,
}

impl ListKind {
    fn of(start: Option<u64>, items: &[ListItem]) -> Self {
        if start.is_some() {
            Self::Ordered
        } else if items.iter().any(|it| it.task.is_some()) {
            Self::Task
        } else {
            Self::Bullet
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ordered => t("有序列表"),
            Self::Task => t("任务列表"),
            Self::Bullet => t("无序列表"),
        }
    }
}

fn block_kind_label(block: &Block) -> Option<&'static str> {
    match block {
        Block::Paragraph(_) => Some(t("正文")),
        Block::Heading { .. } => Some(t("标题")),
        Block::List { start, items, .. } => Some(ListKind::of(*start, items).label()),
        Block::Quote(_) => Some(t("引用")),
        Block::Details { .. } => Some(t("折叠块")),
        Block::MathDisplay { .. } => Some(t("公式块")),
        Block::Raw { kind: RawKind::Code, .. } => Some(t("代码块")),
        Block::Raw { kind: RawKind::Table, .. } => Some(t("表格")),
        _ => None,
    }
}

fn list_kind_note(before: ListKind, after: ListKind) -> Option<String> {
    (before != after).then(|| format!("{} → {}", before.label(), after.label()))
}

fn item_note(pair: Pair, before: &[ListItem], after: &[ListItem]) -> Option<String> {
    let Pair::Both(b, a) = pair else { return None };
    match (before[b].task, after[a].task) {
        (Some(false), Some(true)) => Some(t("待办 → 已完成").into()),
        (Some(true), Some(false)) => Some(t("已完成 → 待办").into()),
        _ => None,
    }
}

fn structural_note(before: &Block, after: &Block) -> Option<String> {
    match (before, after) {
        (Block::Heading { level: l1, .. }, Block::Heading { level: l2, .. }) if l1 != l2 => {
            Some(format!("H{l1} → H{l2}"))
        }
        (Block::Paragraph(_), Block::Heading { level, .. }) => {
            Some(tf!("正文 → H{level}", level => level))
        }
        (Block::Heading { level, .. }, Block::Paragraph(_)) => {
            Some(tf!("H{level} → 正文", level => level))
        }
        (
            Block::List { start: s1, items: i1, .. },
            Block::List { start: s2, items: i2, .. },
        ) => list_kind_note(ListKind::of(*s1, i1), ListKind::of(*s2, i2)).or_else(|| {
            let notes: Vec<String> =
                pair_items(i1, i2).into_iter().filter_map(|pair| item_note(pair, i1, i2)).collect();
            match notes.as_slice() {
                [] => None,
                [first, rest @ ..] if rest.iter().all(|note| note == first) => Some(first.clone()),
                _ => Some(t("任务状态变更").into()),
            }
        }),
        (a, b) if std::mem::discriminant(a) != std::mem::discriminant(b) => {
            let la = block_kind_label(a)?;
            let lb = block_kind_label(b)?;
            Some(format!("{la} → {lb}"))
        }
        _ => None,
    }
}

fn plain_text_of_blocks(blocks: &[Block]) -> String {
    let mut out = String::new();
    for b in blocks {
        match b {
            Block::Paragraph(ins) | Block::Heading { content: ins, .. } => {
                out.push_str(&Flat::from_inlines(ins).text);
            }
            Block::List { items, .. } => {
                for it in items {
                    out.push_str(&plain_text_of_blocks(&it.blocks));
                }
            }
            Block::Quote(ch) | Block::Details { children: ch, .. } => {
                out.push_str(&plain_text_of_blocks(ch));
            }
            Block::MathDisplay { tex } => out.push_str(tex),
            Block::Raw { source, .. } => out.push_str(source),
            Block::Columns(cols) => {
                for c in cols {
                    out.push_str(&plain_text_of_blocks(&c.blocks));
                }
            }
        }
        out.push('\n');
    }
    out
}

fn mark_inline_block_all(block: &mut Block, refs: &Arc<RefDefs>, mark: &HtmlMark) {
    match block {
        Block::Paragraph(ins) | Block::Heading { content: ins, .. } => {
            let mut f = Flat::from_inlines_with_refs(ins, refs);
            mark_flat_all(&mut f, mark);
            *ins = f.to_inlines();
        }
        Block::List { items, .. } => {
            for it in items {
                for ch in &mut it.blocks {
                    mark_inline_block_all(ch, refs, mark);
                }
            }
        }
        Block::Quote(children) => {
            for ch in children {
                mark_inline_block_all(ch, refs, mark);
            }
        }
        _ => {}
    }
}

/// Where a merged row comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pair {
    Both(usize, usize),
    Before(usize),
    After(usize),
}

/// `met` in reading order, and before, between and after them what `left` makes of the rest of
/// `old` and `new`.
fn fill(
    old: Range<usize>,
    new: Range<usize>,
    met: &[(usize, usize)],
    left: &dyn Fn(Range<usize>, Range<usize>) -> Vec<Pair>,
) -> Vec<Pair> {
    let mut out = Vec::new();
    let (mut b_next, mut a_next) = (old.start, new.start);
    for &(b, a) in met {
        out.extend(left(b_next..b, a_next..a));
        out.push(Pair::Both(b, a));
        (b_next, a_next) = (b + 1, a + 1);
    }
    out.extend(left(b_next..old.end, a_next..new.end));
    out
}

/// Nothing of `old` meets anything of `new`.
fn alone(old: Range<usize>, new: Range<usize>) -> Vec<Pair> {
    old.map(Pair::Before).chain(new.map(Pair::After)).collect()
}

fn in_turn(old: Range<usize>, new: Range<usize>) -> Vec<Pair> {
    let met: Vec<(usize, usize)> = old.clone().zip(new.clone()).collect();
    fill(old, new, &met, &alone)
}

/// Sets `old` of `before` beside `new` of `after` in reading order: the longest pairing of equal
/// items wins, and among equally long ones the one that keeps most items at their own place
/// (same offset in `old` and `new`) wins. `left` pairs what stands between them.
fn pair_up<T: PartialEq>(
    before: &[T],
    after: &[T],
    old: Range<usize>,
    new: Range<usize>,
    left: &dyn Fn(Range<usize>, Range<usize>) -> Vec<Pair>,
) -> Vec<Pair> {
    let (olds, news) = (&before[old.clone()], &after[new.clone()]);
    let head = olds.iter().zip(news).take_while(|(b, a)| b == a).count();
    let tail = if olds.len() == news.len() || olds.len() + news.len() - 2 * head > DIFF_MAX {
        olds[head..].iter().rev().zip(news[head..].iter().rev()).take_while(|(b, a)| b == a).count()
    } else {
        0
    };
    let mut met: Vec<(usize, usize)> = (0..head).map(|i| (old.start + i, new.start + i)).collect();
    let mid_old = &olds[head..olds.len() - tail];
    let mid_new = &news[head..news.len() - tail];
    if !mid_old.is_empty() && !mid_new.is_empty() && mid_old.len() + mid_new.len() <= DIFF_MAX {
        met.extend(
            best_pairs(mid_old.len(), mid_new.len(), |r, c| {
                (mid_old[r] == mid_new[c]).then_some((1, usize::from(r == c)))
            })
            .into_iter()
            .map(|(r, c)| (old.start + head + r, new.start + head + c)),
        );
    }
    met.extend((0..tail).map(|i| (old.end - tail + i, new.end - tail + i)));
    fill(old, new, &met, left)
}

/// The words of `blocks`, sorted.
fn sorted_words(blocks: &[Block]) -> Vec<String> {
    let mut words: Vec<String> = edits::words(&plain_text_of_blocks(blocks))
        .into_iter()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(str::to_owned)
        .collect();
    words.sort_unstable();
    words
}

/// How many words two sorted lists share, or `0` when that is less than half of the shorter one.
fn shared_words(a: &[String], b: &[String]) -> usize {
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        let order = a[i].cmp(&b[j]);
        shared += usize::from(order.is_eq());
        i += usize::from(order.is_le());
        j += usize::from(order.is_ge());
    }
    enough_overlap(shared, a.len(), b.len())
}

/// Pairs the items `old` and `new` so that their own lines share the most words (counting only
/// pairs that share at least half of the shorter one). Two that share none meet only when neither
/// has enough words in common with anything in the other list: an item that went on in another
/// one, or came out of it, does not stand for a third. Ties keep the most items at their own place.
fn by_likeness(before: &[ListItem], after: &[ListItem], old: Range<usize>, new: Range<usize>) -> Vec<Pair> {
    if old.len() + new.len() > DIFF_MAX {
        return in_turn(old, new);
    }
    let own_words = |items: &[ListItem]| -> Vec<Vec<String>> {
        items.iter().map(|item| sorted_words(item.blocks.get(..1).unwrap_or_default())).collect()
    };
    let all_words = |items: &[ListItem]| -> Vec<Vec<String>> {
        items.iter().map(|item| sorted_words(&item.blocks)).collect()
    };
    let known = |own: &[Vec<String>], others: &[Vec<String>]| -> Vec<bool> {
        own.iter().map(|words| others.iter().any(|other| shared_words(words, other) > 0)).collect()
    };
    let (olds, news) = (&before[old.clone()], &after[new.clone()]);
    let (old_words, new_words) = (own_words(olds), own_words(news));
    let (old_known, new_known) = (known(&old_words, &all_words(news)), known(&new_words, &all_words(olds)));
    let met: Vec<(usize, usize)> =
        best_pairs(olds.len(), news.len(), |b, a| match shared_words(&old_words[b], &new_words[a]) {
            0 => (!old_known[b] && !new_known[a]).then_some((0, usize::from(b == a))),
            shared => Some((shared, usize::from(b == a))),
        })
        .into_iter()
        .map(|(b, a)| (old.start + b, new.start + a))
        .collect();
    fill(old, new, &met, &alone)
}

/// Which item of one list is which of the other, by the two lists alone: those equal as a whole,
/// between them those that say the same, and between these the ones most alike.
fn pair_items(before: &[ListItem], after: &[ListItem]) -> Vec<Pair> {
    let texts = |items: &[ListItem]| -> Vec<String> {
        items.iter().map(|item| plain_text_of_blocks(&item.blocks)).collect()
    };
    let (b_texts, a_texts) = (texts(before), texts(after));
    let by_text = |old: Range<usize>, new: Range<usize>| {
        pair_up(&b_texts, &a_texts, old, new, &|old: Range<usize>, new: Range<usize>| {
            by_likeness(before, after, old, new)
        })
    };
    pair_up(before, after, 0..before.len(), 0..after.len(), &by_text)
}

/// The items of a list on one side of the review and where they stand in that side's text.
struct ItemSide<'a> {
    text: &'a str,
    items: &'a [ListItem],
    places: Vec<Range<usize>>,
    /// The text slices of each item, excluding blank lines between items at any depth.
    parts: Vec<Vec<Range<usize>>>,
}

impl ItemSide<'_> {
    /// `span` from its first line on: the line break it opens with ends the item before.
    fn after_breaks(&self, span: &Range<usize>) -> Range<usize> {
        let breaks = self.text.as_bytes()[span.clone()].iter().take_while(|&&b| b == b'\n').count();
        if breaks < span.len() { span.start + breaks..span.end } else { span.clone() }
    }

    /// Items put in or taken out before "- x" can be told as "new\n- " after its marker: how much
    /// of that item stands before `span` and is told again at its end, where a later item begins.
    /// `other` is the text of the other side up to the change.
    fn told_after(&self, span: &Range<usize>, other: &str) -> usize {
        let at = self.places.partition_point(|place| place.end <= span.start);
        let Some(item) = self.places.get(at).filter(|place| place.contains(&span.start)) else {
            return 0;
        };
        let shared = &self.text.as_bytes()[item.start..span.start];
        let next_begun = self.places[at + 1..].iter().any(|later| later.start + shared.len() == span.end);
        let again = self.text.as_bytes()[span.clone()].ends_with(shared) && other.as_bytes().ends_with(shared);
        if next_begun && again { shared.len() } else { 0 }
    }
}

/// Where each change stands in two lists, an item put in or taken out from its marker on.
fn hunks_of_lists(before: &ItemSide, after: &ItemSide, revs: &[Revision]) -> Vec<edits::Piece> {
    revs.iter()
        .map(|rev| {
            let old = before.after_breaks(&rev.span.old);
            let new = after.after_breaks(&rev.span.new);
            let back = match (old.is_empty(), new.is_empty()) {
                (false, true) => before.told_after(&old, &after.text[..new.start]),
                (true, false) => after.told_after(&new, &before.text[..old.start]),
                _ => 0,
            };
            edits::Piece { old: old.start - back..old.end - back, new: new.start - back..new.end - back }
        })
        .collect()
}

/// Whether `place` has text of `span`.
fn has_text(place: &Range<usize>, span: &Range<usize>) -> bool {
    !span.is_empty() && place.start < span.end && span.start < place.end
}

/// What a row of a block that is drawn in place shows; a list has one for each item.
#[derive(Clone, Default)]
struct RowOf {
    /// The changes it tells of.
    changes: Vec<usize>,
    /// Those its removed text comes from: blank lines between items at any depth are none of it.
    old_text: Vec<usize>,
    /// Those its added text comes from: blank lines between items at any depth are none of it.
    new_text: Vec<usize>,
    /// Those of its changes that lead here: a change shown by several rows leads to one.
    leads: Vec<usize>,
    note: Option<String>,
}

impl RowOf {
    /// The change a click on this row goes to: one whose text is in this row (preferring one
    /// that leads here), or else one it merely tells.
    fn target(&self) -> Option<usize> {
        let has_text = |c: &usize| self.old_text.contains(c) || self.new_text.contains(c);
        self.leads
            .iter()
            .copied()
            .find(has_text)
            .or_else(|| self.new_text.first().copied())
            .or_else(|| self.old_text.first().copied())
            .or_else(|| self.leads.first().copied())
            .or_else(|| self.changes.first().copied())
    }
}

/// The rows of `block` when nothing in it changed.
fn plain_rows(block: &Block) -> Vec<RowOf> {
    let rows = match block {
        Block::List { items, .. } => items.len(),
        _ => 1,
    };
    vec![RowOf::default(); rows]
}

/// How far an item is from a change on one side: 0 when the change is in it or at its marker.
fn apart(place: &Range<usize>, span: &Range<usize>) -> usize {
    if place.end <= span.start {
        span.start - place.end + 1
    } else if span.end <= place.start {
        place.start - span.end
    } else {
        0
    }
}

/// The rows of two lists set side by side, each with its changes. Every change belongs to a row,
/// and every row that differs has a change: those whose item text parts on either side hold the
/// change (recording the old and new sides separately so each colour reflects its own change, and
/// leaving blank lines between items at any depth out of both), or else the nearest. A change
/// leads to the first row that shows it where it stands in the new text.
fn rows_of_list(
    pairs: &[Pair],
    before: &ItemSide,
    after: &ItemSide,
    changes: &[usize],
    hunks: &[edits::Piece],
) -> Vec<RowOf> {
    let sides = |row: usize| match pairs[row] {
        Pair::Both(b, a) => (Some(b), Some(a)),
        Pair::Before(b) => (Some(b), None),
        Pair::After(a) => (None, Some(a)),
    };
    let places = |row: usize| {
        let (b, a) = sides(row);
        (b.and_then(|b| before.places.get(b)), a.and_then(|a| after.places.get(a)))
    };
    let differs = |row: usize| !matches!(pairs[row], Pair::Both(b, a) if before.items[b] == after.items[a]);
    // Without text on this side, the change is in the item it stood right before in the line.
    let within = |side: &ItemSide, item: Option<usize>, span: &Range<usize>, other: &str| {
        let Some(item) = item else { return false };
        let Some(place) = side.places.get(item) else { return false };
        let parts = side.parts.get(item).map_or(&[][..], Vec::as_slice);
        parts
            .iter()
            .any(|part| has_text(part, span) || (span.is_empty() && part.start < span.start && span.start < part.end))
            || (span.is_empty() && span.start == place.start && !other.ends_with('\n'))
    };
    let distance = |row: usize, c: usize| {
        let (b, a) = places(row);
        let (b, a) = (b.map(|place| apart(place, &hunks[c].old)), a.map(|place| apart(place, &hunks[c].new)));
        b.into_iter().chain(a).min().unwrap_or(usize::MAX)
    };
    let mut rows: Vec<RowOf> = (0..pairs.len())
        .map(|row| {
            let (mut own, mut old_text, mut new_text) = (Vec::new(), Vec::new(), Vec::new());
            if differs(row) {
                let (b, a) = sides(row);
                for &c in changes {
                    let edits::Piece { old, new } = &hunks[c];
                    let in_old = within(before, b, old, &after.text[new.clone()]);
                    let in_new = within(after, a, new, &before.text[old.clone()]);
                    if in_old || in_new {
                        own.push(c);
                    }
                    if in_old && !old.is_empty() {
                        old_text.push(c);
                    }
                    if in_new && !new.is_empty() {
                        new_text.push(c);
                    }
                }
                if own.is_empty() {
                    own.extend(changes.iter().copied().min_by_key(|&c| distance(row, c)));
                }
            }
            RowOf { changes: own, old_text, new_text, ..RowOf::default() }
        })
        .collect();
    for &c in changes {
        if !rows.iter().any(|row| row.changes.contains(&c))
            && let Some(row) = (0..rows.len()).min_by_key(|&row| distance(row, c))
        {
            merge_sorted_unique(&mut rows[row].changes, &[c]);
        }
        let lead = (0..rows.len()).filter(|&row| rows[row].changes.contains(&c)).min_by_key(|&row| {
            let new_place = places(row).1;
            (new_place.is_none(), new_place.map(|place| apart(place, &hunks[c].new)))
        });
        if let Some(row) = lead {
            rows[row].leads.push(c);
        }
    }
    rows
}

/// The items of two lists as one list, each pair with the marks (deleted, added) of its row.
fn merge_items(
    before: &[ListItem],
    after: &[ListItem],
    pairs: &[Pair],
    b_refs: &Arc<RefDefs>,
    a_refs: &Arc<RefDefs>,
    marks: &dyn Fn(usize) -> (HtmlMark, HtmlMark),
) -> Option<Vec<ListItem>> {
    if before.iter().chain(after).any(|it| it.blocks.iter().any(is_special_block)) {
        return None;
    }
    let marked = |item: &ListItem, refs: &Arc<RefDefs>, mark: &HtmlMark| {
        let mut item = item.clone();
        for block in &mut item.blocks {
            mark_inline_block_all(block, refs, mark);
        }
        item
    };
    pairs
        .iter()
        .enumerate()
        .map(|(row, &pair)| {
            let (del, add) = marks(row);
            Some(match pair {
                Pair::Before(b) => marked(&before[b], b_refs, &del),
                Pair::After(a) => marked(&after[a], a_refs, &add),
                Pair::Both(b, a) => ListItem::new(
                    after[a].task,
                    try_merge_block_list(&before[b].blocks, &after[a].blocks, b_refs, a_refs, &del, &add)?,
                ),
            })
        })
        .collect()
}

fn try_merge_block_list(
    before: &[Block],
    after: &[Block],
    b_refs: &Arc<RefDefs>,
    a_refs: &Arc<RefDefs>,
    del: &HtmlMark,
    add: &HtmlMark,
) -> Option<Vec<Block>> {
    if before.iter().any(is_special_block) || after.iter().any(is_special_block) {
        return None;
    }
    let keys = |blocks: &[Block]| blocks.iter().map(|b| plain_text_of_blocks(std::slice::from_ref(b))).collect::<Vec<_>>();
    pair_up(&keys(before), &keys(after), 0..before.len(), 0..after.len(), &in_turn)
        .into_iter()
        .map(|pair| match pair {
            Pair::Before(b) => {
                let mut block = before[b].clone();
                mark_inline_block_all(&mut block, b_refs, del);
                Some(block)
            }
            Pair::After(a) => {
                let mut block = after[a].clone();
                mark_inline_block_all(&mut block, a_refs, add);
                Some(block)
            }
            Pair::Both(b, a) => try_merge_block_inline(&before[b], &after[a], b_refs, a_refs, del, add),
        })
        .collect()
}

fn try_merge_block_inline(
    before: &Block,
    after: &Block,
    b_refs: &Arc<RefDefs>,
    a_refs: &Arc<RefDefs>,
    del: &HtmlMark,
    add: &HtmlMark,
) -> Option<Block> {
    if is_special_block(before) || is_special_block(after) {
        return None;
    }
    match (before, after) {
        (
            Block::Paragraph(bi) | Block::Heading { content: bi, .. },
            Block::Paragraph(ai),
        ) => {
            let bf = Flat::from_inlines_with_refs(bi, b_refs);
            let af = Flat::from_inlines_with_refs(ai, a_refs);
            if has_changed_image_atom(&bf, &af) {
                return None;
            }
            Some(Block::Paragraph(diff_flat_revise(&bf, &af, del, add).to_inlines()))
        }
        (
            Block::Paragraph(bi) | Block::Heading { content: bi, .. },
            Block::Heading { level, content: ai },
        ) => {
            let bf = Flat::from_inlines_with_refs(bi, b_refs);
            let af = Flat::from_inlines_with_refs(ai, a_refs);
            if has_changed_image_atom(&bf, &af) {
                return None;
            }
            Some(Block::Heading {
                level: *level,
                content: diff_flat_revise(&bf, &af, del, add).to_inlines(),
            })
        }
        (Block::Quote(bc), Block::Quote(ac)) => {
            let merged = try_merge_block_list(bc, ac, b_refs, a_refs, del, add)?;
            Some(Block::Quote(merged))
        }
        (Block::Paragraph(bi), Block::Quote(ac)) if ac.len() == 1 => {
            if let Block::Paragraph(ai) = &ac[0] {
                let bf = Flat::from_inlines_with_refs(bi, b_refs);
                let af = Flat::from_inlines_with_refs(ai, a_refs);
                if has_changed_image_atom(&bf, &af) {
                    return None;
                }
                return Some(Block::Quote(vec![Block::Paragraph(
                    diff_flat_revise(&bf, &af, del, add).to_inlines(),
                )]));
            }
            None
        }
        (Block::Quote(bc), Block::Paragraph(ai)) if bc.len() == 1 => {
            if let Block::Paragraph(bi) = &bc[0] {
                let bf = Flat::from_inlines_with_refs(bi, b_refs);
                let af = Flat::from_inlines_with_refs(ai, a_refs);
                if has_changed_image_atom(&bf, &af) {
                    return None;
                }
                return Some(Block::Paragraph(
                    diff_flat_revise(&bf, &af, del, add).to_inlines(),
                ));
            }
            None
        }
        (
            Block::List { items: bi_list, .. },
            Block::List { start, marker, tight, items: ai_list },
        ) => {
            let pairs = pair_items(bi_list, ai_list);
            let items =
                merge_items(bi_list, ai_list, &pairs, b_refs, a_refs, &|_: usize| (del.clone(), add.clone()))?;
            Some(Block::List { start: *start, marker: *marker, tight: *tight, items })
        }
        _ => None,
    }
}

fn touched_blocks(
    positions: &Positions,
    text: &str,
    span: &Range<usize>,
    other_text: &str,
) -> Vec<usize> {
    if !span.is_empty() {
        return positions
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                r.as_ref()
                    .filter(|r| r.start < span.end && r.end > span.start)
                    .map(|_| i)
            })
            .collect();
    }
    let p = span.start;
    positions
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let r = r.as_ref()?;
            if r.start < p && p < r.end {
                return Some(i);
            }
            if p == r.start && !other_text.ends_with('\n') {
                return Some(i);
            }
            if p >= r.end && p <= text.len() {
                let gap = &text[r.end..p];
                if gap.bytes().all(|b| b == b'\n') {
                    let gap_nl = gap.len();
                    let other_nl = other_text.bytes().take_while(|&b| b == b'\n').count();
                    if gap_nl + other_nl < 2 && !(gap_nl > 0 && other_text.is_empty()) {
                        return Some(i);
                    }
                }
            }
            None
        })
        .collect()
}

/// Whether `span` is of line breaks alone, and in no block.
fn only_breaks(positions: &Positions, text: &str, span: &Range<usize>) -> bool {
    text[span.clone()].bytes().all(|b| b == b'\n')
        && !positions.blocks.iter().flatten().any(|place| place.start < span.end && span.start < place.end)
}

/// The blocks a change is in, before and after. A list that goes on beyond the change brings the
/// list its other items are in on the other side.
fn touched_sides(
    before: (&Document, &Positions, &str),
    after: (&Document, &Positions, &str),
    span: &edits::Piece,
) -> (Vec<usize>, Vec<usize>) {
    let mut b_blocks = touched_blocks(before.1, before.2, &span.old, &after.2[span.new.clone()]);
    let mut a_blocks = touched_blocks(after.1, after.2, &span.new, &before.2[span.old.clone()]);
    let b_more = lists_going_on((after.0, after.1, &a_blocks, &span.new), (before.0, before.1, &b_blocks, &span.old));
    let a_more = lists_going_on((before.0, before.1, &b_blocks, &span.old), (after.0, after.1, &a_blocks, &span.new));
    merge_sorted_unique(&mut b_blocks, &b_more);
    merge_sorted_unique(&mut a_blocks, &a_more);
    (b_blocks, a_blocks)
}

/// The last block that begins before `at`.
fn block_before(positions: &Positions, at: usize) -> Option<usize> {
    positions.blocks.iter().rposition(|place| place.as_ref().is_some_and(|place| place.start < at))
}

type TouchedSide<'a> = (&'a Document, &'a Positions, &'a [usize], &'a Range<usize>);

/// The lists of `there`, not touched yet, that hold items of a list touched `here` from before or
/// after the change.
fn lists_going_on(here: TouchedSide, there: TouchedSide) -> Vec<usize> {
    let (doc, positions, touched, span) = here;
    let (other_doc, other_positions, other_touched, other_span) = there;
    let mut found = Vec::new();
    for &block in touched {
        let (Block::List { items, .. }, Some(range)) = (&doc.blocks[block].block, &positions.blocks[block]) else {
            continue;
        };
        let others = &other_positions.blocks;
        let ahead = (range.start < span.start)
            .then(|| block_before(other_positions, other_span.start))
            .flatten();
        let behind = (range.end > span.end)
            .then(|| others.iter().position(|r| r.as_ref().is_some_and(|r| r.end > other_span.end)))
            .flatten();
        found.extend([ahead, behind].into_iter().flatten().filter(|other| {
            !other_touched.contains(other)
                && matches!(
                    &other_doc.blocks[*other].block,
                    Block::List { items: others, .. } if items.iter().any(|item| others.contains(item))
                )
        }));
    }
    found
}

fn diff_table_sides(
    before_side: &mut Document,
    after_side: &mut Document,
    del: &HtmlMark,
    add: &HtmlMark,
) {
    let top = TextPath::top(0);
    let Some((br, bc)) = before_side.table_cells(&top) else {
        return;
    };
    let Some((ar, ac)) = after_side.table_cells(&top) else {
        return;
    };
    let mut b_edits = Vec::new();
    let mut a_edits = Vec::new();
    let max_r = br.max(ar);
    let max_c = bc.max(ac);
    for r in 0..max_r {
        for c in 0..max_c {
            let cell_path = TextPath { cell: Some((r, c)), ..top.clone() };
            match (r < br && c < bc, r < ar && c < ac) {
                (true, true) => {
                    if let (Some(bf), Some(af)) = (before_side.flat(&cell_path), after_side.flat(&cell_path)) {
                        let (mut ba, mut aa) = diff_flat_sides(&bf, &af, del, add);
                        if ba != bf {
                            b_edits.push(((r, c), std::mem::take(&mut ba).to_inlines()));
                        }
                        if aa != af {
                            a_edits.push(((r, c), std::mem::take(&mut aa).to_inlines()));
                        }
                    }
                }
                (true, false) => {
                    if let Some(mut bf) = before_side.flat(&cell_path) {
                        mark_flat_all(&mut bf, del);
                        b_edits.push(((r, c), bf.to_inlines()));
                    }
                }
                (false, true) => {
                    if let Some(mut af) = after_side.flat(&cell_path) {
                        mark_flat_all(&mut af, add);
                        a_edits.push(((r, c), af.to_inlines()));
                    }
                }
                (false, false) => {}
            }
        }
    }
    if !b_edits.is_empty() {
        before_side.set_cells(&top, b_edits);
    }
    if !a_edits.is_empty() {
        after_side.set_cells(&top, a_edits);
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread went through the places of a block.
    static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The places with text of the block at `block`, found by going through all of it.
fn places_of(doc: &Document, block: usize) -> Vec<TextPath> {
    #[cfg(test)]
    WALKS.with(|n| n.set(n.get() + 1));
    doc.places_in(block)
}

/// The places with text of the list at `block`, item by item.
fn places_by_item(doc: &Document, block: usize, items: usize) -> Vec<Vec<TextPath>> {
    let mut by_item = vec![Vec::new(); items];
    for path in places_of(doc, block) {
        if let Some(&Step::List(item, _)) = path.steps.first() {
            by_item[item].push(path);
        }
    }
    by_item
}

/// Marks what differs between two lists, item by item.
fn diff_list_sides(
    before_side: &mut Document,
    after_side: &mut Document,
    before: &[ListItem],
    after: &[ListItem],
    del: &HtmlMark,
    add: &HtmlMark,
) {
    let mut b_all = places_by_item(before_side, 0, before.len());
    let mut a_all = places_by_item(after_side, 0, after.len());
    for pair in pair_items(before, after) {
        let (b_places, a_places) = match pair {
            Pair::Both(b, a) if before[b] == after[a] => continue,
            Pair::Both(b, a) => (std::mem::take(&mut b_all[b]), std::mem::take(&mut a_all[a])),
            Pair::Before(b) => (std::mem::take(&mut b_all[b]), Vec::new()),
            Pair::After(a) => (Vec::new(), std::mem::take(&mut a_all[a])),
        };
        if b_places.len() != a_places.len() {
            mark_places(before_side, b_places, del);
            mark_places(after_side, a_places, add);
            continue;
        }
        for (p_b, p_a) in b_places.iter().zip(&a_places) {
            if p_b.cell.is_none()
                && p_a.cell.is_none()
                && !before_side.is_code(p_b)
                && !before_side.is_math_display(p_b)
                && !after_side.is_code(p_a)
                && !after_side.is_math_display(p_a)
                && let (Some(bf), Some(af)) = (before_side.flat(p_b), after_side.flat(p_a))
            {
                let (ba, aa) = diff_flat_sides(&bf, &af, del, add);
                before_side.set_flat(p_b, &ba);
                after_side.set_flat(p_a, &aa);
            }
        }
    }
}

fn diff_side_docs(
    before_side: &mut Document,
    after_side: &mut Document,
    del: &HtmlMark,
    add: &HtmlMark,
) -> bool {
    let mut unfold_details = false;
    let check_details = |d: &Document| -> bool {
        d.blocks
            .iter()
            .any(|e| matches!(e.block, Block::Details { .. }))
    };
    if before_side.blocks.len() == 1 && after_side.blocks.len() == 1 {
        let b_blk = before_side.blocks[0].block.clone();
        let a_blk = after_side.blocks[0].block.clone();
        match (&b_blk, &a_blk) {
            (
                Block::Raw { kind: RawKind::Table, .. },
                Block::Raw { kind: RawKind::Table, .. },
            ) => {
                diff_table_sides(before_side, after_side, del, add);
                return false;
            }
            (Block::List { items: before, .. }, Block::List { items: after, .. }) => {
                diff_list_sides(before_side, after_side, before, after, del, add);
                return false;
            }
            (Block::Details { children: bc, .. }, Block::Details { children: ac, .. }) => {
                if bc.len() != ac.len() || bc.get(1..) != ac.get(1..) {
                    unfold_details = true;
                }
                let shared_n = bc.len().min(ac.len());
                for ci in 0..shared_n {
                    let mut p = TextPath::top(0);
                    p.steps.push(Step::Details(ci));
                    if let (Some(bf), Some(af)) = (before_side.flat(&p), after_side.flat(&p)) {
                        let (ba, aa) = diff_flat_sides(&bf, &af, del, add);
                        before_side.set_flat(&p, &ba);
                        after_side.set_flat(&p, &aa);
                    }
                }
                for ci in shared_n..bc.len() {
                    let mut p = TextPath::top(0);
                    p.steps.push(Step::Details(ci));
                    if let Some(mut bf) = before_side.flat(&p) {
                        mark_flat_all(&mut bf, del);
                        before_side.set_flat(&p, &bf);
                    }
                }
                for ci in shared_n..ac.len() {
                    let mut p = TextPath::top(0);
                    p.steps.push(Step::Details(ci));
                    if let Some(mut af) = after_side.flat(&p) {
                        mark_flat_all(&mut af, add);
                        after_side.set_flat(&p, &af);
                    }
                }
                return unfold_details;
            }
            (
                Block::Paragraph(_) | Block::Heading { .. },
                Block::Paragraph(_) | Block::Heading { .. },
            ) if !is_image_block(&b_blk) && !is_image_block(&a_blk) => {
                let p = TextPath::top(0);
                if let (Some(bf), Some(af)) = (before_side.flat(&p), after_side.flat(&p)) {
                    let (ba, aa) = diff_flat_sides(&bf, &af, del, add);
                    before_side.set_flat(&p, &ba);
                    after_side.set_flat(&p, &aa);
                    return false;
                }
            }
            _ => {}
        }
        let bp = places_of(before_side, 0);
        let ap = places_of(after_side, 0);
        if !is_image_block(&b_blk) && !is_image_block(&a_blk) && bp.len() == ap.len() && !bp.is_empty() {
            for (p_b, p_a) in bp.iter().zip(ap.iter()) {
                if p_b == p_a
                    && p_b.cell.is_none()
                    && !before_side.is_code(p_b)
                    && !before_side.is_math_display(p_b)
                    && !after_side.is_code(p_a)
                    && !after_side.is_math_display(p_a)
                    && let (Some(bf), Some(af)) = (before_side.flat(p_b), after_side.flat(p_a))
                {
                    let (ba, aa) = diff_flat_sides(&bf, &af, del, add);
                    before_side.set_flat(p_b, &ba);
                    after_side.set_flat(p_a, &aa);
                }
            }
            return unfold_details;
        }
    }
    mark_doc_all(before_side, del);
    mark_doc_all(after_side, add);
    if check_details(before_side) || check_details(after_side) {
        unfold_details = true;
    }
    unfold_details
}

fn build_side_pair(
    before_doc: &Document,
    b_blocks: &[usize],
    after_doc: &Document,
    a_blocks: &[usize],
    colors: &ReviewColors,
    del_rejected: bool,
    add_rejected: bool,
) -> (Document, Document, Option<Unfolded>, bool) {
    let pick = |doc: &Document, indices: &[usize]| -> Document {
        let blocks = indices
            .iter()
            .filter_map(|&ix| doc.blocks.get(ix).map(|e| e.block.clone()))
            .collect();
        Document::from_blocks_with_refs(blocks, Arc::clone(doc.ref_defs_arc()))
    };
    let mut before_side = pick(before_doc, b_blocks);
    let mut after_side = pick(after_doc, a_blocks);
    let del_m = del_mark(colors, del_rejected);
    let add_m = add_mark(colors, add_rejected);
    let unfolded = diff_side_docs(&mut before_side, &mut after_side, &del_m, &add_m).then(|| Unfolded {
        before: unfold_details_map(&before_side),
        after: unfold_details_map(&after_side),
    });
    let prefer_stack = before_side.blocks.iter().any(|e| is_table_or_code(&e.block))
        || after_side.blocks.iter().any(|e| is_table_or_code(&e.block));
    (before_side, after_side, unfolded, prefer_stack)
}

/// The `<details>` of the two sides, all open: the change is inside them.
#[derive(Clone, Debug)]
pub(crate) struct Unfolded {
    pub before: HashMap<TextPath, bool>,
    pub after: HashMap<TextPath, bool>,
}

fn collect_details_in(block: &Block, path: &TextPath, out: &mut HashMap<TextPath, bool>) {
    let mut inside = |step: Step, child: &Block| {
        let mut child_path = path.clone();
        child_path.steps.push(step);
        collect_details_in(child, &child_path, out);
    };
    match block {
        Block::Details { children, .. } => {
            children.iter().enumerate().for_each(|(ci, child)| inside(Step::Details(ci), child));
            out.insert(path.clone(), false);
        }
        Block::Quote(children) => {
            children.iter().enumerate().for_each(|(ci, child)| inside(Step::Quote(ci), child));
        }
        Block::List { items, .. } => {
            for (ii, item) in items.iter().enumerate() {
                item.blocks.iter().enumerate().for_each(|(ci, child)| inside(Step::List(ii, ci), child));
            }
        }
        Block::Columns(cols) => {
            for (col_ix, col) in cols.iter().enumerate() {
                col.blocks.iter().enumerate().for_each(|(ci, child)| inside(Step::Column(col_ix, ci), child));
            }
        }
        _ => {}
    }
}

fn unfold_details_map(doc: &Document) -> HashMap<TextPath, bool> {
    let mut map = HashMap::new();
    for (b, entry) in doc.blocks.iter().enumerate() {
        collect_details_in(&entry.block, &TextPath::top(b), &mut map);
    }
    map
}

#[derive(Clone, Debug)]
pub(crate) enum ReviseRow {
    Block {
        block_ix: usize,
        /// The item a row of a list shows; a list has a row for each, so a long one is drawn
        /// only where it is seen.
        item: Option<usize>,
        kind: Option<ChangeKind>,
        changes: Vec<usize>,
        /// The change a click on this row goes to.
        target: Option<usize>,
        state: Option<ChangeState>,
        badge: Option<(usize, ChangeState)>,
        note: Option<String>,
    },
    ChangedBlock {
        before_doc: Document,
        after_doc: Document,
        unfolded: Option<Unfolded>,
        prefer_stack: bool,
        kind: ChangeKind,
        changes: Vec<usize>,
        /// The change a click on this row goes to.
        target: usize,
        state: Option<ChangeState>,
        badge: Option<(usize, ChangeState)>,
        note: Option<String>,
    },
    DeletedBlock {
        doc: Document,
        change_ix: usize,
        rejected: bool,
        badge: Option<(usize, ChangeState)>,
    },
}

pub(crate) struct ReviseDoc {
    pub doc: Document,
    pub footnotes: Arc<FootnoteIndex>,
    pub rows: Vec<ReviseRow>,
    pub change_row: Vec<usize>,
    pub change_kinds: Vec<ChangeKind>,
}

struct RevGroup {
    changes: Vec<usize>,
    /// Those of its changes its removed and added text come from, as in `RowOf`.
    old_text: Vec<usize>,
    new_text: Vec<usize>,
    b_blocks: Vec<usize>,
    a_blocks: Vec<usize>,
    new_pos: usize,
}

impl RevGroup {
    /// The one row of a block that is no list.
    fn row(&self, note: Option<String>) -> RowOf {
        RowOf {
            changes: self.changes.clone(),
            old_text: self.old_text.clone(),
            new_text: self.new_text.clone(),
            leads: self.changes.clone(),
            note,
        }
    }
}

/// Blocks taken out whole, shown above or below the block `anchor` of the new text.
struct RemovedBlocks {
    anchor: usize,
    below: bool,
    doc: Document,
    changes: Vec<usize>,
    rejected: bool,
    badge: Option<(usize, ChangeState)>,
}

impl RemovedBlocks {
    fn push_row(&self, rows: &mut Vec<ReviseRow>, lead_row: &mut [Option<usize>]) {
        lead_to(rows.len(), &self.changes, lead_row);
        rows.push(ReviseRow::DeletedBlock {
            doc: self.doc.clone(),
            change_ix: self.changes[0],
            rejected: self.rejected,
            badge: self.badge,
        });
    }
}

/// `row` is where `changes` lead, but for those told by a row before it.
fn lead_to(row: usize, changes: &[usize], lead_row: &mut [Option<usize>]) {
    for &c in changes {
        lead_row[c].get_or_insert(row);
    }
}

fn merge_sorted_unique(dst: &mut Vec<usize>, src: &[usize]) {
    for &v in src {
        if !dst.contains(&v) {
            dst.push(v);
        }
    }
    dst.sort_unstable();
}

fn aggregate_state(changes: &[usize], states: &[ChangeState]) -> Option<ChangeState> {
    let first = *changes.first()?;
    let s0 = states.get(first).copied().unwrap_or(ChangeState::Pending);
    changes
        .iter()
        .all(|&c| states.get(c).copied().unwrap_or(ChangeState::Pending) == s0)
        .then_some(s0)
}

fn group_kind(changes: &[usize], change_kinds: &[ChangeKind]) -> ChangeKind {
    let has_add = changes
        .iter()
        .any(|&c| matches!(change_kinds.get(c), Some(ChangeKind::Add | ChangeKind::Mix)));
    let has_del = changes
        .iter()
        .any(|&c| matches!(change_kinds.get(c), Some(ChangeKind::Del | ChangeKind::Mix)));
    combine_kind(has_add, has_del)
}

pub(crate) fn build_revise_doc(
    before_unix: &str,
    after_unix: &str,
    revs: &[Revision],
    states: &[ChangeState],
    colors: &ReviewColors,
) -> ReviseDoc {
    let before_doc = Document::open(before_unix);
    let mut after_doc = Document::open(after_unix);
    let footnotes = Arc::new(FootnoteIndex::build(&after_doc));
    let before_pos = Positions::new(&before_doc);
    let after_pos = Positions::new(&after_doc);

    let change_kinds: Vec<ChangeKind> = revs.iter().map(revision_kind).collect();
    let mut groups: Vec<RevGroup> = Vec::new();
    // The blocks of the new text each change is in.
    let mut new_blocks: Vec<Vec<usize>> = Vec::with_capacity(revs.len());
    // The changes of blank lines alone, each with the block before it, which tells them.
    let mut blank: Vec<(usize, usize)> = Vec::new();
    // Changes that have no block before them; shown at the first row there is.
    let mut before_first: Vec<usize> = Vec::new();
    for (i, rev) in revs.iter().enumerate() {
        let (b_blocks, a_blocks) = touched_sides(
            (&before_doc, &before_pos, before_unix),
            (&after_doc, &after_pos, after_unix),
            &rev.span,
        );
        let blank_lines =
            only_breaks(&before_pos, before_unix, &rev.span.old) && only_breaks(&after_pos, after_unix, &rev.span.new);
        if blank_lines || (b_blocks.is_empty() && a_blocks.is_empty()) {
            match block_before(&after_pos, rev.span.new.start) {
                Some(block) => {
                    blank.push((i, block));
                    new_blocks.push(vec![block]);
                }
                None => {
                    before_first.push(i);
                    new_blocks.push(Vec::new());
                }
            }
            continue;
        }
        new_blocks.push(a_blocks.clone());
        let has_old = !rev.span.old.is_empty() && !only_breaks(&before_pos, before_unix, &rev.span.old);
        let has_new = !rev.span.new.is_empty() && !only_breaks(&after_pos, after_unix, &rev.span.new);
        let overlap = groups.iter_mut().find(|g| {
            (!g.a_blocks.is_empty() && a_blocks.iter().any(|ab| g.a_blocks.contains(ab)))
                || (!g.b_blocks.is_empty() && b_blocks.iter().any(|bb| g.b_blocks.contains(bb)))
        });
        if let Some(g) = overlap {
            g.changes.push(i);
            if has_old {
                g.old_text.push(i);
            }
            if has_new {
                g.new_text.push(i);
            }
            merge_sorted_unique(&mut g.b_blocks, &b_blocks);
            merge_sorted_unique(&mut g.a_blocks, &a_blocks);
        } else {
            groups.push(RevGroup {
                changes: vec![i],
                old_text: has_old.then_some(i).into_iter().collect(),
                new_text: has_new.then_some(i).into_iter().collect(),
                b_blocks,
                a_blocks,
                new_pos: rev.span.new.start,
            });
        }
    }

    let mut removed: Vec<RemovedBlocks> = Vec::new();
    let mut block_row_override: HashMap<usize, ReviseRow> = HashMap::new();
    let mut skip_blocks: Vec<bool> = vec![false; after_doc.blocks.len()];
    let mut block_rows: HashMap<usize, Vec<RowOf>> = HashMap::new();
    for &(c, block) in &blank {
        if let Some(g) = groups.iter_mut().find(|g| g.a_blocks.contains(&block)) {
            merge_sorted_unique(&mut g.changes, &[c]);
        } else if let Some(row) = block_rows
            .entry(block)
            .or_insert_with(|| plain_rows(&after_doc.blocks[block].block))
            .last_mut()
        {
            row.changes.push(c);
            row.leads.push(c);
        }
    }
    let all_rejected = |changes: &[usize]| aggregate_state(changes, states) == Some(ChangeState::Rejected);
    // A side takes the answer of the changes its text comes from; a side with none of its own (text
    // that was only split, joined or moved) that of the other side, then that of all the row tells.
    let side_rejected = |own: &[usize], other: &[usize], all: &[usize]| {
        all_rejected([own, other, all].into_iter().find(|from| !from.is_empty()).unwrap_or_default())
    };
    // A change with an answer, which the row it leads to tells.
    let answered = |c: usize| {
        states.get(c).copied().filter(|&state| state != ChangeState::Pending).map(|state| (c, state))
    };

    for g in &groups {
        let st = aggregate_state(&g.changes, states);
        let del_rejected = side_rejected(&g.old_text, &g.new_text, &g.changes);
        let add_rejected = side_rejected(&g.new_text, &g.old_text, &g.changes);
        let kind = group_kind(&g.changes, &change_kinds);
        let badge = g.changes.first().copied().and_then(answered);

        if g.a_blocks.is_empty() && !g.b_blocks.is_empty() {
            let picked: Vec<Block> = g
                .b_blocks
                .iter()
                .filter_map(|&bi| before_doc.blocks.get(bi).map(|e| e.block.clone()))
                .collect();
            let mut del_doc = Document::from_blocks_with_refs(picked, Arc::clone(before_doc.ref_defs_arc()));
            mark_doc_all(&mut del_doc, &del_mark(colors, del_rejected));
            let anchor_b = after_pos
                .blocks
                .iter()
                .enumerate()
                .find_map(|(b, r)| r.as_ref().filter(|r| r.start >= g.new_pos).map(|_| b));
            let (anchor, below) = match anchor_b {
                Some(b) => (b, false),
                None => (after_doc.blocks.len().saturating_sub(1), true),
            };
            removed.push(RemovedBlocks { anchor, below, doc: del_doc, changes: g.changes.clone(), rejected: del_rejected, badge });
            continue;
        }

        if g.b_blocks.is_empty() && !g.a_blocks.is_empty() {
            for &ai in &g.a_blocks {
                let list_rows = match &after_doc.blocks[ai].block {
                    Block::List { items, .. } => {
                        let pairs: Vec<Pair> = (0..items.len()).map(Pair::After).collect();
                        let before = ItemSide { text: before_unix, items: &[], places: Vec::new(), parts: Vec::new() };
                        let (places, parts) = after_pos.list_items(ai);
                        let after = ItemSide { text: after_unix, items, places, parts };
                        let own: Vec<usize> =
                            g.changes.iter().copied().filter(|&c| new_blocks[c].contains(&ai)).collect();
                        let hunks = hunks_of_lists(&before, &after, revs);
                        Some(rows_of_list(&pairs, &before, &after, &own, &hunks))
                    }
                    _ => None,
                };
                let rows = match list_rows {
                    Some(rows) => {
                        for (row, places) in rows.iter().zip(places_by_item(&after_doc, ai, rows.len())) {
                            mark_places(
                                &mut after_doc,
                                places,
                                &add_mark(colors, side_rejected(&row.new_text, &row.old_text, &row.changes)),
                            );
                        }
                        rows
                    }
                    None => {
                        mark_block_all(&mut after_doc, ai, &add_mark(colors, add_rejected));
                        vec![g.row(None)]
                    }
                };
                block_rows.insert(ai, rows);
            }
            continue;
        }

        if g.b_blocks.len() == 1 && g.a_blocks.len() == 1 {
            let bi = g.b_blocks[0];
            let ai = g.a_blocks[0];
            let b_blk = &before_doc.blocks[bi].block;
            let a_blk = &after_doc.blocks[ai].block;
            let note = structural_note(b_blk, a_blk);
            let (b_refs, a_refs) = (before_doc.ref_defs_arc(), after_doc.ref_defs_arc());
            let merged = match (b_blk, a_blk) {
                (
                    Block::List { start: b_start, items: old, .. },
                    Block::List { start, marker, tight, items: new },
                ) => {
                    let (b_places, b_parts) = before_pos.list_items(bi);
                    let (a_places, a_parts) = after_pos.list_items(ai);
                    let before = ItemSide { text: before_unix, items: old, places: b_places, parts: b_parts };
                    let after = ItemSide { text: after_unix, items: new, places: a_places, parts: a_parts };
                    let hunks = hunks_of_lists(&before, &after, revs);
                    let pairs = pair_items(old, new);
                    let mut rows = rows_of_list(&pairs, &before, &after, &g.changes, &hunks);
                    // A list of another kind says so once, at its first item.
                    let mut kind_note = list_kind_note(ListKind::of(*b_start, old), ListKind::of(*start, new));
                    for (row, &pair) in rows.iter_mut().zip(&pairs) {
                        row.note = kind_note.take().or_else(|| item_note(pair, old, new));
                    }
                    let marks = |row: usize| {
                        let row = &rows[row];
                        (
                            del_mark(colors, side_rejected(&row.old_text, &row.new_text, &row.changes)),
                            add_mark(colors, side_rejected(&row.new_text, &row.old_text, &row.changes)),
                        )
                    };
                    merge_items(old, new, &pairs, b_refs, a_refs, &marks)
                        .map(|items| (Block::List { start: *start, marker: *marker, tight: *tight, items }, rows))
                }
                _ => try_merge_block_inline(
                    b_blk,
                    a_blk,
                    b_refs,
                    a_refs,
                    &del_mark(colors, del_rejected),
                    &add_mark(colors, add_rejected),
                )
                .map(|block| (block, vec![g.row(note.clone())])),
            };
            if let Some((block, rows)) = merged {
                after_doc.blocks[ai].block = block;
                block_rows.insert(ai, rows);
                continue;
            }
            let (before_side, after_side, unfolded, prefer_stack) =
                build_side_pair(&before_doc, &g.b_blocks, &after_doc, &g.a_blocks, colors, del_rejected, add_rejected);
            block_row_override.insert(
                ai,
                ReviseRow::ChangedBlock {
                    before_doc: before_side,
                    after_doc: after_side,
                    unfolded,
                    prefer_stack,
                    kind,
                    changes: g.changes.clone(),
                    target: g.row(None).target().unwrap_or(0),
                    state: st,
                    badge,
                    note,
                },
            );
            continue;
        }

        if !g.a_blocks.is_empty() {
            let first_a = g.a_blocks[0];
            let (before_side, after_side, unfolded, prefer_stack) =
                build_side_pair(&before_doc, &g.b_blocks, &after_doc, &g.a_blocks, colors, del_rejected, add_rejected);
            for &ai in &g.a_blocks[1..] {
                skip_blocks[ai] = true;
            }
            block_row_override.insert(
                first_a,
                ReviseRow::ChangedBlock {
                    before_doc: before_side,
                    after_doc: after_side,
                    unfolded,
                    prefer_stack,
                    kind,
                    changes: g.changes.clone(),
                    target: g.row(None).target().unwrap_or(0),
                    state: st,
                    badge,
                    note: None,
                },
            );
        }
    }

    let mut rows = Vec::with_capacity(after_doc.blocks.len() + removed.len());
    // The row each change leads to.
    let mut lead_row: Vec<Option<usize>> = vec![None; revs.len()];

    for b in 0..after_doc.blocks.len() {
        for gone in removed.iter().filter(|gone| gone.anchor == b && !gone.below) {
            gone.push_row(&mut rows, &mut lead_row);
        }

        if footnotes.is_def_block(b) || skip_blocks[b] {
            continue;
        }

        if let Some(custom) = block_row_override.remove(&b) {
            if let ReviseRow::ChangedBlock { changes, .. } = &custom {
                lead_to(rows.len(), changes, &mut lead_row);
            }
            rows.push(custom);
        } else {
            let block = &after_doc.blocks[b].block;
            let is_list = matches!(block, Block::List { .. });
            let own = block_rows.remove(&b).unwrap_or_else(|| plain_rows(block));
            for (i, row_of) in own.into_iter().enumerate() {
                let target = row_of.target();
                let RowOf { changes, leads, note, .. } = row_of;
                let at = rows.len();
                lead_to(at, &leads, &mut lead_row);
                rows.push(ReviseRow::Block {
                    block_ix: b,
                    item: is_list.then_some(i),
                    kind: (!changes.is_empty()).then(|| group_kind(&changes, &change_kinds)),
                    state: aggregate_state(&changes, states),
                    // Said once, by the row the change leads to.
                    badge: leads.iter().filter(|&&c| lead_row[c] == Some(at)).find_map(|&c| answered(c)),
                    changes,
                    target,
                    note,
                });
            }
        }

        for gone in removed.iter().filter(|gone| gone.anchor == b && gone.below) {
            gone.push_row(&mut rows, &mut lead_row);
        }
    }

    // Handle pure-deletion in an otherwise empty document.
    if after_doc.blocks.is_empty() {
        for gone in &removed {
            gone.push_row(&mut rows, &mut lead_row);
        }
    }

    // Changes with no block before them are shown at the first row there is.
    if !before_first.is_empty()
        && let Some((row_ix, row)) = rows
            .iter_mut()
            .enumerate()
            .find(|(_, row)| !matches!(row, ReviseRow::DeletedBlock { .. }))
    {
        lead_to(row_ix, &before_first, &mut lead_row);
        match row {
            ReviseRow::Block { changes, kind, state, badge, target, .. } => {
                merge_sorted_unique(changes, &before_first);
                *kind = Some(group_kind(changes, &change_kinds));
                *state = aggregate_state(changes, states);
                if badge.is_none() {
                    *badge = before_first.iter().copied().find_map(answered);
                }
                if target.is_none() {
                    *target = before_first.first().copied();
                }
            }
            ReviseRow::ChangedBlock { changes, kind, state, badge, .. } => {
                merge_sorted_unique(changes, &before_first);
                *kind = group_kind(changes, &change_kinds);
                *state = aggregate_state(changes, states);
                if badge.is_none() {
                    *badge = before_first.iter().copied().find_map(answered);
                }
            }
            ReviseRow::DeletedBlock { .. } => {}
        }
    }

    // A change before every block of the page leads to its start.
    let change_row = lead_row.into_iter().map(|row| row.unwrap_or(0)).collect();

    ReviseDoc {
        doc: after_doc,
        footnotes,
        rows,
        change_row,
        change_kinds,
    }
}

pub(crate) struct CompareCard {
    pub change_ix: usize,
    pub kind: ChangeKind,
    pub state: ChangeState,
    pub before_doc: Document,
    pub after_doc: Document,
    pub unfolded: Option<Unfolded>,
    pub note: Option<String>,
}

pub(crate) struct CompareDoc {
    pub cards: Vec<CompareCard>,
}

pub(crate) fn build_compare_doc(
    before_unix: &str,
    after_unix: &str,
    revs: &[Revision],
    states: &[ChangeState],
    colors: &ReviewColors,
) -> CompareDoc {
    let before_doc = Document::open(before_unix);
    let after_doc = Document::open(after_unix);
    let before_pos = Positions::new(&before_doc);
    let after_pos = Positions::new(&after_doc);

    let mut cards = Vec::with_capacity(revs.len());
    for (i, rev) in revs.iter().enumerate() {
        let state = states.get(i).copied().unwrap_or(ChangeState::Pending);
        let kind = revision_kind(rev);
        let (b_blocks, a_blocks) = touched_sides(
            (&before_doc, &before_pos, before_unix),
            (&after_doc, &after_pos, after_unix),
            &rev.span,
        );
        let note = if b_blocks.len() == 1 && a_blocks.len() == 1 {
            structural_note(&before_doc.blocks[b_blocks[0]].block, &after_doc.blocks[a_blocks[0]].block)
        } else {
            None
        };
        let (before_side, after_side, unfolded, _) =
            build_side_pair(&before_doc, &b_blocks, &after_doc, &a_blocks, colors, false, false);
        cards.push(CompareCard {
            change_ix: i,
            kind,
            state,
            before_doc: before_side,
            after_doc: after_side,
            unfolded,
            note,
        });
    }
    CompareDoc { cards }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceRow {
    pub kind: char,
    pub old_no: Option<usize>,
    pub new_no: Option<usize>,
    pub line: String,
    pub words: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SourceItem {
    Context(SourceRow),
    Gap,
    Hunk {
        changes: Vec<usize>,
        kind: ChangeKind,
        state: Option<ChangeState>,
        rows: Vec<SourceRow>,
    },
}

pub(crate) struct SourceDoc {
    pub items: Vec<SourceItem>,
    pub change_item: Vec<usize>,
    pub change_kinds: Vec<ChangeKind>,
}

fn word_ranges_pair(del_line: &str, add_line: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if del_line.len() + add_line.len() > 4000 {
        return (Vec::new(), Vec::new());
    }
    let ops = edits::word_diff(del_line, add_line);
    if ops.iter().filter(|(kind, _)| *kind == '=').count() < 1 {
        return (Vec::new(), Vec::new());
    }
    let collect = |keep: char| -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        let mut at = 0usize;
        let mut start: Option<usize> = None;
        for &(kind, word) in &ops {
            if kind != '=' && kind != keep {
                continue;
            }
            if kind == keep {
                start.get_or_insert(at);
            } else if let Some(s) = start.take() {
                ranges.push(s..at);
            }
            at += word.len();
        }
        if let Some(s) = start {
            ranges.push(s..at);
        }
        ranges
    };
    (collect('-'), collect('+'))
}

pub(crate) fn build_source_doc(
    before_unix: &str,
    after_unix: &str,
    revs: &[Revision],
    states: &[ChangeState],
    whole: bool,
    is_new_note: bool,
) -> SourceDoc {
    if is_new_note {
        let mut lines: Vec<&str> = after_unix.split('\n').collect();
        if lines.len() > 1 && lines.last() == Some(&"") {
            lines.pop();
        }
        let rows = lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| SourceRow {
                kind: '+',
                old_no: None,
                new_no: Some(i + 1),
                line: line.to_owned(),
                words: Vec::new(),
            })
            .collect();
        return SourceDoc {
            items: vec![SourceItem::Hunk {
                changes: Vec::new(),
                kind: ChangeKind::Add,
                state: None,
                rows,
            }],
            change_item: Vec::new(),
            change_kinds: Vec::new(),
        };
    }

    let old_lines: Vec<&str> = before_unix.split('\n').collect();
    let hunks = edits::source_hunks(before_unix, after_unix, revs);
    let last = old_lines.len() - usize::from(before_unix.ends_with('\n'));
    let around = 3usize;
    let mut items = Vec::new();
    let mut change_item = vec![0usize; revs.len()];
    let change_kinds: Vec<ChangeKind> = revs.iter().map(revision_kind).collect();

    let mut o = 0usize;
    let mut shift = 0isize;
    let push_context = |from: usize, to: usize, shift: isize, items: &mut Vec<SourceItem>| {
        for k in from..to {
            items.push(SourceItem::Context(SourceRow {
                kind: '=',
                old_no: Some(k + 1),
                new_no: Some((k as isize + 1 + shift) as usize),
                line: old_lines[k].to_owned(),
                words: Vec::new(),
            }));
        }
    };

    for (h, hunk) in hunks.iter().enumerate() {
        if whole {
            push_context(o, hunk.old_lines.start, shift, &mut items);
        } else {
            let start = o.max(hunk.old_lines.start.saturating_sub(around));
            if start > o {
                items.push(SourceItem::Gap);
            }
            push_context(start, hunk.old_lines.start, shift, &mut items);
        }

        let mut rows: Vec<SourceRow> = hunk
            .rows
            .iter()
            .map(|r| SourceRow {
                kind: r.kind,
                old_no: r.old,
                new_no: r.new,
                line: r.line.to_owned(),
                words: Vec::new(),
            })
            .collect();

        let mut i = 0usize;
        while i < rows.len() {
            if rows[i].kind != '-' {
                i += 1;
                continue;
            }
            let del_start = i;
            while i < rows.len() && rows[i].kind == '-' {
                i += 1;
            }
            let del_end = i;
            let add_start = i;
            while i < rows.len() && rows[i].kind == '+' {
                i += 1;
            }
            let add_end = i;
            let pairs = (del_end - del_start).min(add_end - add_start);
            for k in 0..pairs {
                let (dw, aw) = word_ranges_pair(&rows[del_start + k].line, &rows[add_start + k].line);
                rows[del_start + k].words = dw;
                rows[add_start + k].words = aw;
            }
        }

        let hunk_state = if hunk.changes.is_empty() {
            None
        } else {
            let s0 = states.get(hunk.changes[0]).copied().unwrap_or(ChangeState::Pending);
            (s0 != ChangeState::Pending
                && hunk
                    .changes
                    .iter()
                    .all(|&c| states.get(c).copied().unwrap_or(ChangeState::Pending) == s0))
            .then_some(s0)
        };
        let hunk_add = hunk
            .changes
            .iter()
            .any(|&c| matches!(change_kinds.get(c), Some(ChangeKind::Add | ChangeKind::Mix)));
        let hunk_del = hunk
            .changes
            .iter()
            .any(|&c| matches!(change_kinds.get(c), Some(ChangeKind::Del | ChangeKind::Mix)));

        let item_ix = items.len();
        for &c in &hunk.changes {
            if c < change_item.len() {
                change_item[c] = item_ix;
            }
        }
        items.push(SourceItem::Hunk {
            changes: hunk.changes.clone(),
            kind: combine_kind(hunk_add, hunk_del),
            state: hunk_state,
            rows,
        });

        shift += hunk.new_lines.len() as isize - hunk.old_lines.len() as isize;
        o = hunk.old_lines.end;
        if !whole {
            let next_start = hunks.get(h + 1).map_or(last, |nh| nh.old_lines.start);
            let end = next_start.min(last).min(o + around);
            push_context(o, end, shift, &mut items);
            o = end;
        }
    }

    if whole {
        push_context(o, last, shift, &mut items);
    } else if o < last {
        items.push(SourceItem::Gap);
    }

    SourceDoc {
        items,
        change_item,
        change_kinds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_ai::edits::{Edit, PreparedNote, revisions};

    fn colors() -> ReviewColors {
        ReviewColors {
            add_bg_hex: "#d3f5db",
            add_ink_hex: "#0b4f1f",
            del_bg_hex: "#ffdcd8",
            del_ink_hex: "#82071e",
            dropped_bg_hex: "#292e2d14",
            dropped_ink_hex: "#68716e",
            del_rejected_bg_hex: "#292e2d0f",
        }
    }

    fn all_doc_texts(doc: &Document) -> Vec<String> {
        let mut out = Vec::new();
        for b in 0..doc.blocks.len() {
            for p in doc.places_in(b) {
                if let Some(f) = doc.flat(&p) {
                    out.push(f.text);
                }
            }
        }
        out
    }

    fn revise_texts(revise: &ReviseDoc) -> Vec<String> {
        let mut out = Vec::new();
        for row in &revise.rows {
            match row {
                // Told with its first item.
                ReviseRow::Block { item: Some(1..), .. } => {}
                ReviseRow::Block { block_ix, .. } => {
                    for p in revise.doc.places_in(*block_ix) {
                        if let Some(f) = revise.doc.flat(&p) {
                            out.push(f.text);
                        }
                    }
                }
                ReviseRow::ChangedBlock { before_doc, after_doc, .. } => {
                    out.extend(all_doc_texts(before_doc));
                    out.extend(all_doc_texts(after_doc));
                }
                ReviseRow::DeletedBlock { doc, .. } => {
                    out.extend(all_doc_texts(doc));
                }
            }
        }
        out
    }

    #[test]
    fn revise_doc_marks_inline_add_del_and_deleted_blocks() {
        let before = "# Title\n\nWrite the draft.\n\nRemoved paragraph.\n\nEnd line.\n";
        let prepared = PreparedNote::new(before);
        let changes = prepared.locate(
            &[
                Edit { old_text: "the draft".into(), new_text: "the first draft".into() },
                Edit { old_text: "Removed paragraph.\n\n".into(), new_text: "".into() },
            ],
        )
        .unwrap();
        let after = prepared.apply_unix(&changes);
        let revs = revisions(before, &changes);
        let doc = build_revise_doc(
            before,
            &after,
            &revs,
            &[ChangeState::Accepted, ChangeState::Pending],
            &colors(),
        );
        let flat1 = doc.doc.flat(&TextPath::top(1)).unwrap();
        assert!(flat1.text.contains("first"));
        assert!(doc.rows.iter().any(|r| matches!(r, ReviseRow::DeletedBlock { doc, .. } if all_doc_texts(doc).iter().any(|t| t == "Removed paragraph."))));
        assert!(doc.rows.iter().any(|r| matches!(r, ReviseRow::Block { badge: Some((0, ChangeState::Accepted)), .. })));
    }

    /// A list has a row for each item, and a change leads to the row of the item it is in.
    #[test]
    fn a_change_in_a_list_leads_to_its_item() {
        let revise = |before: &str, edits: &[(&str, &str)]| {
            let edits: Vec<Edit> =
                edits.iter().map(|(old, new)| Edit { old_text: (*old).into(), new_text: (*new).into() }).collect();
            let prepared = PreparedNote::new(before);
            let changes = prepared.locate(&edits).unwrap();
            let after = prepared.apply_unix(&changes);
            let revs = revisions(before, &changes);
            build_revise_doc(before, &after, &revs, &vec![ChangeState::Pending; revs.len()], &colors())
        };
        let list = "- one\n- two\n- three\n\nTail old.\n";
        // As many items as before, one less (the old one stays, struck through), and one more.
        for (edit, items, item) in [
            (("three", "four"), 3, 2),
            (("- two\n", ""), 3, 1),
            (("- three\n", "- half\n- three\n"), 4, 2),
        ] {
            let doc = revise(list, &[edit, ("Tail old.", "Tail new.")]);
            let rows: Vec<(usize, Option<usize>)> = doc
                .rows
                .iter()
                .map(|row| match row {
                    ReviseRow::Block { block_ix, item, .. } => (*block_ix, *item),
                    _ => panic!("{edit:?} has a row that is not a block"),
                })
                .collect();
            let mut wanted: Vec<(usize, Option<usize>)> = (0..items).map(|i| (0, Some(i))).collect();
            wanted.push((1, None));
            assert_eq!(rows, wanted, "{edit:?}");
            assert_eq!(doc.change_row, vec![item, items], "{edit:?}");
        }
    }

    /// The proposal `edits` make of `before`, reviewed with `states`, in both full and changes view.
    fn reviewed(before: &str, edits: &[(&str, &str)], states: &[ChangeState]) -> (ReviseDoc, CompareDoc) {
        let edits: Vec<Edit> =
            edits.iter().map(|(old, new)| Edit { old_text: (*old).into(), new_text: (*new).into() }).collect();
        let prepared = PreparedNote::new(before);
        let changes = prepared.locate(&edits).unwrap();
        let after = prepared.apply_unix(&changes);
        let revs = revisions(before, &changes);
        (
            build_revise_doc(before, &after, &revs, states, &colors()),
            build_compare_doc(before, &after, &revs, states, &colors()),
        )
    }

    /// The text of every row and the changes it shows.
    fn told(doc: &ReviseDoc) -> Vec<(String, Vec<usize>)> {
        doc.rows
            .iter()
            .map(|row| {
                let ReviseRow::Block { block_ix, item, kind, changes, .. } = row else {
                    panic!("a row that is not a block");
                };
                assert_eq!(kind.is_some(), !changes.is_empty());
                let mut path = TextPath::top(*block_ix);
                path.steps.extend(item.map(|i| Step::List(i, 0)));
                (doc.doc.flat(&path).unwrap().text, changes.clone())
            })
            .collect()
    }

    fn row(text: &str, changes: &[usize]) -> (String, Vec<usize>) {
        (text.to_string(), changes.to_vec())
    }

    /// The styles of the marked text at `path`.
    fn styles_at(doc: &Document, path: &TextPath) -> String {
        doc.flat(path).unwrap().html_marks.iter().flat_map(|(_, marks)| marks).map(|m| m.open.as_str()).collect()
    }

    #[test]
    fn every_item_shows_the_changes_and_the_state_of_its_own() {
        let list = "- one\n- two\n- three\n- four\n";
        let (doc, _) = reviewed(
            list,
            &[("one", "uno"), ("three", "tres")],
            &[ChangeState::Rejected, ChangeState::Accepted],
        );
        let own: Vec<Vec<usize>> = told(&doc).into_iter().map(|(_, changes)| changes).collect();
        assert_eq!(own, [vec![0], vec![], vec![1], vec![]]);
        assert_eq!(doc.change_row, [0, 2]);
        let states: Vec<_> = doc
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { state, badge, .. } => (*state, *badge),
                _ => panic!("a row that is not a block"),
            })
            .collect();
        let (dropped, taken) = (ChangeState::Rejected, ChangeState::Accepted);
        assert_eq!(
            states,
            [(Some(dropped), Some((0, dropped))), (None, None), (Some(taken), Some((1, taken))), (None, None)]
        );
        // The text is coloured as its own change is answered.
        let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
        let (first, third) = (styles_at(&doc.doc, &item(0)), styles_at(&doc.doc, &item(2)));
        assert!(first.contains(colors().dropped_bg_hex) && !first.contains(colors().add_bg_hex), "{first}");
        assert!(third.contains(colors().add_bg_hex) && !third.contains(colors().dropped_bg_hex), "{third}");
    }

    /// An item put in before another is told from inside that one, and is not its change.
    #[test]
    fn an_item_put_in_is_a_change_of_its_own_row_alone() {
        let list = "- one\n- two\n  more\n";
        let put_in = ("- two\n", "- half\n- two\n");
        let (doc, _) = reviewed(list, &[put_in], &[ChangeState::Pending]);
        let own: Vec<Vec<usize>> = told(&doc).into_iter().map(|(_, changes)| changes).collect();
        assert_eq!(own, [vec![], vec![0], vec![]]);
        assert_eq!(doc.change_row, [1]);
        // Also when that one has a change itself.
        let (doc, _) = reviewed(list, &[put_in, ("more", "less")], &[ChangeState::Pending; 2]);
        assert_eq!(told(&doc).last().unwrap().1, [1]);
        assert_eq!(doc.change_row, [1, 2]);
    }

    #[test]
    fn a_task_box_alone_leads_to_its_item() {
        let (doc, _) = reviewed(
            "- [ ] one\n- [ ] two\n- [ ] three\n",
            &[("- [ ] two", "- [x] two")],
            &[ChangeState::Pending],
        );
        assert_eq!(told(&doc), [row("one", &[]), row("two", &[0]), row("three", &[])]);
        assert_eq!(doc.change_row, [1]);
        let notes: Vec<Option<&str>> = doc
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { note, .. } => note.as_deref(),
                _ => panic!("a row that is not a block"),
            })
            .collect();
        assert_eq!(notes, [None, Some(t("待办 → 已完成")), None]);
    }

    /// The first item taken out with its line break, or one put in before it, leaves the rest of
    /// the list the same list: nothing is told twice.
    #[test]
    fn the_first_item_of_a_list_comes_and_goes_alone() {
        let (doc, cmp) = reviewed("- one\n- two\n- three\n", &[("- one\n", "")], &[ChangeState::Pending]);
        assert_eq!(told(&doc), [row("one", &[0]), row("two", &[]), row("three", &[])]);
        assert_eq!(doc.change_row, [0]);
        let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
        let card = &cmp.cards[0];
        assert!(styles_at(&card.before_doc, &item(0)).contains(colors().del_bg_hex));
        assert_eq!(styles_at(&card.before_doc, &item(1)), "");
        assert_eq!(all_doc_texts(&card.after_doc), ["two", "three"]);
        assert_eq!(styles_at(&card.after_doc, &item(0)), "");

        let (doc, _) =
            reviewed("Intro.\n\n- one\n- two\n", &[("Intro.\n\n", "Intro.\n\n- zero\n")], &[ChangeState::Pending]);
        assert_eq!(told(&doc), [row("Intro.", &[]), row("zero", &[0]), row("one", &[]), row("two", &[])]);
        assert_eq!(doc.change_row, [1]);

        // As many items as before, and still the same ones meet.
        let (doc, _) = reviewed(
            "- one\n- two\n- three\n",
            &[("- one\n", ""), ("- three\n", "- three\n- four\n")],
            &[ChangeState::Pending; 2],
        );
        assert_eq!(told(&doc), [row("one", &[0]), row("two", &[]), row("three", &[]), row("four", &[1])]);
        assert_eq!(doc.change_row, [0, 3]);
    }

    /// The changes of every row, and the row each change leads to.
    fn led(before: &str, edits: &[(&str, &str)]) -> (Vec<Vec<usize>>, Vec<usize>) {
        let (doc, _) = reviewed(before, edits, &vec![ChangeState::Pending; edits.len()]);
        (told(&doc).into_iter().map(|(_, changes)| changes).collect(), doc.change_row)
    }

    /// A blank line is no item's text: the nearest item has the change, not the start of the page.
    #[test]
    fn a_blank_line_in_a_list_belongs_to_the_nearest_item() {
        let page = "Intro\n\n- one\n- two\n";
        assert_eq!(led(page, &[("two", "two\n")]), (vec![vec![], vec![], vec![0]], vec![2]));
        assert_eq!(led(page, &[("- one\n", "- one\n\n")]), (vec![vec![], vec![0], vec![]], vec![1]));
    }

    /// An item that is new is a row of its own, whatever happens to the one beside it.
    #[test]
    fn a_new_item_is_not_set_beside_a_changed_neighbour() {
        let put_in = [("- two\n", "- half\n- two\n"), ("more", "less")];
        assert_eq!(led("- one\n- two\n  more\n", &put_in), (vec![vec![], vec![0], vec![1]], vec![1, 2]));
        let split = [("one two", "one\n- two"), ("three", "tres")];
        assert_eq!(led("- one two\n- three\n", &split), (vec![vec![0], vec![0], vec![1]], vec![1, 2]));
    }

    /// A nested item moved out is told by its new row, which takes the answer; the old place
    /// keeps it struck through.
    #[test]
    fn an_item_moved_out_of_another_is_the_change_of_its_new_row() {
        let list = "- A\n  - B\n- C\n";
        assert_eq!(led(list, &[("  - B", "- B")]), (vec![vec![0], vec![0], vec![]], vec![1]));
        assert_eq!(led(list, &[("  - B", "- B"), ("C", "D")]), (vec![vec![0], vec![0], vec![1]], vec![1, 2]));

        let dropped = ChangeState::Rejected;
        let (doc, _) = reviewed(list, &[("  - B", "- B")], &[dropped]);
        let answers: Vec<_> = doc
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { state, badge, .. } => (*state, *badge),
                _ => panic!("a row that is not a block"),
            })
            .collect();
        assert_eq!(answers, [(Some(dropped), None), (Some(dropped), Some((0, dropped))), (None, None)]);
        let at = |steps: Vec<Step>| styles_at(&doc.doc, &TextPath { steps, ..TextPath::top(0) });
        let (old, new) = (at(vec![Step::List(0, 1), Step::List(0, 0)]), at(vec![Step::List(1, 0)]));
        assert!(old.contains(colors().del_rejected_bg_hex), "{old}");
        assert!(new.contains(colors().dropped_bg_hex) && !new.contains(colors().add_bg_hex), "{new}");
    }

    /// The other way round, the item it moved into leads and the old row is struck through.
    #[test]
    fn an_item_moved_into_another_is_the_change_of_that_one() {
        assert_eq!(led("- A\n- B\n- C\n", &[("- B", "  - B")]), (vec![vec![0], vec![0], vec![]], vec![0]));
    }

    /// An item left as it is stays one, though the change that goes over it begins at its marker.
    #[test]
    fn an_unchanged_item_is_never_taken_out_and_put_in_again() {
        let both = [("- A\n- B", "- X\n- A\n- Y")];
        assert_eq!(led("- A\n- B\n", &both), (vec![vec![0], vec![], vec![0]], vec![0]));
        // Its own text said twice makes no second item.
        let twice = [("- foo", "- foo - foo")];
        assert_eq!(led("- foo\n", &twice), (vec![vec![0]], vec![0]));
        assert_eq!(led("- foo\n- bar\n", &twice), (vec![vec![0], vec![]], vec![0]));
    }

    /// The new row of an item moved out has the move, whatever else changed in it.
    #[test]
    fn an_item_moved_out_and_changed_is_told_by_its_new_row() {
        let list = "- A\n  - B\n- C\n";
        let apart = [("  - ", "- "), ("B", "D")];
        assert_eq!(led(list, &apart), (vec![vec![0, 1], vec![0, 1], vec![]], vec![1, 1]));
        assert_eq!(led(list, &[("  - B", "- D")]), (vec![vec![0], vec![0], vec![]], vec![1]));
    }

    /// A blank line after a block leads to that block, whichever line break the change names.
    #[test]
    fn a_blank_line_after_a_block_leads_to_it() {
        let page = "Intro\n\n- one\n- two\n";
        assert_eq!(led(page, &[("two\n", "two\n\n")]), (vec![vec![], vec![], vec![0]], vec![2]));
        let and_more = [("one", "uno"), ("two\n", "two\n\n")];
        assert_eq!(led(page, &and_more), (vec![vec![], vec![0], vec![1]], vec![1, 2]));
        assert_eq!(led("- one\n\nTail\n", &[("Tail\n", "Tail\n\n")]), (vec![vec![], vec![0]], vec![1]));
    }

    /// The text of the item at `steps` of the list a page is.
    fn item_text(doc: &Document, steps: &[Step]) -> String {
        doc.flat(&TextPath { steps: steps.to_vec(), ..TextPath::top(0) }).unwrap().text
    }

    /// An item that is kept is not taken for another that says the same.
    #[test]
    fn a_kept_item_meets_itself_and_not_one_of_the_same_text() {
        let before = "- [ ] A\n- [x] A\n- B\n";
        let whole: &[(&str, &str)] = &[("- [ ] A\n- [x] A\n- B", "- [x] A\n- C")];
        let apart: &[(&str, &str)] = &[("- [ ] A\n", ""), ("B", "C")];
        for (edits, own, leads) in [
            (whole, vec![vec![0], vec![], vec![0]], vec![2]),
            (apart, vec![vec![0], vec![], vec![1]], vec![0, 2]),
        ] {
            assert_eq!(led(before, edits), (own, leads), "{edits:?}");
            let (doc, cmp) = reviewed(before, edits, &vec![ChangeState::Pending; edits.len()]);
            assert_eq!((0..3).map(|i| item_text(&doc.doc, &[Step::List(i, 0)])).collect::<Vec<_>>(), ["A", "A", "BC"]);
            assert!(doc.rows.iter().all(|row| matches!(row, ReviseRow::Block { note: None, .. })), "{edits:?}");
            let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
            for card in &cmp.cards {
                assert_eq!(card.note, None, "{edits:?}");
                assert!(styles_at(&card.before_doc, &item(0)).contains(colors().del_bg_hex), "{edits:?}");
                assert_eq!(styles_at(&card.before_doc, &item(1)), "", "{edits:?}");
                assert_eq!(styles_at(&card.after_doc, &item(0)), "", "{edits:?}");
            }
        }
    }

    /// The same two lists give the same rows, however the proposal cut its text into changes.
    #[test]
    fn the_rows_of_a_list_do_not_depend_on_the_cut_of_the_changes() {
        let rows = ["new", "red revised", "blue"];
        let one: &[(&str, &str)] = &[("- red\n- blue", "- new\n- red revised")];
        let two: &[(&str, &str)] = &[("red", "new"), ("blue", "red revised")];
        for (edits, own, leads) in [
            (one, vec![vec![0], vec![0], vec![0]], vec![0]),
            (two, vec![vec![0], vec![0, 1], vec![1]], vec![0, 1]),
        ] {
            assert_eq!(led("- red\n- blue\n", edits), (own, leads), "{edits:?}");
            let (doc, cmp) = reviewed("- red\n- blue\n", edits, &vec![ChangeState::Pending; edits.len()]);
            assert_eq!((0..3).map(|i| item_text(&doc.doc, &[Step::List(i, 0)])).collect::<Vec<_>>(), rows, "{edits:?}");
            // The changes view sets the same items side by side.
            let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
            for card in &cmp.cards {
                assert_eq!(styles_at(&card.before_doc, &item(0)), "", "{edits:?}");
                assert!(styles_at(&card.before_doc, &item(1)).contains(colors().del_bg_hex), "{edits:?}");
                assert!(styles_at(&card.after_doc, &item(0)).contains(colors().add_bg_hex), "{edits:?}");
            }
        }
        let nested: &[(&str, &str)] = &[("- red\n  - blue", "- new\n  - red revised")];
        for edits in [nested, two] {
            let (doc, _) =
                reviewed("- top\n  - red\n  - blue\n", edits, &vec![ChangeState::Pending; edits.len()]);
            let texts: Vec<String> =
                (0..3).map(|i| item_text(&doc.doc, &[Step::List(0, 1), Step::List(i, 0)])).collect();
            assert_eq!(texts, rows, "{edits:?}");
        }
    }

    /// Two items put in at once before another are no change of that one either.
    #[test]
    fn several_items_put_in_are_changes_of_their_own_rows_alone() {
        let edits = [("- two\n", "- half\n- extra\n- two\n"), ("more", "less")];
        assert_eq!(led("- one\n- two\n  more\n", &edits), (vec![vec![], vec![0], vec![0], vec![1]], vec![1, 3]));
    }

    /// A row tells of the blank lines after it, but the answer to them does not colour its words.
    #[test]
    fn a_blank_line_has_no_say_in_the_colour_of_the_words_before_it() {
        let (page, list) = ("Intro\n\nTail\n", "- one\n- two\n");
        let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
        for (before, edits, at, path) in [
            (page, [("T", "Z"), ("ail\n", "ail\n\n")], 1, TextPath::top(1)),
            (page, [("T", "Z"), ("ail", "ail\n")], 1, TextPath::top(1)),
            (list, [("tw", "do"), ("o\n", "o\n\n")], 1, item(1)),
            (list, [("on", "un"), ("e\n", "e\n\n")], 0, item(0)),
        ] {
            let (doc, _) = reviewed(before, &edits, &[ChangeState::Rejected, ChangeState::Pending]);
            assert_eq!(doc.change_row, [at, at], "{edits:?}");
            assert_eq!(told(&doc)[at].1, [0, 1], "{edits:?}");
            let styles = styles_at(&doc.doc, &path);
            assert!(styles.contains(colors().dropped_bg_hex) && !styles.contains(colors().add_bg_hex), "{styles}");
        }
    }

    /// Among equally long pairings of equal whole items, the one that keeps the most items at
    /// their own place wins.
    #[test]
    fn an_equal_item_at_its_own_place_keeps_it() {
        let before = "- [ ] A\n- [x] A\n- B\n";
        let whole: &[(&str, &str)] = &[("- [ ] A\n- [x] A\n- B", "- [x] A\n- [x] A\n- C")];
        let apart: &[(&str, &str)] = &[("- [ ] A", "- [x] A"), ("B", "C")];
        for (edits, own, leads) in [
            (whole, vec![vec![0], vec![], vec![0]], vec![0]),
            (apart, vec![vec![0], vec![], vec![1]], vec![0, 2]),
        ] {
            assert_eq!(led(before, edits), (own, leads), "{edits:?}");
            let (doc, cmp) = reviewed(before, edits, &vec![ChangeState::Pending; edits.len()]);
            assert_eq!((0..3).map(|i| item_text(&doc.doc, &[Step::List(i, 0)])).collect::<Vec<_>>(), ["A", "A", "BC"]);
            let notes: Vec<Option<&str>> = doc
                .rows
                .iter()
                .map(|row| match row {
                    ReviseRow::Block { note, .. } => note.as_deref(),
                    _ => panic!("a row that is not a block"),
                })
                .collect();
            assert_eq!(notes, [Some(t("待办 → 已完成")), None, None], "{edits:?}");
            let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
            assert_eq!(styles_at(&cmp.cards[0].before_doc, &item(1)), "", "{edits:?}");
            assert_eq!(styles_at(&cmp.cards[0].after_doc, &item(1)), "", "{edits:?}");
        }
    }

    /// Keeping equal items at their own place also works when the two lists differ in length or
    /// the duplicate items stand in the middle.
    #[test]
    fn an_equal_item_keeps_its_own_place_even_when_the_list_grows() {
        let (doc, _) = reviewed(
            "- [ ] B\n- [x] A\n",
            &[("- [ ] B\n- [x] A", "- [ ] C\n- [x] A\n- [x] A")],
            &[ChangeState::Pending],
        );
        assert_eq!((0..3).map(|i| item_text(&doc.doc, &[Step::List(i, 0)])).collect::<Vec<_>>(), ["BC", "A", "A"]);
        assert_eq!(told(&doc).into_iter().map(|(_, changes)| changes).collect::<Vec<_>>(), [vec![0], vec![], vec![0]]);

        let (doc, _) = reviewed(
            "- [ ] B\n- [ ] A\n- [x] A\n- [ ] D\n",
            &[("- [ ] B\n- [ ] A\n- [x] A\n- [ ] D", "- [ ] C\n- [x] A\n- [x] A\n- [ ] E")],
            &[ChangeState::Pending],
        );
        let notes: Vec<Option<&str>> = doc
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { note, .. } => note.as_deref(),
                _ => panic!("a row that is not a block"),
            })
            .collect();
        assert_eq!(notes, [None, Some(t("待办 → 已完成")), None, None]);
        assert_eq!(
            told(&doc).into_iter().map(|(_, changes)| changes).collect::<Vec<_>>(),
            [vec![0], vec![0], vec![], vec![0]]
        );
    }

    /// A single common word (below half of the shorter item) does not cross-pair rewritten items.
    #[test]
    fn a_single_common_word_does_not_cross_pair_rewritten_items() {
        for (before, edits, expected) in [
            (
                "- 审阅客户的合同\n- 预订航班\n",
                [("审阅客户的合同", "核对条款"), ("预订航班", "买明天的机票")],
                [("审阅客户的合同", "核对条款"), ("预订航班", "买明天的机票")],
            ),
            (
                "- Review the contract\n- Book flights\n",
                [("Review the contract", "Check terms"), ("Book flights", "Reserve the tickets")],
                [("Review", "Check"), ("Book", "Reserve")],
            ),
        ] {
            let (doc, _) = reviewed(before, &edits, &[ChangeState::Pending; 2]);
            assert_eq!(doc.rows.len(), 2, "{before:?}");
            assert_eq!(doc.change_row, [0, 1], "{before:?}");
            for (i, (old, new)) in expected.iter().enumerate() {
                let text = item_text(&doc.doc, &[Step::List(i, 0)]);
                assert!(text.contains(old) && text.contains(new), "{before:?} row {i}: {text:?}");
            }
        }
    }

    /// Two items are alike only when they share at least half of the words of the shorter one.
    #[test]
    fn items_are_alike_only_from_half_of_the_shorter_item() {
        let (below, _) = reviewed(
            "- a b c\n- d e\n",
            &[("a b c", "f g"), ("d e", "a x y")],
            &[ChangeState::Pending; 2],
        );
        assert_eq!(below.rows.len(), 2);
        assert_eq!(below.change_row, [0, 1]);

        let (at_half, _) = reviewed(
            "- a b\n- d e\n",
            &[("a b", "f g"), ("d e", "a x y")],
            &[ChangeState::Pending; 2],
        );
        assert_eq!(at_half.rows.len(), 3);
        let texts: Vec<String> = (0..3).map(|i| item_text(&at_half.doc, &[Step::List(i, 0)])).collect();
        assert_eq!(texts, ["f g", "a bx y", "d e"]);
    }

    /// When a row combines text from two changes, each side takes the state of the change that
    /// owns that side, and clicking the row jumps to the change that leads there.
    #[test]
    fn cross_paired_row_colours_each_side_from_its_own_change_and_clicks_its_lead() {
        let item = |i| TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
        let (doc, _) = reviewed(
            "- red\n- blue\n",
            &[("red", "new"), ("blue", "red revised")],
            &[ChangeState::Pending, ChangeState::Rejected],
        );
        assert_eq!(told(&doc)[1].1, [0, 1]);
        let styles = styles_at(&doc.doc, &item(1));
        assert!(styles.contains(colors().dropped_bg_hex) && !styles.contains(colors().add_bg_hex), "{styles}");
        let targets: Vec<Option<usize>> = doc
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { target, .. } => *target,
                _ => panic!("a row that is not a block"),
            })
            .collect();
        assert_eq!(targets, [Some(0), Some(1), Some(1)]);

        let (doc, _) = reviewed(
            "- red old\n- blue\n",
            &[("red old", "new"), ("blue", "red revised")],
            &[ChangeState::Rejected, ChangeState::Pending],
        );
        let styles = styles_at(&doc.doc, &item(1));
        assert!(styles.contains(colors().del_rejected_bg_hex), "{styles}");
        assert!(styles.contains(colors().add_bg_hex), "{styles}");
    }

    /// Every style a review shows, whichever kind of row it is in.
    fn all_styles(revise: &ReviseDoc) -> String {
        let of = |doc: &Document, block: usize| -> String {
            doc.places_in(block).iter().filter(|p| doc.flat(p).is_some()).map(|p| styles_at(doc, p)).collect()
        };
        let whole = |doc: &Document| -> String { (0..doc.blocks.len()).map(|b| of(doc, b)).collect() };
        revise
            .rows
            .iter()
            .map(|row| match row {
                ReviseRow::Block { block_ix, .. } => of(&revise.doc, *block_ix),
                ReviseRow::ChangedBlock { before_doc, after_doc, .. } => whole(before_doc) + &whole(after_doc),
                ReviseRow::DeletedBlock { doc, .. } => whole(doc),
            })
            .collect()
    }

    /// Text that was only split, joined or said once more has no change of its own on either
    /// side: it takes the answer of the change it belongs to.
    #[test]
    fn text_without_a_change_of_its_own_takes_the_answer_of_its_row() {
        for (before, edit) in [
            ("第一段。第二段。\n", ("第一段。第二段。", "第一段。\n\n第二段。")),
            ("第一段。\n\n第二段。\n", ("第一段。\n\n第二段。", "第一段。第二段。")),
            ("- [ ] B\n- [x] A\n", ("- [ ] B\n- [x] A", "- [ ] C\n- [x] A\n- [x] A")),
        ] {
            let pending = all_styles(&reviewed(before, &[edit], &[ChangeState::Pending]).0);
            assert!(pending.contains(colors().add_bg_hex) || pending.contains(colors().del_bg_hex), "{edit:?}: {pending}");
            let styles = all_styles(&reviewed(before, &[edit], &[ChangeState::Rejected]).0);
            assert!(
                !styles.contains(colors().add_bg_hex) && !styles.contains(colors().del_bg_hex),
                "{edit:?}: {styles}"
            );
        }
    }

    /// Words put in and words taken out of one item each have the colour of their own answer.
    #[test]
    fn an_addition_and_a_removal_in_one_item_keep_their_own_answers() {
        let edits = [("周一", "周一上午"), ("完整初稿", "初稿")];
        let path = TextPath { steps: vec![Step::List(0, 0)], ..TextPath::top(0) };
        let styles = |states: [ChangeState; 2]| styles_at(&reviewed("- 周一提交完整初稿\n", &edits, &states).0.doc, &path);
        let c = colors();
        let first = styles([ChangeState::Rejected, ChangeState::Pending]);
        assert!(first.contains(c.dropped_bg_hex) && !first.contains(c.add_bg_hex), "{first}");
        assert!(first.contains(c.del_bg_hex), "{first}");
        let second = styles([ChangeState::Pending, ChangeState::Rejected]);
        assert!(second.contains(c.add_bg_hex) && !second.contains(c.del_bg_hex), "{second}");
        assert!(second.contains(c.del_rejected_bg_hex), "{second}");
    }

    /// Nor do blank lines between two paragraphs of one item belong to either of them.
    #[test]
    fn a_blank_line_between_paragraphs_of_an_item_does_not_colour_them() {
        let (doc, _) = reviewed(
            "- one\n\n  more\n",
            &[("on", "un"), ("e\n\n", "e\n\n\n")],
            &[ChangeState::Rejected, ChangeState::Pending],
        );
        let styles = styles_at(&doc.doc, &TextPath { steps: vec![Step::List(0, 0)], ..TextPath::top(0) });
        assert!(styles.contains(colors().dropped_bg_hex) && !styles.contains(colors().add_bg_hex), "{styles}");
    }

    /// Blank lines between nested items at any depth belong to no item's text.
    #[test]
    fn a_blank_line_between_nested_items_does_not_colour_rejected_text() {
        let (doc, _) = reviewed(
            "- top\n  - one\n  - two\n",
            &[("on", "un"), ("e\n", "e\n\n")],
            &[ChangeState::Rejected, ChangeState::Pending],
        );
        assert_eq!(doc.change_row, [0, 0]);
        assert_eq!(told(&doc)[0].1, [0, 1]);
        let nested = TextPath { steps: vec![Step::List(0, 1), Step::List(0, 0)], ..TextPath::top(0) };
        let styles = styles_at(&doc.doc, &nested);
        assert!(styles.contains(colors().dropped_bg_hex) && !styles.contains(colors().add_bg_hex), "{styles}");
        assert!(matches!(doc.rows[0], ReviseRow::Block { target: Some(0), .. }));

        // Deeper nesting keeps the same rule.
        let (doc, _) = reviewed(
            "- top\n  - mid\n    - one\n    - two\n",
            &[("on", "un"), ("e\n", "e\n\n")],
            &[ChangeState::Rejected, ChangeState::Pending],
        );
        let deep = TextPath {
            steps: vec![Step::List(0, 1), Step::List(0, 1), Step::List(0, 0)],
            ..TextPath::top(0)
        };
        let styles = styles_at(&doc.doc, &deep);
        assert!(styles.contains(colors().dropped_bg_hex) && !styles.contains(colors().add_bg_hex), "{styles}");

        // When the blank-line change is listed first, clicking still jumps to the text change.
        let (doc, _) = reviewed(
            "- top\n  - one\n  - two\n",
            &[("e\n", "e\n\n"), ("tw", "do")],
            &[ChangeState::Pending, ChangeState::Rejected],
        );
        assert!(matches!(doc.rows[0], ReviseRow::Block { target: Some(1), .. }));
    }

    /// A change with no block before it is shown at the first row there is.
    #[test]
    fn a_change_before_every_block_is_shown_at_the_first_row() {
        for (before, edit, state, kind) in [
            ("\n", ("\n", ""), ChangeState::Accepted, ChangeKind::Del),
            ("\n", ("\n", ""), ChangeState::Pending, ChangeKind::Del),
            ("\nHello\n", ("\nHello", "Hello"), ChangeState::Rejected, ChangeKind::Del),
        ] {
            let (doc, _) = reviewed(before, &[edit], &[state]);
            assert_eq!(doc.change_row, [0], "{before:?} {state:?}");
            let badge = (state != ChangeState::Pending).then_some((0, state));
            assert!(
                matches!(
                    &doc.rows[0],
                    ReviseRow::Block {
                        kind: Some(k),
                        changes,
                        state: Some(st),
                        badge: b,
                        target: Some(0),
                        ..
                    } if *k == kind && changes == &[0] && *st == state && *b == badge
                ),
                "{before:?} {state:?}: {:?}",
                doc.rows[0]
            );
        }
    }

    /// The changes view goes through each side of a list once, however many items changed.
    #[test]
    fn the_changes_view_goes_through_each_side_once() {
        let before = "- one\n- two\n- three\n- four\n";
        let edit = Edit { old_text: before.into(), new_text: "- uno\n- dos\n- tres\n- cuatro\n".into() };
        let prepared = PreparedNote::new(before);
        let changes = prepared.locate(&[edit]).unwrap();
        let after = prepared.apply_unix(&changes);
        let revs = revisions(before, &changes);
        WALKS.with(|n| n.set(0));
        let cmp = build_compare_doc(before, &after, &revs, &[ChangeState::Pending], &colors());
        assert_eq!(WALKS.with(|n| n.get()), 2);
        for i in 0..4 {
            let item = TextPath { steps: vec![Step::List(i, 0)], ..TextPath::top(0) };
            assert!(styles_at(&cmp.cards[0].after_doc, &item).contains(colors().add_bg_hex), "item {i}");
        }
    }

    /// The changes view marks the nested text of the item that changed and of no other.
    #[test]
    fn the_changes_view_marks_the_places_of_the_changed_item() {
        let (_, cmp) = reviewed("- A\n  - x\n- B\n  - y\n", &[("y", "z")], &[ChangeState::Pending]);
        let nested = |i| TextPath { steps: vec![Step::List(i, 1), Step::List(0, 0)], ..TextPath::top(0) };
        let card = &cmp.cards[0];
        assert!(styles_at(&card.before_doc, &nested(1)).contains(colors().del_bg_hex));
        assert!(styles_at(&card.after_doc, &nested(1)).contains(colors().add_bg_hex));
        assert_eq!(styles_at(&card.before_doc, &nested(0)), "");
        assert_eq!(styles_at(&card.after_doc, &nested(0)), "");
    }

    /// Another list after one that is taken out whole is no rest of it.
    #[test]
    fn a_list_taken_out_whole_is_not_set_beside_the_next_one() {
        let (doc, _) = reviewed(
            "- one\n- two\n\n1. other\n",
            &[("- one\n", ""), ("- two\n\n", "")],
            &[ChangeState::Pending; 2],
        );
        assert!(
            matches!(&doc.rows[..], [ReviseRow::DeletedBlock { doc, .. }, ReviseRow::Block { kind: None, .. }]
                if all_doc_texts(doc) == ["one", "two"]),
            "{:?}",
            doc.rows
        );
    }

    #[test]
    fn compare_doc_and_source_doc_match_electron_hunks() {
        let before = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\nline 11\nline 12\n";
        let prepared = PreparedNote::new(before);
        let changes = prepared.locate(
            &[
                Edit { old_text: "line 2".into(), new_text: "line two".into() },
                Edit { old_text: "line 11".into(), new_text: "line eleven".into() },
            ],
        )
        .unwrap();
        let after = prepared.apply_unix(&changes);
        let revs = revisions(before, &changes);

        let cmp = build_compare_doc(before, &after, &revs, &[ChangeState::Pending, ChangeState::Rejected], &colors());
        assert_eq!(cmp.cards.len(), 2);
        assert!(!cmp.cards[0].before_doc.blocks.is_empty());
        assert!(!cmp.cards[0].after_doc.blocks.is_empty());

        let src_changes = build_source_doc(before, &after, &revs, &[ChangeState::Pending, ChangeState::Rejected], false, false);
        assert!(src_changes.items.iter().any(|it| matches!(it, SourceItem::Gap)));
    }

    #[test]
    fn rendered_review_never_emits_markdown_source_across_all_12_cases() {
        let before = concat!(
            "# Fixture\n\n",
            "Use **old term** here.\n\n",
            "The quick fox jumps.\n\n",
            "## Section Two\n\n",
            "- Item alpha\n- Item beta\n\n",
            "> An old quoted note.\n\n",
            "```rust\nlet x = 1;\n```\n\n",
            "```mermaid\ngraph LR\n  A[Start] --> B[Old]\n```\n\n",
            "![old](before.png)\n\n",
            "| Key | Val |\n| --- | --- |\n| alpha | old |\n\n",
            "Inline $x^2 + 1$ formula.\n\n",
            "$$\\int_0^1 x\\,dx$$\n\n",
            "<details>\n<summary>Old summary</summary>\n\nBody text.\n</details>\n",
        );
        let edits = vec![
            Edit { old_text: "Use **old term** here.".into(), new_text: "Use **new term** here.".into() },
            Edit { old_text: "The quick fox jumps.".into(), new_text: "The **quick** fox jumps.".into() },
            Edit { old_text: "## Section Two".into(), new_text: "### Section Two".into() },
            Edit { old_text: "- Item alpha\n- Item beta".into(), new_text: "- [ ] Item alpha\n- [x] Item beta".into() },
            Edit { old_text: "> An old quoted note.".into(), new_text: "> A refined quoted note.".into() },
            Edit { old_text: "let x = 1;".into(), new_text: "let x = 42;".into() },
            Edit { old_text: "A[Start] --> B[Old]".into(), new_text: "A[Start] --> B[New]\n  B --> C[Done]".into() },
            Edit { old_text: "![old](before.png)".into(), new_text: "![new](after.png)".into() },
            Edit { old_text: "| alpha | old |".into(), new_text: "| alpha | new |".into() },
            Edit { old_text: "$x^2 + 1$".into(), new_text: "$x^3 + 1$".into() },
            Edit { old_text: "$$\\int_0^1 x\\,dx$$".into(), new_text: "$$\\int_0^1 x^2\\,dx$$".into() },
            Edit { old_text: "<summary>Old summary</summary>".into(), new_text: "<summary>New summary</summary>".into() },
        ];
        let prepared = PreparedNote::new(before);
        let changes = prepared.locate(&edits).unwrap();
        let after = prepared.apply_unix(&changes);
        let revs = revisions(before, &changes);
        let states = vec![ChangeState::Pending; revs.len()];

        let revise = build_revise_doc(before, &after, &revs, &states, &colors());
        let texts = revise_texts(&revise);
        let joined = texts.join("\n");
        for forbidden in ["**", "##", "```", "![", "| alpha", "<summary>", "$$"] {
            assert!(!joined.contains(forbidden), "unexpected raw markdown {forbidden:?} in revise:\n{joined}");
        }

        // Word turned bold preserves strong mark on the added run and non-strong on deleted run.
        let bold_word_flat = revise.doc.flat(&TextPath::top(2)).unwrap();
        assert!(bold_word_flat.text.contains("quick"), "flat={}", bold_word_flat.text);
        let mut saw_del = false;
        let mut saw_bold_add = false;
        let mut pos = 0usize;
        for (len, hm) in &bold_word_flat.html_marks {
            let mut mpos = 0usize;
            let m = bold_word_flat
                .marks
                .iter()
                .find_map(|(mlen, m)| {
                    let hit = mpos <= pos && pos < mpos + *mlen;
                    mpos += *mlen;
                    hit.then_some(*m)
                })
                .unwrap_or_default();
            if hm.iter().any(|h| h.tag == "del") && !m.strong {
                saw_del = true;
            }
            if hm.iter().any(|h| h.tag == "span") && m.strong {
                saw_bold_add = true;
            }
            pos += *len;
        }
        assert!(saw_del && saw_bold_add, "marks={:?} html={:?}", bold_word_flat.marks, bold_word_flat.html_marks);

        // Inline math edit keeps old and new Math atoms with del/add HtmlMarks.
        let math_flat = revise.doc.flat(&TextPath::top(10)).unwrap();
        assert_eq!(math_flat.atoms.len(), 2, "expected old+new Math atoms in inline math diff: {:?}", math_flat.atoms);
        assert!(matches!(&math_flat.atoms[0], Inline::Math { tex, .. } if tex == "x^2 + 1"));
        assert!(matches!(&math_flat.atoms[1], Inline::Math { tex, .. } if tex == "x^3 + 1"));

        // Heading level change & list -> task list carry structural notes.
        assert!(revise.rows.iter().any(|r| matches!(r, ReviseRow::Block { note: Some(n), .. } if n == "H2 → H3")));
        assert!(revise.rows.iter().any(|r| matches!(r, ReviseRow::Block { note: Some(n), .. } if n == "无序列表 → 任务列表")));

        // Special blocks become ChangedBlock rows with before_doc and after_doc.
        let changed_count = revise.rows.iter().filter(|r| matches!(r, ReviseRow::ChangedBlock { .. })).count();
        assert_eq!(changed_count, 6, "code, mermaid, image, table, display math, details => 6 ChangedBlocks");

        // CompareDoc matches notes and never emits raw Markdown source.
        let cmp = build_compare_doc(before, &after, &revs, &states, &colors());
        assert_eq!(cmp.cards.len(), 12);
        assert_eq!(cmp.cards[2].note.as_deref(), Some("H2 → H3"));
        assert_eq!(cmp.cards[3].note.as_deref(), Some("无序列表 → 任务列表"));
        let cmp_joined: String = cmp
            .cards
            .iter()
            .flat_map(|c| all_doc_texts(&c.before_doc).into_iter().chain(all_doc_texts(&c.after_doc)))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["**", "##", "```", "![", "| alpha", "<summary>", "$$"] {
            assert!(!cmp_joined.contains(forbidden), "unexpected raw markdown {forbidden:?} in compare:\n{cmp_joined}");
        }
    }

    #[test]
    fn task_list_structural_note_uses_typed_list_kind() {
        let todo = Document::open("- [ ] one\n- [x] two\n");
        let done = Document::open("- [x] one\n- [x] two\n");
        let flipped = Document::open("- [x] one\n- [ ] two\n");
        let bullet = Document::open("- one\n- two\n");
        let ordered = Document::open("1. one\n2. two\n");

        let kind_of = |doc: &Document| match &doc.blocks[0].block {
            Block::List { start, items, .. } => ListKind::of(*start, items),
            other => panic!("expected list block, got {other:?}"),
        };
        assert_eq!(kind_of(&todo), ListKind::Task);
        assert_eq!(kind_of(&bullet), ListKind::Bullet);
        assert_eq!(kind_of(&ordered), ListKind::Ordered);

        assert_eq!(
            structural_note(&todo.blocks[0].block, &done.blocks[0].block).as_deref(),
            Some(t("待办 → 已完成"))
        );
        assert_eq!(
            structural_note(&done.blocks[0].block, &todo.blocks[0].block).as_deref(),
            Some(t("已完成 → 待办"))
        );
        assert_eq!(
            structural_note(&todo.blocks[0].block, &flipped.blocks[0].block).as_deref(),
            Some(t("任务状态变更"))
        );
        assert_eq!(marklore_core::i18n::lookup_en("任务列表"), Some("Task list"));
        assert_eq!(marklore_core::i18n::lookup_en("待办 → 已完成"), Some("To-do → Done"));
        assert_eq!(marklore_core::i18n::lookup_en("已完成 → 待办"), Some("Done → To-do"));
        assert_eq!(marklore_core::i18n::lookup_en("任务状态变更"), Some("Task status changed"));
    }

    #[test]
    fn is_table_or_code_reuses_diagram_rule() {
        let upper = Block::raw("```MERMAID\ngraph TD\nA-->B\n```", RawKind::Code);
        let tilde = Block::raw("~~~mermaid\ngraph TD\nA-->B\n~~~", RawKind::Code);
        let other = Block::raw("```mermaidjs\nlet x = 1;\n```", RawKind::Code);
        let rust = Block::raw("```rust\nfn main() {}\n```", RawKind::Code);
        assert!(!is_table_or_code(&upper));
        assert!(!is_table_or_code(&tilde));
        assert!(is_table_or_code(&other));
        assert!(is_table_or_code(&rust));
    }
}
