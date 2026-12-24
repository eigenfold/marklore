//! Source mode's Markdown keys, as Electron's source pane has them
//! (CodeMirror with `markdown()` and `src/editing.js`): Enter and Backspace
//! on list and quote markup (`@codemirror/lang-markdown`
//! `insertNewlineContinueMarkup`, `deleteMarkupBackward`), Tab between
//! table cells (`tableCell`), and the format keys (`markdown-edits.js`
//! `markdownEdit`). Pure text functions; the view applies what
//! they return as one undo step.
//!
//! CodeMirror reads the markup from its syntax tree; here a small reading
//! of the block containers (quotes, lists and their items, fenced code),
//! as `@lezer/markdown` finds them, stands in for it.

use std::ops::Range;

/// An edit: `range` of the text becomes `insert`, then the selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub range: Range<usize>,
    pub insert: String,
    pub anchor: usize,
    pub head: usize,
}

/// Each line without its break.
fn lines(text: &str) -> Vec<Range<usize>> {
    let b = text.as_bytes();
    let mut v = Vec::new();
    let mut s = 0;
    for (i, &c) in b.iter().enumerate() {
        if c == b'\n' {
            let e = if i > s && b[i - 1] == b'\r' { i - 1 } else { i };
            v.push(s..e);
            s = i + 1;
        }
    }
    v.push(s..text.len());
    v
}

fn line_at(lines: &[Range<usize>], pos: usize) -> usize {
    lines.partition_point(|r| r.start <= pos).saturating_sub(1)
}

fn is_sp(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

fn skip_space(t: &[u8], mut i: usize) -> usize {
    while i < t.len() && is_sp(t[i]) {
        i += 1;
    }
    i
}

/// The column of byte `to` (tabs to multiples of 4, as CodeMirror's
/// `countColumn` and Lezer count them).
fn col(t: &[u8], to: usize) -> usize {
    t[..to.min(t.len())].iter().fold(0, |c, &b| if b == b'\t' { c + 4 - c % 4 } else { c + 1 })
}

/// The first byte at or past column `goal`.
fn at_col(t: &[u8], goal: usize) -> usize {
    let (mut i, mut c) = (0, 0);
    while i < t.len() && c < goal {
        c = if t[i] == b'\t' { c + 4 - c % 4 } else { c + 1 };
        i += 1;
    }
    i
}

/// `s` from byte `i` (rounded up to a character), empty past its end.
fn tail(s: &str, mut i: usize) -> &str {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    s.get(i..).unwrap_or("")
}

/// `s` up to byte `i` (rounded down to a character).
fn head(s: &str, i: usize) -> &str {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

fn blank_or_quote(s: &str) -> bool {
    s.chars().all(|c| c.is_whitespace() || c == '>')
}

// --- Block containers, as `@lezer/markdown` reads them ----------------------

fn bullet(t: &[u8], p: usize) -> bool {
    matches!(t.get(p), Some(b'-' | b'+' | b'*')) && (p + 1 == t.len() || t.get(p + 1).is_some_and(|c| is_sp(*c)))
}

/// An ordered item's mark at `p`: its length (digits and `.` or `)`).
fn ordered(t: &[u8], p: usize) -> Option<usize> {
    let mut q = p;
    while q < t.len() && t[q].is_ascii_digit() {
        q += 1;
    }
    if q == t.len() || q == p || q > p + 9 || !matches!(t[q], b'.' | b')') || (q + 1 < t.len() && !is_sp(t[q + 1])) {
        return None;
    }
    Some(q + 1 - p)
}

/// A list mark at `p`: ordered, its character (`-+*` or `.)`), its length.
fn marker(t: &[u8], p: usize) -> Option<(bool, u8, usize)> {
    if bullet(t, p) {
        return Some((false, t[p], 1));
    }
    ordered(t, p).map(|n| (true, t[p + n - 1], n))
}

fn rule(t: &[u8], p: usize) -> bool {
    let c = match t.get(p) {
        Some(&c @ (b'-' | b'*' | b'_')) => c,
        _ => return false,
    };
    let mut n = 0;
    for &b in &t[p..] {
        if b == c {
            n += 1;
        } else if !is_sp(b) {
            return false;
        }
    }
    n >= 3
}

fn heading(t: &[u8], p: usize) -> bool {
    let n = t[p..].iter().take_while(|c| **c == b'#').count();
    (1..=6).contains(&n) && t.get(p + n).is_none_or(|c| *c == b' ')
}

/// A code fence opening at `p`: its character and length.
fn fence(t: &[u8], p: usize) -> Option<(u8, usize)> {
    let c = *t.get(p).filter(|c| **c == b'`' || **c == b'~')?;
    let n = t[p..].iter().take_while(|x| **x == c).count();
    (n >= 3 && !(c == b'`' && t[p + n..].contains(&b'`'))).then_some((c, n))
}

/// Where a list item's content starts (`getListIndent`), as a column.
fn list_indent(t: &[u8], pos: usize) -> usize {
    let after = col(t, pos);
    let skipped = skip_space(t, pos);
    let indented = col(t, skipped);
    if indented >= after + 5 || skipped >= t.len() { after + 1 } else { indented }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    Quote(usize),
    List(usize),
    Item(usize),
}

struct Item {
    /// Where the item starts (Lezer's `basePos`: before the mark's indent).
    from: usize,
    /// The end of its last line holding content.
    to: usize,
    list: usize,
    /// The content's indent past the parent's.
    value: usize,
}

struct List {
    ordered: bool,
    mark: u8,
    items: Vec<usize>,
}

#[derive(Default)]
struct Tree {
    items: Vec<Item>,
    lists: Vec<List>,
    quotes: Vec<Range<usize>>,
    /// The containers open at the end of the line asked about.
    at: Vec<Node>,
    /// That line is in fenced code.
    in_code: bool,
}

impl Tree {
    fn extend(&mut self, stack: &[Node], end: usize) {
        for n in stack {
            match *n {
                Node::Quote(q) => self.quotes[q].end = end,
                Node::Item(i) => self.items[i].to = end,
                Node::List(_) => {}
            }
        }
    }

    fn in_list(&self, stack: &[Node], ordered: bool) -> bool {
        stack.iter().any(|n| matches!(n, Node::List(l) if self.lists[*l].ordered == ordered))
    }

    /// A line that ends a paragraph instead of continuing it lazily
    /// (`DefaultEndLeaf`, breaking).
    fn ends_paragraph(&self, stack: &[Node], t: &[u8], p: usize) -> bool {
        heading(t, p)
            || fence(t, p).is_some()
            || t[p] == b'>'
            || (bullet(t, p) && (self.in_list(stack, false) || skip_space(t, p + 2) < t.len()))
            || ordered(t, p).is_some_and(|n| self.in_list(stack, true) || !(skip_space(t, p + n) >= t.len() || n > 2 || t[p] != b'1'))
            || rule(t, p)
    }
}

/// The block containers of `text` down to line `target` (and the lists
/// open there to their ends).
fn parse(text: &str, lines: &[Range<usize>], target: usize) -> Tree {
    let mut tr = Tree::default();
    let mut stack: Vec<Node> = Vec::new();
    let mut para = false;
    let mut code: Option<(u8, usize, usize)> = None;
    for (li, r) in lines.iter().enumerate() {
        if li > target && stack.is_empty() {
            break;
        }
        let t = text[r.clone()].as_bytes();
        let (mut base, mut base_col) = (0usize, 0usize);
        let mut depth = 0;
        // The open containers this line continues.
        while depth < stack.len() {
            let p = skip_space(t, base);
            let blank = p >= t.len();
            let ind = col(t, p).saturating_sub(base_col);
            let ok = match stack[depth] {
                Node::Quote(q) => {
                    let ok = t.get(p) == Some(&b'>');
                    if ok {
                        base = p + 1 + usize::from(t.get(p + 1).is_some_and(|c| is_sp(*c)));
                        base_col = col(t, base);
                        tr.quotes[q].end = r.end;
                    }
                    ok
                }
                Node::List(l) => {
                    let item_goes_on = matches!(stack.get(depth + 1), Some(Node::Item(i)) if ind >= tr.items[*i].value);
                    blank
                        || item_goes_on
                        || (ind < 4
                            && marker(t, p).is_some_and(|(ord, mark, _)| {
                                ord == tr.lists[l].ordered && mark == tr.lists[l].mark && (ord || !rule(t, p))
                            }))
                }
                Node::Item(i) => {
                    let v = tr.items[i].value;
                    let ok = blank || ind >= v;
                    if ok {
                        base_col += v;
                        base = at_col(t, base_col);
                    }
                    ok
                }
            };
            if !ok {
                break;
            }
            depth += 1;
        }
        let p = skip_space(t, base);
        let blank = p >= t.len();
        let ind = col(t, p).saturating_sub(base_col);
        if let Some((c, n, d)) = code {
            if depth >= d {
                if !blank && ind < 4 && t[p] == c && t[p..].iter().take_while(|x| **x == c).count() >= n && t[p..].iter().all(|x| *x == c || is_sp(*x)) {
                    code = None;
                }
                stack.truncate(d);
                tr.extend(&stack, r.end);
                if li == target {
                    tr.at = stack.clone();
                    tr.in_code = true;
                }
                continue;
            }
            code = None;
        }
        // A paragraph going on, lazily past the containers it left.
        if para && !blank && !(ind < 4 && tr.ends_paragraph(&stack, t, p)) {
            tr.extend(&stack, r.end);
            if li == target {
                tr.at = stack.clone();
            }
            continue;
        }
        stack.truncate(depth);
        para = false;
        if !blank {
            // New containers.
            loop {
                let p = skip_space(t, base);
                if p >= t.len() || col(t, p).saturating_sub(base_col) >= 4 {
                    break;
                }
                if t[p] == b'>' {
                    tr.quotes.push(r.start + p..r.end);
                    stack.push(Node::Quote(tr.quotes.len() - 1));
                    base = p + 1 + usize::from(t.get(p + 1).is_some_and(|c| is_sp(*c)));
                    base_col = col(t, base);
                    continue;
                }
                if rule(t, p) {
                    break;
                }
                let Some((ord, mark, size)) = marker(t, p) else { break };
                let list = match stack.last() {
                    Some(&Node::List(l)) if tr.lists[l].ordered == ord => l,
                    _ => {
                        tr.lists.push(List { ordered: ord, mark, items: Vec::new() });
                        stack.push(Node::List(tr.lists.len() - 1));
                        tr.lists.len() - 1
                    }
                };
                let content = list_indent(t, p + size);
                tr.items.push(Item { from: r.start + base, to: r.end, list, value: content - base_col });
                tr.lists[list].items.push(tr.items.len() - 1);
                stack.push(Node::Item(tr.items.len() - 1));
                base_col = content;
                base = at_col(t, base_col);
            }
            let p = skip_space(t, base);
            if p < t.len() && col(t, p).saturating_sub(base_col) < 4 {
                if let Some((c, n)) = fence(t, p) {
                    code = Some((c, n, stack.len()));
                    if li == target {
                        tr.in_code = true;
                    }
                } else {
                    para = !heading(t, p) && !rule(t, p);
                }
            }
            tr.extend(&stack, r.end);
        }
        if li == target {
            tr.at = stack.clone();
        }
    }
    tr
}

// --- CodeMirror's contexts ----------------------------------------------------

/// One level of markup (`Context` in `@codemirror/lang-markdown`), its
/// columns on the line it starts.
#[derive(Clone, Debug)]
struct Ctx {
    quote: bool,
    item: Option<usize>,
    from: usize,
    to: usize,
    before: usize,
    after: usize,
    kind: String,
}

impl Ctx {
    fn blank(&self, max_width: Option<usize>, trailing: bool) -> String {
        let mut s = " ".repeat(self.before);
        if self.quote {
            s.push('>');
        }
        match max_width {
            Some(w) => {
                while s.len() < w {
                    s.push(' ');
                }
            }
            None => {
                let n = (self.to - self.from).saturating_sub(s.len() + self.after);
                s.push_str(&" ".repeat(n));
                if trailing {
                    s.push_str(&" ".repeat(self.after));
                }
            }
        }
        s
    }

    fn marker(&self, text: &str, tr: &Tree, add: i64) -> String {
        let number = match self.item.filter(|i| tr.lists[tr.items[*i].list].ordered) {
            Some(i) => item_number(text, tr.items[i].from).map(|(_, _, n)| (n + add).to_string()).unwrap_or_default(),
            None => String::new(),
        };
        format!("{}{}{}{}", " ".repeat(self.before), number, self.kind, " ".repeat(self.after))
    }
}

/// An ordered item's number: the space before it, its digits, its value.
fn item_number(text: &str, from: usize) -> Option<(usize, usize, i64)> {
    let s = head(tail(text, from), 10).as_bytes();
    let lead = s.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let digits = s[lead..].iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || !matches!(s.get(lead + digits), Some(b'.' | b')')) {
        return None;
    }
    let n = std::str::from_utf8(&s[lead..lead + digits]).ok()?.parse().ok()?;
    Some((lead, digits, n))
}

fn contexts(text: &str, lines: &[Range<usize>], tr: &Tree, nodes: &[Node]) -> Vec<Ctx> {
    let mut out = Vec::new();
    for n in nodes {
        let from = match *n {
            Node::Quote(q) => tr.quotes[q].start,
            Node::Item(i) => tr.items[i].from,
            Node::List(_) => continue,
        };
        let line = lines[line_at(lines, from)].clone();
        let sp = from - line.start;
        let t = &text.as_bytes()[from..line.end];
        let k = t.iter().take_while(|c| **c == b' ').count();
        match *n {
            Node::Quote(_) => {
                if t.get(k) == Some(&b'>') {
                    let after = usize::from(t.get(k + 1) == Some(&b' '));
                    out.push(Ctx { quote: true, item: None, from: sp, to: sp + k + 1 + after, before: 0, after, kind: ">".into() });
                }
            }
            Node::Item(i) if tr.lists[tr.items[i].list].ordered => {
                let d = t[k..].iter().take_while(|c| c.is_ascii_digit()).count();
                let Some(&delim) = t.get(k + d).filter(|c| d > 0 && matches!(c, b'.' | b')')) else { continue };
                let mut after = t[k + d + 1..].iter().take_while(|c| **c == b' ').count();
                let mut len = k + d + 1 + after;
                if after >= 4 {
                    after -= 4;
                    len -= 4;
                }
                out.push(Ctx { quote: false, item: Some(i), from: sp, to: sp + len, before: k, after, kind: (delim as char).to_string() });
            }
            Node::Item(i) => {
                let Some(&mark) = t.get(k).filter(|c| matches!(c, b'-' | b'+' | b'*')) else { continue };
                let rest = &t[k + 1..];
                // `( {1,4}\[[ xX]\])?( +)`
                let s = rest.iter().take_while(|c| **c == b' ').count();
                let task = (1..=4).contains(&s)
                    && rest.get(s) == Some(&b'[')
                    && matches!(rest.get(s + 1), Some(b' ' | b'x' | b'X'))
                    && rest.get(s + 2) == Some(&b']')
                    && rest.get(s + 3) == Some(&b' ');
                let (kind, box_len) = if task { (format!("{}{}[ ]", mark as char, " ".repeat(s)), s + 3) } else { ((mark as char).to_string(), 0) };
                let mut after = rest[box_len..].iter().take_while(|c| **c == b' ').count();
                if after == 0 {
                    continue;
                }
                let mut len = k + 1 + box_len + after;
                if after > 4 {
                    after -= 4;
                    len -= 4;
                }
                out.push(Ctx { quote: false, item: Some(i), from: sp, to: sp + len, before: k, after, kind });
            }
            Node::List(_) => {}
        }
    }
    out
}

/// The markup for a blank line in the list (`blankLine`).
fn blank_line(ctx: &[Ctx], line: &[u8]) -> String {
    let mut s = String::new();
    let e = ctx.len() as isize - 2;
    for i in 0..ctx.len().saturating_sub(1) {
        let last = i as isize == e;
        let w = (!last).then(|| col(line, ctx[i + 1].from).saturating_sub(s.len()));
        s.push_str(&ctx[i].blank(w, !last));
    }
    s
}

/// Items after `item` numbered on from it (`renumberList`).
fn renumber(text: &str, tr: &Tree, item: usize, offset: i64, out: &mut Vec<(Range<usize>, String)>) {
    let list = &tr.lists[tr.items[item].list];
    let Some(start) = list.items.iter().position(|x| *x == item) else { return };
    let mut prev: Option<i64> = None;
    for &s in &list.items[start..] {
        let from = tr.items[s].from;
        let Some((lead, digits, n)) = item_number(text, from) else { return };
        if let Some(p) = prev {
            if n != p + 1 {
                return;
            }
            out.push((from + lead..from + lead + digits, (p + 2 + offset).to_string()));
        }
        prev = Some(n);
    }
}

/// Whether a blank line parts the list's first two items (`nonTightList`).
fn loose(text: &str, lines: &[Range<usize>], tr: &Tree, list: usize) -> bool {
    let l = &tr.lists[list];
    let (Some(&a), Some(&b)) = (l.items.first(), l.items.get(1)) else { return false };
    let l1 = line_at(lines, tr.items[a].to);
    let l2 = line_at(lines, tr.items[b].from);
    let empty = blank_or_quote(&text[lines[l1].clone()]);
    l1 + usize::from(!empty) < l2
}

/// Several edits as one, the selection then `anchor..head`.
fn combine_sel(
    text: &str,
    mut changes: Vec<(Range<usize>, String)>,
    anchor: usize,
    head: usize,
) -> Change {
    changes.sort_by_key(|c| c.0.start);
    let start = changes[0].0.start;
    let end = changes.iter().map(|c| c.0.end).max().unwrap_or(start);
    let mut insert = String::new();
    let mut at = start;
    for (r, s) in &changes {
        insert.push_str(&text[at..r.start]);
        insert.push_str(s);
        at = r.end;
    }
    insert.push_str(&text[at..end]);
    Change { range: start..end, insert, anchor, head }
}

/// Several edits as one, the caret then at `caret`.
fn combine(text: &str, changes: Vec<(Range<usize>, String)>, caret: usize) -> Change {
    combine_sel(text, changes, caret, caret)
}

/// Enter in list or quote markup (`insertNewlineContinueMarkup`): the
/// markup goes on on the new line, or an empty item's is taken away.
/// `None`: a plain line break.
pub fn continue_markup(text: &str, pos: usize, eol: &str) -> Option<Change> {
    let ls = lines(text);
    let li = line_at(&ls, pos);
    let line = ls[li].clone();
    let lt = &text[line.clone()];
    let lb = lt.as_bytes();
    let c = pos - line.start;
    let tr = parse(text, &ls, li);
    if tr.in_code {
        return None;
    }
    // The markup around the caret (`resolveInner(pos, -1)` and its parents).
    let around: Vec<Node> = tr
        .at
        .iter()
        .copied()
        .filter(|n| match *n {
            Node::Quote(q) => tr.quotes[q].start < pos && pos <= tr.quotes[q].end,
            Node::Item(i) => tr.items[i].from < pos && pos <= tr.items[i].to,
            Node::List(_) => false,
        })
        .collect();
    let mut ctx = contexts(text, &ls, &tr, &around);
    while ctx.last().is_some_and(|x| x.from > c) {
        ctx.pop();
    }
    let inner = ctx.last()?.clone();
    if inner.to - inner.after > c {
        return None;
    }
    let empty_line = c >= inner.to - inner.after && !tail(lt, inner.to).chars().any(|x| !x.is_whitespace());
    let mut changes = Vec::new();
    if let (Some(it), true) = (inner.item, empty_line) {
        let item = &tr.items[it];
        if item.from < line.start && !blank_or_quote(head(lt, inner.to)) {
            return None;
        }
        let list = &tr.lists[item.list];
        let first = &tr.items[list.items[0]];
        let second = list.items.get(1).map(|s| &tr.items[*s]);
        let after_blank = li > 0 && blank_or_quote(&text[ls[li - 1].clone()]);
        if first.to >= pos || second.is_some_and(|s| s.to < pos) || after_blank {
            // Out of the item: one level of markup less.
            let next = ctx.len().checked_sub(2).map(|i| &ctx[i]);
            let (del_to, insert) = match next {
                Some(n) if n.item.is_some() => (line.start + n.from, n.marker(text, &tr, 1)),
                Some(n) => (line.start + n.to.min(c), String::new()),
                None => (line.start, String::new()),
            };
            let caret = del_to + insert.len();
            changes.push((del_to..pos, insert));
            if list.ordered {
                renumber(text, &tr, it, -2, &mut changes);
            }
            if let Some(ni) = next.and_then(|n| n.item).filter(|i| tr.lists[tr.items[*i].list].ordered) {
                renumber(text, &tr, ni, 0, &mut changes);
            }
            return Some(combine(text, changes, caret));
        }
        // An empty second item moves down: the list becomes loose.
        let ins = blank_line(&ctx, lb);
        let caret = pos + ins.len() + eol.len();
        return Some(combine(text, vec![(line.start..line.start, format!("{ins}{eol}"))], caret));
    }
    if inner.quote && empty_line && li > 0 {
        // Two empty quote lines in a row leave the quote.
        let pl = ls[li - 1].clone();
        let pt = text[pl.clone()].trim_end();
        if pt.ends_with('>') && pt.len() - 1 == inner.from {
            let a = pl.start + inner.from..pl.end;
            let b = line.start + inner.from..line.end;
            let caret = b.start - a.len();
            return Some(combine(text, vec![(a, String::new()), (b, String::new())], caret));
        }
    }
    let continued = inner.item.is_some_and(|i| tr.items[i].from < line.start);
    let mut insert = String::new();
    let lead = lb.iter().take_while(|b| b" \t0123456789.)-+*>".contains(b)).count();
    if !continued || lead >= inner.to {
        let e = ctx.len() - 1;
        for i in 0..=e {
            let s = if i == e && !continued {
                ctx[i].marker(text, &tr, 1)
            } else {
                ctx[i].blank((i < e).then(|| col(lb, ctx[i + 1].from).saturating_sub(insert.len())), true)
            };
            insert.push_str(&s);
        }
    }
    // CodeMirror renumbers the items after even when no item is added (a
    // continued line); here only when one is.
    if !continued {
        if let Some(it) = inner.item.filter(|i| tr.lists[tr.items[*i].list].ordered) {
            renumber(text, &tr, it, 0, &mut changes);
        }
    }
    let mut from = pos;
    while from > line.start {
        let ch = text[..from].chars().next_back().unwrap_or('x');
        if !ch.is_whitespace() {
            break;
        }
        from -= ch.len_utf8();
    }
    if let Some(it) = inner.item {
        if loose(text, &ls, &tr, tr.items[it].list) {
            insert = format!("{}{eol}{insert}", blank_line(&ctx, lb));
        }
    }
    let caret = from + eol.len() + insert.len();
    changes.push((from..pos, format!("{eol}{insert}")));
    Some(combine(text, changes, caret))
}

/// The spaces and tabs the caret's line begins with, up to the caret: what
/// a plain line break (no markup to go on with) carries to the new line.
pub fn leading_blanks(text: &str, pos: usize) -> &str {
    let pos = pos.min(text.len());
    let start = text.as_bytes()[..pos].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let n = text.as_bytes()[start..pos].iter().take_while(|&&c| is_sp(c)).count();
    &text[start..start + n]
}

/// Backspace right after list or quote markup (`deleteMarkupBackward`):
/// one level of it taken away (a later item's mark becomes spaces first).
/// `None`: a plain Backspace.
pub fn delete_markup(text: &str, anchor: usize, pos: usize) -> Option<Change> {
    if anchor != pos {
        return None;
    }
    let ls = lines(text);
    let li = line_at(&ls, pos);
    let line = ls[li].clone();
    let lt = &text[line.clone()];
    let c = pos - line.start;
    let tr = parse(text, &ls, li);
    if tr.in_code {
        return None;
    }
    let ctx = contexts(text, &ls, &tr, &tr.at);
    let inner = ctx.last()?;
    let space_end = inner.to - inner.after + usize::from(inner.after > 0);
    let cut = |r: Range<usize>| Some(Change { anchor: r.start, head: r.start, range: r, insert: String::new() });
    if c > space_end && lt.get(space_end..c).is_some_and(|s| s.chars().all(char::is_whitespace)) {
        return cut(line.start + space_end..pos);
    }
    let own_line = inner.item.is_some_and(|i| line.start <= tr.items[i].from);
    if c == space_end && (own_line || blank_or_quote(head(lt, inner.to))) {
        let start = line.start + inner.from;
        if let Some(i) = inner.item {
            let list_from = tr.items[tr.lists[tr.items[i].list].items[0]].from;
            let mark = lt.get(inner.from..inner.to.min(lt.len())).unwrap_or("");
            if list_from < tr.items[i].from && mark.chars().any(|x| !x.is_whitespace()) {
                let lb = lt.as_bytes();
                let ins = inner.blank(Some(col(lb, inner.to) - col(lb, inner.from)), true);
                let caret = start + ins.len();
                return Some(Change { range: start..line.start + inner.to.min(lt.len()), insert: ins, anchor: caret, head: caret });
            }
        }
        if start < pos {
            return cut(start..pos);
        }
    }
    None
}

// --- Tab between table cells (`src/editing.js` `tableCell`) -------------------

fn table_row(t: &str) -> bool {
    t.trim_start().starts_with('|')
}

fn delimiter_row(t: &str) -> bool {
    let s = t.trim_start();
    t.contains('-') && s.len() > 1 && s.starts_with('|') && s[1..].chars().all(|c| c.is_whitespace() || matches!(c, ':' | '|' | '-'))
}

/// A row's cells between its pipes (not escaped, not in code spans).
fn cells(t: &str, start: usize) -> Vec<Range<usize>> {
    let b = t.as_bytes();
    let mut pipes = Vec::new();
    let mut ticks = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'`' => {
                let run = b[i..].iter().take_while(|c| **c == b'`').count();
                if ticks == 0 {
                    ticks = run;
                } else if ticks == run {
                    ticks = 0;
                }
                i += run - 1;
            }
            b'|' if ticks == 0 => pipes.push(i),
            _ => {}
        }
        i += 1;
    }
    pipes.windows(2).map(|w| start + w[0] + 1..start + w[1]).collect()
}

/// Returns `true` when `anchor` and `head` sit inside the same pipe-table cell.
pub fn in_table_cell(text: &str, anchor: usize, head: usize) -> bool {
    let ls = lines(text);
    let li = line_at(&ls, head);
    let line = ls[li].clone();
    if !table_row(&text[line.clone()]) {
        return false;
    }
    let current = cells(&text[line.clone()], line.start);
    let Some(c) = current.iter().find(|c| head >= c.start && head <= c.end) else {
        return false;
    };
    anchor >= c.start && anchor <= c.end
}

/// Detects the note's indent unit (`"  "`, `"    "`, or `"\t"`), defaulting to
/// CodeMirror's 2 spaces.
pub fn indent_unit_of(text: &str) -> &'static str {
    let mut tab_lines = 0usize;
    let mut two_space_lines = 0usize;
    let mut four_space_lines = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()).take(500) {
        let b = line.as_bytes();
        if b.first() == Some(&b'\t') {
            tab_lines += 1;
            continue;
        }
        let spaces = b.iter().take_while(|&&c| c == b' ').count();
        if spaces > 0 && b.get(spaces) != Some(&b'\t') {
            if spaces % 4 == 2 {
                two_space_lines += 1;
            } else if spaces % 4 == 0 {
                four_space_lines += 1;
            }
        }
    }
    if tab_lines > two_space_lines + four_space_lines && tab_lines > 0 {
        "\t"
    } else if two_space_lines == 0 && four_space_lines > 0 {
        "    "
    } else {
        "  "
    }
}

fn indent_string(cols: usize, use_tabs: bool) -> String {
    if use_tabs {
        let tabs = cols / 4;
        let spaces = cols % 4;
        format!("{}{}", "\t".repeat(tabs), " ".repeat(spaces))
    } else {
        " ".repeat(cols)
    }
}

fn map_pos(pos: usize, edits: &[(Range<usize>, String)]) -> usize {
    let mut delta: isize = 0;
    for (r, ins) in edits {
        if r.start == r.end {
            if pos >= r.start {
                delta += ins.len() as isize;
            }
        } else if pos >= r.end {
            delta += ins.len() as isize - (r.end - r.start) as isize;
        } else if pos > r.start {
            delta += (r.start + ins.len()) as isize - pos as isize;
        }
    }
    pos.saturating_add_signed(delta)
}

/// Indents or outdents the selected lines (or caret line) by the note's indent
/// unit as a single undo step, keeping list markers intact and working inside
/// fenced code blocks (CodeMirror `indentMore` / `indentLess`).
pub fn indent_lines(text: &str, anchor: usize, head: usize, indent: bool) -> Option<Change> {
    let ls = lines(text);
    let from = anchor.min(head);
    let to = anchor.max(head);
    let first_li = line_at(&ls, from);
    let mut last_li = line_at(&ls, to);
    if anchor != head && last_li > first_li && to == ls[last_li].start {
        last_li -= 1;
    }
    let unit = indent_unit_of(text);
    let use_tabs = unit == "\t";
    let unit_cols = if use_tabs { 4 } else { unit.len() };
    let multi = first_li < last_li;
    let mut edits = Vec::new();
    for r in &ls[first_li..=last_li] {
        if indent {
            if multi && r.is_empty() {
                continue;
            }
            edits.push((r.start..r.start, unit.to_string()));
        } else {
            let line = &text[r.clone()];
            let ws_len = line.bytes().take_while(|&b| is_sp(b)).count();
            if ws_len == 0 {
                continue;
            }
            let space = &line[..ws_len];
            let cur_col = col(space.as_bytes(), ws_len);
            let target_col = cur_col.saturating_sub(unit_cols);
            let new_space = indent_string(target_col, use_tabs);
            let keep = space
                .bytes()
                .zip(new_space.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            edits.push((r.start + keep..r.start + ws_len, new_space[keep..].to_string()));
        }
    }
    if edits.is_empty() {
        return None;
    }
    let new_anchor = map_pos(anchor, &edits);
    let new_head = map_pos(head, &edits);
    Some(combine_sel(text, edits, new_anchor, new_head))
}

/// Smart `Home` target relative to the current line: toggles between the first
/// non-whitespace byte and column `0` (stepping to wrapped `row_start` first
/// when on a wrapped continuation row).
pub fn smart_home_offset(line: &str, rel_head: usize, row_start: usize) -> usize {
    if row_start > 0 && rel_head != row_start {
        return row_start;
    }
    let first_non_ws = line.bytes().take_while(|&b| is_sp(b)).count();
    if first_non_ws == 0 || first_non_ws == line.len() || rel_head == first_non_ws {
        0
    } else {
        first_non_ws
    }
}

/// Tab (`dir` 1) or Shift+Tab (-1) in a pipe-table row: the next or
/// previous cell's text selected, across rows (the delimiter row passed
/// over). `None`: not in a table's cell.
pub fn table_cell(text: &str, anchor: usize, head: usize, dir: isize) -> Option<(usize, usize)> {
    let ls = lines(text);
    let li = line_at(&ls, head);
    let line = ls[li].clone();
    if !table_row(&text[line.clone()]) {
        return None;
    }
    let current = cells(&text[line.clone()], line.start);
    let index = current.iter().position(|c| head >= c.start && head <= c.end)?;
    if anchor < current[index].start || anchor > current[index].end {
        return None;
    }
    let mut target = index.checked_add_signed(dir).and_then(|i| current.get(i)).cloned();
    let mut n = li as isize + dir;
    while target.is_none() && n >= 0 && (n as usize) < ls.len() {
        let r = ls[n as usize].clone();
        let row = &text[r.clone()];
        if !table_row(row) {
            break;
        }
        n += dir;
        if delimiter_row(row) {
            continue;
        }
        let adjacent = cells(row, r.start);
        target = if dir > 0 { adjacent.first() } else { adjacent.last() }.cloned();
    }
    let t = target?;
    let value = &text[t.clone()];
    let leading = value.len() - value.trim_start().len();
    let trailing = value.len() - value.trim_end().len();
    let from = t.start + leading;
    Some((from, from.max(t.end - trailing)))
}

// --- Format keys (`src/markdown-edits.js` `markdownEdit`) ---------------------

/// Ctrl+B, Ctrl+I, Ctrl+E, Ctrl+K.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Strike,
    Code,
    InlineMath,
    Link,
}

/// What Electron wraps when nothing is selected (`t("文字")`).
const PLACEHOLDER: &str = "文字"; // i18n-key
const LINK_PLACEHOLDER: &str = "链接"; // i18n-key

fn is_escaped(s: &str, idx: usize) -> bool {
    s.as_bytes()[..idx].iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1
}

fn is_image_open(text: &str, open: usize) -> bool {
    open > 0 && text.as_bytes()[open - 1] == b'!' && !is_escaped(text, open - 1)
}

fn find_dest_end(after_paren: &str) -> Option<usize> {
    let b = after_paren.as_bytes();
    if b.first() == Some(&b'<') {
        let mut i = 1;
        while i < b.len() {
            if matches!(b[i], b'\n' | b'\r') {
                return None;
            }
            if b[i] == b'>' && !is_escaped(after_paren, i) {
                let mut j = i + 1;
                while j < b.len() && is_sp(b[j]) {
                    j += 1;
                }
                return (b.get(j) == Some(&b')')).then_some(j + 1);
            }
            i += 1;
        }
        return None;
    }
    let mut depth = 1usize;
    let mut i = 0;
    while i < b.len() {
        if matches!(b[i], b'\n' | b'\r') {
            return None;
        }
        if b[i] == b'(' && !is_escaped(after_paren, i) {
            depth += 1;
        } else if b[i] == b')' && !is_escaped(after_paren, i) {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

fn valid_link_label(label: &str) -> bool {
    if label.contains(['\n', '\r']) {
        return false;
    }
    let b = label.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if (c == b'[' || c == b']') && !is_escaped(label, i) {
            return false;
        }
    }
    true
}

fn format_link(text: &str, from: usize, to: usize) -> Change {
    let selected = &text[from..to];
    let result = |start: usize, end: usize, insert: String, anchor: usize, head: usize| Change {
        range: start..end,
        insert,
        anchor,
        head,
    };

    // 1. Whole selection is `[label](dest)`.
    if selected.starts_with('[') && !is_image_open(text, from) {
        let b = selected.as_bytes();
        for i in 1..b.len() {
            if b[i] == b']' && !is_escaped(selected, i) && selected[i..].starts_with("](") {
                let label = &selected[1..i];
                if valid_link_label(label)
                    && find_dest_end(&selected[i + 2..]) == Some(selected.len() - (i + 2))
                {
                    return result(from, to, label.to_string(), from, from + label.len());
                }
                break;
            }
        }
    }

    // 2. Selection is `label` inside `[label](dest)`.
    if from > 0
        && text.as_bytes()[from - 1] == b'['
        && !is_escaped(text, from - 1)
        && !is_image_open(text, from - 1)
        && valid_link_label(selected)
        && text[to..].starts_with("](")
    {
        if let Some(dest_len) = find_dest_end(&text[to + 2..]) {
            let start = from - 1;
            let end = to + 2 + dest_len;
            return result(start, end, selected.to_string(), start, start + selected.len());
        }
    }

    // 3. Caret or selection is inside `(dest)` of `[label](dest)`.
    let line_start = text[..from].rfind('\n').map_or(0, |i| i + 1);
    let bytes = text.as_bytes();
    let mut scan = from;
    while scan >= line_start + 2 {
        if bytes[scan - 2] == b']' && bytes[scan - 1] == b'(' {
            let close_br = scan - 2;
            if !is_escaped(text, close_br) && !text[scan..from].contains(['(', ')']) {
                if let Some(dest_len) = find_dest_end(&text[scan..]) {
                    let link_end = scan + dest_len;
                    if link_end >= to {
                        // Find matching `[` on the same line.
                        let mut open_br = None;
                        let mut j = close_br;
                        while j > line_start {
                            j -= 1;
                            if bytes[j] == b']' && !is_escaped(text, j) {
                                break;
                            }
                            if bytes[j] == b'[' && !is_escaped(text, j) {
                                open_br = Some(j);
                                break;
                            }
                        }
                        if let Some(open) = open_br.filter(|&o| !is_image_open(text, o)) {
                            let label = &text[open + 1..close_br];
                            if valid_link_label(label) {
                                return result(open, link_end, label.to_string(), open, open + label.len());
                            }
                        }
                    }
                }
            }
            break;
        }
        scan -= 1;
    }

    if selected.is_empty() {
        let placeholder = marklore_core::i18n::t(LINK_PLACEHOLDER);
        let insert = format!("[{placeholder}]()");
        return result(from, to, insert, from + 1, from + 1 + placeholder.len());
    }
    if marklore_core::clipboard::is_paste_link_url(selected) {
        let dest = selected.trim();
        let placeholder = marklore_core::i18n::t(LINK_PLACEHOLDER);
        let insert = format!("[{placeholder}]({dest})");
        return result(from, to, insert, from + 1, from + 1 + placeholder.len());
    }
    let insert = format!("[{selected}]()");
    let caret = from + 1 + selected.len() + 2;
    result(from, to, insert, caret, caret)
}

fn eq_ci(a: Option<&str>, b: &str) -> bool {
    a.is_some_and(|a| a.eq_ignore_ascii_case(b))
}

fn stars(s: &str, at_end: bool) -> usize {
    if at_end { s.bytes().rev().take_while(|c| *c == b'*').count() } else { s.bytes().take_while(|c| *c == b'*').count() }
}

/// The selection `from..to` wrapped in the format's marks, or unwrapped
/// when it already is (inside or just outside the selection, Markdown or
/// the same format's HTML tag); nothing selected wraps a placeholder.
pub fn format(text: &str, from: usize, to: usize, f: Format) -> Change {
    if f == Format::Link {
        return format_link(text, from, to);
    }
    let selected = &text[from..to];
    let result = |start: usize, end: usize, insert: String, sel: Option<(usize, usize)>| {
        let (anchor, head) = sel.unwrap_or((start, start + insert.len()));
        Change { range: start..end, insert, anchor, head }
    };
    let tags: &[&str] = match f {
        Format::Bold => &["strong", "b"],
        Format::Italic => &["em", "i"],
        Format::Strike => &["s", "del", "strike"],
        Format::Code | Format::InlineMath | Format::Link => &[],
    };
    for tag in tags {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        if selected.len() >= open.len() + close.len() && eq_ci(selected.get(..open.len()), &open) && eq_ci(selected.get(selected.len() - close.len()..), &close) {
            if let Some(body) = selected.get(open.len()..selected.len() - close.len()) {
                let lower = body.to_ascii_lowercase();
                if !lower.contains(&open) && !lower.contains(&close) {
                    return result(from, to, body.to_string(), None);
                }
                break;
            }
        }
    }
    for tag in tags {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        if from >= open.len() && eq_ci(text.get(from - open.len()..from), &open) {
            if eq_ci(text.get(to..to + close.len()), &close) {
                return result(from - open.len(), to + close.len(), selected.to_string(), None);
            }
            break;
        }
    }
    let mut mark = match f {
        Format::Bold => "**".to_string(),
        Format::Italic => "*".to_string(),
        Format::Strike => "~~".to_string(),
        Format::InlineMath => "$".to_string(),
        Format::Code | Format::Link => "`".to_string(),
    };
    if f == Format::Code && selected.contains('`') {
        let longest = selected.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        mark = "`".repeat(longest + 1);
    }
    let n = mark.len();
    let italic = f == Format::Italic;
    if selected.len() >= 2 * n
        && selected.starts_with(&mark)
        && selected.ends_with(&mark)
        && (!italic || (stars(selected, false) % 2 == 1 && stars(selected, true) % 2 == 1))
    {
        return result(from, to, selected[n..selected.len() - n].to_string(), None);
    }
    if from >= n
        && text.get(from - n..from) == Some(mark.as_str())
        && text.get(to..to + n) == Some(mark.as_str())
        && (!italic || (stars(&text[..from], true) % 2 == 1 && stars(&text[to..], false) % 2 == 1))
    {
        return result(from - n, to + n, selected.to_string(), None);
    }
    let body = if selected.is_empty() {
        if f == Format::InlineMath { "x" } else { marklore_core::i18n::t(PLACEHOLDER) }
    } else {
        selected
    };
    let pad = if f == Format::Code && (body.starts_with('`') || body.ends_with('`')) { " " } else { "" };
    let start = from + n + pad.len();
    result(from, to, format!("{mark}{pad}{body}{pad}{mark}"), Some((start, start + body.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `[` and `]` mark the selection, before and after.
    fn fmt(src: &str, f: Format) -> String {
        let from = src.find('[').unwrap();
        let to = src.find(']').unwrap() - 1;
        let text = src.replace(['[', ']'], "");
        let c = format(&text, from, to, f);
        let mut t = text.clone();
        t.replace_range(c.range.clone(), &c.insert);
        t.insert(c.head, ']');
        t.insert(c.anchor, '[');
        t
    }

    #[test]
    fn format_keys_wrap_and_unwrap() {
        assert_eq!(fmt("a [word] b", Format::Bold), "a **[word]** b");
        assert_eq!(fmt("a [**word**] b", Format::Bold), "a [word] b");
        assert_eq!(fmt("a **[word]** b", Format::Bold), "a [word] b");
        assert_eq!(fmt("a [word] b", Format::Italic), "a *[word]* b");
        assert_eq!(fmt("a *[word]* b", Format::Italic), "a [word] b");
        // Inside bold, italic wraps again (an even run of stars).
        assert_eq!(fmt("**[word]**", Format::Italic), "***[word]***");
        assert_eq!(fmt("[***word***]", Format::Italic), "[**word**]");
        assert_eq!(fmt("x [] y", Format::Bold), "x **[文字]** y");
        assert_eq!(fmt("[]", Format::Code), "`[文字]`");
        assert_eq!(fmt("[code]", Format::Code), "`[code]`");
        assert_eq!(fmt("`[code]`", Format::Code), "[code]");
        assert_eq!(fmt("[a`b]", Format::Code), "``[a`b]``");
        assert_eq!(fmt("[`x`]", Format::Code), "`` [`x`] ``");
        // The same format's HTML tags come off.
        assert_eq!(fmt("[<b>x</b>]", Format::Bold), "[x]");
        assert_eq!(fmt("<STRONG>[x]</strong>", Format::Bold), "[x]");
        assert_eq!(fmt("<em>[x]</em>", Format::Italic), "[x]");
        assert_eq!(fmt("<em>[x]</em>", Format::Bold), "<em>**[x]**</em>");
    }

    fn fmt_link(src: &str) -> String {
        let from = src.find('{').unwrap();
        let to = src.find('}').unwrap() - 1;
        let text = src.replace(['{', '}'], "");
        let c = format(&text, from, to, Format::Link);
        let mut t = text.clone();
        t.replace_range(c.range.clone(), &c.insert);
        t.insert(c.head, '}');
        t.insert(c.anchor, '{');
        t
    }

    #[test]
    fn format_link_wraps_inserts_and_toggles_off() {
        // Wrap selection -> caret inside `()`.
        assert_eq!(fmt_link("a {hello} b"), "a [hello]({}) b");
        // Empty selection -> `[链接]()` with `链接` selected.
        assert_eq!(fmt_link("a {} b"), "a [{链接}]() b");
        // URL selection -> `[链接](url)` with `链接` selected.
        assert_eq!(fmt_link("a {https://example.com/a} b"), "a [{链接}](https://example.com/a) b");
        // Toggle off: whole link selected.
        assert_eq!(fmt_link("a {[hello](https://example.com)} b"), "a {hello} b");
        assert_eq!(fmt_link("a {[hello](<https://example.com>)} b"), "a {hello} b");
        // Toggle off: label selected inside `[...]`.
        assert_eq!(fmt_link("a [{hello}](https://example.com) b"), "a {hello} b");
        // Toggle off: caret inside `()` (e.g. pressing Ctrl+K twice).
        assert_eq!(fmt_link("a [hello]({}) b"), "a {hello} b");
        assert_eq!(fmt_link("a [中文]({https://a.test/中文}) b"), "a {中文} b");
        // Do not unwrap images.
        assert_eq!(fmt_link("a ![{alt}](pic.png) b"), "a ![[alt]({})](pic.png) b");
    }

    /// `^` marks the caret; the cell selected comes back in brackets.
    fn tab(src: &str, dir: isize) -> Option<String> {
        let pos = src.find('^').unwrap();
        let text = src.replace('^', "");
        table_cell(&text, pos, pos, dir).map(|(a, h)| {
            let mut t = text.clone();
            t.insert(h, ']');
            t.insert(a, '[');
            t.lines().find(|l| l.contains('[')).unwrap().to_string()
        })
    }

    #[test]
    fn tab_moves_between_table_cells() {
        let t = "| a | b |\n|---|:-:|\n| c | `x|y` | d \\| e |\n|   | f |\n\ntext";
        let at = |needle: &str| t.replacen(needle, &format!("^{needle}"), 1);
        assert_eq!(tab(&at("a |"), 1).as_deref(), Some("| a | [b] |"));
        assert_eq!(tab(&at("b |"), 1).as_deref(), Some("| [c] | `x|y` | d \\| e |"));
        assert_eq!(tab(&at("c |"), 1).as_deref(), Some("| c | [`x|y`] | d \\| e |"));
        assert_eq!(tab(&at("`x"), 1).as_deref(), Some("| c | `x|y` | [d \\| e] |"));
        assert_eq!(tab(&at("d \\"), 1).as_deref(), Some("|   []| f |"));
        assert_eq!(tab(&at("f |"), 1), None);
        assert_eq!(tab(&at("c |"), -1).as_deref(), Some("| a | [b] |"));
        assert_eq!(tab(&at("a |"), -1), None);
        assert_eq!(tab(&at("text"), 1), None);
        // A selection starting before the cell: not a cell move.
        let text = t.to_string();
        assert_eq!(table_cell(&text, 0, 3, 1), None);
        assert_eq!(table_cell(&text, 2, 3, 1), Some((6, 7)));
    }

    #[test]
    fn table_cell_returns_none_for_reversed_multiline_or_multicell_selection() {
        let text = "| a | b |\n| --- | --- |\n| c | d |\n";
        let head_a = text.find('a').unwrap();
        let anchor_b = text.find('b').unwrap();
        let anchor_c = text.find('c').unwrap();

        // Reversed multi-line selection ending inside cell `a`: must not jump cells.
        assert_eq!(table_cell(text, anchor_c, head_a, 1), None);
        assert_eq!(table_cell(text, anchor_c, head_a, -1), None);
        assert!(!in_table_cell(text, anchor_c, head_a));
        assert!(indent_lines(text, anchor_c, head_a, true).is_some());

        // Reversed multi-cell selection on the same row ending inside cell `a`: must not jump cells.
        assert_eq!(table_cell(text, anchor_b, head_a, 1), None);
        assert_eq!(table_cell(text, anchor_b, head_a, -1), None);

        // Forward selection inside cell `a` still jumps to `b`.
        assert_eq!(table_cell(text, head_a, head_a + 1, 1), Some((6, 7)));
    }

    /// `|` marks the caret, before and after.
    fn enter(src: &str) -> Option<String> {
        let pos = src.find('|').unwrap();
        let text = src.replace('|', "");
        continue_markup(&text, pos, "\n").map(|c| show(&text, &c))
    }

    fn back(src: &str) -> Option<String> {
        let pos = src.find('|').unwrap();
        let text = src.replace('|', "");
        delete_markup(&text, pos, pos).map(|c| show(&text, &c))
    }

    fn show(text: &str, c: &Change) -> String {
        let mut t = text.to_string();
        t.replace_range(c.range.clone(), &c.insert);
        t.insert(c.head, '|');
        t
    }

    #[test]
    fn enter_continues_lists_and_quotes() {
        assert_eq!(enter("- a|").as_deref(), Some("- a\n- |"));
        assert_eq!(enter("* a  |").as_deref(), Some("* a\n* |"));
        assert_eq!(enter("1. a|\n2. b\n3. c").as_deref(), Some("1. a\n2. |\n3. b\n4. c"));
        assert_eq!(enter("7) a|").as_deref(), Some("7) a\n8) |"));
        assert_eq!(enter("- [x] done|").as_deref(), Some("- [x] done\n- [ ] |"));
        assert_eq!(enter("> quote|").as_deref(), Some("> quote\n> |"));
        assert_eq!(enter("> - a|").as_deref(), Some("> - a\n> - |"));
        assert_eq!(enter("- a\n  - b|").as_deref(), Some("- a\n  - b\n  - |"));
        assert_eq!(enter("- ab|c").as_deref(), Some("- ab\n- |c"));
        // Text going on in the item: its indent, no mark.
        assert_eq!(enter("1. a\n   b|\n2. c").as_deref(), Some("1. a\n   b\n   |\n2. c"));
    }

    #[test]
    fn enter_elsewhere_is_a_plain_break() {
        assert_eq!(enter("plain|"), None);
        assert_eq!(enter("|- a"), None);
        assert_eq!(enter("```\n- a|\n```"), None);
        assert_eq!(enter("- a\n|"), None);
        assert_eq!(enter("# - a|"), None);
        assert_eq!(enter("---|"), None);
    }

    #[test]
    fn a_plain_break_carries_the_blanks_before_the_caret() {
        let blanks = |src: &str| {
            let pos = src.find('|').unwrap();
            leading_blanks(&src.replace('|', ""), pos).to_string()
        };
        assert_eq!(blanks("```\n    return x|\n```"), "    ");
        assert_eq!(blanks("a\r\n \t b|"), " \t ");
        assert_eq!(blanks("    |  x"), "    ");
        assert_eq!(blanks("  |"), "  ");
        assert_eq!(blanks("plain|"), "");
        assert_eq!(blanks("|"), "");
    }

    #[test]
    fn enter_on_an_empty_item_leaves_it() {
        // The first item, or the third on: the mark goes.
        assert_eq!(enter("- |").as_deref(), Some("|"));
        assert_eq!(enter("- a\n- b\n- |").as_deref(), Some("- a\n- b\n|"));
        // The second: the list made loose, as CodeMirror does.
        assert_eq!(enter("- a\n- |").as_deref(), Some("- a\n\n- |"));
        assert_eq!(enter("- a\n\n- |").as_deref(), Some("- a\n\n|"));
        // Nested: back to the outer list, numbered on.
        assert_eq!(enter("- a\n  - |").as_deref(), Some("- a\n- |"));
        assert_eq!(enter("1. a\n   1. |\n2. b").as_deref(), Some("1. a\n2. |\n3. b"));
        // A removed ordered item: the items after count down.
        assert_eq!(enter("1. a\n2. b\n3. |\n4. c").as_deref(), Some("1. a\n2. b\n|\n3. c"));
        // In a quote: the quote mark stays.
        assert_eq!(enter("> - a\n> - b\n> - |").as_deref(), Some("> - a\n> - b\n> |"));
    }

    #[test]
    fn enter_in_a_loose_list_keeps_it_loose() {
        assert_eq!(enter("- a\n\n- b|").as_deref(), Some("- a\n\n- b\n\n- |"));
    }

    #[test]
    fn two_empty_quote_lines_leave_the_quote() {
        assert_eq!(enter("> a\n> |").as_deref(), Some("> a\n>\n> |"));
        assert_eq!(enter("> a\n>\n> |").as_deref(), Some("> a\n\n|"));
    }

    #[test]
    fn crlf_notes_get_crlf() {
        let text = "- a\r\n- b";
        let c = continue_markup(text, text.len(), "\r\n").unwrap();
        assert_eq!(c.insert, "\r\n- ");
        assert_eq!(c.head, text.len() + 4);
    }

    #[test]
    fn backspace_after_markup() {
        assert_eq!(back("- |").as_deref(), Some("|"));
        assert_eq!(back("1. |").as_deref(), Some("|"));
        assert_eq!(back("> |").as_deref(), Some("|"));
        // A later item's mark becomes spaces: its text joins the item before.
        assert_eq!(back("- a\n- |").as_deref(), Some("- a\n  |"));
        assert_eq!(back("- a\n  |").as_deref(), Some("- a\n|"));
        assert_eq!(back("- a\n  - |").as_deref(), Some("- a\n  |"));
        // Extra space after the mark first.
        assert_eq!(back("-   |").as_deref(), Some("- |"));
        // A task's box is part of its mark.
        assert_eq!(back("- [ ] |").as_deref(), Some("|"));
    }

    #[test]
    fn backspace_elsewhere_is_plain() {
        assert_eq!(back("- a|"), None);
        assert_eq!(back("-| a"), None);
        assert_eq!(back("plain |"), None);
        assert_eq!(back("```\n- |\n```"), None);
        let text = "- a";
        assert_eq!(delete_markup(text, 0, 2), None);
    }

    #[test]
    fn indent_unit_detects_two_four_and_tab() {
        assert_eq!(indent_unit_of("plain\ntext\n"), "  ");
        assert_eq!(indent_unit_of("- a\n  - b\n"), "  ");
        assert_eq!(indent_unit_of("- a\n    - b\n    - c\n"), "    ");
        assert_eq!(indent_unit_of("- a\n\t- b\n\t- c\n"), "\t");
        assert_eq!(indent_unit_of("- a\n  - b\n    - c\n"), "  ");
    }

    #[test]
    fn indent_and_outdent_lines_keep_list_markers_and_work_in_code_blocks() {
        use crate::sourcebuf::Buffer;
        use std::time::Instant;

        // Single caret line on a list item keeps `- ` marker and maps caret right.
        let src = "- a\n- b\n";
        let c = indent_lines(src, 2, 2, true).unwrap();
        let mut buf = Buffer::new(src.to_string());
        buf.move_to(2, false);
        buf.apply(c.range, &c.insert, (c.anchor, c.head), Instant::now());
        assert_eq!(buf.text, "  - a\n- b\n");
        assert_eq!((buf.anchor, buf.head), (4, 4));
        buf.undo();
        assert_eq!(buf.text, src);
        assert_eq!((buf.anchor, buf.head), (2, 2));

        // Multi-line selection across list items, blank line, and fenced code block: one undo step.
        let code_src = "```rust\nlet a = 1;\n\nlet b = 2;\n```\n- item\n";
        let start = code_src.find("let a").unwrap() + 4;
        let end = code_src.find("let b").unwrap() + 4;
        let c = indent_lines(code_src, start, end, true).unwrap();
        let mut cbuf = Buffer::new(code_src.to_string());
        cbuf.move_to(start, false);
        cbuf.move_to(end, true);
        cbuf.apply(c.range, &c.insert, (c.anchor, c.head), Instant::now());
        assert_eq!(cbuf.text, "```rust\n  let a = 1;\n\n  let b = 2;\n```\n- item\n");
        assert_eq!(cbuf.anchor, start + 2);
        assert_eq!(cbuf.head, end + 4);
        cbuf.undo();
        assert_eq!(cbuf.text, code_src);
        assert_eq!((cbuf.anchor, cbuf.head), (start, end));

        // Reversed multi-line selection ending at col 0 of a trailing line does not indent that trailing line.
        let two = "alpha\nbeta\ngamma\n";
        let gamma_start = two.find("gamma").unwrap();
        let c = indent_lines(two, gamma_start, 2, true).unwrap();
        let mut rbuf = Buffer::new(two.to_string());
        rbuf.apply(c.range, &c.insert, (c.anchor, c.head), Instant::now());
        assert_eq!(rbuf.text, "  alpha\n  beta\ngamma\n");
        assert_eq!((rbuf.anchor, rbuf.head), (gamma_start + 4, 4));

        // 4-space note outdent, partial-indent outdent, tab-to-2-space outdent, and no-op.
        let four = "- top\n    - sub\n        - deep\n";
        let pos = four.find("sub").unwrap();
        let c = indent_lines(four, pos, pos, false).unwrap();
        assert_eq!(c.range, 6..10);
        assert_eq!(c.insert, "");
        assert_eq!(indent_lines("plain\n", 2, 2, false), None);

        let partial = " - a\n";
        let c = indent_lines(partial, 3, 3, false).unwrap();
        assert_eq!(c.range, 0..1);
        assert_eq!(c.insert, "");

        let tab_in_two = "- a\n  - b\n\t- c\n";
        let c_pos = tab_in_two.find("- c").unwrap() + 2;
        let c = indent_lines(tab_in_two, c_pos, c_pos, false).unwrap();
        assert_eq!(c.range, tab_in_two.find('\t').unwrap()..tab_in_two.find('\t').unwrap() + 1);
        assert_eq!(c.insert, "  ");
    }

    #[test]
    fn smart_home_toggles_first_non_space_and_col_zero() {
        let line = "    hello world";
        assert_eq!(smart_home_offset(line, line.len(), 0), 4);
        assert_eq!(smart_home_offset(line, 4, 0), 0);
        assert_eq!(smart_home_offset(line, 0, 0), 4);
        assert_eq!(smart_home_offset(line, 2, 0), 4);

        assert_eq!(smart_home_offset("\t- item", 7, 0), 1);
        assert_eq!(smart_home_offset("\t- item", 1, 0), 0);
        assert_eq!(smart_home_offset("plain", 3, 0), 0);
        assert_eq!(smart_home_offset("    ", 2, 0), 0);

        // Wrapped row lands on row_start first, then toggles first non-space / col 0.
        assert_eq!(smart_home_offset("    long wrapped line", 15, 10), 10);
        assert_eq!(smart_home_offset("    long wrapped line", 10, 10), 4);
    }
}
