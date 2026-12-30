//! Read-only structural views parsed from `Block::Raw` source text for GUI
//! rendering. Keeps `Block::Raw` untouched in the document tree so files round-trip
//! byte-for-byte.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::edit::{Flat, Step, TextPath};
use crate::images::{ImageSpec, ImageWidth, parse_img_tag, parse_width};
use crate::model::{Block, Inline, Marks, RawKind, normalise_inlines};
use crate::properties::{split_frontmatter_block, split_lines};
use crate::read;

/// Column or wrapper alignment in a GFM pipe table or HTML wrapper.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    None,
    Left,
    Center,
    Right,
}

/// Alignment inherited from enclosing HTML wrappers (`<div align="...">`,
/// `<center>`, `<div style="text-align:...">`, etc.).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct WrapAlign {
    /// Alignment for text, headings, and table body cells.
    pub text: Align,
    /// Alignment for shrink-wrapped block boxes such as tables (`div[align]`
    /// and `<center>`, matching Chromium's `-webkit-center` / `-webkit-left` / `-webkit-right`).
    pub block: Align,
}

/// Parsed GFM pipe table with normalized rows and inline Markdown per cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableView {
    pub align: Vec<Align>,
    pub header: Vec<Vec<Inline>>,
    pub rows: Vec<Vec<Vec<Inline>>>,
}

/// One visual run inside the supported HTML subset.
#[derive(Debug, Clone, PartialEq)]
pub enum HtmlInline {
    Text {
        text: String,
        marks: Marks,
        sub: bool,
        sup: bool,
    },
    Break,
    Img {
        src: Arc<str>,
        alt: String,
        title: Option<Arc<str>>,
        width: Option<ImageWidth>,
    },
}

/// Block-level nodes inside the supported HTML subset.
#[derive(Debug, Clone, PartialEq)]
pub enum HtmlBlock {
    Flow(Vec<HtmlInline>),
    Aligned {
        align: Align,
        blocks: Vec<HtmlBlock>,
    },
    Details {
        open: bool,
        /// Empty when none is written: what is shown for it is `TextWalk::fold`'s.
        summary: Vec<HtmlInline>,
        /// When `<summary>` held plain text alone (no HTML tags) and passes the
        /// raw-HTML summary check, its Markdown inline content parsed once and
        /// shared by index, window, and export.
        summary_inlines: Option<Vec<Inline>>,
        body: Vec<HtmlBlock>,
    },
    CommentOnly,
    /// Anything else the sanitized page shows, read into the note's own blocks.
    Blocks(Vec<Block>),
}

/// Structured view of a `Block::Raw` for drawing.
#[derive(Debug, Clone, PartialEq)]
pub enum RawView {
    Table(TableView),
    Quote(Vec<Block>),
    Code {
        lang: Option<String>,
        code: String,
    },
    Rule,
    Html(Vec<HtmlBlock>),
    /// Blocks side by side (`columns.rs`): each column's share and blocks.
    Columns(Vec<(Option<f32>, Vec<Block>)>),
    /// Front matter rendered as a collapsed property-count summary (e.g. `3 项属性 ›`).
    FrontMatter(usize),
    Fallback,
}

/// Parses a `Block::Raw` into its visual drawing representation.
/// Unsupported HTML constructs and `RawKind::Other` yield `RawView::Fallback`.
pub fn parse(kind: RawKind, source: &str) -> RawView {
    parse_with_fold_tags(kind, source, None).0
}

/// How deep the drawing of a raw block goes that stands `depth` deep: a level
/// for each quote and each raw block around it. `None` for one nested too
/// deep, which is shown as its source.
pub(crate) fn raw_depth(kind: RawKind, depth: usize) -> Option<usize> {
    let source = depth >= crate::quote::MAX_QUOTE_DEPTH && matches!(kind, RawKind::Quote | RawKind::Html);
    (!source).then_some(depth + 1)
}

/// Maximum element nesting accepted while parsing raw HTML blocks.
const MAX_HTML_NESTING: usize = 64;

/// Whether a span produced while reading a raw block belongs to a fold opener
/// or a code card (or is an untyped span mapped from Markdown inside raw blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpanKind {
    Fold,
    Code,
}

#[derive(Debug, Clone)]
struct TaggedSpan {
    kind: Option<SpanKind>,
    range: Range<usize>,
}

impl TaggedSpan {
    fn fold(range: Range<usize>) -> Self {
        Self { kind: Some(SpanKind::Fold), range }
    }

    fn code(range: Range<usize>) -> Self {
        Self { kind: Some(SpanKind::Code), range }
    }

    fn untyped(range: Range<usize>) -> Self {
        Self { kind: None, range }
    }
}

/// [`parse`] and, for a raw block drawn `depth` deep, the opening tags of the
/// folds and spans of code cards in drawing order.
fn parse_with_fold_tags(kind: RawKind, source: &str, depth: Option<usize>) -> (RawView, Vec<TaggedSpan>) {
    match kind {
        RawKind::Table => (parse_table(source).map_or(RawView::Fallback, RawView::Table), Vec::new()),
        RawKind::Quote => {
            let (blocks, tags) = parse_quote_with_tags(source, depth);
            (RawView::Quote(blocks), tags.into_iter().map(TaggedSpan::untyped).collect())
        }
        RawKind::Code => {
            let (lang, code) = match crate::codeblock::parse(source) {
                Some(cb) => {
                    let lang = cb.lang().map(ToString::to_string);
                    (lang, cb.text)
                }
                None => (None, String::new()),
            };
            (RawView::Code { lang, code }, Vec::new())
        }
        RawKind::Rule => (RawView::Rule, Vec::new()),
        RawKind::Html => match crate::columns::parse(source) {
            Some(cols) => {
                let bodies = crate::columns::Containers::new(source).whole();
                if let Some(bodies) = bodies
                    && bodies.len() == cols.len()
                {
                    let mut out_cols = Vec::with_capacity(cols.len());
                    let mut tags = Vec::new();
                    for (c, body) in cols.into_iter().zip(bodies) {
                        let (blocks, ct) = read::parse_blocks_in_raw(&source[body.clone()], depth);
                        tags.extend(ct.into_iter().map(|r| TaggedSpan::untyped(body.start + r.start..body.start + r.end)));
                        out_cols.push((c.width, blocks));
                    }
                    (RawView::Columns(out_cols), tags)
                } else {
                    (
                        RawView::Columns(cols.iter().map(|c| (c.width, crate::columns::blocks(c))).collect()),
                        Vec::new(),
                    )
                }
            }
            None => parse_html_or_table_with_tags(source, depth),
        },
        RawKind::FrontMatter => (RawView::FrontMatter(count_frontmatter_keys(source)), Vec::new()),
        RawKind::IndexRun | RawKind::Other => (RawView::Fallback, Vec::new()),
    }
}

/// Counts top-level YAML keys inside front matter (matching Electron `properties.js`).
fn count_frontmatter_keys(source: &str) -> usize {
    let mut count = 0usize;
    for line in split_lines(split_frontmatter_block(source).yaml) {
        if line.trim().is_empty() || line.starts_with([' ', '\t', '#']) {
            continue;
        }
        if is_top_level_yaml_key(line) {
            count += 1;
        }
    }
    count
}

fn is_top_level_yaml_key(line: &str) -> bool {
    let rest = if let Some(after_q) = line.strip_prefix('"') {
        let Some(end_q) = after_q.find('"') else {
            return false;
        };
        if end_q == 0 {
            return false;
        }
        after_q[end_q + 1..].trim_start_matches([' ', '\t'])
    } else if let Some(after_q) = line.strip_prefix('\'') {
        let Some(end_q) = after_q.find('\'') else {
            return false;
        };
        if end_q == 0 {
            return false;
        }
        after_q[end_q + 1..].trim_start_matches([' ', '\t'])
    } else {
        let first = line.as_bytes()[0];
        if matches!(first, b'#' | b':' | b'\'' | b'"') {
            return false;
        }
        if line.starts_with("- ") || line.starts_with("-\t") || line == "-" {
            return false;
        }
        let Some(colon) = line.find(':') else {
            return false;
        };
        if colon == 0 {
            return false;
        }
        &line[colon..]
    };

    let Some(after_colon) = rest.strip_prefix(':') else {
        return false;
    };
    after_colon.is_empty() || after_colon.starts_with([' ', '\t'])
}

/// Parses inline Markdown inside a table cell using `marklore_core::read`,
/// preventing leading list/heading/rule tokens from triggering block structure.
pub(crate) fn parse_cell_inlines(cell: &str) -> Vec<Inline> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let wrapped = format!("x {trimmed}");
    let mut blocks = read::parse_blocks(&wrapped);
    let Some(Block::Paragraph(mut inlines)) = blocks.drain(..).next() else {
        return vec![Inline::Text {
            text: trimmed.to_string(),
            marks: Marks::default(),
        }];
    };
    if let Some(Inline::Text { text, .. }) = inlines.first_mut() {
        if let Some(rest) = text.strip_prefix("x ") {
            *text = rest.to_string();
        }
        if text.is_empty() {
            inlines.remove(0);
        }
    }
    inlines
}

/// HTML jump targets inside a table cell or `<details>` summary, with byte
/// ranges relative to `cell`.
pub(crate) fn cell_target_spans(cell: &str) -> Vec<crate::places::TargetSpan> {
    if !cell.contains('<') {
        return Vec::new();
    }
    let lead_trimmed = cell.trim_start();
    let lead = cell.len() - lead_trimmed.len();
    let trimmed = lead_trimmed.trim_end();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let wrapped = format!("x {trimmed}");
    let (_, places) =
        read::parse_blocks_depth_with_places(&wrapped, 0, crate::places::PlaceNeed::TARGETS);
    let mut raw_targets = Vec::new();
    crate::places::PlaceNode::collect_targets(&places, 0, &mut raw_targets);
    raw_targets
        .into_iter()
        .filter(|(_, _, is_def)| !*is_def)
        .filter_map(|(_, mut ts, _)| {
            let start = ts.range.start.checked_sub(2)?;
            let end = ts.range.end.checked_sub(2)?;
            if end <= trimmed.len() {
                ts.range = lead + start..lead + end;
                Some(ts)
            } else {
                None
            }
        })
        .collect()
}

fn split_pipe_row_with_places(line: &str, line_start: usize) -> Vec<(String, Vec<usize>)> {
    let lead_trimmed = line.trim_start();
    let trim_off = line.len() - lead_trimmed.len();
    let s = lead_trimmed.trim_end();
    if s.is_empty() {
        return Vec::new();
    }
    let s_base = line_start + trim_off;
    let chars: Vec<char> = s.chars().collect();
    let guard = crate::table::math_pipes(&chars);
    let mut guarded = vec![false; s.len()];
    for ((at, _), g) in s.char_indices().zip(guard) {
        guarded[at] = g;
    }
    let bytes = s.as_bytes();
    let has_leading_pipe = bytes[0] == b'|';
    let mut ended_with_pipe = false;
    let mut cells: Vec<(String, Vec<usize>)> = Vec::new();
    let mut cur = String::new();
    let mut cur_places: Vec<usize> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'|' {
                cur.push('|');
                cur_places.push(s_base + i + 1);
                i += 2;
            } else {
                let ch = s[i + 1..].chars().next().expect("valid utf8 boundary");
                cur.push('\\');
                cur_places.push(s_base + i);
                cur.push(ch);
                for k in 0..ch.len_utf8() {
                    cur_places.push(s_base + i + 1 + k);
                }
                i += 1 + ch.len_utf8();
            }
            continue;
        }
        if b == b'|' && !guarded[i] {
            cur_places.push(s_base + i);
            cells.push((std::mem::take(&mut cur), std::mem::take(&mut cur_places)));
            i += 1;
            if i == bytes.len() {
                ended_with_pipe = true;
            }
            continue;
        }
        let ch = s[i..].chars().next().expect("valid utf8 boundary");
        cur.push(ch);
        for k in 0..ch.len_utf8() {
            cur_places.push(s_base + i + k);
        }
        i += ch.len_utf8();
    }

    if !ended_with_pipe {
        cur_places.push(s_base + s.len());
        cells.push((cur, cur_places));
    }
    if has_leading_pipe && !cells.is_empty() {
        cells.remove(0);
    }
    cells
}

/// HTML jump targets inside a GFM pipe table, with byte ranges relative to `source`.
pub(crate) fn table_target_spans(source: &str) -> Vec<crate::places::TargetSpan> {
    if !source.contains('<') {
        return Vec::new();
    }
    let lines: Vec<(usize, &str)> = crate::properties::line_ranges(source)
        .filter_map(|(r, _)| {
            let line = &source[r.clone()];
            (!line.trim().is_empty()).then_some((r.start, line))
        })
        .collect();
    if lines.len() < 2 {
        return Vec::new();
    }
    let header_raw = split_pipe_row_with_places(lines[0].1, lines[0].0);
    let delim_raw = split_pipe_row(lines[1].1);
    if delim_raw.is_empty() || header_raw.len() != delim_raw.len() {
        return Vec::new();
    }
    if delim_raw.iter().any(|c| parse_align_cell(c).is_none()) {
        return Vec::new();
    }
    let cols = delim_raw.len();
    let mut out = Vec::new();
    for (cell, places) in &header_raw {
        for mut ts in cell_target_spans(cell) {
            if let Some(mapped) = crate::quote::quote_range(places, ts.range) {
                ts.range = mapped;
                out.push(ts);
            }
        }
    }
    for &(line_start, line) in &lines[2..] {
        let raw_cells = split_pipe_row_with_places(line, line_start);
        for (cell, places) in raw_cells.iter().take(cols) {
            for mut ts in cell_target_spans(cell) {
                if let Some(mapped) = crate::quote::quote_range(places, ts.range) {
                    ts.range = mapped;
                    out.push(ts);
                }
            }
        }
    }
    out
}

/// Splits one GFM pipe-table row as Electron reads it: every unescaped `|`
/// splits cells (inside inline code spans too) except one inside a formula
/// (`table::math_pipes`, Electron's `folio_math_tables`), while `\|`
/// unescapes to `|`.
fn split_pipe_row(line: &str) -> Vec<String> {
    let s = line.trim();
    if s.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = s.chars().collect();
    let guard = crate::table::math_pipes(&chars);
    let mut guarded = vec![false; s.len()];
    for ((at, _), g) in s.char_indices().zip(guard) {
        guarded[at] = g;
    }
    let bytes = s.as_bytes();
    let has_leading_pipe = bytes[0] == b'|';
    let mut ended_with_pipe = false;
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'|' {
                cur.push('|');
                i += 2;
            } else {
                let ch = s[i + 1..].chars().next().expect("valid utf8 boundary");
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
            }
            continue;
        }
        if b == b'|' && !guarded[i] {
            cells.push(std::mem::take(&mut cur));
            i += 1;
            if i == bytes.len() {
                ended_with_pipe = true;
            }
            continue;
        }
        let ch = s[i..].chars().next().expect("valid utf8 boundary");
        cur.push(ch);
        i += ch.len_utf8();
    }

    if !ended_with_pipe {
        cells.push(cur);
    }
    if has_leading_pipe && !cells.is_empty() {
        cells.remove(0);
    }
    cells
}

fn parse_align_cell(cell: &str) -> Option<Align> {
    let t = cell.trim();
    if t.is_empty() {
        return None;
    }
    let left = t.starts_with(':');
    let right = t.ends_with(':');
    let mid_start = usize::from(left);
    let mid_end = t.len().saturating_sub(usize::from(right));
    if mid_end <= mid_start || !t.as_bytes()[mid_start..mid_end].iter().all(|&b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (true, false) => Align::Left,
        (false, true) => Align::Right,
        (false, false) => Align::None,
    })
}

fn parse_table(source: &str) -> Option<TableView> {
    let lines: Vec<&str> = source
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.len() < 2 {
        return None;
    }
    let header_raw = split_pipe_row(lines[0]);
    let delim_raw = split_pipe_row(lines[1]);
    if delim_raw.is_empty() || header_raw.len() != delim_raw.len() {
        return None;
    }
    let align: Vec<Align> = delim_raw
        .iter()
        .map(|c| parse_align_cell(c))
        .collect::<Option<Vec<_>>>()?;

    let cols = align.len();
    let header = header_raw.iter().map(|c| parse_cell_inlines(c)).collect();
    let mut rows = Vec::with_capacity(lines.len().saturating_sub(2));
    for line in &lines[2..] {
        let raw_cells = split_pipe_row(line);
        let mut row = Vec::with_capacity(cols);
        for c in 0..cols {
            let cell = raw_cells.get(c).map(|s| parse_cell_inlines(s)).unwrap_or_default();
            row.push(cell);
        }
        rows.push(row);
    }
    Some(TableView { align, header, rows })
}

/// Strips one blockquote prefix layer (`>` plus at most one optional space/tab) per line
/// and re-parses inner content with `marklore_core::read`, returning opening `<details>` tag
/// spans mapped back into `source` for one drawn `depth` deep.
fn parse_quote_with_tags(source: &str, depth: Option<usize>) -> (Vec<Block>, Vec<Range<usize>>) {
    let source = source.split('\0').next().unwrap_or(source);
    let inner = crate::quote::quote_inner(source, 0);
    if inner.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    let (blocks, tags) = read::parse_blocks_in_raw(&inner, depth);
    if tags.is_empty() {
        return (blocks, tags);
    }
    let places = crate::quote::quote_places(source, &inner, 0);
    let mapped = tags.into_iter().map(|r| crate::quote::quote_range(&places, r).unwrap_or(0..0)).collect();
    (blocks, mapped)
}

/// How rendered text shows an inline raw atom (`Inline::Raw`), as Electron's
/// Read view shows the HTML markdown-it makes of it after its sanitizer
/// (`src/markdown.js`: `finishHtml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineAtom {
    /// `<br>`: a line break.
    Break,
    /// A comment, or a tag of an element the sanitizer keeps: nothing shown.
    Hidden,
    /// An angle autolink (`<https://…>`, `<a@b.c>`): its text, and where it
    /// leads when the sanitizer keeps the link (`https`, `http`, `mailto`, `tel`).
    Autolink { text: String, dest: Option<String> },
    /// Anything else: shown as source.
    Source,
}

/// Elements kept by Electron's sanitizer (DOMPurify's defaults less
/// `FORBID_TAGS`) whose tags show nothing in running text. Images, inputs and
/// the other replaced elements are not here: they draw something of their own.
const KEPT_TAGS: &[&str] = &[
    "a", "abbr", "acronym", "address", "article", "aside", "b", "bdi", "bdo", "big", "blockquote", "center",
    "cite", "code", "data", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure",
    "font", "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "i", "ins", "kbd", "label", "li",
    "main", "mark", "nav", "nobr", "ol", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp", "section", "small",
    "span", "strike", "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time",
    "tr", "tt", "u", "ul", "var", "wbr",
];

pub fn inline_atom(source: &str) -> InlineAtom {
    let s = source.trim();
    if s.starts_with("<!--") && s.ends_with("-->") {
        return InlineAtom::Hidden;
    }
    if let Some(inner) = s.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        if let Some(text) = autolink_text(inner) {
            let lower = text.to_ascii_lowercase();
            let dest = if !text.contains(':') {
                Some(format!("mailto:{text}"))
            } else {
                ["https:", "http:", "mailto:", "tel:"].iter().any(|p| lower.starts_with(p)).then(|| text.to_string())
            };
            return InlineAtom::Autolink { text: text.to_string(), dest };
        }
    }
    let tag = crate::htmlmark::parse_open_tag(s)
        .or_else(|| crate::htmlmark::parse_close_tag(s))
        .or_else(|| {
            let inner = s.strip_prefix('<')?.strip_suffix("/>")?.trim_end();
            crate::htmlmark::parse_open_tag(&format!("<{inner}>"))
        });
    match tag.as_deref() {
        // A browser reads `</br>` as `<br>` too.
        Some("br") => InlineAtom::Break,
        Some(t) if KEPT_TAGS.contains(&t) => InlineAtom::Hidden,
        _ => InlineAtom::Source,
    }
}

/// The text of a CommonMark autolink between its angle brackets: an absolute
/// URI (scheme of 2-32 characters, no spaces or `<`/`>`) or an email address.
fn autolink_text(inner: &str) -> Option<&str> {
    if inner.is_empty() || inner.contains(|c: char| c.is_whitespace() || c.is_control() || c == '<' || c == '>') {
        return None;
    }
    if let Some(colon) = inner.find(':') {
        let scheme = &inner[..colon];
        let ok = (2..=32).contains(&scheme.len())
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        return ok.then_some(inner);
    }
    let (local, domain) = inner.split_once('@')?;
    let local_ok = !local.is_empty() && local.chars().all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c));
    let domain_ok = !domain.is_empty()
        && domain.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    (local_ok && domain_ok).then_some(inner)
}

// ---------------------------------------------------------------------------
// Restricted HTML subset & plain HTML table parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Open {
        name: String,
        self_close: bool,
        attrs: Vec<(String, String)>,
    },
    Close {
        name: String,
    },
    Comment,
    Text(String),
}

fn parse_html_or_table_with_tags(source: &str, depth: Option<usize>) -> (RawView, Vec<TaggedSpan>) {
    let Some((tokens, spans)) = tokenize_html_with(source, false) else {
        return (RawView::Fallback, Vec::new());
    };
    if let Some(table) = try_parse_html_table(source, &tokens, &spans, false) {
        return (RawView::Table(table), Vec::new());
    }
    if let Some((blocks, tags)) = parse_html_tokens_with_tags(source, tokens.clone(), &spans) {
        return (RawView::Html(blocks), tags.into_iter().map(TaggedSpan::fold).collect());
    }
    // Beyond the subset above: what the sanitized page shows, read into the
    // note's own blocks; a lone wrapper tag (`<div>`, `</div>`) shows nothing.
    let mut conv = Conv::new(source, &tokens, &spans, depth.unwrap_or(1));
    match conv.html_blocks(None) {
        Some(blocks) if blocks.is_empty() => (RawView::Html(vec![HtmlBlock::CommentOnly]), Vec::new()),
        Some(blocks) => (RawView::Html(blocks), conv.inner_spans),
        None => (RawView::Fallback, Vec::new()),
    }
}

/// Parses clipboard HTML (`CF_HTML` fragment or full HTML snippet) into
/// Marklore blocks, stripping metadata/style wrappers and converting tables to
/// GFM tables. Returns `None` when nothing convertible is present.
pub fn parse_clipboard_html(html: &str) -> Option<Vec<Block>> {
    let (mut tokens, mut spans) = tokenize_html_with(html, true)?;
    let table = table_around_part(html, &tokens);
    let html = table.as_deref().unwrap_or(html);
    if table.is_some() {
        (tokens, spans) = tokenize_html_with(html, true)?;
    }
    let blocks = Conv::for_clipboard(html, &tokens, &spans).blocks(None)?;
    (!blocks.is_empty()).then_some(blocks)
}

/// A clipboard fragment that begins inside a table (Excel's starts after the
/// `<table>` tag) with that table's tags put back around it. `None` for any
/// other fragment, and for a single cell, which is pasted as its text.
fn table_around_part(html: &str, tokens: &[Token]) -> Option<String> {
    let first = tokens.iter().find(|t| match t {
        Token::Comment => false,
        Token::Text(text) => !text.trim().is_empty(),
        _ => true,
    });
    let Some(Token::Open { name, .. }) = first else { return None };
    let in_row = matches!(name.as_str(), "td" | "th");
    if !in_row && !matches!(name.as_str(), "col" | "colgroup" | "thead" | "tbody" | "tfoot" | "tr") {
        return None;
    }
    let cells = tokens.iter().filter(|t| matches!(t, Token::Open { name, .. } if name == "td" || name == "th")).count();
    if cells < 2 {
        return None;
    }
    let row_ended = tokens.iter().rev().find_map(|t| match t {
        Token::Open { name, .. } if name == "tr" => Some(false),
        Token::Close { name } if name == "tr" => Some(true),
        _ => None,
    });
    let open = if in_row { "<tr>" } else { "" };
    let close = if row_ended == Some(true) { "" } else { "</tr>" };
    Some(format!("<table>{open}{html}{close}</table>"))
}

/// Decodes HTML character references as a browser does in text and in
/// attribute values: every HTML5 named reference (the table CommonMark
/// uses, through the Markdown reader) and numeric ones.
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match entity_at(rest) {
            Some((len, decoded)) => {
                out.push_str(&decoded);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character reference `text` starts with: its length and what it names.
pub(crate) fn entity_at(text: &str) -> Option<(usize, String)> {
    let entity = text.strip_prefix('&')?;
    let semi = entity.as_bytes().iter().take(33).position(|&b| b == b';')?;
    Some((semi + 2, decode_one_entity(&entity[..semi])?))
}

fn decode_one_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) if !hex.is_empty() && hex.len() <= 8 => u32::from_str_radix(hex, 16).ok()?,
            None if !num.is_empty() && num.len() <= 9 && num.bytes().all(|b| b.is_ascii_digit()) => num.parse().ok()?,
            _ => return None,
        };
        let ch = char::from_u32(code).filter(|&c| c != '\0').unwrap_or('\u{FFFD}');
        return Some(ch.to_string());
    }
    if entity.is_empty() || !entity.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let reference = format!("&{entity};");
    let mut text = String::new();
    for event in pulldown_cmark::Parser::new(&reference) {
        if let pulldown_cmark::Event::Text(t) = event {
            text.push_str(&t);
        }
    }
    (text != reference && !text.is_empty()).then_some(text)
}

pub(crate) fn visit_attrs<'a>(
    s: &'a str,
    mut f: impl FnMut(&'a str, Option<&'a str>) -> bool,
) -> Option<bool> {
    let s = s.trim();
    let bytes = s.as_bytes();
    // A trailing slash can end a name but stays in an unquoted value.
    let name_limit = s.strip_suffix('/').map_or(bytes.len(), |s| s.trim_end().len());
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= name_limit {
            return Some(i < bytes.len());
        }
        let name_start = i;
        while i < name_limit && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &s[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                val = Some(&s[vstart..i]);
                i += 1;
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(&s[vstart..i]);
            }
        }
        if !name.is_empty() && f(name, val) {
            break;
        }
    }
    Some(false)
}

fn parse_attrs(s: &str) -> Option<(Vec<(String, String)>, bool)> {
    let mut attrs = Vec::new();
    let self_close = visit_attrs(s, |name, val| {
        attrs.push((name.to_ascii_lowercase(), val.map(decode_entities).unwrap_or_default()));
        false
    })?;
    Some((attrs, self_close))
}

pub(crate) fn starts_open_tag(bytes: &[u8], lt: usize) -> bool {
    bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic)
}

pub(crate) fn read_open_tag_header(src: &str, lt: usize) -> Option<(usize, &str, &str)> {
    let gt = find_tag_end(src, lt + 1)?;
    let inner = src[lt + 1..gt].trim();
    let name_end = inner.find(|c: char| c.is_ascii_whitespace() || c == '/').unwrap_or(inner.len());
    Some((gt, &inner[..name_end], &inner[name_end..]))
}

#[cfg(test)]
thread_local! {
    static TAG_END_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    #[cfg(test)]
    TAG_END_SCANS.set(TAG_END_SCANS.get() + 1);
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_close_tag_end(src: &str, from: usize, name: &str) -> usize {
    let lower = src[from..].to_ascii_lowercase();
    let needle = format!("</{name}");
    if let Some(rel) = lower.find(&needle) {
        let after = from + rel + needle.len();
        if let Some(gt) = src[after..].find('>') {
            return after + gt + 1;
        }
    }
    src.len()
}

/// The tokens of `src` and the source range of each.
fn tokenize_html_with(src: &str, clipboard: bool) -> Option<(Vec<Token>, Vec<Range<usize>>)> {
    let mut tokens = Vec::new();
    let mut spans = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // A `<` not starting a tag (`a < b`) is text, as a browser reads it.
        let tag_start = bytes[i] == b'<'
            && (starts_open_tag(bytes, i) || matches!(bytes.get(i + 1), Some(b'/' | b'!' | b'?')));
        if tag_start {
            if src[i..].starts_with("<!--") {
                let end = src[i + 4..].find("-->")?;
                tokens.push(Token::Comment);
                spans.push(i..i + 4 + end + 3);
                i += 4 + end + 3;
                continue;
            }
            if src[i..].starts_with("<!") || src[i..].starts_with("<?") {
                if clipboard {
                    let gt = find_tag_end(src, i + 2)?;
                    i = gt + 1;
                    continue;
                }
                return None;
            }
            let (gt, token) = if bytes[i + 1] == b'/' {
                let gt = find_tag_end(src, i + 1)?;
                let name = src[i + 2..gt].trim().to_ascii_lowercase();
                if name.is_empty() || name.contains(char::is_whitespace) || (!clipboard && !is_allowed_tag(&name)) {
                    if clipboard {
                        i = gt + 1;
                        continue;
                    }
                    return None;
                }
                (gt, Token::Close { name })
            } else {
                let (gt, name, attrs) = read_open_tag_header(src, i)?;
                let name = name.to_ascii_lowercase();
                if !clipboard && !is_allowed_tag(&name) {
                    if clipboard {
                        i = gt + 1;
                        continue;
                    }
                    return None;
                }
                let (attrs, self_close) = parse_attrs(attrs)?;
                if clipboard && matches!(name.as_str(), "style" | "script" | "head" | "title" | "noscript") {
                    i = if self_close { gt + 1 } else { find_close_tag_end(src, gt + 1, &name) };
                    continue;
                }
                if clipboard && matches!(name.as_str(), "meta" | "link" | "base") {
                    i = gt + 1;
                    continue;
                }
                (gt, Token::Open { name, self_close, attrs })
            };
            tokens.push(token);
            spans.push(i..gt + 1);
            i = gt + 1;
        } else {
            let from = i + src[i..].chars().next().map_or(1, char::len_utf8);
            let next_lt = src[from..].find('<').map(|p| from + p).unwrap_or(src.len());
            tokens.push(Token::Text(decode_entities(&src[i..next_lt])));
            spans.push(i..next_lt);
            i = next_lt;
        }
    }
    Some((tokens, spans))
}

/// The `<img>` tags of the HTML `source`, in order, with the byte offset each
/// starts at. None from HTML that is shown as source because of its tags, and
/// none inside what the conversion shows as code text: `pre` (`Conv::pre`) and
/// `code`, `samp`, `tt` in a line (`Conv::inlines`).
pub(crate) fn html_images(source: &str) -> Vec<(usize, ImageSpec)> {
    let (tokens, spans) = tokenize_html_with(source, false).unwrap_or_default();
    // The code elements a place stands in. Inside `pre` only `pre` counts.
    let mut open: Vec<&str> = Vec::new();
    let mut images = Vec::new();
    for (token, span) in tokens.iter().zip(spans) {
        let in_pre = open.last() == Some(&"pre");
        match token {
            Token::Open { name, self_close, .. } => match name.as_str() {
                "img" if open.is_empty() => {
                    if let Some(image) = parse_img_tag(&source[span.clone()]) {
                        images.push((span.start, image));
                    }
                }
                "pre" if !*self_close => open.push("pre"),
                "code" | "samp" | "tt" if !*self_close && !in_pre => open.push(name.as_str()),
                _ => {}
            },
            // An end tag ends the element it names; a stray one ends nothing.
            Token::Close { name } if !in_pre || name.as_str() == "pre" => {
                if let Some(at) = open.iter().rposition(|tag| *tag == name.as_str()) {
                    open.truncate(at);
                }
            }
            _ => {}
        }
    }
    images
}

fn is_inline_tag(name: &str) -> bool {
    matches!(name, "br" | "b" | "strong" | "i" | "em" | "sub" | "sup" | "span" | "img")
}

/// Tags the sanitizer keeps that are read here; any other makes the block
/// show its source.
fn is_allowed_tag(name: &str) -> bool {
    is_inline_tag(name) || KEPT_TAGS.contains(&name) || matches!(name, "hr" | "input" | "caption" | "col" | "colgroup")
}

#[derive(Clone, Copy)]
struct HtmlStyle {
    marks: Marks,
    sub: bool,
    sup: bool,
}

fn collapse_html_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn push_html_text(run: &mut Vec<HtmlInline>, raw: &str, style: HtmlStyle) {
    let collapsed = collapse_html_ws(raw);
    if collapsed.is_empty() {
        return;
    }
    let slice = if run.is_empty() || matches!(run.last(), Some(HtmlInline::Break)) {
        collapsed.trim_start_matches(' ')
    } else if matches!(run.last(), Some(HtmlInline::Text { text, .. }) if text.ends_with(' ')) {
        collapsed.trim_start_matches(' ')
    } else {
        collapsed.as_str()
    };
    if slice.is_empty() {
        return;
    }
    if let Some(HtmlInline::Text { text, marks, sub, sup }) = run.last_mut() {
        if *marks == style.marks && *sub == style.sub && *sup == style.sup {
            text.push_str(slice);
            return;
        }
    }
    run.push(HtmlInline::Text {
        text: slice.to_string(),
        marks: style.marks,
        sub: style.sub,
        sup: style.sup,
    });
}

fn trim_flow_trailing(flow: &mut Vec<HtmlInline>) {
    while let Some(last) = flow.last_mut() {
        match last {
            HtmlInline::Text { text, .. } => {
                let t = text.trim_end_matches(' ');
                if t.is_empty() {
                    flow.pop();
                } else {
                    if t.len() < text.len() {
                        text.truncate(t.len());
                    }
                    break;
                }
            }
            _ => break,
        }
    }
}

fn flush_flow(blocks: &mut Vec<HtmlBlock>, flow: &mut Vec<HtmlInline>) {
    trim_flow_trailing(flow);
    if !flow.is_empty() {
        blocks.push(HtmlBlock::Flow(std::mem::take(flow)));
    }
}

/// Parses a compact `<details><summary>…</summary>` label that holds only
/// plain text (no HTML tags) as inline Markdown, matching export's raw-HTML
/// summary check so index, window, and export agree.
fn compact_summary_inlines(raw: &str) -> Option<Vec<Inline>> {
    if raw.ends_with('\\') {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('<') || (trimmed.contains("^[") && !trimmed.contains(']')) {
        return None;
    }
    if (trimmed.contains('\n') || trimmed.contains('`'))
        && !crate::export::validate_compact_summary(trimmed)
    {
        return None;
    }
    Some(parse_cell_inlines(trimmed))
}

struct HtmlParser<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    spans: &'a [Range<usize>],
    pos: usize,
    saw_comment: bool,
    details_tags: Vec<Range<usize>>,
}

impl HtmlParser<'_> {
    fn parse_inline_element(
        &mut self,
        name: &str,
        self_close: bool,
        attrs: Vec<(String, String)>,
        style: HtmlStyle,
        flow: &mut Vec<HtmlInline>,
        depth: usize,
    ) -> Option<()> {
        match name {
            "br" => flow.push(HtmlInline::Break),
            "img" => {
                let mut src = String::new();
                let mut alt = String::new();
                let mut title: Option<Arc<str>> = None;
                let mut width: Option<ImageWidth> = None;
                for (k, v) in attrs {
                    match k.as_str() {
                        "src" => src = v,
                        "alt" => alt = v.trim().to_string(),
                        "title" => {
                            if !v.is_empty() {
                                title = Some(v.into());
                            }
                        }
                        "width" => width = parse_width(&v),
                        _ => {}
                    }
                }
                flow.push(HtmlInline::Img {
                    src: src.into(),
                    alt,
                    title,
                    width,
                });
            }
            "b" | "strong" | "i" | "em" | "sub" | "sup" | "span" => {
                if name == "span" && attrs.iter().any(|(k, _)| k == "style") {
                    return None;
                }
                if self_close {
                    return Some(());
                }
                let mut next_style = style;
                match name {
                    "b" | "strong" => next_style.marks.strong = true,
                    "i" | "em" => next_style.marks.em = true,
                    "sub" => next_style.sub = true,
                    "sup" => next_style.sup = true,
                    _ => {}
                }
                self.parse_inline_tag(name, next_style, flow, depth + 1)?;
            }
            _ => return None,
        }
        Some(())
    }

    fn parse_blocks(
        &mut self,
        stop_tag: Option<&str>,
        style: HtmlStyle,
        depth: usize,
    ) -> Option<Vec<HtmlBlock>> {
        if depth >= MAX_HTML_NESTING {
            return None;
        }
        let mut blocks = Vec::new();
        let mut flow = Vec::new();

        while self.pos < self.tokens.len() {
            match self.tokens[self.pos].clone() {
                Token::Close { name } => {
                    if stop_tag == Some(name.as_str()) {
                        self.pos += 1;
                        flush_flow(&mut blocks, &mut flow);
                        return Some(blocks);
                    }
                    return None;
                }
                Token::Comment => {
                    self.saw_comment = true;
                    self.pos += 1;
                }
                Token::Text(t) => {
                    self.pos += 1;
                    push_html_text(&mut flow, &t, style);
                }
                Token::Open { name, self_close, attrs } => {
                    self.pos += 1;
                    match name.as_str() {
                        "br" => {
                            if !flow.is_empty() {
                                flow.push(HtmlInline::Break);
                            }
                        }
                        "img" | "b" | "strong" | "i" | "em" | "sub" | "sup" | "span" => {
                            self.parse_inline_element(&name, self_close, attrs, style, &mut flow, depth)?;
                        }
                        "div" | "p" | "center" => {
                            flush_flow(&mut blocks, &mut flow);
                            if !self_close {
                                let align = element_wrap_align(&name, &attrs).map(|w| w.text);
                                let inner = self.parse_blocks(Some(&name), style, depth + 1)?;
                                match align {
                                    Some(a) => blocks.push(HtmlBlock::Aligned {
                                        align: if a == Align::None { Align::Left } else { a },
                                        blocks: inner,
                                    }),
                                    None => blocks.extend(inner),
                                }
                            }
                        }
                        "details" => {
                            let tag_pos = self.pos - 1;
                            flush_flow(&mut blocks, &mut flow);
                            blocks.push(self.parse_details_elem(tag_pos, self_close, &attrs, style, depth + 1)?);
                        }
                        _ => return None,
                    }
                }
            }
        }

        if stop_tag.is_some() {
            return None;
        }
        flush_flow(&mut blocks, &mut flow);
        Some(blocks)
    }

    fn parse_details_elem(
        &mut self,
        tag_pos: usize,
        self_close: bool,
        attrs: &[(String, String)],
        style: HtmlStyle,
        depth: usize,
    ) -> Option<HtmlBlock> {
        let open = attrs.iter().any(|(k, _)| k == "open");
        if let Some(span) = self.spans.get(tag_pos) {
            self.details_tags.push(span.clone());
        }
        let (summary, summary_inlines, body) = if self_close { Default::default() } else { self.parse_details(style, depth)? };
        Some(HtmlBlock::Details { open, summary, summary_inlines, body })
    }

    fn parse_inline_tag(
        &mut self,
        tag: &str,
        style: HtmlStyle,
        flow: &mut Vec<HtmlInline>,
        depth: usize,
    ) -> Option<()> {
        if depth >= MAX_HTML_NESTING {
            return None;
        }
        while self.pos < self.tokens.len() {
            match self.tokens[self.pos].clone() {
                Token::Close { name } => {
                    if name == tag {
                        self.pos += 1;
                        return Some(());
                    }
                    return None;
                }
                Token::Comment => {
                    self.saw_comment = true;
                    self.pos += 1;
                }
                Token::Text(t) => {
                    self.pos += 1;
                    push_html_text(flow, &t, style);
                }
                Token::Open { name, self_close, attrs } => {
                    self.pos += 1;
                    self.parse_inline_element(&name, self_close, attrs, style, flow, depth)?;
                }
            }
        }
        None
    }

    fn parse_details(&mut self, style: HtmlStyle, depth: usize) -> Option<(Vec<HtmlInline>, Option<Vec<Inline>>, Vec<HtmlBlock>)> {
        if depth >= MAX_HTML_NESTING {
            return None;
        }
        let mut summary: Option<(Vec<HtmlInline>, Option<Vec<Inline>>)> = None;
        let mut body_blocks = Vec::new();
        let mut flow = Vec::new();
        let mut skipped_comment = false;

        while self.pos < self.tokens.len() {
            match self.tokens[self.pos].clone() {
                Token::Close { name } if name == "details" => {
                    self.pos += 1;
                    flush_flow(&mut body_blocks, &mut flow);
                    let (sflow, sinl) = summary.unwrap_or_default();
                    return Some((sflow, sinl, body_blocks));
                }
                Token::Close { .. } => return None,
                Token::Comment => {
                    self.saw_comment = true;
                    skipped_comment = true;
                    self.pos += 1;
                }
                Token::Text(t) => {
                    self.pos += 1;
                    push_html_text(&mut flow, &t, style);
                }
                Token::Open { name, self_close, attrs } => {
                    self.pos += 1;
                    match name.as_str() {
                        "summary" => {
                            if summary.is_some() {
                                return None;
                            }
                            let is_first_child = !skipped_comment && body_blocks.is_empty() && flow.is_empty();
                            let open_end = self.spans.get(self.pos - 1).map_or(0, |s| s.end);
                            let start_tok = self.pos;
                            let mut sflow = Vec::new();
                            let mut inlines = None;
                            if !self_close {
                                self.parse_inline_tag("summary", style, &mut sflow, depth + 1)?;
                                trim_flow_trailing(&mut sflow);
                                let close_tok = self.pos.saturating_sub(1);
                                let close_start = self.spans.get(close_tok).map_or(open_end, |s| s.start);
                                let plain_only = is_first_child
                                    && self.pos > start_tok
                                    && self.tokens[start_tok..close_tok]
                                        .iter()
                                        .all(|t| matches!(t, Token::Text(_)));
                                if plain_only {
                                    inlines = self.src.get(open_end..close_start).and_then(compact_summary_inlines);
                                }
                            }
                            summary = Some((sflow, inlines));
                        }
                        "div" | "p" | "center" => {
                            flush_flow(&mut body_blocks, &mut flow);
                            if !self_close {
                                let inner = self.parse_blocks(Some(&name), style, depth + 1)?;
                                if name == "center" {
                                    body_blocks.push(HtmlBlock::Aligned {
                                        align: Align::Center,
                                        blocks: inner,
                                    });
                                } else {
                                    body_blocks.extend(inner);
                                }
                            }
                        }
                        "details" => {
                            let tag_pos = self.pos - 1;
                            flush_flow(&mut body_blocks, &mut flow);
                            body_blocks.push(self.parse_details_elem(tag_pos, self_close, &attrs, style, depth + 1)?);
                        }
                        _ => self.parse_inline_element(&name, self_close, attrs, style, &mut flow, depth)?,
                    }
                }
            }
        }
        None
    }
}

fn parse_html_tokens_with_tags(source: &str, tokens: Vec<Token>, spans: &[Range<usize>]) -> Option<(Vec<HtmlBlock>, Vec<Range<usize>>)> {
    let mut parser = HtmlParser {
        src: source,
        tokens,
        spans,
        pos: 0,
        saw_comment: false,
        details_tags: Vec::new(),
    };
    let blocks = parser.parse_blocks(
        None,
        HtmlStyle {
            marks: Marks::default(),
            sub: false,
            sup: false,
        },
        0,
    )?;
    if blocks.is_empty() && parser.saw_comment {
        return Some((vec![HtmlBlock::CommentOnly], Vec::new()));
    }
    if blocks.is_empty() {
        return None;
    }
    Some((blocks, parser.details_tags))
}

/// A standalone `<table>` (`<caption>` aside; `<thead>`/`<tbody>`/`<tfoot>`,
/// `<tr>`, `<th>`/`<td>`) whose cells hold inline HTML, as a `TableView`.
fn try_parse_html_table(src: &str, tokens: &[Token], spans: &[Range<usize>], clipboard: bool) -> Option<TableView> {
    let skip_blank = |p: &mut usize| {
        while matches!(tokens.get(*p), Some(Token::Comment)) || matches!(tokens.get(*p), Some(Token::Text(t)) if t.trim().is_empty()) {
            *p += 1;
        }
    };
    let mut p = 0usize;
    skip_blank(&mut p);
    if !matches!(tokens.get(p), Some(Token::Open { name, self_close: false, .. }) if name == "table") {
        return None;
    }
    let mut conv = if clipboard {
        Conv::for_clipboard(src, tokens, spans)
    } else {
        Conv::new(src, tokens, spans, 1)
    };
    conv.pos = p + 1;
    let mut header_row: Option<Vec<Vec<Inline>>> = None;
    let mut body_rows: Vec<Vec<Vec<Inline>>> = Vec::new();
    loop {
        skip_blank(&mut conv.pos);
        match tokens.get(conv.pos)? {
            Token::Close { name } if name == "table" => break,
            Token::Open { name, .. } if matches!(name.as_str(), "thead" | "tbody" | "tfoot") => conv.pos += 1,
            Token::Close { name } if matches!(name.as_str(), "thead" | "tbody" | "tfoot") => conv.pos += 1,
            Token::Open { name, self_close, .. } if clipboard && name == "colgroup" => {
                conv.pos += 1;
                if !self_close {
                    while let Some(tok) = tokens.get(conv.pos) {
                        conv.pos += 1;
                        if matches!(tok, Token::Close { name } if name == "colgroup") {
                            break;
                        }
                    }
                }
            }
            Token::Open { name, .. } | Token::Close { name } if clipboard && name == "col" => conv.pos += 1,
            Token::Open { name, self_close: false, .. } if name == "tr" => {
                conv.pos += 1;
                let (cells, all_th) = parse_html_tr(&mut conv)?;
                if all_th && header_row.is_none() && body_rows.is_empty() {
                    header_row = Some(cells);
                } else {
                    body_rows.push(cells);
                }
            }
            _ => return None,
        }
    }
    conv.pos += 1;
    skip_blank(&mut conv.pos);
    if conv.pos < tokens.len() {
        return None;
    }
    let ncols = header_row.iter().chain(&body_rows).map(Vec::len).max().filter(|&n| n > 0)?;
    let mut header = header_row.unwrap_or_default();
    if !header.is_empty() {
        header.resize_with(ncols, Vec::new);
    }
    for row in &mut body_rows {
        row.resize_with(ncols, Vec::new);
    }
    Some(TableView { align: vec![Align::None; ncols], header, rows: body_rows })
}

/// The cells of a `<tr>` (its start tag read), and whether all are `<th>`.
fn parse_html_tr(conv: &mut Conv) -> Option<(Vec<Vec<Inline>>, bool)> {
    let mut cells = Vec::new();
    let mut all_th = true;
    loop {
        match conv.tokens.get(conv.pos)? {
            Token::Comment => conv.pos += 1,
            Token::Text(t) if t.trim().is_empty() => conv.pos += 1,
            Token::Close { name } if name == "tr" => {
                conv.pos += 1;
                let all_th = !cells.is_empty() && all_th;
                return Some((cells, all_th));
            }
            Token::Open { name, self_close, .. } if name == "th" || name == "td" => {
                let (name, self_close) = (name.clone(), *self_close);
                conv.pos += 1;
                all_th &= name == "th";
                let mut cell = Vec::new();
                if !self_close {
                    conv.inlines(&name, Marks::default(), &mut cell)?;
                }
                cells.push(tidy(cell));
            }
            _ => return None,
        }
    }
}

/// Elements that make blocks of their own on the page.
fn is_html_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div" | "section" | "article" | "aside" | "header" | "footer" | "main" | "nav" | "address" | "center"
            | "hgroup" | "figure" | "figcaption" | "dl" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul"
            | "ol" | "li" | "blockquote" | "pre" | "table" | "details" | "summary" | "hr"
    )
}

/// Whether the sanitizer keeps `href` as a link (`ALLOWED_URI_REGEXP` in
/// `src/markdown.js`: `http(s)`, `mailto`, `tel`, a drive path, or no scheme).
fn uri_allowed(href: &str) -> bool {
    let h: String = href.chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect::<String>().to_ascii_lowercase();
    let b = h.as_bytes();
    if b.is_empty() || ["https:", "http:", "mailto:", "tel:"].iter().any(|p| h.starts_with(p)) {
        return !b.is_empty();
    }
    if !b[0].is_ascii_lowercase() || (b.len() > 2 && b[1] == b':' && matches!(b[2], b'/' | b'\\')) {
        return true;
    }
    let n = b.iter().take_while(|c| c.is_ascii_lowercase() || matches!(c, b'+' | b'.' | b'-')).count();
    n == b.len() || b[n] != b':'
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Parses the effective `text-align` value from an inline CSS `style` attribute.
/// Returns `None` when no `text-align` declaration is present (or it is `inherit`).
fn parse_style_text_align(style: &str) -> Option<Align> {
    let mut found = None;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        if !k.trim().eq_ignore_ascii_case("text-align") {
            continue;
        }
        let mut val = v.trim();
        if let Some(prefix) = val.strip_suffix("!important").or_else(|| {
            let n = val.len();
            (n >= 10 && val[n - 10..].eq_ignore_ascii_case("!important")).then(|| &val[..n - 10])
        }) {
            val = prefix.trim();
        }
        match val.to_ascii_lowercase().as_str() {
            "left" | "start" => found = Some(Align::Left),
            "center" => found = Some(Align::Center),
            "right" | "end" => found = Some(Align::Right),
            "justify" | "initial" | "unset" => found = Some(Align::None),
            "inherit" => found = None,
            _ => {}
        }
    }
    found
}

fn parse_attr_align(val: &str, allow_middle: bool) -> Option<Align> {
    match val.trim().to_ascii_lowercase().as_str() {
        "left" => Some(Align::Left),
        "center" => Some(Align::Center),
        "middle" if allow_middle => Some(Align::Center),
        "right" => Some(Align::Right),
        "justify" => Some(Align::None),
        _ => None,
    }
}

/// Alignment honoured by Electron/Chromium on an HTML element:
/// - `style="text-align: left|start|center|right|end|justify|initial|unset"` on any block wrapper
/// - `<center>` (presentational `-webkit-center`)
/// - `align="left|center|middle|right|justify"` on `div` (presentational `-webkit-*`)
/// - `align="left|center|right|justify"` on `p` and `h1`..`h6` (text-align only)
fn element_wrap_align(name: &str, attrs: &[(String, String)]) -> Option<WrapAlign> {
    if let Some(sa) = attr(attrs, "style").and_then(parse_style_text_align) {
        return Some(WrapAlign { text: sa, block: Align::None });
    }
    if name == "center" {
        return Some(WrapAlign { text: Align::Center, block: Align::Center });
    }
    if name == "div" {
        return attr(attrs, "align")
            .and_then(|v| parse_attr_align(v, true))
            .map(|a| WrapAlign { text: a, block: a });
    }
    if matches!(name, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        return attr(attrs, "align")
            .and_then(|v| parse_attr_align(v, false))
            .map(|a| WrapAlign { text: a, block: Align::None });
    }
    None
}

/// HTML block container tags that stay open across blank lines in HTML5 / Electron
/// (`<p>` is excluded because HTML5 implicitly closes `<p>` before any block element).
pub fn is_html_wrapper_container(name: &str) -> bool {
    matches!(
        name,
        "div" | "center" | "section" | "article" | "aside" | "header" | "footer" | "main" | "nav" | "figure"
    )
}

/// Advances an open HTML wrapper stack across one `RawKind::Html` block's tags.
pub fn advance_html_wrapper_stack(source: &str, stack: &mut Vec<(String, WrapAlign)>, base: WrapAlign) {
    if crate::columns::is_columns(source) || crate::imglayout::is_html_image_line(source) {
        return;
    }
    let Some((tokens, _)) = tokenize_html_with(source, false) else {
        return;
    };
    for tok in tokens {
        match tok {
            Token::Open { name, self_close: false, attrs } if is_html_wrapper_container(&name) => {
                let parent = stack.last().map_or(base, |(_, a)| *a);
                let next = element_wrap_align(&name, &attrs).unwrap_or(parent);
                stack.push((name, next));
            }
            Token::Close { name } if is_html_wrapper_container(&name) => {
                if let Some(pos) = stack.iter().rposition(|(t, _)| t == &name) {
                    stack.truncate(pos);
                }
            }
            _ => {}
        }
    }
}

/// Computes the inherited HTML wrapper alignment entering each of `blocks`, which follow one another.
pub fn wrapper_aligns<'a>(blocks: impl Iterator<Item = &'a Block> + Clone, inherited: WrapAlign) -> Vec<WrapAlign> {
    if !blocks.clone().any(|b| matches!(b, Block::Raw { kind: RawKind::Html, .. })) {
        return blocks.map(|_| inherited).collect();
    }
    let mut stack: Vec<(String, WrapAlign)> = Vec::new();
    blocks
        .map(|block| {
            let align = stack.last().map_or(inherited, |(_, a)| *a);
            if let Block::Raw { kind: RawKind::Html, source, .. } = block {
                advance_html_wrapper_stack(source, &mut stack, inherited);
            }
            align
        })
        .collect()
}

/// [`wrapper_aligns`] of the blocks of a container.
pub fn block_wrapper_aligns(blocks: &[Block], inherited: WrapAlign) -> Vec<WrapAlign> {
    wrapper_aligns(blocks.iter(), inherited)
}

/// [`wrapper_aligns`] of the top-level blocks of a note.
pub fn entry_wrapper_aligns(entries: &[crate::doc::Entry]) -> Vec<WrapAlign> {
    wrapper_aligns(entries.iter().map(|e| &e.block), WrapAlign::default())
}

/// Spaces as the page shows them: none at the start of a line or after
/// another space, none at the end.
fn tidy(mut inlines: Vec<Inline>) -> Vec<Inline> {
    fn squeeze(v: &mut [Inline], space_before: &mut bool) {
        for i in v {
            match i {
                Inline::Text { text, .. } => {
                    if *space_before {
                        *text = text.trim_start_matches(' ').to_string();
                    }
                    if !text.is_empty() {
                        *space_before = text.ends_with(' ');
                    }
                }
                Inline::HardBreak => *space_before = true,
                Inline::Link { children, .. } | Inline::Html { children, .. } => squeeze(children, space_before),
                _ => *space_before = false,
            }
        }
    }
    fn trim_end(v: &mut [Inline]) -> bool {
        match v.last_mut() {
            Some(Inline::Text { text, .. }) => {
                text.truncate(text.trim_end_matches(' ').len());
                !text.is_empty() || { let n = v.len(); trim_end(&mut v[..n - 1]) }
            }
            Some(Inline::Link { children, .. } | Inline::Html { children, .. }) => trim_end(children),
            _ => true,
        }
    }
    squeeze(&mut inlines, &mut true);
    trim_end(&mut inlines);
    normalise_inlines(&mut inlines);
    inlines
}

fn flush_para(out: &mut Vec<Block>, run: &mut Vec<Inline>) {
    let inlines = tidy(std::mem::take(run));
    if !inlines.is_empty() {
        out.push(Block::Paragraph(inlines));
    }
}

/// Reads sanitized HTML into the note's own blocks and inlines, as the page
/// lays it out (the subset `HtmlParser` does not draw). An element read
/// nowhere here makes it `None`; end tags are forgiven as a browser does
/// (an element left open ends with its parent, a stray end tag is dropped).
fn table_view_to_block(tv: TableView) -> Block {
    let ncols = tv.align.len();
    let to_cell = |inl: Vec<Inline>, align: Align, header: bool| {
        let plain = crate::write::write_cell(&inl, false);
        let text = if crate::cell::cell_inlines(&plain) == inl {
            plain
        } else {
            crate::write::write_cell(&inl, true)
        };
        crate::table::Cell { text, align, header }
    };
    let mut rows = Vec::new();
    let mut body = tv.rows.into_iter();
    if !tv.header.is_empty() {
        rows.push(tv.header.into_iter().zip(&tv.align).map(|(c, &a)| to_cell(c, a, true)).collect());
    } else if let Some(first) = body.next() {
        rows.push(first.into_iter().zip(&tv.align).map(|(c, &a)| to_cell(c, a, true)).collect());
    } else {
        rows.push((0..ncols).map(|i| crate::table::Cell { text: String::new(), align: tv.align[i], header: true }).collect());
    }
    for row in body {
        rows.push(row.into_iter().zip(&tv.align).map(|(c, &a)| to_cell(c, a, false)).collect());
    }
    let table = crate::table::Table { padded: false, rows };
    Block::raw(crate::table::write_table(None, &table), RawKind::Table)
}

struct Conv<'a> {
    src: &'a str,
    tokens: &'a [Token],
    spans: &'a [Range<usize>],
    pos: usize,
    /// Elements open around `pos`.
    open: Vec<String>,
    clipboard: bool,
    quote_depth: usize,
    inner_spans: Vec<TaggedSpan>,
}

impl<'a> Conv<'a> {
    fn new(src: &'a str, tokens: &'a [Token], spans: &'a [Range<usize>], quote_depth: usize) -> Self {
        Self { src, tokens, spans, pos: 0, open: Vec::new(), clipboard: false, quote_depth, inner_spans: Vec::new() }
    }

    fn for_clipboard(src: &'a str, tokens: &'a [Token], spans: &'a [Range<usize>]) -> Self {
        Self { src, tokens, spans, pos: 0, open: Vec::new(), clipboard: true, quote_depth: 1, inner_spans: Vec::new() }
    }

    /// At the end tag `name`: whether it ends the element being read (taken
    /// when it is `stop`, left for the parent it belongs to otherwise).
    fn ends(&mut self, name: &str, stop: Option<&str>) -> bool {
        if stop == Some(name) {
            self.pos += 1;
            return true;
        }
        if self.open.iter().any(|o| o == name) {
            return true;
        }
        self.pos += 1;
        false
    }

    /// Blocks up to the end of `stop` (or of the source).
    fn blocks(&mut self, stop: Option<&str>) -> Option<Vec<Block>> {
        if self.open.len() >= MAX_HTML_NESTING {
            return None;
        }
        self.open.extend(stop.map(String::from));
        let (mut out, mut run) = (Vec::new(), Vec::new());
        let done = loop {
            match self.tokens.get(self.pos) {
                None => break Some(()),
                Some(Token::Close { name }) => {
                    if self.ends(&name.clone(), stop) {
                        break Some(());
                    }
                }
                // `<li>` ends the item before it.
                Some(Token::Open { name, .. }) if name == "li" && stop == Some("li") => break Some(()),
                Some(Token::Open { name, self_close, attrs })
                    if is_html_block(name) || (self.clipboard && matches!(name.as_str(), "html" | "body")) =>
                {
                    let (name, self_close, attrs) = (name.clone(), *self_close, attrs.clone());
                    flush_para(&mut out, &mut run);
                    self.pos += 1;
                    if self.block(&name, self_close, &attrs, &mut out).is_none() {
                        break None;
                    }
                }
                Some(_) => {
                    if self.inline(&mut run, Marks::default()).is_none() {
                        break None;
                    }
                }
            }
        };
        if stop.is_some() {
            self.open.pop();
        }
        done?;
        flush_para(&mut out, &mut run);
        Some(out)
    }

    /// Blocks up to the end of `stop`, preserving `HtmlBlock::Aligned` wrappers.
    fn html_blocks(&mut self, stop: Option<&str>) -> Option<Vec<HtmlBlock>> {
        if self.open.len() >= MAX_HTML_NESTING {
            return None;
        }
        self.open.extend(stop.map(String::from));
        let mut out: Vec<HtmlBlock> = Vec::new();
        let mut pending: Vec<Block> = Vec::new();
        let mut run: Vec<Inline> = Vec::new();
        let flush_pending = |out: &mut Vec<HtmlBlock>, pending: &mut Vec<Block>, run: &mut Vec<Inline>| {
            flush_para(pending, run);
            if !pending.is_empty() {
                out.push(HtmlBlock::Blocks(std::mem::take(pending)));
            }
        };
        let done = loop {
            match self.tokens.get(self.pos) {
                None => break Some(()),
                Some(Token::Close { name }) => {
                    if self.ends(&name.clone(), stop) {
                        break Some(());
                    }
                }
                Some(Token::Open { name, .. }) if name == "li" && stop == Some("li") => break Some(()),
                Some(Token::Open { name, self_close, attrs }) if is_html_block(name) => {
                    let (name, self_close, attrs) = (name.clone(), *self_close, attrs.clone());
                    let aligned = (!self_close).then(|| element_wrap_align(&name, &attrs)).flatten();
                    if let Some(wa) = aligned {
                        flush_pending(&mut out, &mut pending, &mut run);
                        self.pos += 1;
                        let eff = if wa.text == Align::None { Align::Left } else { wa.text };
                        let inner = if is_html_wrapper_container(&name) || name == "p" {
                            match self.html_blocks(Some(&name)) {
                                Some(v) => v,
                                None => break None,
                            }
                        } else {
                            let mut h = Vec::new();
                            if self.block(&name, false, &attrs, &mut h).is_none() {
                                break None;
                            }
                            if h.is_empty() { Vec::new() } else { vec![HtmlBlock::Blocks(h)] }
                        };
                        if !inner.is_empty() {
                            out.push(HtmlBlock::Aligned { align: eff, blocks: inner });
                        }
                    } else {
                        flush_para(&mut pending, &mut run);
                        self.pos += 1;
                        if self.block(&name, self_close, &attrs, &mut pending).is_none() {
                            break None;
                        }
                    }
                }
                Some(_) => {
                    if self.inline(&mut run, Marks::default()).is_none() {
                        break None;
                    }
                }
            }
        };
        if stop.is_some() {
            self.open.pop();
        }
        done?;
        flush_pending(&mut out, &mut pending, &mut run);
        Some(out)
    }

    /// The block element `name`, its start tag read.
    fn block(&mut self, name: &str, self_close: bool, attrs: &[(String, String)], out: &mut Vec<Block>) -> Option<()> {
        match name {
            "hr" => out.push(Block::raw("---", RawKind::Rule)),
            // A closed tag alone is a fold with nothing in it, as in `HtmlParser`.
            "details" => {
                if let Some(span) = self.spans.get(self.pos - 1) {
                    self.inner_spans.push(TaggedSpan::fold(span.clone()));
                }
                let mut children = vec![Block::empty_paragraph()];
                if !self_close {
                    let mut summary = Vec::new();
                    let mut skipped_comment = false;
                    while matches!(self.tokens.get(self.pos), Some(Token::Comment))
                        || matches!(self.tokens.get(self.pos), Some(Token::Text(t)) if t.trim().is_empty())
                    {
                        if matches!(self.tokens.get(self.pos), Some(Token::Comment)) {
                            skipped_comment = true;
                        }
                        self.pos += 1;
                    }
                    let mut plain_summary_raw: Option<&str> = None;
                    if matches!(self.tokens.get(self.pos), Some(Token::Open { name, self_close: false, .. }) if name == "summary") {
                        let open_end = self.spans.get(self.pos).map_or(0, |s| s.end);
                        self.pos += 1;
                        let start_tok = self.pos;
                        self.open.push("details".to_string());
                        self.inlines("summary", Marks::default(), &mut summary)?;
                        self.open.pop();
                        if !self.clipboard && !skipped_comment {
                            let close_pos = self.pos.saturating_sub(1);
                            let closed_by_summary = self.pos > start_tok
                                && matches!(self.tokens.get(close_pos), Some(Token::Close { name }) if name == "summary");
                            if closed_by_summary
                                && self.tokens[start_tok..close_pos].iter().all(|t| matches!(t, Token::Text(_)))
                            {
                                let close_start = self.spans.get(close_pos).map_or(open_end, |s| s.start);
                                plain_summary_raw = self.src.get(open_end..close_start);
                            }
                        }
                    }
                    children = vec![Block::Paragraph(tidy(summary))];
                    children.extend(self.blocks(Some("details"))?);
                    let closed_by_details = matches!(
                        self.tokens.get(self.pos.saturating_sub(1)),
                        Some(Token::Close { name }) if name == "details"
                    );
                    if closed_by_details
                        && let Some(raw) = plain_summary_raw
                        && let Some(parsed) = compact_summary_inlines(raw)
                    {
                        children[0] = Block::Paragraph(tidy(parsed));
                    }
                }
                let open = attr(attrs, "open").is_some();
                let mut fold = crate::details::Fold { folded: !open, ..crate::details::Fold::new_default() };
                fold.set_open_attr(open);
                out.push(Block::Details { fold, children });
            }
            _ if self_close => {}
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let mut content = Vec::new();
                self.inlines(name, Marks::default(), &mut content)?;
                out.push(Block::Heading { level: name.as_bytes()[1] - b'0', content: tidy(content) });
            }
            "ul" | "ol" => out.push(self.list(name, attrs)?),
            "blockquote" => {
                self.quote_depth += 1;
                let inner = self.blocks(Some(name));
                self.quote_depth -= 1;
                out.push(Block::Quote(inner?));
            }
            "pre" => {
                let start = self.spans[self.pos - 1].start;
                out.push(self.pre());
                self.inner_spans.push(TaggedSpan::code(start..self.spans[self.pos - 1].end));
            }
            "table" => out.push(self.table()?),
            _ => out.extend(self.blocks(Some(name))?),
        }
        Some(())
    }

    /// A list, its start tag read: its items (a leading checkbox makes a task).
    fn list(&mut self, name: &str, attrs: &[(String, String)]) -> Option<Block> {
        if self.open.len() >= MAX_HTML_NESTING {
            return None;
        }
        self.open.push(name.to_string());
        let mut items = Vec::new();
        let done = loop {
            match self.tokens.get(self.pos) {
                None => break Some(()),
                Some(Token::Close { name: n }) => {
                    if self.ends(&n.clone(), Some(name)) {
                        break Some(());
                    }
                }
                Some(Token::Open { name: n, .. }) if n == "li" => {
                    self.pos += 1;
                    while matches!(self.tokens.get(self.pos), Some(Token::Text(t)) if t.trim().is_empty()) {
                        self.pos += 1;
                    }
                    let task = match self.tokens.get(self.pos) {
                        Some(Token::Open { name, attrs, .. }) if name == "input" && attr(attrs, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox")) => {
                            self.pos += 1;
                            Some(attr(attrs, "checked").is_some())
                        }
                        _ => None,
                    };
                    match self.blocks(Some("li")) {
                        Some(blocks) => items.push(crate::model::ListItem::new(task, blocks)),
                        None => break None,
                    }
                }
                Some(Token::Comment) => self.pos += 1,
                Some(Token::Text(t)) if t.trim().is_empty() => self.pos += 1,
                Some(_) => break None,
            }
        };
        self.open.pop();
        done?;
        let start = (name == "ol").then(|| attr(attrs, "start").and_then(|s| s.trim().parse().ok()).unwrap_or(1));
        Some(Block::List { start, marker: if start.is_some() { '.' } else { '-' }, tight: true, items })
    }

    /// Preformatted text, its start tag read, as a code block (language from
    /// `<code class="language-…">`).
    fn pre(&mut self) -> Block {
        let (mut text, mut lang, mut depth) = (String::new(), String::new(), 0usize);
        while let Some(tok) = self.tokens.get(self.pos) {
            self.pos += 1;
            match tok {
                Token::Text(t) => text.push_str(t),
                Token::Open { name, attrs, .. } => match name.as_str() {
                    "br" => text.push('\n'),
                    "pre" => depth += 1,
                    "code" if lang.is_empty() => {
                        let class = attr(attrs, "class").unwrap_or("");
                        lang = class.split_whitespace().find_map(|c| c.strip_prefix("language-")).unwrap_or("").to_string();
                    }
                    _ => {}
                },
                Token::Close { name } if name == "pre" => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let norm;
        let text_norm = if text.contains('\r') {
            norm = text.replace("\r\n", "\n");
            norm.as_str()
        } else {
            text.as_str()
        };
        let text = text_norm.strip_prefix('\n').unwrap_or(text_norm);
        let text = text.strip_suffix('\n').unwrap_or(text);
        let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat((longest + 1).max(3));
        Block::raw(format!("{fence}{lang}\n{text}\n{fence}"), RawKind::Code)
    }

    /// A table, its start tag read: kept as its own HTML, drawn as a table.
    fn table(&mut self) -> Option<Block> {
        let from = self.spans[self.pos - 1].start;
        let mut depth = 0usize;
        while let Some(tok) = self.tokens.get(self.pos) {
            self.pos += 1;
            match tok {
                Token::Open { name, self_close: false, .. } if name == "table" => depth += 1,
                Token::Close { name } if name == "table" && depth > 0 => depth -= 1,
                Token::Close { name } if name == "table" => {
                    let end = self.spans[self.pos - 1].end;
                    let source = &self.src[from..end];
                    let (tokens, spans) = tokenize_html_with(source, self.clipboard)?;
                    let tv = try_parse_html_table(source, &tokens, &spans, self.clipboard)?;
                    if self.clipboard {
                        return Some(table_view_to_block(tv));
                    }
                    if raw_depth(RawKind::Html, self.quote_depth).is_none() {
                        self.inner_spans.push(TaggedSpan::code(from..end));
                    }
                    return Some(Block::raw(source, RawKind::Html));
                }
                _ => {}
            }
        }
        None
    }

    /// Inline content up to the end of `stop`.
    fn inlines(&mut self, stop: &str, marks: Marks, out: &mut Vec<Inline>) -> Option<()> {
        if self.open.len() >= MAX_HTML_NESTING {
            return None;
        }
        self.open.push(stop.to_string());
        let done = loop {
            match self.tokens.get(self.pos) {
                None => break Some(()),
                Some(Token::Close { name }) => {
                    if self.ends(&name.clone(), Some(stop)) {
                        break Some(());
                    }
                }
                Some(_) => {
                    if self.inline(out, marks).is_none() {
                        break None;
                    }
                }
            }
        };
        self.open.pop();
        done
    }

    /// One inline token at `pos`, with the content of an element it starts.
    fn inline(&mut self, out: &mut Vec<Inline>, marks: Marks) -> Option<()> {
        let span = self.spans[self.pos].clone();
        let tok = self.tokens[self.pos].clone();
        self.pos += 1;
        let Token::Open { name, self_close, attrs } = tok else {
            if let Token::Text(t) = tok {
                out.push(Inline::Text { text: collapse_html_ws(&t), marks });
            }
            return Some(());
        };
        let mut m = marks;
        let mut inner = Vec::new();
        match name.as_str() {
            "br" => out.push(Inline::HardBreak),
            "img" => out.push(Inline::Raw { source: self.src[span].to_string() }),
            "wbr" | "col" => {}
            _ if self_close => {}
            "b" | "strong" | "i" | "em" | "cite" | "dfn" | "var" | "s" | "del" | "strike" => {
                match name.as_str() {
                    "b" if self.clipboard => {
                        if crate::htmlmark::parse_safe_style(&self.src[span]).bold != Some(false) {
                            m.strong = true;
                        }
                    }
                    "b" | "strong" => m.strong = true,
                    "s" | "del" | "strike" => m.strike = true,
                    _ => m.em = true,
                }
                self.inlines(&name, m, out)?;
            }
            "code" | "samp" | "tt" => {
                self.inlines(&name, m, &mut inner)?;
                out.push(Inline::Code { text: crate::model::plain(&inner), marks: m });
            }
            "a" => {
                self.inlines("a", m, &mut inner)?;
                match attr(&attrs, "href").filter(|h| uri_allowed(h)) {
                    Some(dest) => out.push(Inline::Link {
                        dest: dest.to_string(),
                        title: attr(&attrs, "title").unwrap_or("").to_string(),
                        ref_label: None,
                        children: inner,
                    }),
                    None => out.extend(inner),
                }
            }
            "q" => {
                out.push(Inline::Text { text: "\u{201c}".into(), marks: m }); // i18n-ignore: HTML <q> typographic quote
                self.inlines("q", m, out)?;
                out.push(Inline::Text { text: "\u{201d}".into(), marks: m }); // i18n-ignore: HTML <q> typographic quote
            }
            t if crate::htmlmark::is_html_mark_tag(t) => {
                if self.clipboard {
                    let safe = crate::htmlmark::parse_safe_style(&self.src[span]);
                    if let Some(b) = safe.bold {
                        m.strong = b;
                    }
                    if let Some(it) = safe.italic {
                        m.em = it;
                    }
                    if let Some(st) = safe.strike {
                        m.strike = st;
                    }
                    self.inlines(&name, m, out)?;
                } else {
                    self.inlines(&name, m, &mut inner)?;
                    let mark = crate::htmlmark::HtmlMark { open: self.src[span].to_string(), close: format!("</{name}>"), tag: name };
                    out.push(Inline::Html { mark, children: inner });
                }
            }
            // Blocks met inside running text (a cell, a heading): their
            // content on a line of its own.
            t if is_html_block(t) && !matches!(t, "table" | "ul" | "ol" | "pre" | "details" | "hr") => {
                if out.iter().any(|i| !matches!(i, Inline::Text { text, .. } if text.trim().is_empty())) {
                    out.push(Inline::HardBreak);
                }
                self.inlines(&name, m, out)?;
            }
            t if KEPT_TAGS.contains(&t) && !is_html_block(t) => self.inlines(&name, m, out)?,
            _ if self.clipboard => self.inlines(&name, m, out)?,
            _ => return None,
        }
        Some(())
    }
}

/// Visual role of a text extracted from a raw block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HtmlSlotKind {
    Flow { align: Align },
    Summary,
    Heading(u8),
    TableCell { row: usize, col: usize, header: bool },
    Code,
    /// The TeX of a display formula.
    Math,
    ListItem,
    Quote,
}

/// One text of a raw block.
#[derive(Debug, Clone, PartialEq)]
pub struct HtmlTextSlot {
    pub flat: Rc<Flat>,
    pub kind: HtmlSlotKind,
    /// Enclosing `<details>` folds `(detail_index, default_open)` from outer to inner.
    pub enclosing_details: Vec<(usize, bool)>,
    /// Set on `<summary>` slots: `(detail_index, default_open)`.
    pub details_summary: Option<(usize, bool)>,
    /// The steps to it from the raw block, whose own `block` is 0 here
    /// (`RawTexts::at`).
    pub place: TextPath,
    /// Where its footnote references are counted, as steps from the raw block,
    /// and how many of each came before it there (`FootnoteIndex`); `None`
    /// where the index counts none.
    pub notes: Option<(TextPath, Vec<(String, usize)>)>,
    /// Whether the source holds this text; not so for the word shown for a
    /// fold without a summary.
    pub written: bool,
    /// The language a code box names.
    pub lang: Option<String>,
}

impl HtmlTextSlot {
    /// Under which path of the note its inline footnotes are counted, and how
    /// many of each came before it there; `raw` is where its raw block lies.
    pub fn notes_in(&self, raw: &TextPath) -> (Option<TextPath>, Vec<(String, usize)>) {
        self.notes.as_ref().map_or_else(Default::default, |(place, before)| {
            (Some(path_of(raw, place)), before.clone())
        })
    }

    /// Where it is drawn; `raw` is where its raw block lies.
    pub fn drawn_at(&self, raw: &TextPath) -> TextPath {
        path_of(raw, &self.place)
    }
}

/// Container kinds recorded inside a raw block's tree for outside-in pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RawContainerKind {
    Root,
    Quote,
    List,
    ListItem,
    Columns,
    Column,
}

/// Tree node recorded while walking a raw block so `doc.rs` pairs containers
/// from the outside in and hashes nested contents once.
#[derive(Debug, Clone)]
pub(crate) enum RawTreeNode {
    Container {
        parent: Option<usize>,
        kind: RawContainerKind,
    },
    Fold {
        parent: usize,
        index: usize,
        written: bool,
        summary_slot: Option<usize>,
        span: Range<usize>,
    },
    Code {
        parent: usize,
        slot: usize,
        span: Range<usize>,
    },
    Text {
        parent: usize,
        slot: usize,
    },
}

/// The texts of a raw block, read once (`raw_texts_cached`). Find, AI marks,
/// the selection and the drawing all know a text by its number here.
#[derive(Debug, Default)]
pub struct RawTexts {
    /// The texts a selection takes, in reading order: a text's number is its
    /// index, as in `Document::raw_html_path`.
    pub slots: Vec<HtmlTextSlot>,
    /// Lines of images, which a selection passes over: numbered after `slots`.
    image_lines: Vec<HtmlTextSlot>,
    /// Every number, in reading order.
    order: Vec<usize>,
    places: HashMap<TextPath, usize>,
    /// The number of the fold at a place (`Document::html_details_is_open`).
    folds: HashMap<TextPath, usize>,
    /// Source byte span of each fold's `<details ...>` opening tag, indexed by fold number.
    fold_tags: Vec<Range<usize>>,
    /// Fold openers and code card spans, in the same order as the walk.
    pub(crate) inner_spans: Vec<Range<usize>>,
    /// Container, fold, code and text tree in reading order for outside-in pairing.
    pub(crate) nodes: Vec<RawTreeNode>,
    /// Image-line alignment when the block is a line of images written as HTML (`imglayout`).
    image_line: Option<Option<crate::images::ImageAlign>>,
}

/// `place` in the raw block at `raw` as a path of the note.
fn path_of(raw: &TextPath, place: &TextPath) -> TextPath {
    TextPath { block: raw.block, steps: raw.steps.iter().chain(&place.steps).copied().collect(), cell: place.cell }
}

/// `path` as steps from the raw block at `raw`, which holds it.
fn place_in(raw: &TextPath, path: &TextPath) -> TextPath {
    TextPath { block: 0, steps: path.steps[raw.steps.len()..].to_vec(), cell: path.cell }
}

impl RawTexts {
    pub fn get(&self, number: usize) -> Option<&HtmlTextSlot> {
        self.slots.get(number).or_else(|| self.image_lines.get(number.checked_sub(self.slots.len())?))
    }

    /// Every text and its number, in reading order.
    pub fn in_order(&self) -> impl Iterator<Item = (usize, &HtmlTextSlot)> {
        self.order.iter().filter_map(|&number| Some((number, self.get(number)?)))
    }

    /// The text at `path`, which lies in the raw block at `raw`.
    pub fn at(&self, raw: &TextPath, path: &TextPath) -> Option<(usize, &HtmlTextSlot)> {
        let number = *self.places.get(&place_in(raw, path))?;
        Some((number, self.get(number)?))
    }

    /// The number of the fold at `path`, which lies in the raw block at `raw`.
    pub fn fold_at(&self, raw: &TextPath, path: &TextPath) -> Option<usize> {
        self.folds.get(&place_in(raw, path)).copied()
    }

    /// How many folds there are, numbered from 0 in reading order.
    pub fn fold_count(&self) -> usize {
        self.folds.len()
    }

    pub fn fold_tag(&self, index: usize) -> Option<Range<usize>> {
        self.fold_tags.get(index).cloned()
    }

    pub fn fold_tags(&self) -> &[Range<usize>] {
        &self.fold_tags
    }

    pub fn is_image_line(&self) -> bool {
        self.image_line.is_some()
    }

    pub fn image_line_align(&self) -> Option<Option<crate::images::ImageAlign>> {
        self.image_line
    }
}

/// The word a browser shows for a fold whose summary shows nothing.
pub fn missing_summary(summary: &Flat) -> Option<&'static str> {
    summary.text.is_empty().then_some("Details")
}

/// Whether an [`HtmlInline`] flow contains only images and whitespace (no selectable text).
pub fn html_flow_is_pure_images(flow: &[HtmlInline]) -> bool {
    let mut has_img = false;
    for node in flow {
        match node {
            HtmlInline::Img { .. } => has_img = true,
            HtmlInline::Text { text, .. } if text.trim().is_empty() => {}
            _ => return false,
        }
    }
    has_img
}

fn html_img_tag(src: &str, alt: &str, title: Option<&str>, width: Option<ImageWidth>) -> String {
    let mut out = format!(r#"<img src="{}" alt="{}""#, crate::export::escape_html(src), crate::export::escape_html(alt));
    if let Some(t) = title.filter(|t| !t.is_empty()) {
        out.push_str(&format!(r#" title="{}""#, crate::export::escape_html(t)));
    }
    if let Some(w) = width {
        let w_str = match w {
            ImageWidth::Percent(p) => format!("{p}%"),
            ImageWidth::Pixels(px) => format!("{px}"),
        };
        out.push_str(&format!(r#" width="{w_str}""#));
    }
    out.push('>');
    out
}

/// Converts an [`HtmlInline`] flow to [`Inline`] nodes preserving `sub`/`sup` and inline images.
pub fn html_flow_to_inlines_rich(flow: &[HtmlInline]) -> Vec<Inline> {
    let mut out = Vec::new();
    for node in flow {
        match node {
            HtmlInline::Text { text, marks, sub, sup } => {
                let mut item = Inline::Text { text: text.clone(), marks: *marks };
                if *sup {
                    item = Inline::Html {
                        mark: crate::htmlmark::HtmlMark { open: "<sup>".into(), close: "</sup>".into(), tag: "sup".into() },
                        children: vec![item],
                    };
                }
                if *sub {
                    item = Inline::Html {
                        mark: crate::htmlmark::HtmlMark { open: "<sub>".into(), close: "</sub>".into(), tag: "sub".into() },
                        children: vec![item],
                    };
                }
                out.push(item);
            }
            HtmlInline::Break => out.push(Inline::HardBreak),
            HtmlInline::Img { src, alt, title, width } => {
                out.push(Inline::Raw { source: html_img_tag(src, alt, title.as_deref(), *width) });
            }
        }
    }
    out
}

/// Reads the texts of one raw block, going the way its drawing goes: the
/// steps it takes are the paths of the blocks drawn.
struct TextWalk {
    /// The texts in reading order, and whether a selection takes them.
    texts: Vec<(HtmlTextSlot, bool)>,
    folds: HashMap<TextPath, usize>,
    fold_tags: Vec<Range<usize>>,
    inner_spans: Vec<Range<usize>>,
    nodes: Vec<RawTreeNode>,
    cur_node: usize,
    tag_stream: Option<std::iter::Peekable<std::vec::IntoIter<TaggedSpan>>>,
    details_stack: Vec<(usize, bool)>,
    place: TextPath,
    /// `place` as the footnote index has it: without the columns of a raw
    /// columns block, and none below other HTML.
    noted: Option<TextPath>,
    /// Inline footnotes met so far, by the path they are counted under.
    notes: HashMap<(TextPath, String), usize>,
}

impl TextWalk {
    fn with_container(&mut self, kind: RawContainerKind, read: impl FnOnce(&mut Self)) {
        let prev = self.cur_node;
        let next = self.nodes.len();
        self.nodes.push(RawTreeNode::Container { parent: Some(prev), kind });
        self.cur_node = next;
        read(self);
        self.cur_node = prev;
    }

    fn take_span(&mut self, want: SpanKind) -> Range<usize> {
        let Some(stream) = self.tag_stream.as_mut() else {
            return 0..0;
        };
        let matches = stream.peek().is_some_and(|ts| ts.kind.is_none() || ts.kind == Some(want));
        if matches {
            stream.next().map_or(0..0, |ts| ts.range)
        } else {
            0..0
        }
    }

    fn inside(&mut self, step: Step, noted: bool, read: impl FnOnce(&mut Self)) {
        self.place.steps.push(step);
        let noted = self.noted.as_mut().filter(|_| noted).map(|p| p.steps.push(step)).is_some();
        read(self);
        self.place.steps.pop();
        if noted && let Some(p) = &mut self.noted {
            p.steps.pop();
        }
    }

    fn push_text(
        &mut self,
        flat: Flat,
        kind: HtmlSlotKind,
        details_summary: Option<(usize, bool)>,
        selectable: bool,
        record_node: bool,
    ) -> usize {
        let notes = self.noted.as_ref().and_then(|at| {
            let at = TextPath { cell: self.place.cell, ..at.clone() };
            let (path, before) = crate::footnotes::fn_occ_for_flat(&flat, &at, &mut self.notes);
            path.map(|path| (path, before))
        });
        let slot = HtmlTextSlot {
            flat: Rc::new(flat),
            kind,
            enclosing_details: self.details_stack.clone(),
            details_summary,
            place: self.place.clone(),
            notes,
            written: true,
            lang: None,
        };
        let walk_idx = self.texts.len();
        self.texts.push((slot, selectable));
        if record_node {
            self.nodes.push(RawTreeNode::Text { parent: self.cur_node, slot: walk_idx });
        }
        walk_idx
    }

    fn text(&mut self, flat: Flat, kind: HtmlSlotKind, details_summary: Option<(usize, bool)>, selectable: bool) {
        let _ = self.push_text(flat, kind, details_summary, selectable, true);
    }

    fn code(&mut self, code: &str, lang: Option<String>) {
        let span = self.take_span(SpanKind::Code);
        self.inner_spans.push(span.clone());
        let walk_idx = self.push_text(Flat::from_code(code), HtmlSlotKind::Code, None, true, false);
        self.texts[walk_idx].0.lang = lang;
        self.nodes.push(RawTreeNode::Code { parent: self.cur_node, slot: walk_idx, span });
    }

    fn inlines(&mut self, inlines: &[Inline], kind: HtmlSlotKind) {
        self.text(Flat::from_inlines(inlines), kind, None, true);
    }

    /// A fold: its summary's text at its first step, and its body.
    fn fold(&mut self, open: bool, summary: Option<Flat>, body: impl FnOnce(&mut Self)) {
        let fold = (self.folds.len(), open);
        self.folds.insert(self.place.clone(), fold.0);
        let tag = self.take_span(SpanKind::Fold);
        self.inner_spans.push(tag.clone());
        self.fold_tags.push(tag.clone());
        let mut written = false;
        let mut summary_slot = None;
        if let Some(flat) = summary {
            let missing = missing_summary(&flat);
            written = missing.is_none();
            let flat = missing.map_or(flat, Flat::from_code);
            let mut at = 0;
            self.inside(Step::Details(0), true, |w| {
                at = w.push_text(flat, HtmlSlotKind::Summary, Some(fold), true, false);
            });
            self.texts[at].0.written = written;
            summary_slot = Some(at);
        }
        let prev = self.cur_node;
        let fold_node = self.nodes.len();
        self.nodes.push(RawTreeNode::Fold {
            parent: prev,
            index: fold.0,
            written,
            summary_slot,
            span: tag,
        });
        self.cur_node = fold_node;
        self.details_stack.push(fold);
        body(self);
        self.details_stack.pop();
        self.cur_node = prev;
    }

    fn html_blocks(&mut self, blocks: &[HtmlBlock], align: Align, depth: usize) {
        for (i, block) in blocks.iter().enumerate() {
            self.inside(Step::Quote(i), true, |w| w.html_block(block, align, depth));
        }
    }

    fn html_block(&mut self, block: &HtmlBlock, align: Align, depth: usize) {
        match block {
            HtmlBlock::CommentOnly => {}
            HtmlBlock::Flow(flow) => {
                let flat = Flat::from_inlines(&html_flow_to_inlines_rich(flow));
                self.text(flat, HtmlSlotKind::Flow { align }, None, !html_flow_is_pure_images(flow));
            }
            HtmlBlock::Aligned { align, blocks } => self.html_blocks(blocks, *align, depth),
            HtmlBlock::Details { open, summary, summary_inlines, body } => {
                let flat = match summary_inlines {
                    Some(inlines) => Flat::from_inlines(inlines),
                    None => Flat::from_inlines(&html_flow_to_inlines_rich(summary)),
                };
                self.fold(*open, Some(flat), |w| {
                    w.inside(Step::Details(1), true, |w| w.html_blocks(body, Align::None, depth));
                });
            }
            HtmlBlock::Blocks(inner) => self.quoted(inner, HtmlSlotKind::Flow { align }, depth),
        }
    }

    /// Blocks one below the other.
    fn quoted(&mut self, blocks: &[Block], para_kind: HtmlSlotKind, depth: usize) {
        for (i, block) in blocks.iter().enumerate() {
            self.inside(Step::Quote(i), true, |w| w.block(block, para_kind, depth));
        }
    }

    fn table(&mut self, tv: &TableView) {
        for (row, cells) in std::iter::once(&tv.header).chain(&tv.rows).enumerate() {
            for (col, cell) in cells.iter().enumerate() {
                self.place.cell = Some((row, col));
                self.inlines(cell, HtmlSlotKind::TableCell { row, col, header: row == 0 });
            }
        }
        self.place.cell = None;
    }

    fn block(&mut self, block: &Block, para_kind: HtmlSlotKind, depth: usize) {
        let flow = HtmlSlotKind::Flow { align: Align::None };
        match block {
            Block::Paragraph(inl) => {
                self.text(Flat::from_inlines(inl), para_kind, None, !crate::images::is_image_line(inl));
            }
            Block::Heading { level, content } => self.inlines(content, HtmlSlotKind::Heading(*level)),
            Block::List { items, .. } => {
                self.with_container(RawContainerKind::List, |w| {
                    for (i, item) in items.iter().enumerate() {
                        w.with_container(RawContainerKind::ListItem, |w| {
                            for (c, b) in item.blocks.iter().enumerate() {
                                w.inside(Step::List(i, c), true, |w| w.block(b, HtmlSlotKind::ListItem, depth));
                            }
                        });
                    }
                });
            }
            Block::Quote(children) => {
                self.with_container(RawContainerKind::Quote, |w| {
                    w.quoted(children, HtmlSlotKind::Quote, depth + 1);
                });
            }
            Block::Details { fold, children } => {
                let summary = children.first().map(|first| match first {
                    Block::Paragraph(inl) | Block::Heading { content: inl, .. } => Flat::from_inlines(inl),
                    _ => Flat::default(),
                });
                self.fold(fold.open, summary, |w| {
                    for (i, b) in children.iter().enumerate().skip(1) {
                        w.inside(Step::Details(i), true, |w| w.block(b, flow, depth));
                    }
                });
            }
            Block::Columns(cols) => {
                self.with_container(RawContainerKind::Columns, |w| {
                    for (c, col) in cols.iter().enumerate() {
                        w.with_container(RawContainerKind::Column, |w| {
                            for (i, b) in col.blocks.iter().enumerate() {
                                w.inside(Step::Column(c, i), true, |w| w.block(b, flow, depth));
                            }
                        });
                    }
                });
            }
            Block::MathDisplay { tex } => self.text(Flat::from_code(tex), HtmlSlotKind::Math, None, true),
            Block::Raw { kind, source, .. } => {
                if *kind == RawKind::Html
                    && let Some((images, _)) = crate::imglayout::html_image_line_inlines(source)
                {
                    self.text(Flat::from_inlines(&images), para_kind, None, false);
                } else if let Some(depth) = raw_depth(*kind, depth) {
                    self.raw(*kind, source, depth);
                } else {
                    // Its text here tells the drawing that it is shown as source.
                    self.code(source, None);
                }
            }
        }
    }

    fn raw(&mut self, kind: RawKind, source: &str, depth: usize) {
        let view = if self.tag_stream.is_none() {
            let (view, tags) = parse_with_fold_tags(kind, source, Some(depth));
            let spans = if matches!(view, RawView::Fallback | RawView::Code { .. }) {
                vec![TaggedSpan::code(0..source.len())]
            } else {
                tags
            };
            self.tag_stream = Some(spans.into_iter().peekable());
            view
        } else {
            parse(kind, source)
        };
        match view {
            RawView::Html(blocks) => self.html_blocks(&blocks, Align::None, depth),
            RawView::Table(tv) => self.table(&tv),
            RawView::Quote(blocks) => self.quoted(&blocks, HtmlSlotKind::Quote, depth),
            RawView::Code { lang, code } => self.code(&code, lang),
            RawView::Columns(cols) => {
                self.with_container(RawContainerKind::Columns, |w| {
                    for (c, (_, blocks)) in cols.iter().enumerate() {
                        w.with_container(RawContainerKind::Column, |w| {
                            for (i, b) in blocks.iter().enumerate() {
                                w.inside(Step::Column(c, i), true, |w| w.block(b, HtmlSlotKind::Flow { align: Align::None }, depth));
                            }
                        });
                    }
                });
            }
            RawView::Fallback => self.code(source, None),
            RawView::Rule | RawView::FrontMatter(_) => {}
        }
    }
}

/// Maps the byte offset of each `<details>` opener in raw HTML `source`
/// (relative to `source`) to the `TextPath` of its `<summary>` slot under
/// `base`, following the exact same `Step` sequence as `TextWalk`.
pub(crate) fn html_summary_paths(source: &str, base: &TextPath) -> HashMap<usize, TextPath> {
    fn walk_html(
        blocks: &[HtmlBlock],
        path: &mut TextPath,
        tags: &mut std::vec::IntoIter<Range<usize>>,
        out: &mut HashMap<usize, TextPath>,
    ) {
        for (i, hb) in blocks.iter().enumerate() {
            path.steps.push(Step::Quote(i));
            match hb {
                HtmlBlock::Aligned { blocks, .. } => walk_html(blocks, path, tags, out),
                HtmlBlock::Details { body, .. } => {
                    if let Some(tag) = tags.next() {
                        let mut sum = path.clone();
                        sum.steps.push(Step::Details(0));
                        out.insert(tag.start, sum);
                    }
                    path.steps.push(Step::Details(1));
                    walk_html(body, path, tags, out);
                    path.steps.pop();
                }
                HtmlBlock::Blocks(inner) => walk_blocks(inner, path, tags, out),
                HtmlBlock::Flow(_) | HtmlBlock::CommentOnly => {}
            }
            path.steps.pop();
        }
    }
    fn walk_blocks(
        blocks: &[Block],
        path: &mut TextPath,
        tags: &mut std::vec::IntoIter<Range<usize>>,
        out: &mut HashMap<usize, TextPath>,
    ) {
        for (i, block) in blocks.iter().enumerate() {
            path.steps.push(Step::Quote(i));
            walk_block(block, path, tags, out);
            path.steps.pop();
        }
    }
    fn walk_block(
        block: &Block,
        path: &mut TextPath,
        tags: &mut std::vec::IntoIter<Range<usize>>,
        out: &mut HashMap<usize, TextPath>,
    ) {
        match block {
            Block::Details { children, .. } => {
                if let Some(tag) = tags.next() {
                    let mut sum = path.clone();
                    sum.steps.push(Step::Details(0));
                    out.insert(tag.start, sum);
                }
                for (i, b) in children.iter().enumerate().skip(1) {
                    path.steps.push(Step::Details(i));
                    walk_block(b, path, tags, out);
                    path.steps.pop();
                }
            }
            Block::Quote(children) => walk_blocks(children, path, tags, out),
            Block::List { items, .. } => {
                for (i, item) in items.iter().enumerate() {
                    for (c, b) in item.blocks.iter().enumerate() {
                        path.steps.push(Step::List(i, c));
                        walk_block(b, path, tags, out);
                        path.steps.pop();
                    }
                }
            }
            Block::Columns(cols) => {
                for (c, col) in cols.iter().enumerate() {
                    for (i, b) in col.blocks.iter().enumerate() {
                        path.steps.push(Step::Column(c, i));
                        walk_block(b, path, tags, out);
                        path.steps.pop();
                    }
                }
            }
            _ => {}
        }
    }
    let (view, tags) = parse_with_fold_tags(RawKind::Html, source, Some(1));
    let mut out = HashMap::new();
    if let RawView::Html(blocks) = view {
        let mut path = base.clone();
        let mut tags = tags.into_iter().filter(|t| t.kind != Some(SpanKind::Code)).map(|t| t.range).collect::<Vec<_>>().into_iter();
        walk_html(&blocks, &mut path, &mut tags, &mut out);
    }
    out
}

/// Reads the texts of a raw block drawn `depth` deep (`raw_depth`).
pub(crate) fn raw_texts(kind: RawKind, source: &str, depth: usize) -> RawTexts {
    let mut walk = TextWalk {
        texts: Vec::new(),
        folds: HashMap::new(),
        fold_tags: Vec::new(),
        inner_spans: Vec::new(),
        nodes: vec![RawTreeNode::Container { parent: None, kind: RawContainerKind::Root }],
        cur_node: 0,
        tag_stream: None,
        details_stack: Vec::new(),
        place: TextPath::top(0),
        noted: Some(TextPath::top(0)),
        notes: HashMap::new(),
    };
    walk.raw(kind, source, depth);
    let selectable = walk.texts.iter().filter(|(_, selectable)| *selectable).count();
    let image_line = (kind == RawKind::Html)
        .then(|| crate::imglayout::html_image_line_align(source))
        .flatten();
    let mut read = RawTexts {
        folds: walk.folds,
        fold_tags: walk.fold_tags,
        inner_spans: walk.inner_spans,
        image_line,
        ..RawTexts::default()
    };
    let mut walk_to_num = Vec::with_capacity(walk.texts.len());
    for (slot, selectable_text) in walk.texts {
        let number = if selectable_text { read.slots.len() } else { selectable + read.image_lines.len() };
        walk_to_num.push(number);
        read.order.push(number);
        read.places.insert(slot.place.clone(), number);
        let texts = if selectable_text { &mut read.slots } else { &mut read.image_lines };
        texts.push(slot);
    }
    for node in &mut walk.nodes {
        match node {
            RawTreeNode::Fold { summary_slot: Some(slot), .. }
            | RawTreeNode::Code { slot, .. }
            | RawTreeNode::Text { slot, .. } => {
                *slot = walk_to_num[*slot];
            }
            _ => {}
        }
    }
    read.nodes = walk.nodes;
    read
}

/// The texts of a raw block, kept by its source and what the reading depends
/// on: the reference definitions in force and how emphasis is read.
pub fn raw_texts_cached(kind: RawKind, source: &str) -> Rc<RawTexts> {
    #[cfg(any(test, feature = "test-support"))]
    crate::edit::raw_source_lookups::count();
    type Read = HashMap<String, Rc<RawTexts>>;
    thread_local! {
        static CACHE: RefCell<HashMap<(RawKind, u64, bool), Read>> = RefCell::new(HashMap::new());
    }
    let read_as = (kind, crate::read::active_ref_defs_hash(), crate::read::cjk_emphasis());
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&read_as).and_then(|read| read.get(source)) {
            return Rc::clone(hit);
        }
        let texts = Rc::new(raw_texts(kind, source, 1));
        let mut cache = cache.borrow_mut();
        if cache.values().map(HashMap::len).sum::<usize>() >= 256 {
            cache.clear();
        }
        cache.entry(read_as).or_default().insert(source.to_string(), Rc::clone(&texts));
        texts
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_splits_strictly_by_gfm_pipes_and_keeps_escapes_and_ragged_rows() {
        let src = "| Feature | Alignment | Inline & Escapes | Score |\n\
                   | :--- | :---: | :--- | ---: |\n\
                   | **Bold** & *Em* | Centered `a|b` | Escaped \\| pipe and $E = mc^2$ | 100 |\n\
                   | `$a|b$` | only |";
        let RawView::Table(t) = parse(RawKind::Table, src) else {
            panic!("expected Table");
        };
        assert_eq!(
            t.align,
            vec![Align::Left, Align::Center, Align::Left, Align::Right]
        );
        assert_eq!(t.header.len(), 4);
        assert_eq!(t.rows.len(), 2);

        // `Centered \`a|b\`` splits into `Centered \`a` and `b\`` per GFM table extension.
        assert_eq!(crate::model::plain(&t.rows[0][1]), "Centered `a");
        assert_eq!(crate::model::plain(&t.rows[0][2]), "b`");
        assert!(crate::model::plain(&t.rows[0][3]).contains("Escaped | pipe"));

        // Pipe inside `$...$` splits as well per GFM table extension.
        assert_eq!(crate::model::plain(&t.rows[1][0]), "`$a");
        assert_eq!(crate::model::plain(&t.rows[1][1]), "b$`");
        assert_eq!(crate::model::plain(&t.rows[1][2]), "only");
        assert!(t.rows[1][3].is_empty());
    }

    #[test]
    fn quote_strips_prefix_and_keeps_formatting_and_nested_blocks() {
        let src = "> Hello **world** and $e^x$\n>\n> > Nested quote";
        let RawView::Quote(blocks) = parse(RawKind::Quote, src) else {
            panic!("expected Quote");
        };
        assert_eq!(blocks.len(), 2);
        assert!(matches!(blocks[0], Block::Paragraph(_)));
        assert!(matches!(blocks[1], Block::Quote(_)));
    }

    #[test]
    fn code_fenced_and_indented_and_check_doc_open() {
        let fenced = "```rust\nfn main() {}\n```";
        assert_eq!(
            parse(RawKind::Code, fenced),
            RawView::Code {
                lang: Some("rust".to_string()),
                code: "fn main() {}".to_string(),
            }
        );
        let indented = "    // Indented code block (4 spaces)\n    let x = 42;";
        assert_eq!(
            parse(RawKind::Code, indented),
            RawView::Code {
                lang: None,
                code: "// Indented code block (4 spaces)\nlet x = 42;".to_string(),
            }
        );
        // A note opened with indented code keeps it a code block, also after a
        // paragraph and a blank line, and saves it byte for byte.
        let src = "text\n\n    // Indented code block\n    let x = 42;\n";
        let doc = crate::Document::open(src);
        assert!(matches!(doc.blocks[1].block, Block::Raw { kind: RawKind::Code, .. }));
        assert_eq!(doc.save(), src);
        let doc = crate::Document::open("    // Indented code block\n    let x = 42;\n");
        assert!(matches!(doc.blocks[0].block, Block::Raw { kind: RawKind::Code, .. }));
        let parsed = crate::read::parse_blocks("    // Indented code block\n    let x = 42;\n");
        assert!(matches!(
            parsed.as_slice(),
            [Block::Raw { kind: RawKind::Code, .. }]
        ));
    }

    #[test]
    fn rule_and_frontmatter_key_count() {
        assert_eq!(parse(RawKind::Rule, "---"), RawView::Rule);
        let fm = "---\ntitle: Note\nauthor: Marklore\n# comment\ntags:\n  - a\n  - b\n---";
        assert_eq!(parse(RawKind::FrontMatter, fm), RawView::FrontMatter(3));
        assert_eq!(
            parse(RawKind::FrontMatter, "---\n---"),
            RawView::FrontMatter(0)
        );
    }

    #[test]
    fn html_subset_tables_entities_comments_and_fallback() {
        let comment = "<!-- hidden note -->";
        assert_eq!(
            parse(RawKind::Html, comment),
            RawView::Html(vec![HtmlBlock::CommentOnly])
        );

        let subset = "<p>H<sub>2</sub>O &amp; <b>10 &lt; 20</b>&#65;<br><img src=\"x.png\" alt=\"Dia &quot;1&quot;\"></p>";
        let RawView::Html(blocks) = parse(RawKind::Html, subset) else {
            panic!("expected Html");
        };
        assert_eq!(blocks.len(), 1);
        let HtmlBlock::Flow(inlines) = &blocks[0] else {
            panic!("expected Flow");
        };
        assert!(matches!(
            &inlines[1],
            HtmlInline::Text { text, sub: true, .. } if text == "2"
        ));
        assert!(matches!(
            inlines.last(),
            Some(HtmlInline::Img { src, alt, .. }) if &**src == "x.png" && alt == "Dia \"1\""
        ));

        let aligned = "<p align=\"right\"><img src=\"a.png\" alt=\"hi\" width=\"40%\"></p>";
        let RawView::Html(ablocks) = parse(RawKind::Html, aligned) else {
            panic!("expected Aligned Html");
        };
        assert!(matches!(
            ablocks.as_slice(),
            [HtmlBlock::Aligned { align: Align::Right, blocks }]
            if matches!(blocks.as_slice(), [HtmlBlock::Flow(flow)] if matches!(flow.as_slice(), [HtmlInline::Img { src, width: Some(ImageWidth::Percent(w)), .. }] if &**src == "a.png" && (*w - 40.0).abs() < 0.01))
        ));

        let details = "<details open><summary>More <i>info</i></summary><div>Line 1</div></details>";
        let RawView::Html(dblocks) = parse(RawKind::Html, details) else {
            panic!("expected Details Html");
        };
        assert!(matches!(
            &dblocks[0],
            HtmlBlock::Details { open: true, summary, body, .. }
            if summary.len() == 2 && body.len() == 1
        ));

        let closed_html = "<details><summary>Closed</summary><ul><li>One</li></ul></details>";
        let RawView::Html(cblocks) = parse(RawKind::Html, closed_html) else {
            panic!("expected Html");
        };
        let [HtmlBlock::Blocks(inner)] = cblocks.as_slice() else { panic!("expected Blocks") };
        let [Block::Details { fold, .. }] = inner.as_slice() else { panic!("expected Details") };
        assert!(!fold.open && fold.folded, "HTML <details> without open must start folded");

        let open_html = "<details open><summary>Open</summary><ul><li>One</li></ul></details>";
        let RawView::Html(oblocks) = parse(RawKind::Html, open_html) else {
            panic!("expected Html");
        };
        let [HtmlBlock::Blocks(oinner)] = oblocks.as_slice() else { panic!("expected Blocks") };
        let [Block::Details { fold: ofold, .. }] = oinner.as_slice() else { panic!("expected Details") };
        assert!(ofold.open && !ofold.folded, "HTML <details open> must start open");

        let simple_html_table = "<table><tr><td>Unsupported HTML table falls back to raw source</td></tr></table>";
        let RawView::Table(ht) = parse(RawKind::Html, simple_html_table) else {
            panic!("expected simple HTML table");
        };
        assert!(ht.header.is_empty());
        assert_eq!(ht.rows.len(), 1);
        assert_eq!(
            crate::model::plain(&ht.rows[0][0]),
            "Unsupported HTML table falls back to raw source"
        );

        let unsupported = "<svg width=\"10\" height=\"10\"></svg>";
        assert_eq!(parse(RawKind::Html, unsupported), RawView::Fallback);
        assert_eq!(parse(RawKind::Other, "misc"), RawView::Fallback);
    }

    #[test]
    fn inline_atoms_render_as_the_sanitized_html_shows_them() {
        use InlineAtom::*;
        assert_eq!(inline_atom("<br>"), Break);
        assert_eq!(inline_atom("<BR />"), Break);
        assert_eq!(inline_atom("</br>"), Break);
        assert_eq!(inline_atom("<!--hidden-->"), Hidden);
        assert_eq!(inline_atom("<abbr title=\"x\">"), Hidden);
        assert_eq!(inline_atom("</cite>"), Hidden);
        assert_eq!(inline_atom("<wbr>"), Hidden);
        let link = |t: &str, d: Option<&str>| Autolink { text: t.into(), dest: d.map(Into::into) };
        assert_eq!(inline_atom("<https://example.org>"), link("https://example.org", Some("https://example.org")));
        assert_eq!(inline_atom("<a@b.org>"), link("a@b.org", Some("mailto:a@b.org")));
        // The sanitizer drops a link it does not allow; its text stays.
        assert_eq!(inline_atom("<javascript:alert(1)>"), link("javascript:alert(1)", None));
        assert_eq!(inline_atom("<ftp://x.org>"), link("ftp://x.org", None));
        // Forbidden, replaced or unknown elements keep their source.
        for s in ["<script>", "<iframe src=x>", "<input type=checkbox>", "<foo-bar>", "<not a tag"] {
            assert_eq!(inline_atom(s), Source, "{s}");
        }
        // As read: `A<br>B <https://example.org> <!--hidden-->`.
        let blocks = crate::read::parse_blocks("A<br>B <https://example.org> <!--hidden-->");
        let Block::Paragraph(inl) = &blocks[0] else { panic!() };
        let atoms: Vec<_> = inl.iter().filter_map(|i| match i {
            Inline::Raw { source } => Some(inline_atom(source)),
            _ => None,
        }).collect();
        assert_eq!(atoms, vec![Break, link("https://example.org", Some("https://example.org")), Hidden]);
    }

    fn html_blocks(src: &str) -> Vec<Block> {
        match parse(RawKind::Html, src) {
            RawView::Html(v) => match v.as_slice() {
                [HtmlBlock::Blocks(b)] => b.clone(),
                other => panic!("{src}: {other:?}"),
            },
            other => panic!("{src}: {other:?}"),
        }
    }

    #[test]
    fn html_beyond_the_subset_reads_into_blocks_as_the_page_shows_it() {
        let strong = Marks { strong: true, ..Marks::default() };
        let b = html_blocks("<ul><li><strong>Area</strong></li>\n<li><input type=\"checkbox\" checked> done</ul>");
        let [Block::List { start: None, items, .. }] = b.as_slice() else { panic!("{b:?}") };
        assert_eq!(items[0].blocks, vec![Block::Paragraph(vec![Inline::Text { text: "Area".into(), marks: strong }])]);
        assert_eq!(items[1].task, Some(true));
        let b = html_blocks("<h2>Area &copy; <u>x</u></h2>\n<ol start=\"3\"><li>a<li>b</ol><blockquote><p>q</p></blockquote><hr><pre><code class=\"language-rs\">a &lt; b\n```\n</code></pre>");
        assert!(matches!(&b[0], Block::Heading { level: 2, content } if crate::model::plain(content) == "Area © x"
            && matches!(&content[1], Inline::Html { mark, .. } if mark.tag == "u")));
        assert!(matches!(&b[1], Block::List { start: Some(3), items, .. } if items.len() == 2));
        assert!(matches!(&b[2], Block::Quote(q) if q.len() == 1));
        assert!(matches!(&b[3], Block::Raw { kind: RawKind::Rule, .. }));
        assert_eq!(b[4], Block::raw("````rs\na < b\n```\n````", RawKind::Code));
        // Figures: the image, then its caption; entities decoded in text and attributes.
        let b = html_blocks("<figure><img src=\"a.png\" alt=\"Area &copy;\"><figcaption>Area &copy;&#x1F600;</figcaption></figure>");
        assert!(matches!(&b[0], Block::Paragraph(p) if matches!(&p[..], [Inline::Raw { source }]
            if crate::images::parse_inline_image(source).is_some_and(|s| s.alt == "Area ©"))));
        assert_eq!(crate::model::plain(match &b[1] { Block::Paragraph(p) => p, _ => panic!() }), "Area ©😀");
        // Links the sanitizer keeps; others keep only their text.
        let b = html_blocks("<p><a href=\"notes/a.md\">A</a> <a href=\"javascript:x\">B</a> <code>c</code></p>");
        let Block::Paragraph(p) = &b[0] else { panic!() };
        assert!(matches!(&p[0], Inline::Link { dest, .. } if dest == "notes/a.md"));
        assert!(matches!(&p[1], Inline::Text { text, .. } if text == " B "));
        assert!(matches!(&p[2], Inline::Code { text, .. } if text == "c"));
        // A wrapper split around Markdown shows nothing of itself.
        assert_eq!(parse(RawKind::Html, "<div align=\"center\">"), RawView::Html(vec![HtmlBlock::CommentOnly]));
        assert_eq!(parse(RawKind::Html, "</div>"), RawView::Html(vec![HtmlBlock::CommentOnly]));
        // Elements read nowhere keep the source look.
        for src in ["<iframe src=\"x\"></iframe>", "<p><input type=\"text\"></p>", "<script>x</script>", "<div><custom-el>x</custom-el></div>"] {
            assert_eq!(parse(RawKind::Html, src), RawView::Fallback, "{src}");
        }
    }

    #[test]
    fn html_cells_keep_images_links_and_marks() {
        let RawView::Table(t) = parse(RawKind::Html, "<table><tr><th>A</th></tr><tr><td><img src=\"a.png\" alt=\"Plot\"><br><a href=\"b.md\">b</a> <mark>m</mark></td></tr></table>") else {
            panic!()
        };
        let cell = &t.rows[0][0];
        assert!(matches!(&cell[0], Inline::Raw { source } if source == "<img src=\"a.png\" alt=\"Plot\">"));
        assert!(matches!(&cell[1], Inline::HardBreak));
        assert!(matches!(&cell[2], Inline::Link { dest, .. } if dest == "b.md"));
        assert!(matches!(&cell[4], Inline::Html { mark, .. } if mark.tag == "mark"));
    }

    #[test]
    fn every_table_the_reader_finds_lays_out_as_cells() {
        // `parse_table` has fallbacks; no table the reader finds reaches them.
        fn tables(blocks: &[Block], out: &mut Vec<String>) {
            for b in blocks {
                match b {
                    Block::Raw { kind: RawKind::Table, source, .. } => out.push(source.clone()),
                    Block::Quote(c) | Block::Details { children: c, .. } => tables(c, out),
                    Block::List { items, .. } => items.iter().for_each(|i| tables(&i.blocks, out)),
                    _ => {}
                }
            }
        }
        let inputs = [
            "a|b\n-|-\nc|d\n",
            "| a | b |\n|:-|-:|\n| `x|y` | z |\n",
            "|a|\n|-|\n",
            "a | b\n--- | ---\n| c\n",
            "a | b\n- | -\nc | d | e\n",
            "| $a|b$ | c |\n| - | - |\n| 1 | 2 |\n",
            "a \\| b | c\n- | -\nx | y\n",
            "| a |\n| :-: |\nlazy line\n",
            "- | a | b |\n  | - | - |\n  | 1 | 2 |\n",
            "> | a | b |\n> | - | - |\n> | 1 | 2 |\n",
            "1. x\n\n   | a | b |\n   |---|---|\n   | 1 | 2 |\n",
            "| a | b |\n|---|---|\n\t| 1 | 2 |\n",
            "| 甲 | 乙 |\n| -- | -- |\n| ｜ | 丙 |\n",
            "<details>\n<summary>S</summary>\n\n| a |\n| - |\n| 1 |\n\n</details>\n",
            "|a|b|\n|-|-|\n|1|2|\n||\n",
        ];
        for src in inputs {
            let mut found = Vec::new();
            tables(&read::parse_blocks(src), &mut found);
            assert!(!found.is_empty(), "no table in {src:?}");
            for t in found {
                assert!(parse_table(&t).is_some(), "{t:?} from {src:?}");
            }
        }
    }

    #[test]
    fn entities_and_sanitizer_links() {
        assert_eq!(decode_entities("a &amp; &copy;&AMP;&NotEqualTilde;&#65;&#x41;&#0;&nope; &"), "a & ©&\u{2242}\u{338}AA\u{FFFD}&nope; &");
        for ok in ["https://x", "HTTP://x", "mailto:a", "tel:1", "notes/a.md", "#h", "c:\\x", "./a:b", "a.md"] {
            assert!(uri_allowed(ok), "{ok}");
        }
        for bad in ["javascript:x", "java\nscript:x", "data:text/html,x", "file:///x", "vbscript:x", ""] {
            assert!(!uri_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn parses_raw_blocks_produced_by_read_parse_blocks() {
        let doc = "---\ntitle: Doc\nauthor: Gate\ntags: [a, b]\n---\n\n\
                   | Col A | Col B |\n| :--- | ---: |\n| **ok** | two \\| pipes |\n\n\
                   > Quote **line**\n\n\
                   ```txt\nhello\n```\n\n\
                   ---\n\n\
                   <!-- note -->\n\n\
                   <div><span>hi</span> &amp; <img src=\"a.png\" alt=\"alt\"></div>\n";
        let blocks = crate::read::parse_blocks(doc);
        let kinds: Vec<_> = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Raw { kind, source, .. } => Some((*kind, parse(*kind, source))),
                _ => None,
            })
            .collect();
        assert_eq!(kinds.len(), 6);
        assert!(matches!(kinds[0], (RawKind::FrontMatter, RawView::FrontMatter(3))));
        assert!(matches!(kinds[1], (RawKind::Table, RawView::Table(_))));
        assert!(matches!(kinds[2], (RawKind::Code, RawView::Code { lang: Some(_), .. })));
        assert!(matches!(kinds[3], (RawKind::Rule, RawView::Rule)));
        assert!(matches!(kinds[4], (RawKind::Html, RawView::Html(ref v)) if v == &[HtmlBlock::CommentOnly]));
        assert!(matches!(kinds[5], (RawKind::Html, RawView::Html(_))));
    }

    #[test]
    fn parse_clipboard_html_handles_rich_fragments_wrappers_and_tables() {
        let b = parse_clipboard_html("<strong>x</strong>").unwrap();
        assert_eq!(b, vec![Block::Paragraph(vec![Inline::Text { text: "x".into(), marks: Marks { strong: true, ..Default::default() } }])]);

        let b = parse_clipboard_html("<!DOCTYPE html><html><head><style>b{}</style></head><body><span>plain</span> and <a href=\"https://example.com\">link</a></body></html>").unwrap();
        assert_eq!(crate::write::write_block(&b[0]), "plain and [link](https://example.com)");

        let b = parse_clipboard_html("<table><tr><th>H</th></tr><tr><td><b>v</b></td></tr></table>").unwrap();
        assert!(matches!(&b[0], Block::Raw { kind: RawKind::Table, source, .. } if source.contains("| H |") && source.contains("| **v** |")));
    }

    #[test]
    fn parse_clipboard_html_strips_vscode_word_chrome_and_gdocs_wrappers() {
        let write_all = |blocks: &[Block]| {
            blocks.iter().map(crate::write::write_block).collect::<Vec<_>>().join("\n\n")
        };

        // VS Code span soup
        let vscode = r#"<div style="color: #d4d4d4;background-color: #1e1e1e;font-family: Consolas, monospace;font-weight: normal;white-space: pre;"><div><span style="color: #569cd6;">fn</span><span style="color: #d4d4d4;"> </span><span style="color: #dcdcaa;">main</span><span style="color: #d4d4d4;">() {}</span></div></div>"#;
        let md = write_all(&parse_clipboard_html(vscode).unwrap());
        assert_eq!(md, "fn main() {}");

        // Word fragment + table with colgroup and <p> inside <td>
        let word = r##"<p class="MsoNormal"><span style="font-size:11.0pt;color:#1F497D">Hello </span><span style="font-weight:bold;color:rgb(0,0,0)">Word</span> <font face="Calibri" color="#0000ff">text</font></p><table><colgroup><col></colgroup><tr><td><p><span style="color:rgb(0,0,0)">Cell</span></p></td></tr></table>"##;
        let blocks = parse_clipboard_html(word).unwrap();
        let md = write_all(&blocks);
        assert!(!md.contains("<span") && !md.contains("<font") && !md.contains("<br"), "word: {md}");
        assert!(md.contains("Hello **Word** text"), "word: {md}");
        assert!(md.contains("| Cell |"), "word table: {md}");

        // Chrome / ChatGPT selection
        let chrome = r#"<h2><span style="color:rgb(13,13,13)">Title</span></h2><p><span style="color:rgb(13,13,13);background-color:rgb(255,255,255)">Plain</span> <strong style="color:rgb(13,13,13)">bold</strong> <em style="color:#222">ital</em> <code style="background:rgb(240,240,240)">x</code> <a href="https://example.com"><span style="color:blue">link</span></a></p><ul><li><span style="color:#111">item</span></li></ul>"#;
        let md = write_all(&parse_clipboard_html(chrome).unwrap());
        assert!(!md.contains("<span") && !md.contains("<font"), "chrome: {md}");
        assert_eq!(
            md,
            "## Title\n\nPlain **bold** *ital* `x` [link](https://example.com)\n\n- item"
        );

        // Google Docs <b style="font-weight:normal">
        let gdocs = r#"<b style="font-weight:normal" id="docs-internal-guid-1"><span style="font-style:italic">note</span></b>"#;
        let md = write_all(&parse_clipboard_html(gdocs).unwrap());
        assert_eq!(md, "*note*");
    }

    /// The texts of an HTML block a selection takes.
    fn html_text_slots(source: &str) -> Vec<HtmlTextSlot> {
        raw_texts(RawKind::Html, source, 1).slots
    }

    #[test]
    fn a_fold_written_as_one_closed_tag_is_a_fold_whatever_stands_after_it() {
        // The list has the whole block read by the other of the two readers of HTML.
        for after in ["<p>After</p>", "<ul><li>After</li></ul>"] {
            for (tag, open) in [("<details open/>", true), ("<details/>", false)] {
                let texts = raw_texts(RawKind::Html, &format!("{tag}\n{after}"), 1);
                assert_eq!(texts.fold_count(), 1, "{tag}{after}");
                let [summary, body] = texts.slots.as_slice() else { panic!("two texts: {tag}{after}") };
                assert_eq!(summary.flat.text, "Details");
                assert_eq!((summary.details_summary, summary.written), (Some((0, open)), false), "{tag}{after}");
                assert_eq!(body.flat.text, "After");
                assert!(body.enclosing_details.is_empty(), "{tag}{after}");
            }
        }
    }

    /// Past `MAX_QUOTE_DEPTH` a quote or HTML is drawn as its source: a fold in
    /// it is no fold there, and must not take the tag of the next one.
    #[test]
    fn a_fold_shown_as_source_in_deep_quotes_leaves_the_next_fold_its_tag() {
        const FOLD: &str = "<details><summary>In</summary>x</details>";
        for quotes in [crate::quote::MAX_QUOTE_DEPTH, crate::quote::MAX_QUOTE_DEPTH + 2, 300] {
            let source = format!("{}{FOLD}\n>\n> <details open><summary>Next</summary>y</details>", "> ".repeat(quotes));
            let texts = raw_texts(RawKind::Quote, &source, 1);
            assert_eq!(texts.fold_count(), 1, "{quotes}");
            assert_eq!(&source[texts.fold_tag(0).unwrap()], "<details open>", "{quotes}");
        }
        let source = format!("> > {FOLD}\n>\n> <details open><summary>Next</summary>y</details>");
        let texts = raw_texts(RawKind::Quote, &source, 1);
        let tags: Vec<&str> = texts.fold_tags().iter().map(|r| &source[r.clone()]).collect();
        assert_eq!(tags, ["<details>", "<details open>"]);
    }

    #[test]
    fn a_fold_from_the_clipboard_is_written_with_its_tags_and_reads_back() {
        for (tag, open) in [("<details open>", true), ("<details>", false)] {
            let pasted = parse_clipboard_html(&format!("{tag}<summary>More</summary><p>Body</p></details>")).expect("blocks");
            let [Block::Details { children, .. }] = pasted.as_slice() else { panic!("a fold: {pasted:?}") };
            let written = crate::write::write_block(&pasted[0]);
            assert!(written.starts_with(tag) && written.ends_with("</details>"), "{written}");
            let doc = crate::Document::open(&written);
            assert_eq!(doc.blocks.len(), 1);
            let Block::Details { fold, children: read } = &doc.blocks[0].block else { panic!("a fold: {written}") };
            assert_eq!((fold.open, read), (open, children), "{written}");
        }
    }

    #[test]
    fn html_text_slots_cover_details_containers_spans_center_and_tables() {
        let tight = "<details open>\n<summary>Sum</summary>\nBody line\n</details>";
        let slots = html_text_slots(tight);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].flat.text, "Sum");
        assert_eq!(slots[0].kind, HtmlSlotKind::Summary);
        assert_eq!(slots[0].details_summary, Some((0, true)));
        assert_eq!(slots[1].flat.text, "Body line");
        assert_eq!(slots[1].enclosing_details, vec![(0, true)]);
        assert_eq!(slots[1].details_summary, None);

        let closed_nested = "<details><summary>Outer</summary><details open><summary>Inner</summary>Text</details></details>";
        let slots = html_text_slots(closed_nested);
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0].details_summary, Some((0, false)));
        assert_eq!(slots[1].details_summary, Some((1, true)));
        assert_eq!(slots[1].enclosing_details, vec![(0, false)]);
        assert_eq!(slots[2].enclosing_details, vec![(0, false), (1, true)]);

        let styled = "<div><span style=\"color:#c00\">Red</span> plain</div>";
        let slots = html_text_slots(styled);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].flat.text, "Red plain");
        assert!(!slots[0].flat.html_marks.is_empty());

        let centered = "<center>Middle</center>";
        let slots = html_text_slots(centered);
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].kind, HtmlSlotKind::Flow { align: Align::Center });
        assert_eq!(slots[0].flat.text, "Middle");

        let tbl = "<table><thead><tr><th>H1</th><th>H2</th></tr></thead><tbody><tr><td>C1</td><td>C2</td></tr></tbody></table>";
        let slots = html_text_slots(tbl);
        assert_eq!(slots.len(), 4);
        assert_eq!(slots[0].kind, HtmlSlotKind::TableCell { row: 0, col: 0, header: true });
        assert_eq!(slots[3].kind, HtmlSlotKind::TableCell { row: 1, col: 1, header: false });

        assert!(html_text_slots("<!-- only comment -->").is_empty());
        assert!(html_text_slots("<p><img src=\"a.png\" alt=\"alt\"></p>").is_empty());
    }

    #[test]
    fn html_wrapper_context_across_blank_lines_nested_unclosed_and_attrs() {
        let center_both = WrapAlign { text: Align::Center, block: Align::Center };
        let right_both = WrapAlign { text: Align::Right, block: Align::Right };
        let left_both = WrapAlign { text: Align::Left, block: Align::Left };
        let none = WrapAlign::default();

        // Sample note: <div align="center"> around Markdown blocks across blank lines.
        let sample = "<div align=\"center\">\n\n**Area**\n\n![logo](logo.png)\n\n</div>\n";
        let doc = crate::doc::Document::open(sample);
        assert_eq!(entry_wrapper_aligns(&doc.blocks), vec![none, center_both, center_both, center_both]);
        // Byte-for-byte round-trip of unedited note.
        assert_eq!(doc.save(), sample);
        // Editing the inner paragraph keeps the wrapper lines intact.
        let mut edited = crate::doc::Document::open(sample);
        let caret = crate::edit::Caret { path: crate::edit::TextPath::top(1), at: 4 };
        edited.insert_text(&caret, " 51");
        assert_eq!(
            edited.save(),
            "<div align=\"center\">\n\n**Area 51**\n\n![logo](logo.png)\n\n</div>\n"
        );

        // Nested wrappers, plain inner <div>, <div align="left">, and <center>.
        let nested = concat!(
            "<div align=\"center\">\n\n",
            "Outer1\n\n",
            "<div>\n\n",
            "PlainInner\n\n",
            "</div>\n\n",
            "<div align=\"right\">\n\n",
            "RightInner\n\n",
            "<div align=\"left\">\n\n",
            "LeftInner\n\n",
            "</div>\n\n",
            "BackRight\n\n",
            "</div>\n\n",
            "Outer2\n\n",
            "</div>\n\n",
            "After\n",
        );
        let blocks = crate::read::parse_blocks(nested);
        let aligns = block_wrapper_aligns(&blocks, none);
        assert_eq!(
            aligns,
            vec![
                none,        // <div align="center">
                center_both, // Outer1
                center_both, // <div>
                center_both, // PlainInner
                center_both, // </div>
                center_both, // <div align="right">
                right_both,  // RightInner
                right_both,  // <div align="left">
                left_both,   // LeftInner
                left_both,   // </div>
                right_both,  // BackRight
                right_both,  // </div>
                center_both, // Outer2
                center_both, // </div>
                none,        // After
            ]
        );

        // Unclosed wrapper applies to the end of the note (matching HTML5 / Electron).
        let unclosed = "<center>\n\nFirst\n\nSecond\n";
        let blocks = crate::read::parse_blocks(unclosed);
        assert_eq!(block_wrapper_aligns(&blocks, none), vec![none, center_both, center_both]);

        // style="text-align:..." sets text alignment without block-box centering; overrides align="...".
        let styled = concat!(
            "<div style=\"text-align: center\">\n\nP1\n\n</div>\n\n",
            "<section style=\"color: red; text-align: right !important\">\n\nP2\n\n</section>\n\n",
            "<section align=\"center\">\n\nP3\n\n</section>\n\n",
            "<div align=\"center\" style=\"text-align: left\">\n\nP4\n\n</div>\n",
        );
        let blocks = crate::read::parse_blocks(styled);
        let aligns = block_wrapper_aligns(&blocks, none);
        assert_eq!(aligns[1], WrapAlign { text: Align::Center, block: Align::None });
        assert_eq!(aligns[4], WrapAlign { text: Align::Right, block: Align::None });
        assert_eq!(aligns[7], none); // HTML5 ignores align on <section>
        assert_eq!(aligns[10], WrapAlign { text: Align::Left, block: Align::None });

        // <p align="center"> auto-closes before block elements across blank lines (HTML5),
        // while single-block <p style="text-align:..."> and <div align="center"><h1>...</h1></div> work.
        let p_across = "<p align=\"center\">\n\nPara\n\n</p>\n";
        let blocks = crate::read::parse_blocks(p_across);
        assert_eq!(block_wrapper_aligns(&blocks, none), vec![none, none, none]);

        let single_p = parse(RawKind::Html, "<p style=\"text-align: right\">Hi</p>");
        assert!(matches!(single_p, RawView::Html(ref v) if matches!(v.as_slice(), [HtmlBlock::Aligned { align: Align::Right, .. }])));

        let single_h = parse(RawKind::Html, "<div align=\"center\"><h1>Title</h1></div>");
        assert!(matches!(single_h, RawView::Html(ref v) if matches!(v.as_slice(), [HtmlBlock::Aligned { align: Align::Center, .. }])));

        // Multi-tag HTML block opening two nested wrappers without a blank line between them.
        let multi = "<div align=\"center\">\n<div align=\"right\">\n\nInner\n\n</div>\n</div>\n\nAfter\n";
        let blocks = crate::read::parse_blocks(multi);
        assert_eq!(block_wrapper_aligns(&blocks, none), vec![none, right_both, right_both, none]);
    }

    #[test]
    fn html_explicit_anchor_handles_quoted_gt_spaces_and_unclosed_tags() {
        use crate::htmltarget::html_has_target as html_has_explicit_anchor;
        assert!(html_has_explicit_anchor("<div title=\"a > b\" id=\"spot\">body</div>", "spot"));
        assert!(html_has_explicit_anchor("<div id = \"spot\">Target</div>", "spot"));
        assert!(html_has_explicit_anchor("<a name = 'spot' />", "spot"));
        assert!(!html_has_explicit_anchor("<div data-id=\"spot\">Target</div>", "spot"));
        assert!(!html_has_explicit_anchor("<div title=\"id='spot'\">Target</div>", "spot"));
        // Many unclosed open tags without `>` finish in a single linear pass.
        let unclosed = "<div ".repeat(20_000);
        TAG_END_SCANS.set(0);
        assert!(!html_has_explicit_anchor(&unclosed, "spot"));
        assert_eq!(TAG_END_SCANS.get(), 1);
    }

    #[test]
    fn self_closing_slash_must_be_outside_an_attribute_value() {
        let (tokens, _) = tokenize_html_with("Body <a id=spot/></a>", true).unwrap();
        assert_eq!(
            tokens[1],
            Token::Open { name: "a".into(), self_close: false, attrs: vec![("id".into(), "spot/".into())] }
        );
        for attrs in ["id=spot /", "id='spot'/"] {
            assert_eq!(parse_attrs(attrs), Some((vec![("id".into(), "spot".into())], true)));
        }
    }

    #[test]
    fn compact_details_with_leading_comment_keeps_summary_plain() {
        let src = "<details><!-- note --><summary>S^[one]</summary>Body</details>\n\nAfter^[two]\n";
        let view = parse(RawKind::Html, "<details><!-- note --><summary>S^[one]</summary>Body</details>");
        match view {
            RawView::Html(blocks) => match blocks.as_slice() {
                [HtmlBlock::Details { summary_inlines, .. }] => {
                    assert!(summary_inlines.is_none(), "expected plain summary after comment: {summary_inlines:?}");
                }
                other => panic!("unexpected html blocks: {other:?}"),
            },
            other => panic!("unexpected raw view: {other:?}"),
        }
        let doc = crate::Document::open(src);
        let idx = crate::footnotes::FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.inline_body(1), Some("two"));
    }

    #[test]
    fn raw_texts_cached_counts_every_source_lookup() {
        crate::edit::raw_source_lookups::take();
        let _ = raw_texts_cached(RawKind::Html, "<p>direct lookup count</p>");
        assert_eq!(crate::edit::raw_source_lookups::take(), 1);
        let _ = raw_texts_cached(RawKind::Html, "<p>direct lookup count</p>");
        assert_eq!(crate::edit::raw_source_lookups::take(), 1);
    }

    #[test]
    fn deep_html_table_preserves_following_fold_and_guards_nesting_stack() {
        let open_q = "<blockquote>".repeat(crate::quote::MAX_QUOTE_DEPTH - 1);
        let close_q = "</blockquote>".repeat(crate::quote::MAX_QUOTE_DEPTH - 1);
        let source = format!(
            "<div>{open_q}<table><tr><td>a</td></tr></table>{close_q}<details><summary>S</summary><p>b</p></details></div>"
        );
        let texts = raw_texts(RawKind::Html, &source, 1);
        assert_eq!(texts.fold_count(), 1);
        let tag = texts.fold_tag(0).expect("fold tag");
        assert_eq!(&source[tag], "<details>");
        let sum_paths = html_summary_paths(&source, &TextPath::top(0));
        let details_off = source.find("<details>").unwrap();
        assert!(sum_paths.contains_key(&details_off));

        for quotes in [10usize, 100usize] {
            let open_q = "<blockquote>".repeat(quotes);
            let close_q = "</blockquote>".repeat(quotes);
            let deep = format!(
                "<div>{open_q}<table><tr><td>a</td></tr></table>{close_q}<details><summary>S</summary><p>b</p></details></div>"
            );
            let handle = std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn(move || {
                    let _ = parse(RawKind::Html, &deep);
                    let _ = raw_texts(RawKind::Html, &deep, 1);
                })
                .expect("spawn");
            handle.join().expect("deep html must not overflow a 2 MB stack");
        }
    }
}
