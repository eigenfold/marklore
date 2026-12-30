//! The editable tree (ARCHITECTURE.md L1). Editing changes these values; it never
//! applies a keystroke to Markdown source. Equality is structural: an
//! untouched block compares equal to the block as it was read, which is how
//! saving knows to write its original bytes (L2).

use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::htmlmark::HtmlMark;

/// Process-unique identity of a live block (`Entry`, `Block::Raw`, or `Block::Details`).
/// Never written to a note; used as a map key so reader state travels with its block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(u64);

impl BlockId {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Wrapper that carries a [`BlockId`] on a tree node while remaining invisible
/// to structural `PartialEq` and `Hash` (so derives on `Block` ignore it).
#[derive(Debug, Clone, Copy, Eq)]
pub struct TransientId(pub BlockId);

impl TransientId {
    pub fn new() -> Self {
        Self(BlockId::new())
    }

    pub fn get(self) -> BlockId {
        self.0
    }
}

impl PartialEq for TransientId {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::hash::Hash for TransientId {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

/// Inner `BlockId`s assigned to `<details>` folds and code boxes inside a
/// `Block::Raw` (`RawKind::Html | RawKind::Quote`), carried on the block itself
/// so undo history restores them directly and drops them when evicted.
/// Ignored by structural `PartialEq` and `Hash` and never saved to disk.
#[derive(Debug, Clone, Default)]
pub struct RawInner(pub(crate) Option<std::sync::Arc<RawInnerIds>>);

#[derive(Debug, Clone)]
pub(crate) struct RawInnerIds {
    pub(crate) ref_defs: std::sync::Arc<crate::refdefs::RefDefs>,
    pub(crate) folds: std::collections::HashMap<usize, BlockId>,
    pub(crate) codes: std::collections::HashMap<usize, BlockId>,
}

/// Weak observer for tests proving a deleted raw block's `RawInnerIds` is
/// dropped once undo history no longer holds the block.
#[cfg(any(test, feature = "test-support"))]
pub struct RawInnerProbe(std::sync::Weak<RawInnerIds>);

#[cfg(any(test, feature = "test-support"))]
impl RawInnerProbe {
    pub fn is_alive(&self) -> bool {
        self.0.strong_count() > 0
    }
}

impl RawInner {
    pub fn is_empty(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|ids| ids.folds.is_empty() && ids.codes.is_empty())
    }

    pub(crate) fn fold_id(&self, index: usize) -> Option<BlockId> {
        self.0.as_ref()?.folds.get(&index).copied()
    }

    pub(crate) fn code_id(&self, slot: usize) -> Option<BlockId> {
        self.0.as_ref()?.codes.get(&slot).copied()
    }

    pub(crate) fn same_ids(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b) => true,
            (Some(a), Some(b)) => a.folds == b.folds && a.codes == b.codes,
            _ => false,
        }
    }

    pub(crate) fn take(&mut self) -> Option<std::sync::Arc<RawInnerIds>> {
        self.0.take()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn probe(&self) -> Option<RawInnerProbe> {
        self.0.as_ref().map(|arc| RawInnerProbe(std::sync::Arc::downgrade(arc)))
    }
}

impl PartialEq for RawInner {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RawInner {}

impl std::hash::Hash for RawInner {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

// Fold equality ignores its transient view state. Hash only the authored tags.
impl std::hash::Hash for crate::details::Fold {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&(&self.head, &self.tail, &self.close, self.open), state);
    }
}

/// Inline formatting carried by a run of text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Marks {
    pub strong: bool,
    pub em: bool,
    pub strike: bool,
    /// Inline code in the flat editing buffer. Read and written as `Inline::Code`.
    pub code: bool,
    /// The source of an inline formula open for editing (PLAN L6): written
    /// as it is, never escaped; never read from a file.
    pub src: bool,
}

/// Opening/closing delimiter style of an inline formula.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MathDelim {
    #[default]
    Dollar,
    DoubleDollar,
    Paren,
    Bracket,
    Env,
}

impl MathDelim {
    pub fn is_display(self) -> bool {
        matches!(self, Self::DoubleDollar | Self::Bracket | Self::Env)
    }

    pub fn wrap(self, tex: &str) -> String {
        match self {
            Self::Dollar => format!("${tex}$"),
            Self::DoubleDollar => format!("$${tex}$$"),
            Self::Paren => format!("\\({tex}\\)"),
            Self::Bracket => format!("\\[{tex}\\]"),
            Self::Env => tex.to_string(),
        }
    }
}

/// Authored reference style and label of a Markdown reference link.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LinkRef {
    Full(String),
    Collapsed(String),
    Shortcut(String),
}

impl LinkRef {
    pub fn label(&self) -> &str {
        match self {
            Self::Full(l) | Self::Collapsed(l) | Self::Shortcut(l) => l.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Inline {
    Text { text: String, marks: Marks },
    /// An inline formula: one unit for caret and selection (L6).
    Math { tex: String, delim: MathDelim },
    Code { text: String, marks: Marks },
    /// A link around inline content.
    Link {
        dest: String,
        title: String,
        ref_label: Option<LinkRef>,
        children: Vec<Inline>,
    },
    /// A paired inline HTML formatting mark (`<span style="color: …">`,
    /// `<mark>`, `<u>`, `<sub>`…).
    Html { mark: HtmlMark, children: Vec<Inline> },
    /// Inline HTML, an image, an autolink or anything else the prototype does
    /// not edit: kept verbatim and shown as source.
    Raw { source: String },
    SoftBreak,
    HardBreak,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ListItem {
    /// `Some(checked)` for a task item.
    pub task: Option<bool>,
    /// Backspace can delete the separator without deleting the checkbox.
    pub(crate) task_gap_removed: bool,
    pub blocks: Vec<Block>,
}

impl ListItem {
    pub fn new(task: Option<bool>, blocks: Vec<Block>) -> Self {
        Self { task, task_gap_removed: false, blocks }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Block {
    Paragraph(Vec<Inline>),
    Heading { level: u8, content: Vec<Inline> },
    /// `start` is `Some(n)` for an ordered list.
    /// `marker` is how its items are marked: `-`, `*` or `+` for a bullet
    /// list, `.` or `)` after the numbers of an ordered one (lists differing
    /// in it are two lists, as in CommonMark and the Electron editor).
    List { start: Option<u64>, marker: char, tight: bool, items: Vec<ListItem> },
    /// A `$$…$$` formula on lines of its own.
    MathDisplay { tex: String },
    /// A blockquote container holding inner blocks (up to `MAX_QUOTE_DEPTH`).
    Quote(Vec<Block>),
    /// A `<details>` fold (`details.rs`): `children[0]` is its summary
    /// line (a paragraph), the rest its blocks.
    Details { fold: crate::details::Fold, children: Vec<Block> },
    /// Side-by-side layout columns (`columns.rs`): `<div class="columns">`.
    Columns(Vec<ColumnBlock>),
    /// Anything the prototype does not edit (tables, code, HTML,
    /// front matter, rules, deep quotes): kept byte for byte and shown as source.
    Raw { id: TransientId, source: String, kind: RawKind, inner: RawInner },
}

/// One column in a `<div class="columns">` container (`columns.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnBlock {
    pub width: Option<String>,
    pub blocks: Vec<Block>,
}

impl ColumnBlock {
    pub fn width_share(&self) -> Option<f32> {
        self.width
            .as_deref()?
            .strip_suffix('%')?
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawKind {
    FrontMatter,
    Html,
    Code,
    Table,
    Quote,
    Rule,
    IndexRun,
    Other,
}

impl Inline {
    pub fn math(tex: impl Into<String>) -> Self {
        Self::Math { tex: tex.into(), delim: MathDelim::Dollar }
    }
}

impl Block {
    pub fn empty_paragraph() -> Block {
        Block::Paragraph(Vec::new())
    }

    pub fn raw(source: impl Into<String>, kind: RawKind) -> Block {
        Block::Raw { id: TransientId::new(), source: source.into(), kind, inner: RawInner::default() }
    }

    pub fn id(&self) -> Option<BlockId> {
        match self {
            Block::Raw { id, .. } => Some(id.0),
            Block::Details { fold, .. } => Some(fold.id),
            _ => None,
        }
    }

    pub fn refresh_ids(&mut self) {
        match self {
            Block::Raw { id, inner, .. } => {
                *id = TransientId::new();
                *inner = RawInner::default();
            }
            Block::Details { fold, children } => {
                fold.id = BlockId::new();
                for child in children {
                    child.refresh_ids();
                }
            }
            Block::Quote(children) => {
                for child in children {
                    child.refresh_ids();
                }
            }
            Block::List { items, .. } => {
                for item in items {
                    for child in &mut item.blocks {
                        child.refresh_ids();
                    }
                }
            }
            Block::Columns(cols) => {
                for col in cols {
                    for child in &mut col.blocks {
                        child.refresh_ids();
                    }
                }
            }
            Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. } => {}
        }
    }

    pub fn clone_fresh(&self) -> Block {
        let mut copy = self.clone();
        copy.refresh_ids();
        copy
    }

    /// The one entry for rewriting the source text of an existing `Block::Raw`.
    /// When `range` is `Some`, normalises editor line breaks and splices `range`;
    /// when `range` is `None`, diffs against the old source. Remaps `RawInner`
    /// when present, and returns the caret offset after the replacement.
    pub fn replace_raw_source(
        &mut self,
        range: Option<std::ops::Range<usize>>,
        replacement: &str,
    ) -> Option<usize> {
        let Block::Raw { kind, source, inner, .. } = self else {
            return None;
        };
        Some(crate::edit::replace_source(source, range, replacement, Some((*kind, inner))))
    }

    /// Replaces `self` with `next`, or writes `next`'s source through
    /// [`Self::replace_raw_source`] when both are `Block::Raw` of the same kind,
    /// so outer and inner `BlockId`s stay with the existing block.
    pub(crate) fn replace_raw_or_set(&mut self, next: Block) {
        if let Block::Raw { source: new_src, kind: nk, .. } = &next
            && matches!(self, Block::Raw { kind: ok, .. } if *ok == *nk)
        {
            self.replace_raw_source(None, new_src);
            return;
        }
        *self = next;
    }
}

/// Plain text of inline content, with formulas as their TeX between `$`.
pub fn plain(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for i in inlines {
        match i {
            Inline::Text { text, .. } | Inline::Code { text, .. } => out.push_str(text),
            Inline::Math { tex, .. } => {
                out.push('$');
                out.push_str(tex);
                out.push('$');
            }
            Inline::Link { children, .. } | Inline::Html { children, .. } => out.push_str(&plain(children)),
            Inline::Raw { source } => out.push_str(source),
            Inline::SoftBreak | Inline::HardBreak => out.push('\n'),
        }
    }
    out
}

/// Inline content as a plain label (Electron `plainTitle`): code text and bare
/// TeX kept, links as their text, images and HTML left out, `==` marks
/// dropped, whitespace collapsed.
pub fn label_text(inlines: &[Inline]) -> String {
    fn push(inlines: &[Inline], out: &mut String) {
        for i in inlines {
            match i {
                Inline::Text { text, .. } => out.push_str(&text.replace("==", "")),
                Inline::Code { text, .. } => out.push_str(text),
                Inline::Math { tex, .. } => out.push_str(tex.trim()),
                Inline::Link { children, .. } | Inline::Html { children, .. } => push(children, out),
                Inline::Raw { source } if !source.starts_with(['!', '<']) => out.push_str(source),
                Inline::Raw { .. } => {}
                Inline::SoftBreak | Inline::HardBreak => out.push(' '),
            }
        }
    }
    let mut out = String::new();
    push(inlines, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_normalised_html(out: &mut Vec<Inline>, mark: HtmlMark, mut children: Vec<Inline>) {
    normalise_inlines(&mut children);
    if children.is_empty() {
        return;
    }
    // Flatten same-mark nesting if constructed directly.
    let mut flattened = Vec::with_capacity(children.len());
    for c in children {
        match c {
            Inline::Html { mark: inner_m, children: inner_c } if inner_m == mark => {
                flattened.extend(inner_c);
            }
            other => flattened.push(other),
        }
    }
    if flattened.iter().any(|c| matches!(c, Inline::Link { .. })) {
        let mut buf = Vec::new();
        for c in flattened {
            match c {
                Inline::Link { dest, title, ref_label, children: lc } => {
                    if !buf.is_empty() {
                        push_normalised_html(out, mark.clone(), std::mem::take(&mut buf));
                    }
                    let mut wrapped = Vec::new();
                    push_normalised_html(&mut wrapped, mark.clone(), lc);
                    if !wrapped.is_empty() {
                        out.push(Inline::Link { dest, title, ref_label, children: wrapped });
                    }
                }
                other => buf.push(other),
            }
        }
        if !buf.is_empty() {
            push_normalised_html(out, mark, buf);
        }
        return;
    }
    match out.last_mut() {
        Some(Inline::Html { mark: prev_m, children: prev_c }) if *prev_m == mark => {
            prev_c.extend(flattened);
            normalise_inlines(prev_c);
        }
        _ => out.push(Inline::Html { mark, children: flattened }),
    }
}

/// Joins neighbouring text runs with the same marks, so two trees that read
/// the same compare equal however the text was cut while editing.
pub fn normalise_inlines(inlines: &mut Vec<Inline>) {
    let mut out: Vec<Inline> = Vec::with_capacity(inlines.len());
    for i in inlines.drain(..) {
        match (out.last_mut(), i) {
            (Some(Inline::Text { text: a, marks: ma }), Inline::Text { text: b, marks: mb }) if *ma == mb => a.push_str(&b),
            (_, Inline::Text { text, .. }) if text.is_empty() => {}
            (_, Inline::Link { dest, title, ref_label, mut children }) => {
                normalise_inlines(&mut children);
                if !children.is_empty() {
                    out.push(Inline::Link { dest, title, ref_label, children });
                }
            }
            (_, Inline::Html { mark, children }) => {
                push_normalised_html(&mut out, mark, children);
            }
            (_, other) => out.push(other),
        }
    }
    *inlines = out;
}
