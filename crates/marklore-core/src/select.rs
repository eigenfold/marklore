//! A selection that may run over several blocks: deleting it, copying it as
//! Markdown, and pasting Markdown at the caret, all on the tree (ARCHITECTURE.md
//! L1), as the Electron editor (ProseMirror) does them: deleting joins what
//! is left of the last block onto the first; pasted text is read as Markdown.

use crate::doc::{Document, LostDefs};
use crate::edit::{Caret, Flat, Landing, Step, TextPath, block_at_mut, code_text_to_flat};
use crate::model::{Block, Inline, ListItem, normalise_inlines};
use crate::Entry;

fn inlines_to_code_text(inlines: &[Inline], out: &mut String) {
    for i in inlines {
        match i {
            Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
            Inline::Math { tex, delim } => out.push_str(&delim.wrap(tex)),
            Inline::Link { children, .. } | Inline::Html { children, .. } => inlines_to_code_text(children, out),
            Inline::Raw { source } => out.push_str(source),
            Inline::SoftBreak => out.push(' '),
            Inline::HardBreak => out.push('\n'),
        }
    }
}

fn leaves(block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    leaves(child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                leaves(child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                leaves(child, &p, out);
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    leaves(child, &p, out);
                }
            }
        }
        _ => out.push(base.clone()),
    }
}

fn collect_columns(block: &Block, base: &TextPath, out: &mut Vec<TextPath>) {
    match block {
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::List(i, c));
                    collect_columns(child, &p, out);
                }
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Quote(i));
                collect_columns(child, &p, out);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut p = base.clone();
                p.steps.push(Step::Details(i));
                collect_columns(child, &p, out);
            }
        }
        Block::Columns(cols) => {
            out.push(base.clone());
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut p = base.clone();
                    p.steps.push(Step::Column(c, i));
                    collect_columns(child, &p, out);
                }
            }
        }
        _ => {}
    }
}

fn is_ancestor_or_same(anc: &TextPath, child: &TextPath) -> bool {
    anc.block == child.block && child.steps.starts_with(&anc.steps)
}

/// Orders two carets (reading order).
pub fn ordered<'a>(a: &'a Caret, b: &'a Caret) -> (&'a Caret, &'a Caret) {
    if (&a.path, a.at) <= (&b.path, b.at) { (a, b) } else { (b, a) }
}

/// Which parts of a task item's leading `[x] ` prefix are selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskSel {
    #[default]
    None,
    /// Only the space gap between the checkbox and text.
    Gap,
    /// Only the checkbox itself (keeping any space gap as text).
    Box,
    /// Both the checkbox and its following space gap.
    BoxAndGap,
}

/// Single owner of "what the selection includes" for painting, copy/cut, and
/// deletion: endpoints in reading order, whether an atom at either end is
/// included whole (`start_before` / `end_after`), and any task-prefix slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: Caret,
    pub end: Caret,
    pub start_before: bool,
    pub end_after: bool,
    pub task: TaskSel,
    pub end_task: TaskSel,
}

impl SelectionRange {
    /// A plain text range between `a` and `b` with no atom-boundary or task-box inclusion.
    pub fn between(a: &Caret, b: &Caret) -> Self {
        let (start, end) = ordered(a, b);
        Self {
            start: start.clone(),
            end: end.clone(),
            start_before: false,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
            && !self.start_before
            && !self.end_after
            && self.task == TaskSel::None
            && self.end_task == TaskSel::None
    }

    /// Whether a leaf block holding no caret (rule, formula, table, raw HTML)
    /// is covered whole by this selection.
    pub fn covers_block(&self, path: &TextPath) -> bool {
        (*path > self.start.path && *path < self.end.path)
            || (self.start_before && *path == self.start.path)
            || (self.end_after && *path == self.end.path)
    }

    /// The selected byte slice within `path` (`usize::MAX`: to the end), derived
    /// from the edge-aware `SelectionRange` so paint and editing share one range.
    pub fn text_range_in(&self, path: &TextPath) -> Option<std::ops::Range<usize>> {
        if *path < self.start.path || *path > self.end.path {
            return None;
        }
        if self.covers_block(path) {
            return Some(0..usize::MAX);
        }
        let from = if *path == self.start.path { self.start.at } else { 0 };
        let to = if *path == self.end.path { self.end.at } else { usize::MAX };
        (from < to).then_some(from..to)
    }

    /// Whether the task checkbox of list item `item_path` (at `Step::List(i, 0)`)
    /// is covered by this selection.
    pub fn includes_task_box(&self, item_path: &TextPath) -> bool {
        self.covers_block(item_path)
            || (matches!(self.task, TaskSel::Box | TaskSel::BoxAndGap) && self.start.path == *item_path)
            || (self.start.path < *item_path
                && (self.end.path > *item_path
                    || (self.end.path == *item_path
                        && (self.end.at > 0
                            || matches!(self.end_task, TaskSel::Box | TaskSel::BoxAndGap)))))
    }
}

impl Document {
    /// Every block that is not a container (text blocks, formulas, tables…), in
    /// reading order.
    pub fn leaf_paths(&self) -> Vec<TextPath> {
        let mut out = Vec::new();
        for (k, e) in self.blocks.iter().enumerate() {
            leaves(&e.block, &TextPath::top(k), &mut out);
        }
        out
    }

    pub fn task_item_info(&self, path: &TextPath) -> Option<(bool, bool)> {
        let &Step::List(item_ix, 0) = path.steps.last()? else {
            return None;
        };
        let parent = &path.steps[..path.steps.len() - 1];
        let Block::List { items, .. } = self.blocks.get(path.block).and_then(|e| crate::edit::block_at(&e.block, parent))? else {
            return None;
        };
        let item = items.get(item_ix)?;
        item.task.map(|done| (done, item.task_gap_removed))
    }

    pub fn is_joinable_text(&self, p: &TextPath) -> bool {
        self.flat(p).is_some()
            && !self.is_math_display(p)
            && !self.is_local_raw_block(p)
            && !self.is_frontmatter(p)
            && self.frontmatter_card_slot(p).is_none()
            && self.raw_html_slot(p).is_none()
    }

    pub(crate) fn set_task_gap_removed(&mut self, path: &TextPath, removed: bool) {
        let Some(&Step::List(item_ix, 0)) = path.steps.last() else {
            return;
        };
        let parent = &path.steps[..path.steps.len() - 1];
        if let Some(Block::List { items, .. }) = self.blocks.get_mut(path.block).and_then(|e| block_at_mut(&mut e.block, parent))
            && let Some(item) = items.get_mut(item_ix)
            && item.task.is_some()
        {
            item.task_gap_removed = removed;
        }
    }

    pub(crate) fn trim_start_task_prefix(&mut self, path: &TextPath, keep_box: bool, keep_gap: bool) {
        let Some(&Step::List(item_ix, 0)) = path.steps.last() else {
            return;
        };
        let parent = &path.steps[..path.steps.len() - 1];
        let Some(Block::List { items, .. }) = self.blocks.get_mut(path.block).and_then(|e| block_at_mut(&mut e.block, parent)) else {
            return;
        };
        let Some(item) = items.get_mut(item_ix) else {
            return;
        };
        if item.task.is_none() {
            return;
        }
        if !keep_box {
            let was_gap_removed = item.task_gap_removed;
            item.task = None;
            item.task_gap_removed = false;
            if keep_gap
                && !was_gap_removed
                && let Some(Block::Paragraph(inlines) | Block::Heading { content: inlines, .. }) = item.blocks.first_mut()
            {
                inlines.insert(0, Inline::Text { text: " ".to_string(), marks: Default::default() });
                normalise_inlines(inlines);
            }
        } else if !keep_gap {
            item.task_gap_removed = true;
        }
    }

    pub fn can_paste_task_box(&self, caret: &Caret) -> bool {
        if caret.at != 0 || caret.path.cell.is_some() {
            return false;
        }
        let Some(&Step::List(item_ix, 0)) = caret.path.steps.last() else {
            return false;
        };
        let parent = &caret.path.steps[..caret.path.steps.len() - 1];
        let Some(Block::List { items, .. }) = self.blocks.get(caret.path.block).and_then(|e| crate::edit::block_at(&e.block, parent)) else {
            return false;
        };
        items.get(item_ix).is_some_and(|item| item.task.is_none())
    }

    pub fn paste_task_box(&mut self, caret: &Caret, checked: bool, has_gap: bool) -> Option<Caret> {
        if !self.can_paste_task_box(caret) {
            return None;
        }
        let &Step::List(item_ix, 0) = caret.path.steps.last()? else {
            return None;
        };
        let parent = &caret.path.steps[..caret.path.steps.len() - 1];
        let Block::List { items, .. } = self.blocks.get_mut(caret.path.block).and_then(|e| block_at_mut(&mut e.block, parent))? else {
            return None;
        };
        let item = items.get_mut(item_ix)?;
        item.task = Some(checked);
        if has_gap {
            item.task_gap_removed = false;
        } else {
            let mut stripped_space = false;
            if let Some(Block::Paragraph(inlines) | Block::Heading { content: inlines, .. }) = item.blocks.first_mut()
                && let Some(Inline::Text { text, .. }) = inlines.first_mut()
                && let Some(rest) = text.strip_prefix(' ')
            {
                *text = rest.to_string();
                normalise_inlines(inlines);
                stripped_space = true;
            }
            item.task_gap_removed = !stripped_space;
        }
        Some(caret.clone())
    }

    fn apply_task_sel(&mut self, path: &TextPath, task: TaskSel) {
        if task == TaskSel::None {
            return;
        }
        let Some(&Step::List(item_ix, 0)) = path.steps.last() else {
            return;
        };
        let parent = &path.steps[..path.steps.len() - 1];
        let Some(Block::List { items, .. }) = self.blocks.get_mut(path.block).and_then(|e| block_at_mut(&mut e.block, parent)) else {
            return;
        };
        let Some(item) = items.get_mut(item_ix) else {
            return;
        };
        if item.task.is_none() {
            return;
        }
        match task {
            TaskSel::None => {}
            TaskSel::Gap => item.task_gap_removed = true,
            TaskSel::BoxAndGap => {
                item.task = None;
                item.task_gap_removed = false;
            }
            TaskSel::Box => {
                let keep_space = !item.task_gap_removed;
                item.task = None;
                item.task_gap_removed = false;
                if keep_space
                    && let Some(Block::Paragraph(inlines)) = item.blocks.first_mut()
                {
                    inlines.insert(0, Inline::Text { text: " ".to_string(), marks: Default::default() });
                    normalise_inlines(inlines);
                }
            }
        }
    }

    fn remove_covered_blocks(
        &mut self,
        from_inclusive: bool,
        a: &TextPath,
        to_inclusive: bool,
        b: &TextPath,
        lost: &mut LostDefs,
    ) -> TextPath {
        let in_doomed = |p: &TextPath| {
            (if from_inclusive { p >= a } else { p > a }) && (if to_inclusive { p <= b } else { p < b })
        };
        let leaves = self.leaf_paths();
        let mut all_cols = Vec::new();
        for (k, e) in self.blocks.iter().enumerate() {
            collect_columns(&e.block, &TextPath::top(k), &mut all_cols);
        }
        let mut covered_cols: Vec<TextPath> = Vec::new();
        for col in all_cols {
            if covered_cols.iter().any(|c| is_ancestor_or_same(c, &col)) {
                continue;
            }
            let mut has_leaf = false;
            let mut all_in = true;
            for leaf in leaves.iter().filter(|l| is_ancestor_or_same(&col, l)) {
                has_leaf = true;
                if !in_doomed(leaf) {
                    all_in = false;
                    break;
                }
            }
            if has_leaf && all_in {
                covered_cols.push(col);
            }
        }
        let mut targets: Vec<TextPath> = leaves
            .into_iter()
            .filter(|p| in_doomed(p) && !covered_cols.iter().any(|c| is_ancestor_or_same(c, p)))
            .collect();
        targets.extend(covered_cols);
        targets.sort();
        let mut cut = a.clone();
        for p in targets.iter().rev() {
            cut = self.remove_noting_defs(p, lost);
        }
        cut
    }

    /// Deletes `range`, honouring atom boundaries (`start_before`, `end_after`)
    /// and task checkbox selection (`task`) identically to painting and copying.
    pub fn delete_selection(&mut self, range: &SelectionRange) -> Landing {
        if range.is_empty() {
            return Landing::Caret(range.start.clone());
        }
        let a = &range.start;
        let b = &range.end;
        if a.path == b.path {
            if range.start_before || range.end_after {
                return self
                    .delete_node(&a.path)
                    .unwrap_or_else(|| Landing::Caret(Caret { path: TextPath::top(0), at: 0 }));
            }
            let c = if a.at < b.at {
                self.delete_range(&a.path, a.at, b.at)
            } else {
                a.clone()
            };
            self.apply_task_sel(&a.path, range.task);
            return Landing::Caret(c);
        }
        let mut lost = LostDefs::new();
        if range.start_before {
            if !range.end_after {
                if b.at > 0 && self.is_joinable_text(&b.path) {
                    self.delete_range(&b.path, 0, b.at);
                }
                self.apply_task_sel(&b.path, range.end_task);
            }
            let cut = self.remove_covered_blocks(true, &a.path, range.end_after, &b.path, &mut lost);
            if self.blocks.is_empty() {
                self.blocks.push(Entry { block: Block::empty_paragraph(), origin: None });
                return Landing::Caret(Caret { path: TextPath::top(0), at: 0 });
            }
            // Before the definitions go back, so that none of them is landed on.
            let mut landing = self.land_after_cut(cut, 0);
            let path = match &mut landing {
                Landing::Caret(caret) => &mut caret.path,
                Landing::Node(path) => path,
            };
            path.block += self.restore_used_defs(lost, path.block);
            return landing;
        }
        let end_excluded = !range.end_after
            && b.at == 0
            && range.end_task == TaskSel::None
            && !self.is_joinable_text(&b.path);
        if end_excluded {
            if self.is_joinable_text(&a.path)
                && let Some(mut head) = self.flat(&a.path)
            {
                head.delete(a.at, head.text.len());
                self.set_flat(&a.path, &head);
            }
            self.apply_task_sel(&a.path, range.task);
            self.remove_covered_blocks(false, &a.path, false, &b.path, &mut lost);
            self.restore_used_defs(lost, a.path.block);
            return Landing::Caret(a.clone());
        }
        if !self.is_joinable_text(&a.path) {
            if !range.end_after {
                if b.at > 0 && self.is_joinable_text(&b.path) {
                    self.delete_range(&b.path, 0, b.at);
                }
                self.apply_task_sel(&b.path, range.end_task);
            }
            self.remove_covered_blocks(false, &a.path, range.end_after, &b.path, &mut lost);
            self.restore_used_defs(lost, a.path.block);
            return Landing::Caret(a.clone());
        }
        let Some(head) = self.flat(&a.path) else {
            return Landing::Caret(a.clone());
        };
        let tail = if range.end_after || !self.is_joinable_text(&b.path) {
            Flat::from_inlines(&[])
        } else {
            let mut t = self
                .flat(&b.path)
                .map(|mut f| f.split_off(b.at.min(f.text.len())))
                .unwrap_or_else(|| Flat::from_inlines(&[]));
            if b.at == 0
                && let Some((done, gap_removed)) = self.task_item_info(&b.path)
            {
                let prefix = match range.end_task {
                    TaskSel::BoxAndGap | TaskSel::Gap => String::new(),
                    TaskSel::Box => if gap_removed { String::new() } else { " ".to_string() },
                    TaskSel::None => format!("[{}]{}", if done { 'x' } else { ' ' }, if gap_removed { "" } else { " " }),
                };
                if !prefix.is_empty() {
                    let mut p = Flat::from_code(&prefix);
                    p.append(&t);
                    t = p;
                }
            }
            t
        };
        let c = self.join_deleted_span(a, b, head, tail);
        self.apply_task_sel(&c.path, range.task);
        Landing::Caret(c)
    }

    /// Deletes from `a` to `b` (either order), as ProseMirror replaces a
    /// range: every block between goes; what follows `b` in its block joins
    /// the block of `a`; and at each list/quote level, what follows `b` there
    /// joins `a`'s item/list/quote at that level. Levels of `b` deeper than
    /// `a`'s follow `a`'s block.
    pub fn delete_between(&mut self, a: &Caret, b: &Caret) -> Caret {
        match self.delete_selection(&SelectionRange::between(a, b)) {
            Landing::Caret(c) => c,
            Landing::Node(p) => Caret { path: p, at: 0 },
        }
    }

    fn join_deleted_span(&mut self, a: &Caret, b: &Caret, mut head: Flat, mut tail: Flat) -> Caret {
        let a_code = self.is_code(&a.path);
        let b_code = self.is_code(&b.path);
        if !a_code && b_code {
            tail = code_text_to_flat(&tail.text);
        } else if a_code && !b_code {
            let mut plain = String::new();
            inlines_to_code_text(&tail.to_inlines(), &mut plain);
            tail = Flat::from_code(&plain);
        }
        head.delete(a.at, head.text.len());
        head.append(&tail);
        self.set_flat(&a.path, &head);
        // What follows `b` at each of its levels, innermost first (taken out
        // first: it lies after every block removed below, so their paths
        // stay right).
        enum Rest {
            List {
                blocks: Vec<Block>,
                items: Vec<ListItem>,
                list: (Option<u64>, char, bool),
            },
            Quote {
                children: Vec<Block>,
                /// A fold's (its summary went with the selection: a new, empty one).
                fold: Option<crate::details::Fold>,
            },
            Column(Vec<Block>),
        }
        let wrap = |children: Vec<Block>, fold: Option<crate::details::Fold>| match fold {
            Some(fold) => {
                let mut all = vec![Block::empty_paragraph()];
                all.extend(children);
                Block::Details { fold, children: all }
            }
            None => Block::Quote(children),
        };
        let m = b.path.steps.len();
        let mut rest: Vec<Option<Rest>> = (0..=m).map(|_| None).collect();
        for d in (1..=m).rev() {
            match b.path.steps[d - 1] {
                Step::List(i, c) => {
                    if let Some(Block::List { items, start, marker, tight }) = block_at_mut(&mut self.blocks[b.path.block].block, &b.path.steps[..d - 1]) {
                        let blocks = items[i].blocks.drain(c + 1..).collect();
                        let after = items.drain(i + 1..).collect();
                        rest[d] = Some(Rest::List { blocks, items: after, list: (*start, *marker, *tight) });
                    }
                }
                Step::Quote(i) | Step::Details(i) => {
                    let at = &b.path.steps[..d - 1];
                    let fold = match crate::edit::block_at(&self.blocks[b.path.block].block, at) {
                        Some(Block::Details { fold, .. }) => Some(fold.clone()),
                        _ => None,
                    };
                    if let Some(children) = block_at_mut(&mut self.blocks[b.path.block].block, at).and_then(crate::edit::seq_mut) {
                        let rest_children = children.drain(i + 1..).collect();
                        rest[d] = Some(Rest::Quote { children: rest_children, fold });
                    }
                }
                Step::Column(c, i) => {
                    let at = &b.path.steps[..d - 1];
                    if let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[b.path.block].block, at)
                        && let Some(col) = cols.get_mut(c)
                    {
                        let rest_children = col.blocks.drain(i + 1..).collect();
                        rest[d] = Some(Rest::Column(rest_children));
                    }
                }
            }
        }
        // Put back last: a link in the rest can still need a definition.
        let mut lost = LostDefs::new();
        self.remove_covered_blocks(false, &a.path, true, &b.path, &mut lost);
        // Levels deeper than `a`'s: after `a`'s block, items as lists, quotes as quotes.
        let k = a.path.steps.len();
        let mut deeper: Vec<Block> = Vec::new();
        for d in (k + 1..=m).rev() {
            if let Some(r) = rest[d].take() {
                match r {
                    Rest::List { blocks, items, list } => {
                        deeper.extend(blocks);
                        if !items.is_empty() {
                            let (start, marker, tight) = list;
                            deeper.push(Block::List { start, marker, tight, items });
                        }
                    }
                    Rest::Quote { children, fold } => {
                        if !children.is_empty() {
                            deeper.push(wrap(children, fold));
                        }
                    }
                    Rest::Column(children) => deeper.extend(children),
                }
            }
        }
        if k == 0 {
            if !deeper.is_empty() {
                self.insert_after_block(&a.path, deeper);
            }
            self.restore_used_defs(lost, a.path.block);
            return a.clone();
        }
        for d in (1..=k).rev() {
            let r = rest.get_mut(d).and_then(Option::take);
            let mut blocks = if d == k { std::mem::take(&mut deeper) } else { Vec::new() };
            match a.path.steps[d - 1] {
                Step::List(i, c) => {
                    let mut items = Vec::new();
                    if let Some(r) = r {
                        match r {
                            Rest::List { blocks: rb, items: ri, .. } => {
                                blocks.extend(rb);
                                items = ri;
                            }
                            Rest::Quote { children, fold } => {
                                if !children.is_empty() {
                                    blocks.push(wrap(children, fold));
                                }
                            }
                            Rest::Column(children) => blocks.extend(children),
                        }
                    }
                    if let Some(Block::List { items: list, .. }) = block_at_mut(&mut self.blocks[a.path.block].block, &a.path.steps[..d - 1]) {
                        list[i].blocks.splice(c + 1..c + 1, blocks);
                        list.splice(i + 1..i + 1, items);
                    }
                }
                Step::Quote(i) | Step::Details(i) => {
                    if let Some(r) = r {
                        match r {
                            Rest::Quote { children, .. } | Rest::Column(children) => blocks.extend(children),
                            Rest::List { blocks: rb, items: ri, list } => {
                                blocks.extend(rb);
                                if !ri.is_empty() {
                                    let (start, marker, tight) = list;
                                    blocks.push(Block::List { start, marker, tight, items: ri });
                                }
                            }
                        }
                    }
                    if !blocks.is_empty() {
                        if let Some(children) = block_at_mut(&mut self.blocks[a.path.block].block, &a.path.steps[..d - 1]).and_then(crate::edit::seq_mut) {
                            children.splice(i + 1..i + 1, blocks);
                        }
                    }
                }
                Step::Column(c, i) => {
                    if let Some(r) = r {
                        match r {
                            Rest::Quote { children, .. } | Rest::Column(children) => blocks.extend(children),
                            Rest::List { blocks: rb, items: ri, list } => {
                                blocks.extend(rb);
                                if !ri.is_empty() {
                                    let (start, marker, tight) = list;
                                    blocks.push(Block::List { start, marker, tight, items: ri });
                                }
                            }
                        }
                    }
                    if !blocks.is_empty()
                        && let Some(Block::Columns(cols)) = block_at_mut(&mut self.blocks[a.path.block].block, &a.path.steps[..d - 1])
                        && let Some(col) = cols.get_mut(c)
                    {
                        col.blocks.splice(i + 1..i + 1, blocks);
                    }
                }
            }
        }
        self.restore_used_defs(lost, a.path.block);
        a.clone()
    }

    /// A block selected whole as Markdown (`None`: the whole note), as
    /// copying a `NodeSelection` or `AllSelection` gives it.
    pub fn copy_node(&self, p: Option<&TextPath>) -> String {
        let text = match p {
            None => self.save(),
            Some(p) => self.node(&TextPath { cell: None, ..p.clone() }).map(crate::write::write_block).unwrap_or_default(),
        };
        text.trim_start_matches('\u{feff}').trim_end_matches(['\n', '\r']).to_string()
    }

    /// The selection from `a` to `b` as Markdown: whole blocks between as
    /// written, the parts of the first and last block as inline Markdown.
    pub fn copy_markdown(&self, a: &Caret, b: &Caret) -> String {
        self.copy_markdown_range(&SelectionRange::between(a, b))
    }

    pub fn copy_markdown_range(&self, range: &SelectionRange) -> String {
        crate::clipboard::copy_markdown_range_impl(self, range, false, false)
    }

    pub fn copy_markdown_range_with_fm(&self, range: &SelectionRange, fm_unfolded: bool, fm_more: bool) -> String {
        crate::clipboard::copy_markdown_range_impl(self, range, fm_unfolded, fm_more)
    }

    pub fn copy_read_all_markdown(&self, fm_unfolded: bool, fm_more: bool) -> String {
        crate::clipboard::copy_read_all_markdown_impl(self, fm_unfolded, fm_more)
    }

    /// A block selected whole (`None`: the whole note) rendered as HTML plus clean plain text.
    pub fn copy_node_rendered(
        &self,
        p: Option<&TextPath>,
        sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
    ) -> crate::clipboard::RenderedCopy {
        crate::clipboard::copy_node_rendered_impl(self, p, sorted_tables)
    }

    pub fn copy_read_all_rendered(
        &self,
        fm_unfolded: bool,
        fm_more: bool,
        sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
    ) -> crate::clipboard::RenderedCopy {
        crate::clipboard::copy_read_all_rendered_impl(self, fm_unfolded, fm_more, sorted_tables)
    }

    /// The selection from `a` to `b` rendered as HTML plus clean plain text (`Ctrl+Shift+C`).
    pub fn copy_rendered(
        &self,
        a: &Caret,
        b: &Caret,
        sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
    ) -> crate::clipboard::RenderedCopy {
        self.copy_rendered_range(&SelectionRange::between(a, b), sorted_tables)
    }

    pub fn copy_rendered_range(
        &self,
        range: &SelectionRange,
        sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
    ) -> crate::clipboard::RenderedCopy {
        crate::clipboard::copy_rendered_range_impl(self, range, false, false, sorted_tables)
    }

    pub fn copy_rendered_range_with_fm(
        &self,
        range: &SelectionRange,
        fm_unfolded: bool,
        fm_more: bool,
        sorted_tables: &dyn Fn(&TextPath) -> Option<Vec<usize>>,
    ) -> crate::clipboard::RenderedCopy {
        crate::clipboard::copy_rendered_range_impl(self, range, fm_unfolded, fm_more, sorted_tables)
    }

    /// The rectangular cell selection `rect` rendered as `<table>` HTML plus tab-separated plain text.
    pub fn copy_cells_rendered(&self, rect: &crate::cell::CellRect) -> Option<crate::clipboard::RenderedCopy> {
        crate::clipboard::copy_cells_rendered_impl(self, rect)
    }

    /// Pastes text at the caret, read as Markdown as the Electron editor
    /// does (`clipboardTextParser`): within a line, the inline Markdown
    /// (formulas, emphasis) with the spaces around it kept; several blocks:
    /// the first joins the text before the caret, the last the text after.
    pub fn paste(&mut self, caret: &Caret, text: &str) -> Caret {
        crate::clipboard::paste_impl(self, caret, text, true)
    }

    /// As `paste`, with typing Markdown turned off: the text stays as it is.
    pub fn paste_plain(&mut self, caret: &Caret, text: &str) -> Caret {
        crate::clipboard::paste_impl(self, caret, text, false)
    }

    /// Pastes an HTML clipboard flavour, falling back to `plain` (Item 11).
    pub fn paste_html(
        &mut self,
        caret: &Caret,
        html: &str,
        plain: &str,
        markdown: bool,
    ) -> (Caret, Option<crate::cell::CellRect>) {
        crate::clipboard::paste_html_impl(self, caret, html, plain, markdown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caret_on(doc: &Document, needle: &str, after: bool) -> Caret {
        for p in doc.text_paths() {
            let f = doc.flat(&p).unwrap();
            if let Some(i) = f.text.find(needle) {
                return Caret { path: p, at: if after { i + needle.len() } else { i } };
            }
        }
        panic!("{needle} not found")
    }

    #[test]
    fn a_block_or_the_note_selected_whole_copies_and_gives_way() {
        // Review items 9 and 21: the whole note, front matter and footnotes
        // included; a rule copies as itself and typing over it leaves a paragraph.
        let src = "---\na: 1\n---\n\nbody\n\n[^n]: note\n";
        assert_eq!(Document::open(src).copy_node(None), src.trim_end());
        assert_eq!(Document::open("| H |\n| --- |\n| a |\n").copy_node(None), "| H |\n| --- |\n| a |");
        let mut doc = Document::open("a\n\n***\n\nb\n");
        assert_eq!(doc.copy_node(Some(&TextPath::top(1))), "***");
        let c = doc.clear_node(&TextPath::top(1));
        assert_eq!(c, Caret { path: TextPath::top(1), at: 0 });
        let c = doc.paste(&c, "x");
        assert_eq!(c.at, 1);
        assert_eq!(doc.save(), "a\n\nx\n\nb\n");
    }

    #[test]
    fn deleting_over_paragraphs_joins_the_ends() {
        let mut doc = Document::open("one two\n\nmiddle\n\n$$x$$\n\nthree four\n\nlast\n");
        let (a, b) = (caret_on(&doc, "two", false), caret_on(&doc, "four", false));
        let c = doc.delete_between(&b, &a);
        assert_eq!(c, a);
        assert_eq!(doc.save(), "one four\n\nlast\n");
    }

    #[test]
    fn deleting_over_list_items_keeps_the_rest_of_the_last_item() {
        let mut doc = Document::open("- a1\n- b1\n  - nested\n- c1\n");
        let (a, b) = (caret_on(&doc, "1", false), caret_on(&doc, "b1", true));
        doc.delete_between(&a, &b);
        assert_eq!(doc.save(), "- a\n  - nested\n- c1\n");
    }

    #[test]
    fn deleting_from_a_paragraph_into_a_list() {
        let mut doc = Document::open("intro\n\n- a\n- b\n");
        let (a, b) = (caret_on(&doc, "tro", false), caret_on(&doc, "a", true));
        doc.delete_between(&a, &b);
        assert_eq!(doc.save(), "in\n\n- b\n");
    }

    #[test]
    fn deleting_from_one_list_into_another_merges_the_rest_into_the_first() {
        // Electron (a key typed over the selection): the second list's
        // items after the end join the first list.
        let mut doc = Document::open("1. ab\n2. c\n\nmid\n\n1. de\n2. f\n");
        let (a, b) = (caret_on(&doc, "b", false), caret_on(&doc, "e", false));
        let c = doc.delete_between(&a, &b);
        doc.insert_text(&c, "X");
        assert_eq!(doc.save(), "1. aXe\n2. f\n");
    }

    #[test]
    fn pasting_keeps_a_trailing_space_in_an_item() {
        let mut doc = Document::open("1. ab\n");
        doc.paste(&caret_on(&doc, "ab", true), " $x$ ");
        assert_eq!(doc.save(), "1. ab $x$ \n");
    }

    #[test]
    fn copy_keeps_untouched_blocks_and_list_items_as_written() {
        let doc = Document::open("a\n\n1.  wide\n2.  next\n\n$$x$$\n\n- [ ] one\n- [x] two\n- three\n");
        let (a, b) = (caret_on(&doc, "a", false), caret_on(&doc, "two", true));
        assert_eq!(doc.copy_markdown(&a, &b), "a\n\n1.  wide\n2.  next\n\n$$x$$\n\n- [ ] one\n- [x] two");
    }

    #[test]
    fn copy_gives_markdown() {
        let doc = Document::open("x **bold** $a$ y\n\n- item\n\nend z\n");
        let (a, b) = (caret_on(&doc, "bold", false), caret_on(&doc, "end", true));
        assert_eq!(doc.copy_markdown(&a, &b), "**bold** $a$ y\n\n- item\n\nend");
    }

    #[test]
    fn pasting_inline_markdown_makes_a_formula() {
        let mut doc = Document::open("ab\n");
        let c = doc.paste(&caret_on(&doc, "b", false), " $x$ ");
        assert_eq!(doc.save(), "a $x$ b\n");
        assert_eq!(c.at, 1 + 1 + crate::edit::ATOM.len_utf8() + 1);
    }

    #[test]
    fn pasting_blocks_splits_the_paragraph() {
        let mut doc = Document::open("headtail\n");
        let c = doc.paste(&caret_on(&doc, "tail", false), "one\n\n- two\n\nthree");
        assert_eq!(doc.save(), "headone\n\n- two\n\nthreetail\n");
        assert_eq!(c, Caret { path: TextPath::top(2), at: 5 });
    }

    #[test]
    fn cross_code_delete_and_copy_keep_structure() {
        let doc = Document::open("before\n\n```\nab\ncd\n```\n\nafter\n");
        let a = Caret { path: TextPath::top(0), at: 3 };
        let b = Caret { path: TextPath::top(1), at: 2 };
        assert_eq!(doc.copy_markdown(&a, &b), "ore\n\n```\nab\n```");
        let rc = doc.copy_rendered(&a, &b, &|_| None);
        assert!(rc.html.contains("<p>ore</p>") && rc.html.contains("ab"), "html={:?}", rc.html);

        let mut d1 = doc.clone();
        let c = d1.delete_between(&a, &b);
        assert_eq!(c, Caret { path: TextPath::top(0), at: 3 });
        assert_eq!(d1.save(), "bef\\\ncd\n\nafter\n");

        let mut d2 = doc.clone();
        let c2 = d2.delete_between(&Caret { path: TextPath::top(1), at: 2 }, &Caret { path: TextPath::top(2), at: 2 });
        assert_eq!(c2, Caret { path: TextPath::top(1), at: 2 });
        assert_eq!(d2.save(), "before\n\n```\nabter\n```\n");
    }

    #[test]
    fn delete_selection_trailing_closed_math_drops_formula_without_leaking_tex() {
        let mut doc = Document::open("alpha\n\n$$\nx+y\n$$\n");
        let range = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 5 },
            end: Caret { path: TextPath::top(1), at: 0 },
            start_before: false,
            end_after: true,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(doc.copy_markdown_range(&range), "$$\nx+y\n$$");
        let rc = doc.copy_rendered_range(&range, &|_| None);
        assert!(rc.html.contains("math-block") && rc.text.contains("x+y"));
        let land = doc.delete_selection(&range);
        assert_eq!(land, Landing::Caret(Caret { path: TextPath::top(0), at: 5 }));
        assert_eq!(doc.save(), "alpha\n");
    }

    #[test]
    fn delete_selection_rule_before_table_or_math_keeps_trailing_block() {
        let mut doc = Document::open("A\n\n---\n\n| h |\n| --- |\n| keep |\n\nB\n");
        let range = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 1 },
            end: Caret { path: TextPath::top(2), at: 0 },
            start_before: false,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert!(!range.covers_block(&TextPath::top(2)));
        assert_eq!(doc.copy_markdown_range(&range), "---");
        let land = doc.delete_selection(&range);
        assert_eq!(land, Landing::Caret(Caret { path: TextPath::top(0), at: 1 }));
        assert_eq!(doc.save(), "A\n\n| h |\n| --- |\n| keep |\n\nB\n");

        let mut doc2 = Document::open("A\n\n---\n\n$$\nx\n$$\n\nB\n");
        let land2 = doc2.delete_selection(&range);
        assert_eq!(land2, Landing::Caret(Caret { path: TextPath::top(0), at: 1 }));
        assert_eq!(doc2.save(), "A\n\n$$\nx\n$$\n\nB\n");
    }

    #[test]
    fn delete_selection_leading_atom_removes_rule_and_keeps_following_text() {
        let mut doc = Document::open("***\n\nB\n");
        let range = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 0 },
            end: Caret { path: TextPath::top(1), at: 0 },
            start_before: true,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert!(range.covers_block(&TextPath::top(0)));
        assert_eq!(doc.copy_markdown_range(&range), "***");
        let land = doc.delete_selection(&range);
        assert_eq!(land, Landing::Caret(Caret { path: TextPath::top(0), at: 0 }));
        assert_eq!(doc.save(), "B\n");

        let mut doc2 = Document::open("***\n\nB\n");
        let range2 = SelectionRange {
            end: Caret { path: TextPath::top(1), at: 1 },
            ..range
        };
        assert_eq!(doc2.copy_markdown_range(&range2), "***\n\nB");
        let land2 = doc2.delete_selection(&range2);
        assert_eq!(land2, Landing::Caret(Caret { path: TextPath::top(0), at: 0 }));
        assert_eq!(doc2.save(), "\n");
    }

    #[test]
    fn delete_selection_task_box_and_gap_match_copy() {
        let p = TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None };
        let mut doc = Document::open("- [x] keep\n");
        let range = SelectionRange {
            start: Caret { path: p.clone(), at: 0 },
            end: Caret { path: p.clone(), at: 0 },
            start_before: false,
            end_after: false,
            task: TaskSel::BoxAndGap,
            end_task: TaskSel::None,
        };
        assert!(range.includes_task_box(&p));
        assert_eq!(doc.copy_markdown_range(&range), "[x] ");
        let rc = doc.copy_rendered_range(&range, &|_| None);
        assert!(rc.html.contains("task-list-item-checkbox") && rc.text == "[x] ");
        doc.delete_selection(&range);
        assert_eq!(doc.save(), "- keep\n");

        let mut doc2 = Document::open("- [x] keep\n");
        let gap_only = SelectionRange { task: TaskSel::Gap, ..range.clone() };
        assert!(!gap_only.includes_task_box(&p));
        assert_eq!(doc2.copy_markdown_range(&gap_only), " ");
        doc2.delete_selection(&gap_only);
        assert_eq!(doc2.save(), "- [x]keep\n");

        let mut doc3 = Document::open("- [x] keep\n");
        let box_only = SelectionRange { task: TaskSel::Box, ..range };
        assert_eq!(doc3.copy_markdown_range(&box_only), "[x]");
        doc3.delete_selection(&box_only);
        assert_eq!(doc3.save(), "-  keep\n");
    }

    #[test]
    fn delete_selection_preserves_adjacent_atom_code_image_and_handles_end_task_box() {
        // Finding 1: reverse Shift+Left onto rule after closed formula keeps formula untouched.
        let mut doc = Document::open("A\n\n$$\nx\n$$\n\n---\n\nB\n");
        let rev_rule = SelectionRange {
            start: Caret { path: TextPath::top(2), at: 0 },
            end: Caret { path: TextPath::top(3), at: 0 },
            start_before: true,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert!(!rev_rule.covers_block(&TextPath::top(1)));
        assert_eq!(doc.copy_markdown_range(&rev_rule), "---");
        doc.delete_selection(&rev_rule);
        assert_eq!(doc.save(), "A\n\n$$\nx\n$$\n\nB\n");

        // Finding 2: rule before fenced code or aligned image keeps fence/language/alignment.
        let mut doc_code = Document::open("A\n\n---\n\n```js\nkeep\n```\n");
        let rule_before_code = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 1 },
            end: Caret { path: TextPath::top(1), at: 0 },
            start_before: false,
            end_after: true,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        doc_code.delete_selection(&rule_before_code);
        assert_eq!(doc_code.save(), "A\n\n```js\nkeep\n```\n");

        let mut doc_img = Document::open("A\n\n---\n\n<p align=\"right\"><img src=\"x.png\" alt=\"keep\"></p>\n");
        doc_img.delete_selection(&rule_before_code);
        assert_eq!(doc_img.save(), "A\n\n<p align=\"right\"><img src=\"x.png\" alt=\"keep\"></p>\n");

        // Finding 3: task box at selection end (from prose or from leading rule).
        let task_p = TextPath { block: 1, steps: vec![Step::List(0, 0)], cell: None };
        let mut doc_task = Document::open("A\n\n- [x] keep\n");
        let end_box = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 1 },
            end: Caret { path: task_p.clone(), at: 0 },
            start_before: false,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::BoxAndGap,
        };
        assert!(end_box.includes_task_box(&task_p));
        assert_eq!(doc_task.copy_markdown_range(&end_box), "- [x] ");
        doc_task.delete_selection(&end_box);
        assert_eq!(doc_task.save(), "Akeep\n");

        let mut doc_rule_task = Document::open("***\n\n- [x] keep\n");
        let rule_end_box = SelectionRange {
            start: Caret { path: TextPath::top(0), at: 0 },
            end: Caret { path: task_p, at: 0 },
            start_before: true,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::BoxAndGap,
        };
        assert_eq!(doc_rule_task.copy_markdown_range(&rule_end_box), "***\n\n- [x] ");
        doc_rule_task.delete_selection(&rule_end_box);
        assert_eq!(doc_rule_task.save(), "- keep\n");
    }

    #[test]
    fn delete_selection_leading_quoted_formula_lands_on_surviving_rule() {
        let mut doc = Document::open("> $$\n> x\n> $$\n\n---\n\nC\n");
        let range = SelectionRange {
            start: Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }, at: 0 },
            end: Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0)], cell: None }, at: 0 },
            start_before: true,
            end_after: true,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(doc.delete_selection(&range), Landing::Node(TextPath::top(0)));
        assert_eq!(doc.save(), "---\n\nC\n");
    }

    #[test]
    fn paste_task_box_and_trim_start_task_prefix_match_electron() {
        // Finding 4: box-only task fragment restores task metadata and strips its single leading space.
        let p = Caret { path: TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }, at: 0 };
        let mut doc = Document::open("- [x] keep\n");
        let box_only = SelectionRange {
            start: p.clone(),
            end: p.clone(),
            start_before: false,
            end_after: false,
            task: TaskSel::Box,
            end_task: TaskSel::None,
        };
        doc.delete_selection(&box_only);
        assert_eq!(doc.save(), "-  keep\n");
        assert!(doc.can_paste_task_box(&p));
        assert_eq!(doc.paste_task_box(&p, true, false), Some(p.clone()));
        assert_eq!(doc.save(), "- [x] keep\n");

        let mut doc_no_sp = Document::open("- keep\n");
        assert_eq!(doc_no_sp.paste_task_box(&p, false, false), Some(p));
        assert_eq!(doc_no_sp.save(), "- [ ]keep\n");

        // Finding 5: selection starting inside a task item omits the unshaded checkbox in both formats.
        let doc5 = Document::open("- [x] keep\n- more\n");
        let range = SelectionRange {
            start: Caret { path: TextPath { block: 0, steps: vec![Step::List(0, 0)], cell: None }, at: 1 },
            end: Caret { path: TextPath { block: 0, steps: vec![Step::List(1, 0)], cell: None }, at: 1 },
            start_before: false,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(doc5.copy_markdown_range(&range), "- eep\n- m");
        let rc = doc5.copy_rendered_range(&range, &|_| None);
        assert!(!rc.html.contains("task-list-item"), "html={}", rc.html);
        assert_eq!(rc.html, "<ul><li>eep</li><li>m</li></ul>");
    }

    #[test]
    fn delete_selection_removes_fully_covered_columns_whole() {
        let src = "A\n\n<div class=\"columns\">\n<div class=\"column\">\n\nleft\n\n</div>\n<div class=\"column\">\n\nright\n\n</div>\n</div>\n\nB\n";
        let mut doc = Document::open(src);
        let a = Caret { path: TextPath::top(0), at: 1 };
        let b = Caret { path: TextPath::top(2), at: 0 };
        doc.delete_between(&a, &b);
        assert_eq!(doc.save(), "AB\n");
    }

    #[test]
    fn text_range_in_respects_equal_caret_edges_and_task_boxes() {
        let p0 = TextPath::top(0);
        let p1 = TextPath::top(1);
        let p2 = TextPath::top(2);

        // Equal-caret forward atom coverage covers p1 whole, nothing in p0/p2.
        let atom_fwd = SelectionRange {
            start: Caret { path: p1.clone(), at: 0 },
            end: Caret { path: p1.clone(), at: 0 },
            start_before: false,
            end_after: true,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(atom_fwd.text_range_in(&p0), None);
        assert_eq!(atom_fwd.text_range_in(&p1), Some(0..usize::MAX));
        assert_eq!(atom_fwd.text_range_in(&p2), None);

        // Reverse atom coverage onto p1 with start_before also covers p1 whole.
        let atom_rev = SelectionRange {
            start: Caret { path: p1.clone(), at: 0 },
            end: Caret { path: p1.clone(), at: 0 },
            start_before: true,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(atom_rev.text_range_in(&p1), Some(0..usize::MAX));

        // Task-box-only selection at byte 0 has no text slice inside p0.
        let task_only = SelectionRange {
            start: Caret { path: p0.clone(), at: 0 },
            end: Caret { path: p0.clone(), at: 0 },
            start_before: false,
            end_after: false,
            task: TaskSel::Box,
            end_task: TaskSel::None,
        };
        assert_eq!(task_only.text_range_in(&p0), None);

        // Cross-block text selection starts at start.at, covers middle whole, ends at end.at.
        let cross = SelectionRange {
            start: Caret { path: p0.clone(), at: 3 },
            end: Caret { path: p2.clone(), at: 4 },
            start_before: false,
            end_after: false,
            task: TaskSel::None,
            end_task: TaskSel::None,
        };
        assert_eq!(cross.text_range_in(&p0), Some(3..usize::MAX));
        assert_eq!(cross.text_range_in(&p1), Some(0..usize::MAX));
        assert_eq!(cross.text_range_in(&p2), Some(0..4));
    }
}
