//! Footnote references (`[^label]`), footnote definitions (`[^label]: ...`),
//! document-level numbering by order of first reference, and anchor/backlink
//! resolution (`markdown-it-footnote`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::doc::Document;
use crate::edit::{Step, TextPath};
use crate::model::{Block, Inline, RawKind};

/// Maximum nesting depth for inline footnotes (`^[a ^[b ...]]`). Deeper notes
/// stay literal source text in both window and export.
pub const MAX_INLINE_FOOTNOTE_DEPTH: usize = 16;

fn norm_ref_source(source: &str) -> Cow<'_, str> {
    if source.contains('\r') {
        Cow::Owned(source.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(source)
    }
}

/// Parses an inline footnote reference `[^label]` and returns `label`.
/// Rejects empty labels and labels containing whitespace, `[`, `]`, `^`, or newlines.
pub fn parse_footnote_ref(source: &str) -> Option<&str> {
    let inner = source.strip_prefix("[^")?.strip_suffix(']')?;
    if inner.is_empty()
        || inner
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '[' | ']' | '^' | '\r' | '\n'))
    {
        return None;
    }
    Some(inner)
}

/// Parses an inline footnote `^[body]` and returns `body`.
pub fn parse_inline_footnote(source: &str) -> Option<&str> {
    if !source.starts_with("^[") || source.len() < 4 || !source.ends_with(']') {
        return None;
    }
    let close = crate::mathdelim::scan_inline_footnote_end(source, 2, source.len())?;
    (close + 1 == source.len()).then(|| &source[2..close])
}

/// Whether `source` is either a named `[^label]` or inline `^[body]` footnote.
pub fn is_any_footnote_ref(source: &str) -> bool {
    parse_footnote_ref(source).is_some() || parse_inline_footnote(source).is_some()
}

pub(crate) fn split_def_header(source: &str) -> Option<(&str, &str)> {
    let lead_spaces = source.bytes().take(4).take_while(|&b| b == b' ').count();
    if lead_spaces > 3 {
        return None;
    }
    let after_indent = &source[lead_spaces..];
    let after_open = after_indent.strip_prefix("[^")?;
    let close = after_open.find("]:")?;
    let label = &after_open[..close];
    if label.is_empty()
        || label
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '[' | ']' | '^' | '\r' | '\n'))
    {
        return None;
    }
    let rest = &after_open[close + 2..];
    Some((label, rest))
}

/// Fast check for whether a raw block source is a footnote definition (`[^label]: ...`)
/// or a standalone link reference definition (`[id]: url ...`).
pub fn is_footnote_def_source(source: &str) -> bool {
    split_def_header(source).is_some() || crate::refdefs::is_link_ref_def_source(source)
}

fn strip_def_continuation(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut col = 0usize;
    while i < bytes.len() && col < 4 {
        match bytes[i] {
            b' ' => {
                col += 1;
                i += 1;
            }
            b'\t' => {
                // Tab advances to the next 4-column stop, matching markdown-it-footnote.
                i += 1;
                break;
            }
            _ => break,
        }
    }
    &line[i..]
}

/// The columns of blank `line` begins with; a tab ends at the next fourth.
fn blank_columns(line: &str) -> usize {
    let mut col = 0;
    for b in line.bytes() {
        match b {
            b' ' => col += 1,
            b'\t' => col = (col / 4 + 1) * 4,
            _ => break,
        }
    }
    col
}

/// `source` with the lines after its first blank line (from its second line
/// on with `whole`) inside the definition: one that is not gets four spaces,
/// and with it the deeper lines of the code or list it begins. Another
/// definition in the same source starts over.
fn indent_def_lines(source: &str, whole: bool) -> String {
    let mut inside = whole;
    let mut after_blank = false;
    let mut list = false;
    // Its character, length and column, and whether its lines are moved.
    let mut fence: Option<(u8, usize, usize, bool)> = None;
    let mut out = String::with_capacity(source.len() + 32);
    for (i, line) in source.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.trim().is_empty() {
            inside = true;
            after_blank = true;
            out.push_str(line);
            continue;
        }
        let was_blank = std::mem::take(&mut after_blank);
        let col = blank_columns(line);
        let outside = col < 4;
        let text = line.trim_start();
        let moved = if let Some((ch, len, at, moved)) = fence {
            if col < at + 4 && crate::preview_scan::is_closing_fence(text, ch, len) {
                fence = None;
            }
            moved || (inside && outside)
        } else if let Some((_, rest)) = split_def_header(line) {
            inside = whole;
            list = false;
            fence = crate::preview_scan::fence_marker(rest.trim_start()).map(|(ch, len)| (ch, len, 4, whole));
            false
        } else {
            let marker = crate::mathdelim::strip_list_marker_prefix(text);
            if outside && marker.is_some() {
                list = true;
            } else if was_blank && (col == 0 || !outside) {
                list = false;
            }
            let moved = inside && (outside || list);
            if list || col < 8 {
                fence = crate::preview_scan::fence_marker(&text[marker.unwrap_or(0)..]).map(|(ch, len)| (ch, len, col, moved));
            }
            moved
        };
        if moved {
            out.push_str("    ");
        }
        out.push_str(line);
    }
    out
}

/// The definition `source` with the lines typed at the margin indented, so
/// that the file reads all of it back as the definition; `None` when it does
/// as it is. Only when a line right below the text would end it (a list, a
/// code fence) are the lines before the first blank one indented as well.
pub(crate) fn indented_def(source: &str) -> Option<String> {
    split_def_header(source)?;
    let mut out = indent_def_lines(source, false);
    let ends_early = crate::read::parse_blocks(&out).iter().any(|b| {
        !matches!(b, Block::Raw { kind: RawKind::Other, source, .. } if split_def_header(source).is_some())
    });
    if ends_early {
        out = indent_def_lines(source, true);
    }
    (out != source).then_some(out)
}

/// One line of a definition: `len` bytes of text at `from` in what stands
/// behind the label, and at `at` in the Markdown read from it.
struct DefLine {
    from: usize,
    at: usize,
    len: usize,
}

/// The Markdown inside a definition, `rest` being all of it behind its label,
/// line for line: each line ends as the line of `rest` does.
fn def_inner_lines(rest: &str) -> (String, Vec<DefLine>) {
    let mut inner = String::with_capacity(rest.len());
    let mut lines = Vec::new();
    let mut from = 0;
    for (i, whole) in rest.split('\n').enumerate() {
        let line = whole.trim_end_matches('\r');
        let text = if i == 0 {
            line.trim_start_matches([' ', '\t'])
        } else if line.trim().is_empty() {
            // Blank lines stay inside a definition of several paragraphs.
            ""
        } else {
            strip_def_continuation(line)
        };
        if i > 0 {
            inner.push('\n');
        }
        lines.push(DefLine { from: from + line.len() - text.len(), at: inner.len(), len: text.len() });
        inner.push_str(text);
        from += whole.len() + 1;
    }
    (inner, lines)
}

pub(crate) fn def_inner(rest: &str) -> String {
    def_inner_lines(rest).0
}

/// The body of a definition: its Markdown without the empty ends.
pub(crate) fn def_body(inner: &str) -> &str {
    inner
        .trim_end_matches([' ', '\t', '\r', '\n'])
        .trim_start_matches(['\r', '\n'])
}

/// The body of the footnote definition `source`, and where the text of the
/// byte `range` of `source` stands in it; `None` when no text of the body is
/// in the range.
pub fn def_source_to_body_range(
    source: &str,
    range: std::ops::Range<usize>,
) -> Option<(String, std::ops::Range<usize>)> {
    let (_, rest) = split_def_header(source)?;
    let label_len = source.len() - rest.len();
    let (inner, lines) = def_inner_lines(rest);
    let body = def_body(&inner);
    let lead = inner.len() - inner.trim_start_matches(['\r', '\n']).len();
    let mut found: Option<std::ops::Range<usize>> = None;
    for line in &lines {
        let start = range.start.max(label_len + line.from) - label_len;
        let end = range.end.min(label_len + line.from + line.len).saturating_sub(label_len);
        if start < end {
            let end = line.at + end - line.from;
            found = Some(found.map_or(line.at + start - line.from, |f| f.start)..end);
        }
    }
    let found = found?;
    let (start, end) = (found.start - lead, (found.end - lead).min(body.len()));
    (start < end).then(|| (body.to_owned(), start..end))
}

fn parse_footnote_def_with_body(source: &str) -> Option<(String, Vec<Block>, String)> {
    let (label, rest) = split_def_header(source)?;
    let inner = def_inner(rest);
    let trimmed = def_body(&inner);
    let blocks = if trimmed.trim().is_empty() {
        Vec::new()
    } else {
        crate::read::parse_blocks(trimmed)
    };
    Some((label.to_string(), blocks, trimmed.to_string()))
}

/// Parses a footnote definition block `[^label]: ...` into `(label, body_blocks)`.
pub fn parse_footnote_def(source: &str) -> Option<(String, Vec<Block>)> {
    parse_footnote_def_with_body(source).map(|(label, blocks, _)| (label, blocks))
}

/// Where a footnote reference stands when asking `FootnoteIndex` for its
/// number and back-reference id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RefPlace {
    /// A text block (or table cell or fold summary) in the note's main body.
    Body(TextPath),
    /// Inside the body of footnote `owner` (`1`-based), at `path` within that
    /// footnote's parsed `blocks`.
    InFootnote { owner: usize, path: TextPath },
}

impl RefPlace {
    pub fn at(owner: Option<usize>, path: TextPath) -> Self {
        match owner {
            Some(owner) => Self::InFootnote { owner, path },
            None => Self::Body(path),
        }
    }
}

/// Resolved number (`1`-based) and back-reference HTML id for one footnote reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FootnoteRef {
    pub num: usize,
    pub backref_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RefRecord {
    source: String,
    num: usize,
    backref_id: String,
}

/// One referenced footnote in document reference order (`1`-based `num`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FootnoteEntry {
    pub num: usize,
    pub label: String,
    pub def_path: TextPath,
    pub blocks: Vec<Block>,
    /// Text block paths containing references to this footnote, in document order.
    pub refs: Vec<TextPath>,
}

/// Document-wide footnote index built from `Document::blocks`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FootnoteIndex {
    pub entries: Vec<FootnoteEntry>,
    by_label: HashMap<String, usize>,
    top_def_blocks: HashSet<usize>,
    def_paths: HashSet<TextPath>,
    ref_blocks: HashSet<usize>,
    block_count: usize,
    refs_at: HashMap<RefPlace, Vec<RefRecord>>,
    fn_ref_owners: HashSet<usize>,
    inline_bodies: Vec<Option<String>>,
    def_bodies: Vec<Option<String>>,
    defined_labels: HashSet<String>,
    hash: u64,
}

fn has_inline_fn_in_inlines(inlines: &[Inline]) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Raw { source } => parse_inline_footnote(source).is_some(),
        Inline::Link { children, .. } | Inline::Html { children, .. } => {
            has_inline_fn_in_inlines(children)
        }
        _ => false,
    })
}

fn has_any_fn_ref_in_inlines(inlines: &[Inline]) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Raw { source } => is_any_footnote_ref(source),
        Inline::Link { children, .. } | Inline::Html { children, .. } => {
            has_any_fn_ref_in_inlines(children)
        }
        _ => false,
    })
}

fn block_affects_footnotes(block: &Block) -> bool {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            has_any_fn_ref_in_inlines(inlines)
        }
        Block::List { items, .. } => {
            items.iter().any(|it| it.blocks.iter().any(block_affects_footnotes))
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            children.iter().any(block_affects_footnotes)
        }
        Block::Columns(cols) => cols.iter().any(|c| c.blocks.iter().any(block_affects_footnotes)),
        Block::Raw {
            kind: RawKind::Other,
            source,
            ..
        } => is_footnote_def_source(source),
        Block::Raw {
            kind: RawKind::Table | RawKind::Quote | RawKind::Html,
            source,
            ..
        } => source.contains("[^") || source.contains("^["),
        _ => false,
    }
}

fn has_inline_fn_in_block(block: &Block) -> bool {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            has_inline_fn_in_inlines(inlines)
        }
        Block::List { items, .. } => {
            items.iter().any(|it| it.blocks.iter().any(has_inline_fn_in_block))
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            children.iter().any(has_inline_fn_in_block)
        }
        Block::Columns(cols) => cols.iter().any(|c| c.blocks.iter().any(has_inline_fn_in_block)),
        Block::Raw {
            kind: RawKind::Table | RawKind::Quote | RawKind::Html,
            source,
            ..
        } => source.contains("^["),
        _ => false,
    }
}

fn collect_defs_in_html_blocks(
    blocks: &[crate::rawview::HtmlBlock],
    path: &TextPath,
    quote_depth: usize,
    top_def_blocks: &mut HashSet<usize>,
    def_paths: &mut HashSet<TextPath>,
    nested_def_blocks: &mut HashSet<usize>,
    defs: &mut HashMap<String, (TextPath, Vec<Block>, String)>,
    parsed_raws: &mut HashMap<TextPath, crate::rawview::RawView>,
) {
    use crate::rawview::HtmlBlock;
    for (i, hb) in blocks.iter().enumerate() {
        let mut hp = path.clone();
        hp.steps.push(Step::Quote(i));
        match hb {
            HtmlBlock::Aligned { blocks, .. } => {
                collect_defs_in_html_blocks(blocks, &hp, quote_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
            }
            HtmlBlock::Details { body, .. } => {
                hp.steps.push(Step::Details(1));
                collect_defs_in_html_blocks(body, &hp, quote_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
            }
            HtmlBlock::Blocks(inner) => {
                for (j, child) in inner.iter().enumerate() {
                    let mut cp = hp.clone();
                    cp.steps.push(Step::Quote(j));
                    collect_defs_in_block(child, &cp, quote_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                }
            }
            HtmlBlock::Flow(_) | HtmlBlock::CommentOnly => {}
        }
    }
}

fn collect_defs_in_block(
    block: &Block,
    path: &TextPath,
    quote_depth: usize,
    top_def_blocks: &mut HashSet<usize>,
    def_paths: &mut HashSet<TextPath>,
    nested_def_blocks: &mut HashSet<usize>,
    defs: &mut HashMap<String, (TextPath, Vec<Block>, String)>,
    parsed_raws: &mut HashMap<TextPath, crate::rawview::RawView>,
) {
    let is_top_level = path.steps.is_empty();
    match block {
        Block::Raw { kind: RawKind::Other, source, .. } => {
            if let Some((label, blocks, body)) = parse_footnote_def_with_body(source) {
                def_paths.insert(path.clone());
                if is_top_level {
                    top_def_blocks.insert(path.block);
                } else {
                    nested_def_blocks.insert(path.block);
                }
                defs.entry(label).or_insert((path.clone(), blocks, body));
            } else if is_top_level && crate::refdefs::is_link_ref_def_source(source) {
                top_def_blocks.insert(path.block);
                def_paths.insert(path.clone());
            }
        }
        Block::Quote(children) => {
            for (i, child) in children.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Quote(i));
                collect_defs_in_block(child, &cp, quote_depth + 1, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
            }
        }
        Block::Details { children, .. } => {
            for (i, child) in children.iter().enumerate() {
                let mut cp = path.clone();
                cp.steps.push(Step::Details(i));
                collect_defs_in_block(child, &cp, quote_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
            }
        }
        Block::List { items, .. } => {
            for (i, item) in items.iter().enumerate() {
                for (c, child) in item.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::List(i, c));
                    collect_defs_in_block(child, &cp, quote_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                }
            }
        }
        Block::Columns(cols) => {
            for (c, col) in cols.iter().enumerate() {
                for (i, child) in col.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Column(c, i));
                    collect_defs_in_block(child, &cp, 0, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                }
            }
        }
        Block::Raw { kind: RawKind::Quote, source, .. } if source.contains("[^") => {
            let Some(next_depth) = crate::rawview::raw_depth(RawKind::Quote, quote_depth) else {
                return;
            };
            let view = crate::rawview::parse(RawKind::Quote, source);
            if let crate::rawview::RawView::Quote(blocks) = &view {
                for (i, child) in blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Quote(i));
                    collect_defs_in_block(child, &cp, next_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                }
            }
            parsed_raws.insert(path.clone(), view);
        }
        Block::Raw { kind: RawKind::Html, source, .. } if source.contains("[^") => {
            let Some(next_depth) = crate::rawview::raw_depth(RawKind::Html, quote_depth) else {
                return;
            };
            let view = crate::rawview::parse(RawKind::Html, source);
            match &view {
                crate::rawview::RawView::Columns(cols) => {
                    for (c, (_, blocks)) in cols.iter().enumerate() {
                        for (i, child) in blocks.iter().enumerate() {
                            let mut cp = path.clone();
                            cp.steps.push(Step::Column(c, i));
                            collect_defs_in_block(child, &cp, 0, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                        }
                    }
                }
                crate::rawview::RawView::Html(hblocks) => {
                    collect_defs_in_html_blocks(hblocks, path, next_depth, top_def_blocks, def_paths, nested_def_blocks, defs, parsed_raws);
                }
                _ => {}
            }
            parsed_raws.insert(path.clone(), view);
        }
        _ => {}
    }
}

struct CollectCtx<'a> {
    defs: &'a HashMap<String, (TextPath, Vec<Block>, String)>,
    ref_target: Option<&'a TextPath>,
    place_owner: Option<usize>,
    inline_depth: usize,
    entry_depths: &'a mut Vec<usize>,
    parsed_raws: &'a mut HashMap<TextPath, crate::rawview::RawView>,
}

#[cfg(test)]
thread_local! {
    static BUILD_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_build_count() {
    BUILD_COUNT.set(0);
}

#[cfg(test)]
pub(crate) fn build_count() -> usize {
    BUILD_COUNT.get()
}

impl FootnoteIndex {
    pub fn build(doc: &Document) -> Self {
        #[cfg(test)]
        BUILD_COUNT.set(BUILD_COUNT.get() + 1);
        let mut has_any_inline = false;
        let mut may_affect = false;
        for e in &doc.blocks {
            if !may_affect && block_affects_footnotes(&e.block) {
                may_affect = true;
            }
            if !has_any_inline && has_inline_fn_in_block(&e.block) {
                has_any_inline = true;
            }
            if may_affect && has_any_inline {
                break;
            }
        }
        if !may_affect {
            return Self {
                block_count: doc.blocks.len(),
                ..Self::default()
            };
        }

        let mut top_def_blocks = HashSet::new();
        let mut def_paths = HashSet::new();
        let mut nested_def_blocks = HashSet::new();
        let mut defs: HashMap<String, (TextPath, Vec<Block>, String)> = HashMap::new();
        let mut parsed_raws: HashMap<TextPath, crate::rawview::RawView> = HashMap::new();
        crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            for (ix, entry) in doc.blocks.iter().enumerate() {
                collect_defs_in_block(
                    &entry.block,
                    &TextPath::top(ix),
                    0,
                    &mut top_def_blocks,
                    &mut def_paths,
                    &mut nested_def_blocks,
                    &mut defs,
                    &mut parsed_raws,
                );
            }
        });
        if defs.is_empty() && !has_any_inline {
            return Self {
                top_def_blocks,
                def_paths,
                ref_blocks: nested_def_blocks,
                block_count: doc.blocks.len(),
                ..Self::default()
            };
        }

        let defined_labels: HashSet<String> = defs.keys().cloned().collect();
        let mut out = Self {
            entries: Vec::new(),
            by_label: HashMap::new(),
            top_def_blocks,
            def_paths,
            ref_blocks: nested_def_blocks,
            block_count: doc.blocks.len(),
            refs_at: HashMap::new(),
            fn_ref_owners: HashSet::new(),
            inline_bodies: Vec::new(),
            def_bodies: Vec::new(),
            defined_labels,
            hash: 0,
        };
        let mut entry_depths: Vec<usize> = Vec::new();
        crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            let mut ctx = CollectCtx {
                defs: &defs,
                ref_target: None,
                place_owner: None,
                inline_depth: 0,
                entry_depths: &mut entry_depths,
                parsed_raws: &mut parsed_raws,
            };
            for (ix, entry) in doc.blocks.iter().enumerate() {
                if out.top_def_blocks.contains(&ix) {
                    continue;
                }
                out.collect_block(&entry.block, &TextPath::top(ix), 0, &mut ctx);
            }
            // Also index footnote references (and inline footnotes) nested inside
            // referenced footnote bodies. Loop terminates because `by_label` deduplicates
            // named references and inline footnotes stop at `MAX_INLINE_FOOTNOTE_DEPTH`.
            let mut i = 0usize;
            while i < out.entries.len() {
                let blocks = out.entries[i].blocks.clone();
                let owner = out.entries[i].num;
                let def_top = TextPath::top(out.entries[i].def_path.block);
                let depth = entry_depths[i];
                let mut inner_raws = HashMap::new();
                let mut fn_ctx = CollectCtx {
                    defs: &defs,
                    ref_target: Some(&def_top),
                    place_owner: Some(owner),
                    inline_depth: depth,
                    entry_depths: &mut entry_depths,
                    parsed_raws: &mut inner_raws,
                };
                for (b_ix, b) in blocks.iter().enumerate() {
                    out.collect_block(b, &TextPath::top(b_ix), 0, &mut fn_ctx);
                }
                i += 1;
            }
        });
        out.recompute_hash();
        out
    }

    fn recompute_hash(&mut self) {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.entries.len().hash(&mut h);
        for e in &self.entries {
            e.num.hash(&mut h);
            e.label.hash(&mut h);
            e.def_path.hash(&mut h);
            e.refs.len().hash(&mut h);
        }
        self.hash = h.finish();
    }

    pub fn index_hash(&self) -> u64 {
        self.hash
    }

    /// Whether an edit confined to top-level blocks `lo..hi` without changing the
    /// block count leaves the footnote index identical.
    pub fn edit_spares_index(&self, doc: &Document, lo: usize, hi: usize) -> bool {
        self.block_count == doc.blocks.len()
            && lo < hi
            && hi <= doc.blocks.len()
            && (lo..hi).all(|i| {
                !self.top_def_blocks.contains(&i)
                    && !self.ref_blocks.contains(&i)
                    && !block_affects_footnotes(&doc.blocks[i].block)
            })
    }

    /// Updates stored block indices after an edit replacing `lo..old_hi` with
    /// `lo..new_hi` when neither removed nor inserted blocks touch footnotes.
    pub fn shift_after_edit(&mut self, doc: &Document, lo: usize, old_hi: usize, new_hi: usize) -> bool {
        let old_len = self.block_count;
        let new_len = doc.blocks.len();
        if lo > old_hi
            || old_hi > old_len
            || lo > new_hi
            || new_hi > new_len
            || old_len - (old_hi - lo) + (new_hi - lo) != new_len
        {
            return false;
        }
        if (lo..old_hi).any(|i| self.top_def_blocks.contains(&i) || self.ref_blocks.contains(&i))
            || (lo..new_hi).any(|i| block_affects_footnotes(&doc.blocks[i].block))
        {
            return false;
        }
        self.block_count = new_len;
        if old_hi == new_hi
            || (self.entries.is_empty()
                && self.top_def_blocks.is_empty()
                && self.def_paths.is_empty()
                && self.ref_blocks.is_empty()
                && self.refs_at.is_empty())
        {
            return true;
        }
        let delta = new_hi as isize - old_hi as isize;
        let shift = |b: usize| -> usize {
            if b >= old_hi { (b as isize + delta) as usize } else { b }
        };
        self.top_def_blocks = self.top_def_blocks.iter().map(|&b| shift(b)).collect();
        self.def_paths = self
            .def_paths
            .iter()
            .map(|p| TextPath { block: shift(p.block), ..p.clone() })
            .collect();
        self.ref_blocks = self.ref_blocks.iter().map(|&b| shift(b)).collect();
        for entry in &mut self.entries {
            entry.def_path.block = shift(entry.def_path.block);
            for path in &mut entry.refs {
                path.block = shift(path.block);
            }
        }
        let mut next_refs = HashMap::with_capacity(self.refs_at.len());
        for (place, records) in self.refs_at.drain() {
            let next_place = match place {
                RefPlace::Body(mut p) => {
                    p.block = shift(p.block);
                    RefPlace::Body(p)
                }
                other => other,
            };
            next_refs.insert(next_place, records);
        }
        self.refs_at = next_refs;
        self.recompute_hash();
        true
    }

    fn record_ref(&mut self, source: &str, label: &str, place_path: &TextPath, ctx: &mut CollectCtx<'_>) {
        let target = ctx.ref_target.unwrap_or(place_path);
        let (num, occ) = if let Some(&idx) = self.by_label.get(label) {
            let occ = self.entries[idx].refs.len();
            self.entries[idx].refs.push(target.clone());
            (idx + 1, occ)
        } else {
            let Some((def_path, blocks, body)) = ctx.defs.get(label) else {
                return;
            };
            let idx = self.entries.len();
            self.by_label.insert(label.to_string(), idx);
            self.entries.push(FootnoteEntry {
                num: idx + 1,
                label: label.to_string(),
                def_path: def_path.clone(),
                blocks: blocks.clone(),
                refs: vec![target.clone()],
            });
            self.inline_bodies.push(None);
            self.def_bodies.push(Some(body.clone()));
            ctx.entry_depths.push(0);
            (idx + 1, 0)
        };
        let place = RefPlace::at(ctx.place_owner, place_path.clone());
        if let Some(owner) = ctx.place_owner {
            self.fn_ref_owners.insert(owner);
        }
        self.refs_at.entry(place).or_default().push(RefRecord {
            source: norm_ref_source(source).into_owned(),
            num,
            backref_id: Self::backref_id(num, occ),
        });
    }

    fn record_inline(&mut self, source: &str, body: &str, place_path: &TextPath, ctx: &mut CollectCtx<'_>) {
        let idx = self.entries.len();
        let num = idx + 1;
        let target = ctx.ref_target.unwrap_or(place_path);
        let blocks = if body.trim().is_empty() {
            Vec::new()
        } else {
            crate::read::parse_blocks(body.trim())
        };
        self.entries.push(FootnoteEntry {
            num,
            label: format!("^{num}"),
            def_path: target.clone(),
            blocks,
            refs: vec![target.clone()],
        });
        self.inline_bodies.push(Some(body.to_string()));
        self.def_bodies.push(None);
        ctx.entry_depths.push(ctx.inline_depth + 1);
        let key = norm_ref_source(source).into_owned();
        let place = RefPlace::at(ctx.place_owner, place_path.clone());
        if let Some(owner) = ctx.place_owner {
            self.fn_ref_owners.insert(owner);
        }
        self.refs_at.entry(place).or_default().push(RefRecord {
            source: key,
            num,
            backref_id: Self::backref_id(num, 0),
        });
    }

    fn collect_inlines(&mut self, inlines: &[Inline], path: &TextPath, ctx: &mut CollectCtx<'_>) {
        for inline in inlines {
            match inline {
                Inline::Raw { source } => {
                    if let Some(label) = parse_footnote_ref(source) {
                        if ctx.place_owner.is_none() {
                            self.ref_blocks.insert(path.block);
                        }
                        self.record_ref(source, label, path, ctx);
                    } else if let Some(body) = parse_inline_footnote(source) {
                        if ctx.place_owner.is_none() {
                            self.ref_blocks.insert(path.block);
                        }
                        if ctx.inline_depth < MAX_INLINE_FOOTNOTE_DEPTH {
                            self.record_inline(source, body, path, ctx);
                        }
                    }
                }
                Inline::Link { children, .. } | Inline::Html { children, .. } => {
                    self.collect_inlines(children, path, ctx);
                }
                _ => {}
            }
        }
    }

    fn collect_html_blocks(
        &mut self,
        blocks: &[crate::rawview::HtmlBlock],
        path: &TextPath,
        quote_depth: usize,
        ctx: &mut CollectCtx<'_>,
    ) {
        use crate::rawview::HtmlBlock;
        for (i, hb) in blocks.iter().enumerate() {
            let mut hp = path.clone();
            hp.steps.push(Step::Quote(i));
            match hb {
                HtmlBlock::Aligned { blocks, .. } => self.collect_html_blocks(blocks, &hp, quote_depth, ctx),
                HtmlBlock::Details { summary_inlines, body, .. } => {
                    if let Some(inlines) = summary_inlines {
                        let mut sp = hp.clone();
                        sp.steps.push(Step::Details(0));
                        self.collect_inlines(inlines, &sp, ctx);
                    }
                    let mut bp = hp;
                    bp.steps.push(Step::Details(1));
                    self.collect_html_blocks(body, &bp, quote_depth, ctx);
                }
                HtmlBlock::Blocks(inner) => {
                    for (j, child) in inner.iter().enumerate() {
                        let mut cp = hp.clone();
                        cp.steps.push(Step::Quote(j));
                        self.collect_block(child, &cp, quote_depth, ctx);
                    }
                }
                HtmlBlock::Flow(_) | HtmlBlock::CommentOnly => {}
            }
        }
    }

    fn collect_block(&mut self, block: &Block, path: &TextPath, quote_depth: usize, ctx: &mut CollectCtx<'_>) {
        match block {
            Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
                self.collect_inlines(inlines, path, ctx);
            }
            Block::Quote(children) => {
                for (i, child) in children.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(Step::Quote(i));
                    self.collect_block(child, &p, quote_depth + 1, ctx);
                }
            }
            Block::Details { children, .. } => {
                for (i, child) in children.iter().enumerate() {
                    let mut p = path.clone();
                    p.steps.push(Step::Details(i));
                    self.collect_block(child, &p, quote_depth, ctx);
                }
            }
            Block::Columns(cols) => {
                for (c, col) in cols.iter().enumerate() {
                    for (i, child) in col.blocks.iter().enumerate() {
                        let mut p = path.clone();
                        p.steps.push(Step::Column(c, i));
                        self.collect_block(child, &p, 0, ctx);
                    }
                }
            }
            Block::List { items, .. } => {
                for (i, item) in items.iter().enumerate() {
                    for (c, child) in item.blocks.iter().enumerate() {
                        let mut p = path.clone();
                        p.steps.push(Step::List(i, c));
                        self.collect_block(child, &p, quote_depth, ctx);
                    }
                }
            }
            Block::Raw {
                kind: RawKind::Table,
                source,
                ..
            } => {
                if source.contains("[^") || source.contains("^[") {
                    if ctx.place_owner.is_none() {
                        self.ref_blocks.insert(path.block);
                    }
                    if let crate::rawview::RawView::Table(tbl) =
                        crate::rawview::parse(RawKind::Table, source)
                    {
                        for (c, cell) in tbl.header.iter().enumerate() {
                            let mut cp = path.clone();
                            cp.cell = Some((0, c));
                            self.collect_inlines(cell, &cp, ctx);
                        }
                        for (r, row) in tbl.rows.iter().enumerate() {
                            for (c, cell) in row.iter().enumerate() {
                                let mut cp = path.clone();
                                cp.cell = Some((r + 1, c));
                                self.collect_inlines(cell, &cp, ctx);
                            }
                        }
                    }
                }
            }
            Block::Raw {
                kind: RawKind::Quote,
                source,
                ..
            } => {
                if (source.contains("[^") || source.contains("^["))
                    && let Some(next_depth) = crate::rawview::raw_depth(RawKind::Quote, quote_depth)
                {
                    if ctx.place_owner.is_none() {
                        self.ref_blocks.insert(path.block);
                    }
                    let view = ctx
                        .parsed_raws
                        .remove(path)
                        .unwrap_or_else(|| crate::rawview::parse(RawKind::Quote, source));
                    if let crate::rawview::RawView::Quote(blocks) = view {
                        for (i, child) in blocks.iter().enumerate() {
                            let mut p = path.clone();
                            p.steps.push(Step::Quote(i));
                            self.collect_block(child, &p, next_depth, ctx);
                        }
                    }
                }
            }
            Block::Raw {
                kind: RawKind::Html,
                source,
                ..
            } => {
                if (source.contains("[^") || source.contains("^["))
                    && let Some(next_depth) = crate::rawview::raw_depth(RawKind::Html, quote_depth)
                {
                    if ctx.place_owner.is_none() {
                        self.ref_blocks.insert(path.block);
                    }
                    let view = ctx
                        .parsed_raws
                        .remove(path)
                        .unwrap_or_else(|| crate::rawview::parse(RawKind::Html, source));
                    match view {
                        crate::rawview::RawView::Columns(cols) => {
                            for (c, (_, blocks)) in cols.iter().enumerate() {
                                for (i, child) in blocks.iter().enumerate() {
                                    let mut p = path.clone();
                                    p.steps.push(Step::Column(c, i));
                                    self.collect_block(child, &p, 0, ctx);
                                }
                            }
                        }
                        crate::rawview::RawView::Html(hblocks) => {
                            self.collect_html_blocks(&hblocks, path, next_depth, ctx);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_def_block(&self, block_ix: usize) -> bool {
        self.top_def_blocks.contains(&block_ix)
    }

    pub fn is_def_path(&self, path: &TextPath) -> bool {
        self.def_paths.contains(path)
    }

    pub fn block_has_refs(&self, block_ix: usize) -> bool {
        self.ref_blocks.contains(&block_ix)
    }

    pub fn owner_has_refs(&self, owner: usize) -> bool {
        self.fn_ref_owners.contains(&owner)
    }

    pub fn has_anchor(&self, anchor: &str) -> bool {
        match parse_footnote_anchor(anchor) {
            Some(FootnoteAnchor::Note { num }) => self.entry_by_num(num).is_some(),
            Some(FootnoteAnchor::Ref { num, occ }) => {
                self.entry_by_num(num).and_then(|e| e.refs.get(occ)).is_some()
            }
            None => false,
        }
    }

    pub fn is_inline(&self, num: usize) -> bool {
        self.inline_body(num).is_some()
    }

    pub fn number_for(&self, label: &str) -> Option<usize> {
        self.by_label.get(label).map(|&idx| idx + 1)
    }

    /// Strict lookup of the `occ`-th (`0`-based) reference matching `source`
    /// at `place`. Never falls back across paths.
    pub fn ref_at(&self, place: &RefPlace, source: &str, occ: usize) -> Option<FootnoteRef> {
        let records = self.refs_at.get(place)?;
        let key = norm_ref_source(source);
        let find = |needle: &str| {
            records
                .iter()
                .filter(|r| r.source == needle)
                .nth(occ)
                .map(|r| FootnoteRef {
                    num: r.num,
                    backref_id: r.backref_id.clone(),
                })
        };
        if let Some(found) = find(key.as_ref()) {
            return Some(found);
        }
        let in_cell = match place {
            RefPlace::Body(p) | RefPlace::InFootnote { path: p, .. } => p.cell.is_some(),
        };
        if in_cell && key.contains("\\|") {
            let unescaped = key.replace("\\|", "|");
            return find(&unescaped);
        }
        None
    }

    pub fn entry_by_num(&self, num: usize) -> Option<&FootnoteEntry> {
        num.checked_sub(1).and_then(|idx| self.entries.get(idx))
    }

    /// The footnote whose definition (`[^label]: ...`) sits at full `path`:
    /// that definition is not shown where it is written, but at the end of the note.
    pub fn entry_by_def_path(&self, path: &TextPath) -> Option<&FootnoteEntry> {
        self.entries
            .iter()
            .find(|e| !e.label.starts_with('^') && e.def_path == *path)
    }

    /// Resolves `"fn1"` or `"fn2"` to its `FootnoteEntry`.
    pub fn entry_by_anchor(&self, anchor: &str) -> Option<&FootnoteEntry> {
        match parse_footnote_anchor(anchor) {
            Some(FootnoteAnchor::Note { num }) => self.entry_by_num(num),
            _ => None,
        }
    }

    /// Resolves `"fnref1"` or `"fnref1:1"` back to the referencing `TextPath`.
    pub fn ref_target_by_anchor(&self, anchor: &str) -> Option<&TextPath> {
        match parse_footnote_anchor(anchor) {
            Some(FootnoteAnchor::Ref { num, occ }) => self.entry_by_num(num)?.refs.get(occ),
            _ => None,
        }
    }

    /// The HTML element id for footnote `num` (`1`-based).
    pub fn note_id(num: usize) -> String {
        format!("fn{num}")
    }

    /// The HTML element id for occurrence `occ` (`0`-based) of footnote `num`.
    pub fn backref_id(num: usize, occ: usize) -> String {
        if occ == 0 {
            format!("fnref{num}")
        } else {
            format!("fnref{num}:{occ}")
        }
    }

    /// Every back-reference id for footnote `num` in reference order.
    pub fn backref_ids(&self, num: usize) -> Vec<String> {
        let Some(entry) = self.entry_by_num(num) else {
            return Vec::new();
        };
        (0..entry.refs.len()).map(|occ| Self::backref_id(num, occ)).collect()
    }

    /// Raw body source of inline footnote `num`, if `num` is an inline footnote.
    pub fn inline_body(&self, num: usize) -> Option<&str> {
        num.checked_sub(1).and_then(|i| self.inline_bodies.get(i)).and_then(Option::as_deref)
    }

    /// Raw Markdown body of named footnote `num`, if `num` is a named footnote.
    pub fn def_body(&self, num: usize) -> Option<&str> {
        num.checked_sub(1).and_then(|i| self.def_bodies.get(i)).and_then(Option::as_deref)
    }

    /// All footnote labels defined anywhere in the document (referenced or not).
    pub fn defined_labels(&self) -> &HashSet<String> {
        &self.defined_labels
    }
}

/// Parsed form of a footnote (`fn{N}`) or back-reference (`fnref{N}` / `fnref{N}:{occ}`) anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FootnoteAnchor {
    Note { num: usize },
    Ref { num: usize, occ: usize },
}

/// Parses `anchor` as a footnote (`fn{N}`) or back-reference (`fnref{N}` /
/// `fnref{N}:{occ}`) anchor. Shared by `FootnoteIndex` and the link index.
pub fn parse_footnote_anchor(anchor: &str) -> Option<FootnoteAnchor> {
    if let Some(rest) = anchor.strip_prefix("fnref") {
        let (num_str, occ) = match rest.split_once(':') {
            Some((n, k)) => (n, k.parse::<usize>().ok()?),
            None => (rest, 0),
        };
        let num: usize = num_str.parse().ok()?;
        return (num >= 1).then_some(FootnoteAnchor::Ref { num, occ });
    }
    if let Some(rest) = anchor.strip_prefix("fn") {
        let num: usize = rest.parse().ok()?;
        return (num >= 1).then_some(FootnoteAnchor::Note { num });
    }
    None
}

/// Whether `anchor` is a valid footnote (`fn{N}`) or back-reference
/// (`fnref{N}` / `fnref{N}:{occ}`) anchor given each footnote's reference count.
pub fn is_footnote_anchor(ref_counts: &[u32], anchor: &str) -> bool {
    match parse_footnote_anchor(anchor) {
        Some(FootnoteAnchor::Note { num }) => num <= ref_counts.len(),
        Some(FootnoteAnchor::Ref { num, occ }) => {
            ref_counts.get(num - 1).is_some_and(|&cnt| (occ as u64) < u64::from(cnt))
        }
        None => false,
    }
}

/// Where the footnote references (inline or named) of `flat` are counted (`path`)
/// and how many of each came before it there, as counted by `tracker`; no path
/// without any.
pub fn fn_occ_for_flat(
    flat: &crate::edit::Flat,
    path: &TextPath,
    tracker: &mut HashMap<(TextPath, String), usize>,
) -> (Option<TextPath>, Vec<(String, usize)>) {
    let mut offsets: Vec<(String, usize)> = Vec::new();
    for atom in &flat.atoms {
        if let Inline::Raw { source } = atom {
            if is_any_footnote_ref(source) {
                if !offsets.iter().any(|(s, _)| s == source) {
                    let start = tracker
                        .get(&(path.clone(), source.clone()))
                        .copied()
                        .unwrap_or(0);
                    offsets.push((source.clone(), start));
                }
                *tracker.entry((path.clone(), source.clone())).or_insert(0) += 1;
            }
        }
    }
    if offsets.is_empty() {
        (None, Vec::new())
    } else {
        (Some(path.clone()), offsets)
    }
}

fn collect_numeric_footnote_labels(s: &str, used: &mut HashSet<usize>) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'^' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < bytes.len() && bytes[j] == b']' {
                if let Ok(n) = s[i + 2..j].parse::<usize>()
                    && n > 0
                {
                    used.insert(n);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
}

fn collect_used_numbers_in_inlines(inlines: &[Inline], used: &mut HashSet<usize>) {
    for inline in inlines {
        match inline {
            Inline::Raw { source } => {
                if let Some(label) = parse_footnote_ref(source)
                    && label.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(n) = label.parse::<usize>()
                    && n > 0
                {
                    used.insert(n);
                }
            }
            Inline::Link { children, .. } | Inline::Html { children, .. } => {
                collect_used_numbers_in_inlines(children, used);
            }
            _ => {}
        }
    }
}

fn collect_used_numbers_in_block(block: &Block, used: &mut HashSet<usize>) {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            collect_used_numbers_in_inlines(inlines, used);
        }
        Block::Quote(children) | Block::Details { children, .. } => {
            for child in children {
                collect_used_numbers_in_block(child, used);
            }
        }
        Block::List { items, .. } => {
            for it in items {
                for child in &it.blocks {
                    collect_used_numbers_in_block(child, used);
                }
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for child in &col.blocks {
                    collect_used_numbers_in_block(child, used);
                }
            }
        }
        Block::Raw { kind: RawKind::Other, source, .. } => {
            if let Some((label, _)) = split_def_header(source)
                && label.bytes().all(|b| b.is_ascii_digit())
                && let Ok(n) = label.parse::<usize>()
                && n > 0
            {
                used.insert(n);
            }
        }
        Block::Raw { kind: RawKind::Table | RawKind::Quote | RawKind::Html, source, .. } => {
            collect_numeric_footnote_labels(source, used);
        }
        _ => {}
    }
}

/// Returns the smallest positive integer `N` not used as a numeric footnote
/// reference or definition in raw Markdown `text` (skipping fenced code lines).
pub fn next_footnote_number_in_text(text: &str) -> usize {
    let mut used = HashSet::new();
    let mut fence: Option<(char, usize)> = None;
    for line in text.split('\n') {
        let trimmed = line.trim_end_matches('\r').trim_start();
        if let Some((ch, len)) = fence {
            let run = trimmed.bytes().take_while(|&b| b == ch as u8).count();
            if run >= len && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        let first = trimmed.chars().next();
        if let Some(ch @ ('`' | '~')) = first {
            let run = trimmed.bytes().take_while(|&b| b == ch as u8).count();
            if run >= 3 && (ch == '~' || !trimmed[run..].contains('`')) {
                fence = Some((ch, run));
                continue;
            }
        }
        collect_numeric_footnote_labels(line, &mut used);
    }
    (1..).find(|n| !used.contains(n)).unwrap_or(1)
}

/// Returns the smallest positive integer `N` not used as a numeric footnote
/// reference or definition in `doc`.
pub fn next_footnote_number(doc: &Document) -> usize {
    let mut used = HashSet::new();
    for entry in &doc.blocks {
        collect_used_numbers_in_block(&entry.block, &mut used);
    }
    (1..).find(|n| !used.contains(n)).unwrap_or(1)
}

/// Inserts `[^N]` at `caret` (with `N` the next unused number in `doc`) and
/// appends `[^N]: ` at the end of the note. Returns `(N, def_block_ix)`.
pub fn insert_footnote(doc: &mut Document, caret: &crate::edit::Caret) -> Option<(usize, usize)> {
    let path = &caret.path;
    if doc.is_code(path)
        || doc.is_frontmatter(path)
        || doc.is_local_raw_block(path)
        || doc.is_math_display(path)
    {
        return None;
    }
    let mut flat = doc.flat(path)?;
    let n = next_footnote_number(doc);
    let at = caret.at.min(flat.text.len());
    let link = flat.link_for_insert(at);
    let html = flat.html_marks_at(at).to_vec();
    let piece = crate::edit::Flat::object_piece(
        Inline::Raw { source: format!("[^{n}]") },
        link,
        html,
    );
    flat.splice(at, at, &piece);
    doc.set_flat(path, &flat);
    doc.blocks.push(crate::doc::Entry::new(
        Block::raw(format!("[^{n}]: "), RawKind::Other),
        None,
    ));
    Some((n, doc.blocks.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_below_a_footnotes_first_paragraph_is_read_back_as_its_text() {
        for (typed, closed) in [
            ("[^n]: one\n\ntwo\nthree\n\nfour", "[^n]: one\n\n    two\n    three\n\n    four"),
            (
                "[^n]: one\n\n```py\ndef f():\n    a\n\n    b\n```\n\nend",
                "[^n]: one\n\n    ```py\n    def f():\n        a\n\n        b\n    ```\n\n    end",
            ),
            ("[^n]: one\n```\nx\n\ny\n```", "[^n]: one\n    ```\n    x\n\n    y\n    ```"),
            ("[^n]: one\n\n- a\n  - b\n    - c\n- d", "[^n]: one\n\n    - a\n      - b\n        - c\n    - d"),
            ("[^n]: one\n- a\n- b", "[^n]: one\n    - a\n    - b"),
            // Beside a paragraph indented already, which stays where it is.
            ("[^n]: one\n\nnew\n\n    old", "[^n]: one\n\n    new\n\n    old"),
            ("[^n]: one\n\n- new\n\n    old", "[^n]: one\n\n    - new\n\n    old"),
            ("[^n]: one\n\n    ```\n    x\n\ny\n    ```", "[^n]: one\n\n    ```\n    x\n\n    y\n    ```"),
        ] {
            assert_eq!(indented_def(typed).as_deref(), Some(closed), "for {typed:?}");
            assert_eq!(indented_def(closed), None, "for {closed:?}");
            let doc = Document::open(&format!("Text[^n].\n\n{closed}\n"));
            assert_eq!(doc.blocks.len(), 2, "for {closed:?}");
            assert!(
                matches!(&doc.blocks[1].block, Block::Raw { source, .. } if source == closed),
                "for {closed:?}: {:?}",
                doc.blocks[1].block
            );
        }
        assert_eq!(indented_def("[^n]: one\r\n\r\ntwo").as_deref(), Some("[^n]: one\r\n\r\n    two"));
        for kept in ["[^n]: one\ntwo", "[^n]: one\n\n\ttwo", "[^a]: one\n\n[^b]: two", "[a]: one.md", "text\n\nmore"] {
            assert_eq!(indented_def(kept), None, "for {kept:?}");
        }
    }

    #[test]
    fn a_footnote_closed_unchanged_keeps_its_bytes() {
        let source = "Text[^n].\n\n[^n]: one\n\n    two\nlazy\n";
        let mut doc = Document::open(source);
        let p = TextPath::top(1);
        assert!(!doc.close_footnote_def(&p));
        assert_eq!(doc.save(), source);

        let at = doc.flat(&p).unwrap().text.len();
        doc.paste(&crate::edit::Caret { path: p.clone(), at }, "\n\nthree");
        assert!(doc.close_footnote_def(&p));
        let closed = "Text[^n].\n\n[^n]: one\n\n    two\n    lazy\n\n    three\n";
        assert_eq!(doc.save(), closed);
        assert_eq!(Document::open(closed).blocks.len(), 2);
        assert!(!doc.close_footnote_def(&p));
        assert!(!doc.close_footnote_def(&TextPath::top(0)));
    }

    #[test]
    fn roundtrip_and_indexing_match_markdown_it_footnote() {
        let src = concat!(
            "# Footnotes\n\n",
            "First ref[^b] and second[^a], repeat[^b], undefined[^missing].\n\n",
            "[^a]: Second by ref order, with **bold** and $x^2$.\n\n",
            "[^b]: First paragraph of b.\n\n",
            "    Second paragraph of b.\n\n",
            "[^unused]: Never referenced.\n",
        );
        let doc = Document::open(src);
        assert_eq!(doc.save(), src);

        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 2);
        // `[^b]` was referenced first so it becomes [1]; `[^a]` becomes [2].
        assert_eq!(idx.number_for("b"), Some(1));
        assert_eq!(idx.number_for("a"), Some(2));
        assert_eq!(idx.number_for("missing"), None);
        assert_eq!(idx.number_for("unused"), None);

        assert_eq!(idx.entries[0].refs.len(), 2);
        assert_eq!(idx.entries[0].blocks.len(), 2);
        assert_eq!(idx.entries[1].refs.len(), 1);
        assert!(idx.is_def_block(idx.entries[0].def_path.block));
        assert!(idx.is_def_block(idx.entries[1].def_path.block));
        // Unreferenced definition is still hidden in Read mode.
        assert!(idx.is_def_block(doc.blocks.len() - 1));

        assert_eq!(idx.entry_by_anchor("fn1").map(|e| e.label.as_str()), Some("b"));
        assert_eq!(idx.entry_by_anchor("fn2").map(|e| e.label.as_str()), Some("a"));
        assert_eq!(idx.ref_target_by_anchor("fnref1"), Some(&TextPath::top(1)));
        assert_eq!(idx.ref_target_by_anchor("fnref1:1"), Some(&TextPath::top(1)));
    }

    #[test]
    fn adjacent_definitions_and_edited_paragraph_roundtrip_verbatim() {
        let src = "Text[^1] and[^2].\n\n[^1]: One\n[^2]: Two\n";
        let mut doc = Document::open(src);
        assert_eq!(doc.save(), src);

        // Editing the paragraph keeps `[^1]` and `[^2]` unescaped.
        let p = TextPath::top(0);
        let mut flat = doc.flat(&p).unwrap();
        let end = flat.text.len();
        flat.insert(end, " More");
        doc.set_flat(&p, &flat);
        assert_eq!(doc.save(), "Text[^1] and[^2]. More\n\n[^1]: One\n[^2]: Two\n");
    }

    #[test]
    fn inline_footnotes_numbering_nesting_and_roundtrip() {
        let src = concat!(
            "Start^[**Proof** with [a](b.md)] and again^[dup] and repeat^[dup].\n\n",
            "Digit 2^[adj] and escape \\^[lit] and code `^[in code]` and math $a^[b]$.\n",
        );
        let doc = Document::open(src);
        assert_eq!(doc.save(), src);

        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 4);
        assert_eq!(idx.entries[0].num, 1);
        assert_eq!(idx.entries[1].num, 2);
        assert_eq!(idx.entries[2].num, 3);
        assert_eq!(idx.entries[3].num, 4);
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(0)), "^[**Proof** with [a](b.md)]", 0).map(|r| r.num), Some(1));
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(0)), "^[dup]", 0).map(|r| r.num), Some(2));
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(0)), "^[dup]", 1).map(|r| r.num), Some(3));
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(1)), "^[adj]", 0).map(|r| r.num), Some(4));
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(1)), "^[lit]", 0), None);
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(1)), "^[in code]", 0), None);
    }

    #[test]
    fn footnotes_in_containers_and_nested_bodies_and_cycles() {
        let src = concat!(
            "- List item[^l] and inline^[li]\n\n",
            "> Quote[^q]\n\n",
            "| A | B |\n|---|---|\n| C[^t] | D^[ti] |\n\n",
            "<div class=\"columns\">\n<div>\n\nCol[^c]\n\n</div>\n</div>\n\n",
            "<details><summary>Sum</summary>\n\nDet[^d]\n\n</details>\n\n",
            "[^l]: List body referencing[^nested]\n",
            "[^q]: Quote body\n",
            "[^t]: Table body\n",
            "[^c]: Column body\n",
            "[^d]: Details body\n",
            "[^nested]: Nested body[^a]\n",
            "[^a]: Cycle a[^b]\n",
            "[^b]: Cycle b[^a]\n",
        );
        let doc = Document::open(src);
        assert_eq!(doc.save(), src);

        let idx = FootnoteIndex::build(&doc);
        for label in ["l", "q", "t", "c", "d", "nested", "a", "b"] {
            assert!(idx.number_for(label).is_some(), "missing footnote `{label}`");
        }
        assert!(idx.entries.iter().any(|e| e.label.starts_with('^')));
        assert_eq!(idx.entries.iter().filter(|e| e.label.starts_with('^')).count(), 2);
        assert!(idx.number_for("nested").unwrap() > idx.number_for("d").unwrap());
        assert!(idx.number_for("a").unwrap() > idx.number_for("nested").unwrap());
        assert!(idx.number_for("b").unwrap() > idx.number_for("a").unwrap());
    }

    #[test]
    fn identical_inline_footnotes_in_columns_keep_distinct_numbers() {
        let src = concat!(
            "Intro^[Same]\n\n",
            "<div class=\"columns\">\n<div class=\"column\">\n\nCol1^[Same]\n\n</div>\n<div class=\"column\">\n\nCol2^[Same]\n\n</div>\n</div>\n",
        );
        let doc = Document::open(src);
        assert_eq!(doc.blocks.len(), 2);
        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 3);
        assert_eq!(idx.ref_at(&RefPlace::Body(TextPath::top(0)), "^[Same]", 0).map(|r| r.num), Some(1));
        let col0 = TextPath { block: 1, steps: vec![Step::Column(0, 0)], cell: None };
        let col1 = TextPath { block: 1, steps: vec![Step::Column(1, 0)], cell: None };
        assert_eq!(idx.ref_at(&RefPlace::Body(col0), "^[Same]", 0).map(|r| r.num), Some(2));
        assert_eq!(idx.ref_at(&RefPlace::Body(col1), "^[Same]", 0).map(|r| r.num), Some(3));
    }

    #[test]
    fn edit_spares_index_for_plain_edits_only() {
        let plain_doc = Document::open("# Title\n\nAlpha.\n\nBeta.\n");
        let plain_idx = FootnoteIndex::build(&plain_doc);
        let plain_edited = Document::open("# Title\n\nAlpha x.\n\nBeta.\n");
        assert!(plain_idx.edit_spares_index(&plain_edited, 1, 2));
        let added_ref = Document::open("# Title\n\nAlpha[^a].\n\nBeta.\n");
        assert!(!plain_idx.edit_spares_index(&added_ref, 1, 2));
        let added_inline = Document::open("# Title\n\nAlpha^[inline].\n\nBeta.\n");
        assert!(!plain_idx.edit_spares_index(&added_inline, 1, 2));

        let fn_doc = Document::open("# Title\n\nPlain.\n\nHas[^a] and[^missing].\n\nInline^[in].\n\n[^a]: Def\n");
        let fn_idx = FootnoteIndex::build(&fn_doc);
        let fn_plain_edit = Document::open("# Title\n\nPlain edited.\n\nHas[^a] and[^missing].\n\nInline^[in].\n\n[^a]: Def\n");
        assert!(fn_idx.edit_spares_index(&fn_plain_edit, 1, 2));
        // Editing a block that previously held a ref (even undefined) or inline or def must rebuild.
        let removed_ref = Document::open("# Title\n\nPlain.\n\nNo more refs.\n\nInline^[in].\n\n[^a]: Def\n");
        assert!(!fn_idx.edit_spares_index(&removed_ref, 2, 3));
        let removed_inline = Document::open("# Title\n\nPlain.\n\nHas[^a] and[^missing].\n\nNo inline.\n\n[^a]: Def\n");
        assert!(!fn_idx.edit_spares_index(&removed_inline, 3, 4));
        let edited_def = Document::open("# Title\n\nPlain.\n\nHas[^a] and[^missing].\n\nInline^[in].\n\n[^a]: Def 2\n");
        assert!(!fn_idx.edit_spares_index(&edited_def, 4, 5));
        // Block count changes must rebuild unless shifted via shift_after_edit.
        let split_doc = Document::open("# Title\n\nPlain.\n\nExtra.\n\nHas[^a] and[^missing].\n\nInline^[in].\n\n[^a]: Def\n");
        assert!(!fn_idx.edit_spares_index(&split_doc, 1, 3));

        let mut shifted = fn_idx.clone();
        assert!(shifted.shift_after_edit(&split_doc, 1, 2, 3));
        let rebuilt = FootnoteIndex::build(&split_doc);
        assert_eq!(shifted.index_hash(), rebuilt.index_hash());
        assert_eq!(shifted.entries, rebuilt.entries);
        assert_eq!(shifted.top_def_blocks, rebuilt.top_def_blocks);
        assert_eq!(shifted.def_paths, rebuilt.def_paths);
        assert_eq!(shifted.ref_blocks, rebuilt.ref_blocks);

        // Plain doc with no footnotes shifts in O(1).
        let mut plain_shifted = plain_idx.clone();
        let plain_split = Document::open("# Title\n\nAlpha.\n\nNew1.\n\nNew2.\n\nBeta.\n");
        assert!(plain_shifted.shift_after_edit(&plain_split, 1, 2, 4));
        assert_eq!(plain_shifted.index_hash(), FootnoteIndex::build(&plain_split).index_hash());
    }

    #[test]
    fn insert_footnote_allocates_next_unused_number_and_appends_definition() {
        let mut doc = Document::open("Hello world.\n");
        let (n, def_ix) = insert_footnote(&mut doc, &crate::edit::Caret { path: TextPath::top(0), at: 12 }).unwrap();
        assert_eq!((n, def_ix), (1, 1));
        assert_eq!(doc.save(), "Hello world.[^1]\n\n[^1]: \n");

        // Next footnote skips existing [^1] and appends after it.
        let (n2, def_ix2) = insert_footnote(&mut doc, &crate::edit::Caret { path: TextPath::top(0), at: 5 }).unwrap();
        assert_eq!((n2, def_ix2), (2, 2));
        assert_eq!(doc.save(), "Hello[^2] world.[^1]\n\n[^1]: \n\n[^2]: \n");

        // Gap in numbers selects smallest unused positive integer.
        let mut gap = Document::open("One[^1] and three[^3].\n\n[^1]: a\n[^3]: c\n");
        let (ng, _) = insert_footnote(&mut gap, &crate::edit::Caret { path: TextPath::top(0), at: 3 }).unwrap();
        assert_eq!(ng, 2);

        // Source text helper skips fenced code and finds next unused.
        assert_eq!(next_footnote_number_in_text("```md\n[^1]\n```\nBody[^2].\n"), 1);
        assert_eq!(next_footnote_number_in_text("Body[^1] and[^note].\n"), 2);
    }

    #[test]
    fn parse_footnote_def_preserves_rich_inlines_lists_code_and_roundtrip() {
        let src = concat!(
            "Refs[^1][^note][^img][^multi][^code] and inline^[**bold** [Ref][r] $x^2$ ![d][i]].\n\n",
            "[^1]: **bold** *italic* `code` ~~strike~~ $x^2$ \\(\\alpha\\) [Ex](https://example.com) [Ref][r] [Rel](target.md)\n\n",
            "[^note]: 测试**中文**与**（注）**加粗。\n\n",
            "[^img]: Before ![dot](dot.png) and ![ref][i] after.\n\n",
            "[^multi]: First para.\n\n",
            "    Second para with **bold**.\n\n",
            "  \t- Item one\n",
            "\t- Item two\n\n",
            "[^code]:\n",
            "        indented_code();\n\n",
            "[r]: https://example.org \"Ref Title\"\n",
            "[i]: dot.png \"Dot\"\n",
        );
        crate::read::with_cjk_emphasis(true, || {
            let doc = Document::open(src);
            assert_eq!(doc.save(), src);
            let idx = FootnoteIndex::build(&doc);
            assert_eq!(idx.entries.len(), 6);

            // Rich formatting, math, and links in [^1].
            let Block::Paragraph(inlines) = &idx.entries[0].blocks[0] else {
                panic!("expected paragraph in [^1]");
            };
            assert!(inlines.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "bold" && marks.strong)));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "italic" && marks.em)));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Code { text, .. } if text == "code")));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "strike" && marks.strike)));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Math { tex, .. } if tex == "x^2")));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Math { tex, .. } if tex == "\\alpha")));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Link { dest, .. } if dest == "https://example.com")));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Link { ref_label: Some(_), .. })));
            assert!(inlines.iter().any(|i| matches!(i, Inline::Link { dest, .. } if dest == "target.md")));

            // CJK emphasis in [^note].
            let Block::Paragraph(cjk) = &idx.entries[1].blocks[0] else {
                panic!("expected paragraph in [^note]");
            };
            assert!(cjk.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "中文" && marks.strong)));
            assert!(cjk.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "（注）" && marks.strong)));

            // Multi-paragraph + mixed space/tab indented list in [^multi].
            assert_eq!(idx.entries[3].blocks.len(), 3);
            assert!(matches!(idx.entries[3].blocks[2], Block::List { .. }));

            // 8-space indented code block stays RawKind::Code (not stripped to plain paragraph).
            assert!(
                matches!(
                    idx.entries[4].blocks.first(),
                    Some(Block::Raw { kind: RawKind::Code, source, .. }) if source.contains("indented_code();")
                ),
                "expected indented code block, got {:?}",
                idx.entries[4].blocks
            );

            // Inline footnote parses bold, ref link, math, and ref image.
            let Block::Paragraph(inl) = &idx.entries[5].blocks[0] else {
                panic!("expected paragraph in inline footnote");
            };
            assert!(inl.iter().any(|i| matches!(i, Inline::Text { text, marks } if text == "bold" && marks.strong)));
            assert!(inl.iter().any(|i| matches!(i, Inline::Link { ref_label: Some(_), .. })));
            assert!(inl.iter().any(|i| matches!(i, Inline::Math { tex, .. } if tex == "x^2")));
            assert!(inl.iter().any(|i| matches!(i, Inline::Raw { source } if source == "![d][i]")));
        });
    }

    #[test]
    fn nested_defs_depth_limit_and_compact_summaries() {
        // Nested definition inside a quote and two in one list have distinct full TextPaths.
        let src = concat!(
            "Body[^q][^l1][^l2]\n\n",
            "> Quote text\n>\n> [^q]: in quote\n\n",
            "- First\n\n  [^l1]: list one\n\n  [^l2]: list two\n",
        );
        let doc = Document::open(src);
        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 3);
        let q = idx.entry_by_num(1).unwrap();
        let l1 = idx.entry_by_num(2).unwrap();
        let l2 = idx.entry_by_num(3).unwrap();
        assert_eq!(q.def_path.block, 1);
        assert!(!q.def_path.steps.is_empty());
        assert_eq!(l1.def_path.block, 2);
        assert_eq!(l2.def_path.block, 2);
        assert_ne!(l1.def_path, l2.def_path);
        assert!(idx.is_def_path(&q.def_path));
        assert!(idx.is_def_path(&l1.def_path));
        assert!(idx.is_def_path(&l2.def_path));
        assert!(!idx.is_def_block(1));
        assert!(!idx.is_def_block(2));
        assert_eq!(idx.entry_by_def_path(&l1.def_path).map(|e| e.num), Some(2));
        assert_eq!(idx.entry_by_def_path(&l2.def_path).map(|e| e.num), Some(3));
        assert!(!idx.edit_spares_index(&doc, 1, 2));
        assert!(!idx.edit_spares_index(&doc, 2, 3));

        // Shift preserves nested def_paths and Body refs_at entries.
        let split = Document::open(&format!("Lead.\n\n{src}"));
        let mut shifted = idx.clone();
        assert!(shifted.shift_after_edit(&split, 0, 0, 1));
        let rebuilt = FootnoteIndex::build(&split);
        assert_eq!(shifted.def_paths, rebuilt.def_paths);
        assert_eq!(shifted.entries, rebuilt.entries);
        assert_eq!(
            shifted.ref_at(&RefPlace::Body(TextPath::top(1)), "[^q]", 0),
            rebuilt.ref_at(&RefPlace::Body(TextPath::top(1)), "[^q]", 0)
        );

        // Compact <details><summary> counts plain text summaries and skips ones with HTML tags.
        let plain_sum = Document::open("<details><summary>S^[one]</summary>Body</details>\n\nAfter^[two]\n");
        let ps_idx = FootnoteIndex::build(&plain_sum);
        assert_eq!(ps_idx.entries.len(), 2);
        let sum_path = TextPath { block: 0, steps: vec![Step::Quote(0), Step::Details(0)], cell: None };
        assert_eq!(ps_idx.ref_at(&RefPlace::Body(sum_path), "^[one]", 0).map(|r| r.num), Some(1));
        assert_eq!(
            ps_idx.ref_at(&RefPlace::Body(TextPath::top(1)), "^[two]", 0).map(|r| r.num),
            Some(2)
        );

        let tagged_sum = Document::open("<details><summary>S^[one]<sup>x</sup></summary>Body</details>\n\nAfter^[two]\n");
        let ts_idx = FootnoteIndex::build(&tagged_sum);
        assert_eq!(ts_idx.entries.len(), 1);
        assert_eq!(
            ts_idx.ref_at(&RefPlace::Body(TextPath::top(1)), "^[two]", 0).map(|r| r.num),
            Some(1)
        );

        // Depth limit 16: 20,000 nested inline footnotes expand only 16 levels without copying the rest.
        let deep = format!("<details>\n<summary>Label {}x & y{}</summary>\n</details>", "^[x ".repeat(20_000), "]".repeat(20_000));
        let d_doc = Document::open(&deep);
        let d_idx = FootnoteIndex::build(&d_doc);
        assert_eq!(d_idx.entries.len(), MAX_INLINE_FOOTNOTE_DEPTH);
        assert!(d_idx.is_inline(16));
        assert_eq!(d_idx.ref_at(&RefPlace::InFootnote { owner: 16, path: TextPath::top(0) }, &format!("{}x & y{}", "^[x ".repeat(19_984), "]".repeat(19_984)), 0), None);
    }

    #[test]
    fn def_source_to_body_range_maps_single_multi_and_crlf() {
        let single = "[^1]: hello needle world";
        let pos = single.find("needle").unwrap();
        let (body, r) = def_source_to_body_range(single, pos..pos + 6).unwrap();
        assert_eq!(body, "hello needle world");
        assert_eq!(&body[r], "needle");
        assert!(def_source_to_body_range(single, 0..5).is_none());

        let multi = "[^a]:\n    First para.\n\n    Second tail_hit para.\n";
        let pos = multi.find("tail_hit").unwrap();
        let (body, r) = def_source_to_body_range(multi, pos..pos + 8).unwrap();
        assert_eq!(body, "First para.\n\nSecond tail_hit para.");
        assert_eq!(&body[r], "tail_hit");

        let crlf = "[^b]: Line one.\r\n\r\n    Line two end_hit.\r\n";
        let pos = crlf.find("end_hit").unwrap();
        let (body, r) = def_source_to_body_range(crlf, pos..pos + 7).unwrap();
        assert_eq!(body, "Line one.\n\nLine two end_hit.");
        assert_eq!(&body[r], "end_hit");
    }

    #[test]
    fn footnote_anchor_parser_agrees_with_index_and_counts() {
        let doc = Document::open("A[^a] B[^a] C[^b]\n\n[^a]: first\n[^b]: second\n");
        let idx = FootnoteIndex::build(&doc);
        let counts: Vec<u32> = idx.entries.iter().map(|e| e.refs.len() as u32).collect();
        for (probe, expected) in [
            ("fn1", true), ("fn2", true), ("fn3", false), ("fn0", false),
            ("fnref1", true), ("fnref1:0", true), ("fnref1:1", true),
            ("fnref1:2", false), ("fnref2", true), ("fnref2:1", false),
            ("fnref0", false), ("fnrefx", false), ("fn1:0", false), ("other", false),
        ] {
            assert_eq!(idx.has_anchor(probe), expected, "index {probe}");
            assert_eq!(is_footnote_anchor(&counts, probe), expected, "counts {probe}");
        }
    }
}
