//! Read-only visual drawing for `Block::Raw` blocks (tables, blockquotes,
//! code blocks, horizontal rules, restricted HTML, and front matter), matching
//! the Marklore Electron stylesheets without modifying the underlying AST.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, DispatchPhase, Element, ElementId, Font, FontStyle,
    FontWeight, GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, SharedString, StrikethroughStyle, Style, StyledText, TextAlign,
    TextRun, UnderlineStyle, Window, canvas, div, fill, point, px, relative, size,
};
use marklore_core::edit::{ATOM, Flat, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::model::plain;
use marklore_core::rawview::{self, Align, HtmlBlock, HtmlInline, RawView, TableView};
use marklore_core::refdefs::RefDefs;
use marklore_core::{Block, Inline, Marks, RawKind};

use crate::find::{HitSpan, current_match_bg, match_bg};
use crate::formula::formula_element;
use crate::images::ImageContext;
use crate::textblock::{BlockLayout, Formulas, TextStyle, formula, layout_with_footnotes_at};

pub(super) const MAX_QUOTE_DEPTH: usize = 8;

/// Whether a raw block can hold further blocks: only those stop at
/// `MAX_QUOTE_DEPTH`; a table, code block or rule still draws there.
pub(super) fn nests(kind: RawKind) -> bool {
    matches!(kind, RawKind::Quote | RawKind::Html | RawKind::Other)
}

const MAX_CACHE_ENTRIES: usize = 256;

/// The shared hover shadow for prose tables, diagrams and images.
pub(crate) fn prose_shadow(amount: f32, rest_alpha: f32, rest_y: f32, rest_blur: f32) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: gpui::black().opacity((rest_alpha + (18.0 - rest_alpha) * amount) / 255.0),
        offset: gpui::point(px(0.0), px(rest_y + (3.0 - rest_y) * amount)),
        blur_radius: px(rest_blur + (12.0 - rest_blur) * amount),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Pre-parsed view cached per `(RawKind, source)` to avoid reparsing while scrolling.
pub(super) enum PreparedView {
    Table(Rc<PreparedTable>),
    Quote(Vec<PreparedQuoteBlock>),
    Code {
        lang: Option<String>,
        code: SharedString,
    },
    Rule,
    Html(Vec<HtmlBlock>),
    /// Blocks side by side: each column's share and blocks.
    Columns(Vec<(Option<f32>, Vec<Block>)>),
    FrontMatter(usize),
    Fallback,
}

pub(super) enum PreparedQuoteBlock {
    Paragraph {
        inlines: Vec<Inline>,
        math_flat: Option<Rc<Flat>>,
    },
    Other(Block),
}

pub(super) struct PreparedTable {
    pub(super) source: String,
    pub(super) align: Vec<Align>,
    pub(super) header: Vec<Vec<Inline>>,
    pub(super) rows: Vec<Vec<Vec<Inline>>>,
    pub(super) has_images: bool,
}

#[derive(Clone)]
enum PreparedCell {
    Runs(SharedString, Vec<TextRun>),
    Math(Rc<Flat>),
}

struct CachedTableCols {
    source: String,
    ref_hash: u64,
    fn_hash: u64,
    max_table_w: Pixels,
    outer: Pixels,
    style_name: &'static str,
    size_bits: u32,
    lh_bits: u32,
    scale_bits: u32,
    full_width: bool,
    caret_cells: bool,
    table_style: crate::settings::TableStyle,
    dark: bool,
    font: Font,
    header_font: Font,
    mono: Font,
    dpr_bits: u32,
    image_scope: Option<TableImageScope>,
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
}

#[derive(PartialEq, Eq, Hash)]
struct TableImageScope {
    store: gpui::EntityId,
    revision: u64,
    viewport_height: u32,
    note: std::path::PathBuf,
    library: Option<std::path::PathBuf>,
}

struct CachedInline {
    flat: Flat,
    width: Pixels,
    size_bits: u32,
    lh_bits: u32,
    dark: bool,
    weight: FontWeight,
    font_style: FontStyle,
    family: SharedString,
    color: Hsla,
    fn_hash: u64,
    fn_read: bool,
    fn_path: Option<TextPath>,
    fn_occ_offsets: Vec<(String, usize)>,
    lay: Rc<BlockLayout>,
}

struct CacheEntry {
    kind: u8,
    ref_hash: u64,
    source: String,
    prepared: Rc<PreparedView>,
}

#[derive(Clone, Default)]
struct RawDocCtx {
    ref_defs: Option<Arc<RefDefs>>,
    footnotes: Option<Arc<FootnoteIndex>>,
    is_read: bool,
}

thread_local! {
    static VIEW_CACHE: RefCell<HashMap<u64, CacheEntry>> = RefCell::new(HashMap::new());
    static TABLE_CACHE: RefCell<HashMap<u64, CachedTableCols>> = RefCell::new(HashMap::new());
    static INLINE_CACHE: RefCell<HashMap<u64, CachedInline>> = RefCell::new(HashMap::new());
    static RAW_DOC_CTX: RefCell<RawDocCtx> = RefCell::new(RawDocCtx::default());
}

pub(crate) fn set_active_doc_ctx(
    ref_defs: Option<Arc<RefDefs>>,
    footnotes: Option<Arc<FootnoteIndex>>,
    is_read: bool,
) {
    RAW_DOC_CTX.with(|c| {
        *c.borrow_mut() = RawDocCtx {
            ref_defs,
            footnotes,
            is_read,
        };
    });
}

pub(crate) fn with_doc_ctx<R>(
    ref_defs: Option<Arc<RefDefs>>,
    footnotes: Option<Arc<FootnoteIndex>>,
    is_read: bool,
    f: impl FnOnce() -> R,
) -> R {
    struct Guard(RawDocCtx);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = std::mem::take(&mut self.0);
            RAW_DOC_CTX.with(|c| {
                *c.borrow_mut() = prev;
            });
        }
    }
    let prev = RAW_DOC_CTX.with(|c| {
        std::mem::replace(
            &mut *c.borrow_mut(),
            RawDocCtx {
                ref_defs,
                footnotes,
                is_read,
            },
        )
    });
    let _guard = Guard(prev);
    f()
}

fn active_ref_defs_hash() -> u64 {
    RAW_DOC_CTX.with(|c| c.borrow().ref_defs.as_ref().map_or(0, |d| d.hash()))
}

fn with_active_ref_defs<R>(f: impl FnOnce() -> R) -> R {
    let refs = RAW_DOC_CTX.with(|c| c.borrow().ref_defs.clone());
    match refs {
        Some(r) if !r.is_empty() => marklore_core::read::with_ref_defs_arc(&r, f),
        _ => f(),
    }
}

pub(crate) fn active_footnotes_pair() -> Option<(Arc<FootnoteIndex>, bool)> {
    RAW_DOC_CTX.with(|c| {
        let ctx = c.borrow();
        ctx.footnotes
            .as_ref()
            .filter(|f| !f.is_empty())
            .map(|f| (Arc::clone(f), ctx.is_read))
    })
}

pub(crate) fn active_footnotes_hash() -> u64 {
    RAW_DOC_CTX.with(|c| {
        let ctx = c.borrow();
        match ctx.footnotes.as_ref().filter(|f| !f.is_empty()) {
            Some(f) => (f.index_hash() << 1) | u64::from(ctx.is_read),
            None => 0,
        }
    })
}

pub(crate) fn with_active_footnotes<R>(
    f: impl FnOnce(Option<(&FootnoteIndex, bool)>) -> R,
) -> R {
    let pair = active_footnotes_pair();
    f(pair.as_ref().map(|(idx, r)| (&**idx, *r)))
}

pub fn invalidate_color_caches() {
    TABLE_CACHE.with(|c| c.borrow_mut().clear());
    INLINE_CACHE.with(|c| c.borrow_mut().clear());
}

fn kind_tag(kind: RawKind) -> u8 {
    match kind {
        RawKind::FrontMatter => 0,
        RawKind::Html => 1,
        RawKind::Code => 2,
        RawKind::Table => 3,
        RawKind::Quote => 4,
        RawKind::Rule => 5,
        RawKind::Other | RawKind::IndexRun => 6,
    }
}

fn cache_key(kind: u8, ref_hash: u64, source: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    kind.hash(&mut h);
    ref_hash.hash(&mut h);
    source.hash(&mut h);
    h.finish()
}

pub(super) fn prepare_quote_blocks(blocks: Vec<Block>) -> Vec<PreparedQuoteBlock> {
    blocks
        .into_iter()
        .map(|b| match b {
            Block::Paragraph(inlines) => {
                let math_flat =
                    needs_rich_layout(&inlines).then(|| Rc::new(Flat::from_inlines(&inlines)));
                PreparedQuoteBlock::Paragraph { inlines, math_flat }
            }
            other => PreparedQuoteBlock::Other(other),
        })
        .collect()
}

fn build_prepared(kind: RawKind, source: &str) -> PreparedView {
    with_active_ref_defs(|| match rawview::parse(kind, source) {
        RawView::Table(TableView { align, header, rows }) => PreparedView::Table(Rc::new(PreparedTable {
            source: source.to_string(),
            has_images: header.iter().chain(rows.iter().flatten()).any(|cell| crate::tablewidths::holds_image(cell)),
            align,
            header,
            rows,
        })),
        RawView::Quote(blocks) => PreparedView::Quote(prepare_quote_blocks(blocks)),
        RawView::Code { lang, code } => PreparedView::Code {
            lang,
            code: SharedString::from(code),
        },
        RawView::Rule => PreparedView::Rule,
        RawView::Html(blocks) => PreparedView::Html(blocks),
        RawView::Columns(columns) => PreparedView::Columns(columns),
        RawView::FrontMatter(keys) => PreparedView::FrontMatter(keys),
        RawView::Fallback => PreparedView::Fallback,
    })
}

pub(super) fn cached_view(kind: RawKind, source: &str) -> Rc<PreparedView> {
    let tag = kind_tag(kind) | if marklore_core::read::cjk_emphasis() { 0x80 } else { 0 };
    let ref_hash = active_ref_defs_hash();
    let key = cache_key(tag, ref_hash, source);
    VIEW_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(entry) = map.get(&key) {
            if entry.kind == tag && entry.ref_hash == ref_hash && entry.source == source {
                return Rc::clone(&entry.prepared);
            }
        }
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
        let prepared = Rc::new(build_prepared(kind, source));
        crate::trace::count_miss("raw");
        map.insert(
            key,
            CacheEntry {
                kind: tag,
                ref_hash,
                source: source.to_string(),
                prepared: Rc::clone(&prepared),
            },
        );
        prepared
    })
}

pub type RawHitMap = HashMap<usize, Vec<(Vec<HitSpan>, bool)>>;

/// Draws the text of cell `(row, column)` of the note's table, with the
/// cell's style, alignment and padding (`tablecell.rs`).
pub type CellRenderer<'a> = &'a dyn Fn(usize, usize, &TextStyle, TextAlign, (Pixels, Pixels, Pixels)) -> AnyElement;

/// Draws the editable body of a code block (`codeedit.rs`).
pub type CodeRenderer<'a> = &'a dyn Fn(&TextStyle) -> AnyElement;

pub struct RawSegment {
    pub slot: usize,
    pub flat: Option<Flat>,
    pub plain: String,
}

/// Extracts searchable text segments from a `Block::Raw` in the exact slot
/// order used by `render_with_hits`.
pub fn extract_raw_segments(kind: RawKind, source: &str) -> Vec<RawSegment> {
    let mut out = Vec::new();
    let mut slot = 0usize;
    extract_view_segments(kind, source, 1, &mut slot, &mut out);
    out
}

fn extract_view_segments(
    kind: RawKind,
    source: &str,
    depth: usize,
    slot: &mut usize,
    out: &mut Vec<RawSegment>,
) {
    let view = cached_view(kind, source);
    match &*view {
        PreparedView::Table(table) => {
            let ncols = table.align.len();
            if !table.header.is_empty() {
                for j in 0..ncols {
                    if let Some(cell) = table.header.get(j) {
                        push_inline_segment(cell, slot, out);
                    }
                }
            }
            for row in &table.rows {
                for j in 0..ncols {
                    if let Some(cell) = row.get(j) {
                        push_inline_segment(cell, slot, out);
                    }
                }
            }
        }
        PreparedView::Quote(blocks) => {
            for b in blocks {
                match b {
                    PreparedQuoteBlock::Paragraph {
                        math_flat: Some(flat),
                        ..
                    } => {
                        out.push(RawSegment {
                            slot: *slot,
                            flat: Some((**flat).clone()),
                            plain: String::new(),
                        });
                        *slot += 1;
                    }
                    PreparedQuoteBlock::Paragraph {
                        inlines,
                        math_flat: None,
                    } => {
                        push_inline_segment(inlines, slot, out);
                    }
                    PreparedQuoteBlock::Other(inner) => {
                        extract_inner_segments(inner, depth, slot, out);
                    }
                }
            }
        }
        PreparedView::Code { code, .. } => {
            out.push(RawSegment {
                slot: *slot,
                flat: None,
                plain: code.to_string(),
            });
            *slot += 1;
        }
        PreparedView::Rule | PreparedView::FrontMatter(_) => {}
        PreparedView::Html(blocks) => extract_html_segments(blocks, depth, slot, out),
        PreparedView::Columns(columns) => {
            for (_, blocks) in columns {
                for b in blocks {
                    extract_inner_segments(b, depth, slot, out);
                }
            }
        }
        PreparedView::Fallback => {
            out.push(RawSegment {
                slot: *slot,
                flat: None,
                plain: source.to_string(),
            });
            *slot += 1;
        }
    }
}

fn push_inline_segment(inlines: &[Inline], slot: &mut usize, out: &mut Vec<RawSegment>) {
    if needs_rich_layout(inlines) {
        out.push(RawSegment {
            slot: *slot,
            flat: Some(Flat::from_inlines(inlines)),
            plain: String::new(),
        });
    } else {
        out.push(RawSegment {
            slot: *slot,
            flat: None,
            plain: inlines_plain_text(inlines),
        });
    }
    *slot += 1;
}

fn extract_inner_segments(
    block: &Block,
    depth: usize,
    slot: &mut usize,
    out: &mut Vec<RawSegment>,
) {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            push_inline_segment(inlines, slot, out);
        }
        Block::Details { fold, children } => {
            if let Some(first) = children.first() {
                extract_inner_segments(first, depth, slot, out);
            }
            if !fold.folded {
                for child in children.iter().skip(1) {
                    extract_inner_segments(child, depth, slot, out);
                }
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for b in &col.blocks {
                    extract_inner_segments(b, depth, slot, out);
                }
            }
        }
        Block::MathDisplay { .. } => {}
        Block::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    extract_inner_segments(b, depth, slot, out);
                }
            }
        }
        Block::Quote(children) => {
            for child in children {
                extract_inner_segments(child, depth + 1, slot, out);
            }
        }
        Block::Raw { kind, source } => {
            if depth >= MAX_QUOTE_DEPTH && nests(*kind) {
                out.push(RawSegment {
                    slot: *slot,
                    flat: None,
                    plain: source.clone(),
                });
                *slot += 1;
            } else {
                extract_view_segments(*kind, source, depth + 1, slot, out);
            }
        }
    }
}

fn html_flow_is_special(flow: &[HtmlInline]) -> bool {
    flow.iter().any(|n| {
        matches!(
            n,
            HtmlInline::Img { .. }
                | HtmlInline::Text { sub: true, .. }
                | HtmlInline::Text { sup: true, .. }
        )
    })
}

fn html_flow_to_inlines(flow: &[HtmlInline]) -> Vec<Inline> {
    flow.iter()
        .filter_map(|n| match n {
            HtmlInline::Text { text, marks, .. } => Some(Inline::Text {
                text: text.clone(),
                marks: *marks,
            }),
            HtmlInline::Break => Some(Inline::HardBreak),
            HtmlInline::Img { .. } => None,
        })
        .collect()
}

fn html_flow_plain(flow: &[HtmlInline]) -> String {
    let mut s = String::new();
    for n in flow {
        match n {
            HtmlInline::Text { text, .. } => s.push_str(text),
            HtmlInline::Break => s.push('\n'),
            HtmlInline::Img { .. } => s.push(ATOM),
        }
    }
    s
}

fn extract_html_segments(blocks: &[HtmlBlock], depth: usize, slot: &mut usize, out: &mut Vec<RawSegment>) {
    for block in blocks {
        match block {
            HtmlBlock::CommentOnly => {}
            HtmlBlock::Blocks(blocks) => blocks.iter().for_each(|b| extract_inner_segments(b, depth, slot, out)),
            HtmlBlock::Flow(flow) => {
                if !html_flow_is_special(flow) {
                    let inlines = html_flow_to_inlines(flow);
                    push_inline_segment(&inlines, slot, out);
                } else {
                    out.push(RawSegment {
                        slot: *slot,
                        flat: None,
                        plain: html::html_flow_searchable_plain(flow),
                    });
                    *slot += 1;
                }
            }
            HtmlBlock::Aligned { blocks, .. } => {
                extract_html_segments(blocks, depth, slot, out);
            }
            HtmlBlock::Details {
                open,
                summary,
                body,
            } => {
                if !summary.is_empty() {
                    if !html_flow_is_special(summary) {
                        let inlines = html_flow_to_inlines(summary);
                        push_inline_segment(&inlines, slot, out);
                    } else {
                        out.push(RawSegment {
                            slot: *slot,
                            flat: None,
                            plain: html_flow_plain(summary),
                        });
                        *slot += 1;
                    }
                }
                if *open && !body.is_empty() {
                    extract_html_segments(body, depth, slot, out);
                }
            }
        }
    }
}

/// Extracts flat text segments for AI marks from a `Block::Raw` in the exact
/// slot order used by `render_with_hits`.
pub fn extract_raw_mark_segments(kind: RawKind, source: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut slot = 0usize;
    extract_view_mark_segments(kind, source, 1, &mut slot, &mut out);
    out
}

fn extract_view_mark_segments(
    kind: RawKind,
    source: &str,
    depth: usize,
    slot: &mut usize,
    out: &mut Vec<(usize, String)>,
) {
    let view = cached_view(kind, source);
    match &*view {
        PreparedView::Table(table) => {
            let ncols = table.align.len();
            if !table.header.is_empty() {
                for j in 0..ncols {
                    if let Some(cell) = table.header.get(j) {
                        out.push((*slot, Flat::from_inlines(cell).text));
                        *slot += 1;
                    }
                }
            }
            for row in &table.rows {
                for j in 0..ncols {
                    if let Some(cell) = row.get(j) {
                        out.push((*slot, Flat::from_inlines(cell).text));
                        *slot += 1;
                    }
                }
            }
        }
        PreparedView::Quote(blocks) => {
            for b in blocks {
                match b {
                    PreparedQuoteBlock::Paragraph { math_flat: Some(flat), .. } => {
                        out.push((*slot, flat.text.clone()));
                        *slot += 1;
                    }
                    PreparedQuoteBlock::Paragraph { inlines, math_flat: None } => {
                        out.push((*slot, Flat::from_inlines(inlines).text));
                        *slot += 1;
                    }
                    PreparedQuoteBlock::Other(inner) => {
                        extract_inner_mark_segments(inner, depth, slot, out);
                    }
                }
            }
        }
        PreparedView::Code { code, .. } => {
            out.push((*slot, code.to_string()));
            *slot += 1;
        }
        PreparedView::Rule | PreparedView::FrontMatter(_) => {}
        PreparedView::Html(blocks) => extract_html_mark_segments(blocks, depth, slot, out),
        PreparedView::Columns(columns) => {
            for (_, blocks) in columns {
                for b in blocks {
                    extract_inner_mark_segments(b, depth, slot, out);
                }
            }
        }
        PreparedView::Fallback => {
            out.push((*slot, source.to_string()));
            *slot += 1;
        }
    }
}

fn extract_inner_mark_segments(
    block: &Block,
    depth: usize,
    slot: &mut usize,
    out: &mut Vec<(usize, String)>,
) {
    match block {
        Block::Paragraph(inlines) | Block::Heading { content: inlines, .. } => {
            out.push((*slot, Flat::from_inlines(inlines).text));
            *slot += 1;
        }
        Block::Details { fold, children } => {
            if let Some(first) = children.first() {
                extract_inner_mark_segments(first, depth, slot, out);
            }
            if !fold.folded {
                for child in children.iter().skip(1) {
                    extract_inner_mark_segments(child, depth, slot, out);
                }
            }
        }
        Block::Columns(cols) => {
            for col in cols {
                for b in &col.blocks {
                    extract_inner_mark_segments(b, depth, slot, out);
                }
            }
        }
        Block::MathDisplay { .. } => {}
        Block::List { items, .. } => {
            for item in items {
                for b in &item.blocks {
                    extract_inner_mark_segments(b, depth, slot, out);
                }
            }
        }
        Block::Quote(children) => {
            for child in children {
                extract_inner_mark_segments(child, depth + 1, slot, out);
            }
        }
        Block::Raw { kind, source } => {
            if depth >= MAX_QUOTE_DEPTH && nests(*kind) {
                out.push((*slot, source.clone()));
                *slot += 1;
            } else {
                extract_view_mark_segments(*kind, source, depth + 1, slot, out);
            }
        }
    }
}

fn extract_html_mark_segments(
    blocks: &[HtmlBlock],
    depth: usize,
    slot: &mut usize,
    out: &mut Vec<(usize, String)>,
) {
    for block in blocks {
        match block {
            HtmlBlock::CommentOnly => {}
            HtmlBlock::Blocks(blocks) => blocks.iter().for_each(|b| extract_inner_mark_segments(b, depth, slot, out)),
            HtmlBlock::Flow(flow) => {
                let text = if !html_flow_is_special(flow) {
                    Flat::from_inlines(&html_flow_to_inlines(flow)).text
                } else {
                    html_flow_plain(flow)
                };
                out.push((*slot, text));
                *slot += 1;
            }
            HtmlBlock::Aligned { blocks, .. } => {
                extract_html_mark_segments(blocks, depth, slot, out);
            }
            HtmlBlock::Details { open, summary, body } => {
                if !summary.is_empty() {
                    let text = if !html_flow_is_special(summary) {
                        Flat::from_inlines(&html_flow_to_inlines(summary)).text
                    } else {
                        html_flow_plain(summary)
                    };
                    out.push((*slot, text));
                    *slot += 1;
                }
                if *open && !body.is_empty() {
                    extract_html_mark_segments(body, depth, slot, out);
                }
            }
        }
    }
}

/// Context for painting and hit-testing AI marks inside a `Block::Raw`.
pub struct RawMarksCtx<'a> {
    pub spans: &'a crate::aimarks::RawMarkMap,
    pub editor: gpui::Entity<crate::editor::Editor>,
    pub list: gpui::ListState,
    pub popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pub pressed: Rc<RefCell<Option<String>>>,
    pub has_dialog: bool,
}

#[derive(Clone)]
struct RawMarkClick {
    editor: gpui::Entity<crate::editor::Editor>,
    list: gpui::ListState,
    popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pressed: Rc<RefCell<Option<String>>>,
    has_dialog: bool,
}

impl<'a> RawMarksCtx<'a> {
    fn for_slot(&self, slot: usize) -> Option<(&'a [crate::aimarks::Span], RawMarkClick)> {
        let spans = self.spans.get(&slot).filter(|s| !s.is_empty())?;
        Some((
            spans.as_slice(),
            RawMarkClick {
                editor: self.editor.clone(),
                list: self.list.clone(),
                popup: self.popup.clone(),
                rects: self.rects.clone(),
                pressed: self.pressed.clone(),
                has_dialog: self.has_dialog,
            },
        ))
    }
}

pub(in crate::rawdraw) fn slot_marks<'a>(
    marks: Option<&RawMarksCtx<'a>>,
    slot: usize,
) -> Option<(&'a [crate::aimarks::Span], RawMarkClick)> {
    marks.and_then(|m| m.for_slot(slot))
}

fn record_raw_mark_rects(
    rects: &RefCell<HashMap<String, Bounds<Pixels>>>,
    hits: &[(Bounds<Pixels>, String)],
) {
    let mut map = rects.borrow_mut();
    for (hit, id) in hits {
        map.entry(id.clone())
            .and_modify(|existing| *existing = existing.union(hit))
            .or_insert(*hit);
    }
}

fn register_raw_mark_clicks(
    hits: Vec<(Bounds<Pixels>, String)>,
    click: RawMarkClick,
    on_link: impl Fn(Point<Pixels>) -> bool + 'static,
    window: &mut Window,
) {
    if hits.is_empty() || click.has_dialog {
        return;
    }
    let on_link = Rc::new(on_link);
    {
        let hits = hits.clone();
        let click = click.clone();
        let on_link = Rc::clone(&on_link);
        window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
            if phase != DispatchPhase::Bubble
                || ev.button != MouseButton::Left
                || ev.modifiers.shift
                || ev.modifiers.control
                || ev.modifiers.alt
                || ev.modifiers.platform
                || !click.list.viewport_bounds().contains(&ev.position)
                || click.popup.get().is_some_and(|b| b.contains(&ev.position))
                || on_link(ev.position)
                || click.editor.read(cx).preview_paint_is_stale()
            {
                return;
            }
            if let Some((_, id)) = hits.iter().find(|(hit, _)| hit.contains(&ev.position)) {
                *click.pressed.borrow_mut() = Some(id.clone());
                click.editor.update(cx, |ed, cx| {
                    if !ed.shell_modal_open && (ed.anchor.is_some() || ed.cells.sel.is_some()) {
                        ed.anchor = None;
                        ed.cells.sel = None;
                        cx.notify();
                    }
                });
            }
        });
    }
    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble
            || ev.button != MouseButton::Left
            || ev.modifiers.shift
            || ev.modifiers.control
            || ev.modifiers.alt
            || ev.modifiers.platform
            || !click.list.viewport_bounds().contains(&ev.position)
            || click.popup.get().is_some_and(|b| b.contains(&ev.position))
            || on_link(ev.position)
            || click.editor.read(cx).preview_paint_is_stale()
        {
            return;
        }
        if let Some((_, id)) = hits.iter().find(|(hit, _)| hit.contains(&ev.position)) {
            if click.pressed.borrow().as_deref() == Some(id.as_str()) {
                *click.pressed.borrow_mut() = None;
                let ed = click.editor.read(cx);
                if ed.sel().is_none() && ed.cells.sel.is_none() && !ed.shell_modal_open {
                    let shell = ed.ai_marks.shell.clone();
                    crate::aimarks::EditorMarks::open(shell, id.clone(), window, cx);
                }
            }
        }
    });
}

/// Renders a `Block::Raw` block, optionally highlighting matched ranges.
/// Returns `None` for `RawKind::Other` or HTML outside the supported subset
/// so `Editor` falls back to `Editor::raw`.
#[allow(clippy::too_many_arguments)]
pub fn render_with_hits(
    max_width: Pixels,
    path: &TextPath,
    kind: RawKind,
    source: &str,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    table_hits: Option<&TableHits>,
    cells: Option<crate::tablecell::CellBox>,
    order: Option<&[usize]>,
    code_box: Option<CodeRenderer>,
    window: &mut Window,
) -> Option<AnyElement> {
    render_with_marks(
        max_width, path, kind, source, style, formulas, images, hits, None,
        table_hits, cells, order, code_box, None, window,
    )
}

/// Renders a `Block::Raw` block with optional search hits and AI marks.
#[allow(clippy::too_many_arguments)]
pub fn render_with_marks(
    max_width: Pixels,
    path: &TextPath,
    kind: RawKind,
    source: &str,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    table_hits: Option<&TableHits>,
    cells: Option<crate::tablecell::CellBox>,
    order: Option<&[usize]>,
    code_box: Option<CodeRenderer>,
    html_sel: Option<html::HtmlSelectCtx>,
    window: &mut Window,
) -> Option<AnyElement> {
    let t = crate::trace::begin();
    let mut slot = 0usize;
    let mut fn_occ: HashMap<(TextPath, String), usize> = HashMap::new();
    // A table of the note: where its rows and columns are laid out is kept
    // for the context menu (`TableHits`).
    let view = (kind == RawKind::Table || kind == RawKind::Code).then(|| cached_view(kind, source));
    let out = with_active_ref_defs(|| match (kind, view.as_deref(), table_hits, code_box) {
        (_, Some(PreparedView::Table(table)), sink, _) if sink.is_some() || cells.is_some() => {
            let record = sink.map(|s| (s.clone(), path.clone()));
            Some(match (table.has_images, images, cells) {
                (true, Some(images), Some(cells)) => {
                    let mut images = images.clone();
                    images.layout = None;
                    ImageTable {
                        max_width,
                        table: Rc::clone(table),
                        style: style.clone(),
                        formulas: formulas.clone(),
                        images,
                        record,
                        cells,
                        order: order.map(<[usize]>::to_vec),
                        wrap: html::wrap_align(),
                    }.into_any_element()
                }
                (_, images, cells) => render_table(
                    max_width, table, path, style, formulas, hits, marks, &mut slot, &mut fn_occ, record,
                    cells.as_deref(), order, None, cell_images(table, images).as_ref(), window,
                ),
            })
        }
        (_, Some(PreparedView::Code { .. }), _, Some(renderer)) => {
            Some(renderer(style))
        }
        _ if kind == RawKind::Html => match html_sel {
            Some(ctx) => Some(html::render_selectable_html(max_width, path, source, style, formulas, images, hits, marks, ctx, window)),
            None => render_with_ctx(max_width, path, kind, source, style, formulas, images, 1, hits, marks, &mut slot, &mut fn_occ, window),
        },
        _ => render_with_ctx(max_width, path, kind, source, style, formulas, images, 1, hits, marks, &mut slot, &mut fn_occ, window),
    });
    crate::trace::end(t, "raw_render", "");
    out
}

/// Fallback raw block renderer with search hit and AI mark highlights.
pub fn render_fallback_marks(
    source: &str,
    color: Hsla,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<&RawMarksCtx<'_>>,
) -> AnyElement {
    let n = f32::from(style.size);
    let mut col = div()
        .flex()
        .flex_col()
        .font(style.mono.clone())
        .text_size(style.size * 0.85)
        .text_color(color)
        .bg(style.code_bg)
        .px(px(0.5 * n))
        .py(px(0.25 * n));
    let slot_m = slot_marks(marks, 0);
    let mut mono_style = style.clone();
    mono_style.font = style.mono.clone();
    mono_style.size = style.size * 0.85;
    mono_style.color = color;
    let mut offset = 0usize;
    for raw_line in source.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line_start = offset;
        let line_end = line_start + line.len();
        offset += raw_line.len() + 1;
        if line.is_empty() {
            col = col.child(div().child(" "));
            continue;
        }
        let local_hits: Vec<(Vec<HitSpan>, bool)> = hits
            .unwrap_or(&[])
            .iter()
            .filter_map(|(spans, cur)| {
                let mut local = Vec::new();
                for s in spans {
                    if let HitSpan::Flat(r) = s {
                        let a = r.start.max(line_start);
                        let b = r.end.min(line_end);
                        if a < b {
                            local.push(HitSpan::Flat((a - line_start)..(b - line_start)));
                        }
                    }
                }
                (!local.is_empty()).then_some((local, *cur))
            })
            .collect();
        let local_marks: Vec<crate::aimarks::Span> = slot_m
            .as_ref()
            .map(|(spans, _)| {
                spans
                    .iter()
                    .filter_map(|s| {
                        let a = s.range.start.max(line_start);
                        let b = s.range.end.min(line_end);
                        (a < b).then(|| crate::aimarks::Span {
                            range: (a - line_start)..(b - line_start),
                            id: s.id.clone(),
                            taken: s.taken,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let (false, Some((_, click))) = (local_marks.is_empty(), &slot_m) {
            col = col.child(
                MathInlineElement::new(
                    Rc::new(Flat::from_code(line)),
                    mono_style.clone(),
                    formulas.clone(),
                    TextAlign::Left,
                )
                .with_hits(local_hits)
                .with_ai_marks(local_marks, click.clone()),
            );
        } else if local_hits.is_empty() {
            col = col.child(div().child(line.to_string()));
        } else {
            let base = TextRun {
                len: line.len(),
                font: style.mono.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = apply_highlights_to_runs(&[base], &local_hits);
            col = col.child(div().child(StyledText::new(SharedString::from(line.to_string())).with_runs(runs)));
        }
    }
    col.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_with_ctx(
    max_width: Pixels,
    path: &TextPath,
    kind: RawKind,
    source: &str,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> Option<AnyElement> {
    let view = cached_view(kind, source);
    match &*view {
        PreparedView::Table(table) => Some(render_table(
            max_width, table, path, style, formulas, hits, marks, slot, fn_occ, None, None, None, None,
            cell_images(table, images).as_ref(), window,
        )),
        PreparedView::Quote(blocks) => {
            Some(render_quote(max_width, path, blocks, style, formulas, images, depth, hits, marks, slot, fn_occ, window))
        }
        PreparedView::Code { lang, code } => {
            let code_slot = *slot;
            let cell_hits = hits.and_then(|m| m.get(&code_slot)).map(Vec::as_slice);
            let cell_marks = slot_marks(marks, code_slot);
            *slot += 1;
            Some(render_code(path, code_slot, lang.as_deref(), code, style, formulas, cell_hits, cell_marks))
        }
        PreparedView::Rule => Some(render_rule(style)),
        PreparedView::Html(blocks) => {
            // A line of images alone: the space around it is the block's own (`sections.rs`).
            let bx = HtmlBox { room: max_width, margins: !crate::sections::only_images(blocks) };
            Some(render_html_blocks(blocks, html::wrap_align().text, bx, style, formulas, images, hits, marks, slot, &mut 0, (path, depth, fn_occ), window))
        }
        PreparedView::Columns(columns) => {
            Some(render_columns(max_width, path, columns, style, formulas, images, depth, hits, marks, slot, fn_occ, window))
        }
        PreparedView::FrontMatter(keys) => Some(render_frontmatter(*keys, style)),
        PreparedView::Fallback => None,
    }
}

/// Color lookups aligned with Electron `style.css` / `tables.css` / `code-blocks.css`.
fn accent_color() -> Hsla {
    crate::theme::palette().accent
}

fn table_border_color() -> Hsla {
    crate::theme::palette().table_border
}

fn table_row_line_color() -> Hsla {
    crate::theme::palette().table_row_line
}

fn table_paper_bg() -> Hsla {
    crate::theme::palette().reading_paper
}

fn quote_bg() -> Hsla {
    crate::theme::palette().bq_bg
}

// ---------------------------------------------------------------------------
// Inline -> TextRun fast path (adapted from `Ely-GPUI-Components`, MIT)
// ---------------------------------------------------------------------------

fn font_for_marks(style: &TextStyle, m: Marks, cfg: &crate::settings::Settings) -> Font {
    let mut f = style.font.clone();
    if m.strong {
        crate::textblock::apply_strong_font(&mut f, style.dpr, cfg);
    }
    if m.em {
        f.style = FontStyle::Italic;
    }
    f
}

fn stroke_thickness(style: &TextStyle) -> Pixels {
    px((f32::from(style.size) / 16.0).max(1.0))
}

fn is_anchor(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("<a ") && (l.contains(" id=") || l.contains(" name=")) && !l.contains("href")
}

pub(crate) fn needs_rich_layout(inlines: &[Inline]) -> bool {
    inlines.iter().any(|i| match i {
        Inline::Math { .. } | Inline::Code { .. } => true,
        Inline::Raw { source } => {
            marklore_core::footnotes::is_any_footnote_ref(source)
                || marklore_core::images::parse_inline_image(source).is_some()
        }
        Inline::Link { children, .. } => needs_rich_layout(children),
        Inline::Html { mark, children } => {
            matches!(mark.tag.as_str(), "sub" | "sup" | "small" | "kbd" | "code")
                || needs_rich_layout(children)
        }
        _ => false,
    })
}

fn push_styled_segment(
    text: &mut String,
    runs: &mut Vec<TextRun>,
    s: &str,
    font: Font,
    color: Hsla,
    background_color: Option<Hsla>,
    underline: Option<UnderlineStyle>,
    strikethrough: Option<StrikethroughStyle>,
) {
    if s.is_empty() {
        return;
    }
    text.push_str(s);
    if let Some(last) = runs.last_mut() {
        if last.font == font
            && last.color == color
            && last.background_color == background_color
            && last.underline == underline
            && last.strikethrough == strikethrough
        {
            last.len += s.len();
            return;
        }
    }
    runs.push(TextRun {
        len: s.len(),
        font,
        color,
        background_color,
        underline,
        strikethrough,
    });
}

/// Converts math-free `Inline` nodes into a contiguous string and matching `TextRun`s
/// for GPUI `StyledText` (pattern adapted from `Ely-GPUI-Components`
/// `crates/ely-documents/src/render.rs`, MIT).
fn push_inlines_to_runs(
    inlines: &[Inline],
    html_stack: &[marklore_core::HtmlMark],
    style: Option<(&TextStyle, &crate::settings::Settings)>,
    dark: bool,
    thick: Pixels,
    text: &mut String,
    runs: &mut Vec<TextRun>,
) {
    for item in inlines {
        match item {
            Inline::Html { mark, children } => {
                let mut next = html_stack.to_vec();
                if !next.contains(mark) {
                    next.push(mark.clone());
                }
                push_inlines_to_runs(children, &next, style, dark, thick, text, runs);
            }
            Inline::Text { text: t, marks } => {
                if let Some((style, cfg)) = style {
                    let hs = if marks.src {
                        crate::htmlstyle::ResolvedHtmlStyle::default()
                    } else {
                        crate::htmlstyle::resolve_html_marks(html_stack, style, dark)
                    };
                    let eff = marklore_core::Marks {
                        strong: hs.bold.unwrap_or(marks.strong),
                        em: hs.italic.unwrap_or(marks.em),
                        strike: hs.strike.unwrap_or(marks.strike),
                        ..*marks
                    };
                    let mut font = if hs.mono {
                        let mut mf = style.mono.clone();
                        if eff.strong {
                            mf.weight = FontWeight::BOLD;
                        }
                        if eff.em {
                            mf.style = FontStyle::Italic;
                        }
                        mf
                    } else {
                        font_for_marks(style, eff, cfg)
                    };
                    let mut color = hs.color.unwrap_or(style.color);
                    let mut bg = hs.bg;
                    let mut underline = (hs.underline == Some(true)).then_some(UnderlineStyle {
                        color: Some(color),
                        thickness: thick,
                        wavy: false,
                    });
                    if marks.src {
                        font = style.mono.clone();
                        color = style.caret;
                        bg = Some(Hsla { a: 0.08, ..style.caret });
                        underline = None;
                    }
                    let strike = (eff.strike && !marks.src).then_some(StrikethroughStyle {
                        thickness: thick,
                        color: Some(color),
                    });
                    push_styled_segment(text, runs, t, font, color, bg, underline, strike);
                } else {
                    text.push_str(t);
                }
            }
            Inline::Code { text: c, marks } => {
                let clean = c.replace('\n', " ");
                if let Some((style, _)) = style {
                    let hs = crate::htmlstyle::resolve_html_marks(html_stack, style, dark);
                    let mut font = style.mono.clone();
                    if hs.bold.unwrap_or(marks.strong) {
                        font.weight = FontWeight::BOLD;
                    }
                    if hs.italic.unwrap_or(marks.em) {
                        font.style = FontStyle::Italic;
                    }
                    let color = hs.color.unwrap_or(style.color);
                    let bg = hs.bg.or(Some(style.code_bg));
                    let underline = (hs.underline == Some(true)).then_some(UnderlineStyle {
                        color: Some(color),
                        thickness: thick,
                        wavy: false,
                    });
                    let strike = hs.strike.unwrap_or(marks.strike).then_some(StrikethroughStyle {
                        thickness: thick,
                        color: Some(color),
                    });
                    push_styled_segment(text, runs, &clean, font, color, bg, underline, strike);
                } else {
                    text.push_str(&clean);
                }
            }
            Inline::Link { children, .. } => {
                let clean = plain(children).replace('\n', " ");
                if let Some((style, _)) = style {
                    let hs = crate::htmlstyle::resolve_html_marks(html_stack, style, dark);
                    let color = hs.color.unwrap_or(style.link);
                    push_styled_segment(
                        text,
                        runs,
                        &clean,
                        style.font.clone(),
                        color,
                        hs.bg,
                        Some(UnderlineStyle {
                            color: Some(color),
                            thickness: thick,
                            wavy: false,
                        }),
                        None,
                    );
                } else {
                    text.push_str(&clean);
                }
            }
            // A link target (`<a id=…></a>`) draws nothing, as Electron's page.
            Inline::Raw { source } if is_anchor(source) || source.eq_ignore_ascii_case("</a>") => {}
            // Inline HTML as the sanitized page shows it (`rawview::inline_atom`).
            Inline::Raw { source } if rawview::inline_atom(source) != rawview::InlineAtom::Source => {
                let (shown, link) = match rawview::inline_atom(source) {
                    rawview::InlineAtom::Break => ("
".to_string(), false),
                    rawview::InlineAtom::Autolink { text, dest } => (text, dest.is_some()),
                    _ => continue,
                };
                match style {
                    Some((style, _)) => {
                        let color = if link { style.link } else { style.color };
                        let underline = link.then_some(UnderlineStyle { color: Some(color), thickness: thick, wavy: false });
                        push_styled_segment(text, runs, &shown, style.font.clone(), color, None, underline, None);
                    }
                    None => text.push_str(&shown),
                }
            }
            Inline::Raw { source } => {
                let fn_shown = with_active_footnotes(|fns| {
                    let (idx, is_read) = fns?;
                    if let Some(label) = marklore_core::footnotes::parse_footnote_ref(source) {
                        let num = idx.number_for(label)?;
                        return Some(if is_read { format!("[{num}]") } else { format!("^{label}") });
                    }
                    if marklore_core::footnotes::parse_inline_footnote(source).is_some() {
                        let num = idx.number_for_inline(None, source, 0)?;
                        return Some(if is_read { format!("[{num}]") } else { format!("^{num}") });
                    }
                    None
                });
                if let Some(shown) = fn_shown {
                    if let Some((style, _)) = style {
                        push_styled_segment(
                            text,
                            runs,
                            &shown,
                            style.font.clone(),
                            style.link,
                            None,
                            None,
                            None,
                        );
                    } else {
                        text.push_str(&shown);
                    }
                    continue;
                }
                let clean = source.replace('\n', " ");
                if let Some((style, _)) = style {
                    push_styled_segment(
                        text,
                        runs,
                        &clean,
                        style.mono.clone(),
                        style.muted,
                        None,
                        None,
                        None,
                    );
                } else {
                    text.push_str(&clean);
                }
            }
            Inline::SoftBreak => {
                if let Some((style, _)) = style {
                    push_styled_segment(
                        text,
                        runs,
                        " ",
                        style.font.clone(),
                        style.color,
                        None,
                        None,
                        None,
                    );
                } else {
                    text.push(' ');
                }
            }
            Inline::HardBreak => {
                if let Some((style, _)) = style {
                    push_styled_segment(
                        text,
                        runs,
                        "\n",
                        style.font.clone(),
                        style.color,
                        None,
                        None,
                        None,
                    );
                } else {
                    text.push('\n');
                }
            }
            Inline::Math { tex, .. } => {
                let fallback = crate::formula::math_error_inline_text(tex);
                if let Some((style, _)) = style {
                    let (err_ink, err_bg) = crate::formula::math_error_colors();
                    push_styled_segment(
                        text,
                        runs,
                        &fallback,
                        style.mono.clone(),
                        err_ink,
                        Some(err_bg),
                        None,
                        None,
                    );
                } else {
                    text.push_str(&fallback);
                }
            }
        }
    }
}

fn inlines_to_runs_opt(
    inlines: &[Inline],
    style: Option<(&TextStyle, &crate::settings::Settings)>,
) -> (SharedString, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let thick = style.map(|(s, _)| stroke_thickness(s)).unwrap_or_else(|| px(1.0));
    let dark = crate::theme::current().is_dark();
    push_inlines_to_runs(inlines, &[], style, dark, thick, &mut text, &mut runs);
    (SharedString::from(text), runs)
}

fn inlines_plain_text(inlines: &[Inline]) -> String {
    inlines_to_runs_opt(inlines, None).0.to_string()
}

pub(crate) fn inlines_to_runs(inlines: &[Inline], style: &TextStyle) -> (SharedString, Vec<TextRun>) {
    let cfg = crate::settings::current();
    let (text, runs) = inlines_to_runs_opt(inlines, Some((style, &cfg)));
    let runs = crate::fonts::apply_serif_cjk_weights(&text, &runs, cfg.serif_weights_active()).unwrap_or(runs);
    (text, runs)
}

fn apply_highlights_to_runs(runs: &[TextRun], hits: &[(Vec<HitSpan>, bool)]) -> Vec<TextRun> {
    if hits.is_empty() || runs.is_empty() {
        return runs.to_vec();
    }
    let total: usize = runs.iter().map(|r| r.len).sum();
    let mut intervals: Vec<(Range<usize>, bool)> = Vec::new();
    for (spans, cur) in hits {
        for s in spans {
            if let HitSpan::Flat(r) = s {
                let a = r.start.min(total);
                let b = r.end.min(total);
                if a < b {
                    intervals.push((a..b, *cur));
                }
            }
        }
    }
    if intervals.is_empty() {
        return runs.to_vec();
    }
    let mut out = Vec::with_capacity(runs.len() + intervals.len() * 2);
    let mut pos = 0usize;
    for run in runs {
        let r_start = pos;
        let r_end = pos + run.len;
        pos = r_end;
        let mut cuts = vec![r_start, r_end];
        for (iv, _) in &intervals {
            if iv.start > r_start && iv.start < r_end {
                cuts.push(iv.start);
            }
            if iv.end > r_start && iv.end < r_end {
                cuts.push(iv.end);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            let mut sub = run.clone();
            sub.len = b - a;
            let mut has_match = false;
            let mut has_current = false;
            for (iv, cur) in &intervals {
                if iv.start < b && a < iv.end {
                    has_match = true;
                    if *cur {
                        has_current = true;
                        break;
                    }
                }
            }
            if has_current {
                sub.background_color = Some(current_match_bg());
            } else if has_match {
                sub.background_color = Some(match_bg());
            }
            out.push(sub);
        }
    }
    out
}

fn styled_text_from_runs(
    text: SharedString,
    runs: Vec<TextRun>,
    style: &TextStyle,
    align: Align,
) -> AnyElement {
    if text.is_empty() {
        return div().w_full().h(style.size * style.line_height).into_any_element();
    }
    let d = div()
        .w_full()
        .text_size(style.size)
        .line_height(relative(style.line_height))
        .child(StyledText::new(text).with_runs(runs));
    match align {
        Align::Center => d.text_center(),
        Align::Right => d.text_right(),
        Align::None | Align::Left => d.text_left(),
    }
    .into_any_element()
}

// ---------------------------------------------------------------------------
// Inline layout element for cells/blocks containing `Inline::Math`
// ---------------------------------------------------------------------------

fn fn_occ_for_flat(
    flat: &Flat,
    path: &TextPath,
    tracker: &mut HashMap<(TextPath, String), usize>,
) -> (Option<TextPath>, Vec<(String, usize)>) {
    let mut offsets: Vec<(String, usize)> = Vec::new();
    for atom in &flat.atoms {
        if let Inline::Raw { source } = atom {
            if marklore_core::footnotes::parse_inline_footnote(source).is_some() {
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

#[allow(clippy::too_many_arguments)]
fn build_inline_cached(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    footnotes: Option<(&FootnoteIndex, bool)>,
    fn_path: Option<&TextPath>,
    fn_occ_offsets: &[(String, usize)],
    window: &mut Window,
) -> Rc<BlockLayout> {
    let dark = crate::theme::current().is_dark();
    let (fn_hash, fn_read) = footnotes.map_or((0, false), |(f, r)| (f.index_hash(), r));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    flat.text.hash(&mut h);
    flat.marks.hash(&mut h);
    flat.links.hash(&mut h);
    flat.html_marks.hash(&mut h);
    flat.objects().for_each(|(at, _)| at.hash(&mut h));
    dark.hash(&mut h);
    f32::from(width).to_bits().hash(&mut h);
    f32::from(style.size).to_bits().hash(&mut h);
    style.line_height.to_bits().hash(&mut h);
    style.font.weight.hash(&mut h);
    style.font.family.hash(&mut h);
    fn_hash.hash(&mut h);
    fn_read.hash(&mut h);
    fn_path.hash(&mut h);
    fn_occ_offsets.hash(&mut h);
    let key = h.finish();
    let size_bits = f32::from(style.size).to_bits();
    let lh_bits = style.line_height.to_bits();

    if let Some(hit) = INLINE_CACHE.with(|c| {
        c.borrow().get(&key).and_then(|e| {
            (e.width == width
                && e.size_bits == size_bits
                && e.lh_bits == lh_bits
                && e.dark == dark
                && e.weight == style.font.weight
                && e.font_style == style.font.style
                && e.family == style.font.family
                && e.color == style.color
                && e.fn_hash == fn_hash
                && e.fn_read == fn_read
                && e.fn_path.as_ref() == fn_path
                && e.fn_occ_offsets == fn_occ_offsets
                && e.flat == *flat)
                .then(|| Rc::clone(&e.lay))
        })
    }) {
        return hit;
    }

    let lay = Rc::new(layout_with_footnotes_at(
        flat,
        style,
        width,
        formulas,
        footnotes,
        fn_path,
        fn_occ_offsets,
        window,
    ));
    INLINE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 512 {
            map.clear();
        }
        map.insert(
            key,
            CachedInline {
                flat: flat.clone(),
                width,
                size_bits,
                lh_bits,
                dark,
                weight: style.font.weight,
                font_style: style.font.style,
                family: style.font.family.clone(),
                color: style.color,
                fn_hash,
                fn_read,
                fn_path: fn_path.cloned(),
                fn_occ_offsets: fn_occ_offsets.to_vec(),
                lay: Rc::clone(&lay),
            },
        );
    });
    lay
}

struct MathInlineElement {
    flat: Rc<Flat>,
    style: TextStyle,
    formulas: Formulas,
    footnotes: Option<(Arc<FootnoteIndex>, bool)>,
    fn_path: Option<TextPath>,
    fn_occ_offsets: Vec<(String, usize)>,
    images: Option<(crate::images::ImageContext, TextPath)>,
    align: TextAlign,
    hits: Vec<(Vec<HitSpan>, bool)>,
    ai_marks: Vec<crate::aimarks::Span>,
    mark_click: Option<RawMarkClick>,
    cell: Rc<RefCell<Option<(Pixels, Rc<BlockLayout>)>>>,
}

impl MathInlineElement {
    fn new(flat: Rc<Flat>, style: TextStyle, formulas: Formulas, align: TextAlign) -> Self {
        Self {
            flat,
            style,
            formulas,
            footnotes: active_footnotes_pair(),
            fn_path: None,
            fn_occ_offsets: Vec::new(),
            images: None,
            align,
            hits: Vec::new(),
            ai_marks: Vec::new(),
            mark_click: None,
            cell: Rc::new(RefCell::new(None)),
        }
    }

    fn with_images(mut self, images: Option<(&crate::images::ImageContext, TextPath)>) -> Self {
        self.images = images.map(|(ctx, path)| (ctx.clone(), path));
        self
    }

    fn with_fn_occ(mut self, occ: (Option<TextPath>, Vec<(String, usize)>)) -> Self {
        self.fn_path = occ.0;
        self.fn_occ_offsets = occ.1;
        self
    }

    fn with_hits(mut self, hits: Vec<(Vec<HitSpan>, bool)>) -> Self {
        self.hits = hits;
        self
    }

    fn with_ai_marks(mut self, spans: Vec<crate::aimarks::Span>, click: RawMarkClick) -> Self {
        self.ai_marks = spans;
        self.mark_click = Some(click);
        self
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_math_inline(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    footnotes: Option<(&FootnoteIndex, bool)>,
    fn_path: Option<&TextPath>,
    fn_occ_offsets: &[(String, usize)],
    images: Option<&(crate::images::ImageContext, TextPath)>,
    align: TextAlign,
    window: &mut Window,
    cx: &App,
) -> Rc<BlockLayout> {
    // The image path names the image controls only; footnotes keep theirs.
    if let Some((ctx, _)) = images {
        return Rc::new(crate::textblock::layout_read_only_at(
            flat,
            fn_path,
            style,
            width,
            formulas,
            Some((ctx, cx)),
            None,
            footnotes,
            fn_occ_offsets,
            align,
            window,
        ));
    }
    build_inline_cached(flat, style, width, formulas, footnotes, fn_path, fn_occ_offsets, window)
}

impl Element for MathInlineElement {
    type RequestLayoutState = ();
    type PrepaintState = (Rc<BlockLayout>, Vec<AnyElement>);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut s = Style::default();
        s.size.width = relative(1.).into();
        let flat = Rc::clone(&self.flat);
        let tstyle = self.style.clone();
        let formulas = self.formulas.clone();
        let footnotes = self.footnotes.clone();
        let fn_path = self.fn_path.clone();
        let fn_occ_offsets = self.fn_occ_offsets.clone();
        let images = self.images.clone();
        let align = self.align;
        let cell = Rc::clone(&self.cell);
        let id = window.request_measured_layout(s, move |known, available, window, cx| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(640.0),
            });
            let lay = layout_math_inline(
                &flat, &tstyle, width, &formulas,
                footnotes.as_ref().map(|(f, r)| (&**f, *r)),
                fn_path.as_ref(), &fn_occ_offsets, images.as_ref(), align, window, cx,
            );
            let h = lay.height.max(tstyle.size * tstyle.line_height);
            *cell.borrow_mut() = Some((width, Rc::clone(&lay)));
            size(width, h)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> (Rc<BlockLayout>, Vec<AnyElement>) {
        let cached = self.cell.borrow().clone();
        let lay = match cached {
            Some((w, lay)) if w == bounds.size.width => lay,
            _ => layout_math_inline(
                &self.flat, &self.style, bounds.size.width, &self.formulas,
                self.footnotes.as_ref().map(|(f, r)| (&**f, *r)),
                self.fn_path.as_ref(), &self.fn_occ_offsets, self.images.as_ref(), self.align, window, cx,
            ),
        };
        let cards = self.images.as_ref()
            .map(|(ctx, img_path)| lay.prepaint_images(&ctx.store, img_path, bounds.origin, window, cx))
            .unwrap_or_default();
        (lay, cards)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut (),
        state: &mut (Rc<BlockLayout>, Vec<AnyElement>),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (lay, cards) = state;
        let paint_align = if self.images.is_some() { TextAlign::Left } else { self.align };
        lay.paint_backgrounds(bounds.origin, bounds.size.width, paint_align, window, cx);
        if let Some(click) = &self.mark_click {
            let mark_hits = lay.paint_ai_marks(bounds.origin, bounds.size.width, paint_align, &self.ai_marks, window);
            if !mark_hits.is_empty() {
                record_raw_mark_rects(&click.rects, &mark_hits);
                if !click.has_dialog {
                    let lay = Rc::clone(lay);
                    let width = bounds.size.width;
                    register_raw_mark_clicks(
                        mark_hits,
                        click.clone(),
                        move |pos| lay.link_at_aligned(pos - bounds.origin, width, paint_align),
                        window,
                    );
                }
            }
        }
        for (spans, is_current) in &self.hits {
            let bg = if *is_current { current_match_bg() } else { match_bg() };
            for span in spans {
                for b in lay.span_rects_aligned(span, bounds.size.width, paint_align) {
                    window.paint_quad(fill(
                        Bounds {
                            origin: bounds.origin + b.origin,
                            size: b.size,
                        },
                        bg,
                    ));
                }
            }
        }
        lay.paint_foregrounds(bounds.origin, bounds.size.width, paint_align, window, cx);
        for card in cards {
            card.paint(window, cx);
        }
    }
}

pub(in crate::rawdraw) fn inline_element(
    inlines: &[Inline],
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    fn_ctx: Option<(&TextPath, &mut HashMap<(TextPath, String), usize>)>,
    images: Option<(&crate::images::ImageContext, TextPath)>,
) -> AnyElement {
    let img = images.filter(|_| crate::tablewidths::holds_image(inlines));
    let with_occ = |flat: &Rc<Flat>, el: MathInlineElement| -> MathInlineElement {
        match fn_ctx {
            Some((path, tracker)) => el.with_fn_occ(fn_occ_for_flat(flat, path, tracker)),
            None => el,
        }
    };
    if marks.is_some() || needs_rich_layout(inlines) {
        let flat = Rc::new(Flat::from_inlines(inlines));
        let mut el = MathInlineElement::new(Rc::clone(&flat), style.clone(), formulas.clone(), html::wrap_text_align())
            .with_images(img)
            .with_hits(hits.unwrap_or(&[]).to_vec());
        if let Some((ai_marks, click)) = marks {
            el = el.with_ai_marks(ai_marks.to_vec(), click);
        }
        with_occ(&flat, el).into_any_element()
    } else {
        let (text, runs) = inlines_to_runs(inlines, style);
        let runs = hits
            .filter(|h| !h.is_empty())
            .map(|h| apply_highlights_to_runs(&runs, h))
            .unwrap_or(runs);
        styled_text_from_runs(text, runs, style, html::wrap_align().text)
    }
}

// ---------------------------------------------------------------------------
// Table layout & GPUI flex-row rendering
// (flex-row structure & device rounding adapted from `gpui-kit`, Apache-2.0,
//  and `Ely-GPUI-Components`, MIT)
// ---------------------------------------------------------------------------

fn prepare_cell(inlines: &[Inline], style: &TextStyle) -> PreparedCell {
    if needs_rich_layout(inlines) {
        PreparedCell::Math(Rc::new(Flat::from_inlines(inlines)))
    } else {
        let (text, runs) = inlines_to_runs(inlines, style);
        PreparedCell::Runs(text, runs)
    }
}

pub(super) fn align_to_text_align(align: Align) -> TextAlign {
    match align {
        Align::Center => TextAlign::Center,
        Align::Right => TextAlign::Right,
        Align::None | Align::Left => TextAlign::Left,
    }
}

/// Images in a table drawn without the editor's cell renderer: each cell
/// draws its pictures, placed by the cell rather than by the note.
pub(super) fn cell_images(table: &PreparedTable, images: Option<&ImageContext>) -> Option<ImageContext> {
    let mut images = images.filter(|_| table.has_images)?.clone();
    images.layout = None;
    Some(images)
}

#[allow(clippy::too_many_arguments)]
fn render_prepared_cell(
    cell: &PreparedCell,
    raw_inlines: Option<&[Inline]>,
    cell_path: &TextPath,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    style: &TextStyle,
    formulas: &Formulas,
    align: Align,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    images: Option<&ImageContext>,
) -> AnyElement {
    let flat = match (cell, marks.is_some()) {
        (PreparedCell::Runs(..), true) if raw_inlines.is_some() => {
            Rc::new(Flat::from_inlines(raw_inlines.unwrap()))
        }
        (PreparedCell::Runs(text, runs), _) => {
            let runs = hits
                .filter(|h| !h.is_empty())
                .map(|h| apply_highlights_to_runs(runs, h))
                .unwrap_or_else(|| runs.clone());
            return styled_text_from_runs(text.clone(), runs, style, align);
        }
        (PreparedCell::Math(flat), _) => Rc::clone(flat),
    };
    let occ = fn_occ_for_flat(&flat, cell_path, fn_occ);
    let mut el = MathInlineElement::new(flat, style.clone(), formulas.clone(), align_to_text_align(align))
        .with_fn_occ(occ)
        .with_hits(hits.unwrap_or(&[]).to_vec())
        .with_images(images.map(|c| (c, cell_path.clone())));
    if let Some((ai_marks, click)) = marks {
        el = el.with_ai_marks(ai_marks.to_vec(), click);
    }
    el.into_any_element()
}

struct MeasuredTableData {
    pad_x: Pixels,
    pad_y: Pixels,
    pad_end: Pixels,
    col_boxes: Rc<Vec<Pixels>>,
    header_cells: Rc<Vec<PreparedCell>>,
    body_cells: Rc<Vec<Vec<PreparedCell>>>,
}

// Image metadata lives in an entity. Resolve it when GPUI supplies App,
// before requesting the row and cell layouts.
#[derive(IntoElement)]
struct ImageTable {
    max_width: Pixels,
    table: Rc<PreparedTable>,
    style: TextStyle,
    formulas: Formulas,
    images: ImageContext,
    record: Option<(TableHits, TextPath)>,
    cells: crate::tablecell::CellBox,
    order: Option<Vec<usize>>,
    wrap: marklore_core::rawview::WrapAlign,
}

impl RenderOnce for ImageTable {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut slot = 0;
        let mut fn_occ = HashMap::new();
        let path = self.record.as_ref().map(|(_, p)| p.clone()).unwrap_or_else(|| TextPath::top(0));
        html::with_wrap_align(self.wrap, || render_table(
            self.max_width, &self.table, &path, &self.style, &self.formulas, None, None, &mut slot,
            &mut fn_occ, self.record, Some(self.cells.as_ref()), self.order.as_deref(),
            Some((&self.images, cx)), None, window,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn cached_table_col_widths(
    table: &PreparedTable,
    max_table_w: Pixels,
    outer: Pixels,
    full_width: bool,
    caret_cells: bool,
    cell_style: &TextStyle,
    header_style: &TextStyle,
    formulas: &Formulas,
    images: Option<(&ImageContext, &App)>,
    window: &mut Window,
) -> MeasuredTableData {
    let size_bits = f32::from(cell_style.size).to_bits();
    let lh_bits = cell_style.line_height.to_bits();
    let scale = window.scale_factor();
    let scale_bits = scale.to_bits();
    let settings = crate::settings::current();
    let style_name = settings.reading_style.as_str();
    let table_style = settings.table_style;
    let dpr_bits = cell_style.dpr.to_bits();
    let dark = crate::theme::current().is_dark();
    let image_scope = images.map(|(ctx, cx)| TableImageScope {
        store: ctx.store.entity_id(),
        revision: ctx.store.read(cx).rev(),
        viewport_height: ctx.viewport_h.to_bits(),
        note: ctx.note_path.clone(),
        library: ctx.library_root.clone(),
    });
    let ref_hash = active_ref_defs_hash();
    let fn_hash = active_footnotes_hash();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    table.source.hash(&mut h);
    ref_hash.hash(&mut h);
    fn_hash.hash(&mut h);
    f32::from(max_table_w).to_bits().hash(&mut h);
    f32::from(outer).to_bits().hash(&mut h);
    style_name.hash(&mut h);
    size_bits.hash(&mut h);
    lh_bits.hash(&mut h);
    scale_bits.hash(&mut h);
    full_width.hash(&mut h);
    caret_cells.hash(&mut h);
    table_style.as_str().hash(&mut h);
    dark.hash(&mut h);
    cell_style.font.hash(&mut h);
    header_style.font.hash(&mut h);
    cell_style.mono.hash(&mut h);
    dpr_bits.hash(&mut h);
    image_scope.hash(&mut h);
    let key = h.finish();

    if let Some(hit) = TABLE_CACHE.with(|c| {
        c.borrow().get(&key).and_then(|e| {
            (e.max_table_w == max_table_w
                && e.outer == outer
                && e.style_name == style_name
                && e.size_bits == size_bits
                && e.lh_bits == lh_bits
                && e.scale_bits == scale_bits
                && e.full_width == full_width
                && e.caret_cells == caret_cells
                && e.table_style == table_style
                && e.dark == dark
                && e.font == cell_style.font
                && e.header_font == header_style.font
                && e.mono == cell_style.mono
                && e.dpr_bits == dpr_bits
                && e.image_scope == image_scope
                && e.ref_hash == ref_hash
                && e.fn_hash == fn_hash
                && e.source == table.source)
                .then(|| MeasuredTableData {
                    pad_x: e.pad_x,
                    pad_y: e.pad_y,
                    pad_end: e.pad_end,
                    col_boxes: Rc::clone(&e.col_boxes),
                    header_cells: Rc::clone(&e.header_cells),
                    body_cells: Rc::clone(&e.body_cells),
                })
        })
    }) {
        return hit;
    }

    let t = crate::trace::begin();
    crate::trace::count_miss("table");
    // Electron's column widths (`table-layout.js`): `tablewidths.rs`.
    let crate::tablewidths::Columns { pad_x, pad_y, pad_end, boxes: col_boxes } = crate::tablewidths::columns(
        &table.header,
        &table.rows,
        table.align.len(),
        max_table_w,
        outer,
        full_width,
        caret_cells,
        table.has_images,
        images,
        cell_style,
        header_style,
        formulas,
        window,
    );

    let col_boxes = Rc::new(col_boxes);
    let header_cells = Rc::new(
        table
            .header
            .iter()
            .map(|c| prepare_cell(c, header_style))
            .collect::<Vec<_>>(),
    );
    let body_cells = Rc::new(
        table
            .rows
            .iter()
            .map(|r| r.iter().map(|c| prepare_cell(c, cell_style)).collect())
            .collect::<Vec<_>>(),
    );
    crate::trace::end(t, "table_measure", "");

    TABLE_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 128 {
            map.clear();
        }
        map.insert(
            key,
            CachedTableCols {
                source: table.source.clone(),
                ref_hash,
                fn_hash,
                max_table_w,
                outer,
                style_name,
                size_bits,
                lh_bits,
                scale_bits,
                full_width,
                caret_cells,
                table_style,
                dark,
                font: cell_style.font.clone(),
                header_font: header_style.font.clone(),
                mono: cell_style.mono.clone(),
                dpr_bits,
                image_scope,
                pad_x,
                pad_y,
                pad_end,
                col_boxes: Rc::clone(&col_boxes),
                header_cells: Rc::clone(&header_cells),
                body_cells: Rc::clone(&body_cells),
            },
        );
    });
    MeasuredTableData {
        pad_x,
        pad_y,
        pad_end,
        col_boxes,
        header_cells,
        body_cells,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_table(
    max_width: Pixels,
    table: &PreparedTable,
    path: &TextPath,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    record: Option<(TableHits, TextPath)>,
    cells: Option<CellRenderer>,
    order: Option<&[usize]>,
    images: Option<(&ImageContext, &App)>,
    cell_images: Option<&ImageContext>,
    window: &mut Window,
) -> AnyElement {
    let cfg = crate::settings::current();
    let mut cell_style = style.clone();
    cell_style.line_height = cfg.table_line_height();
    let header_style = cell_style.table_header_for_cfg(&cfg);

    let border_extra = if matches!(cfg.table_style, crate::settings::TableStyle::Plain) {
        px(0.0)
    } else {
        px(2.0)
    };
    let max_table_w = (max_width - border_extra).max(px(120.0));
    let MeasuredTableData {
        pad_x,
        pad_y,
        pad_end,
        col_boxes,
        header_cells,
        body_cells,
    } = cached_table_col_widths(
        table,
        max_table_w,
        max_width,
        cfg.table_width == crate::settings::TableWidth::Full,
        cells.is_some(),
        &cell_style,
        &header_style,
        formulas,
        images,
        window,
    );
    let ncols = table.align.len();
    let total_w: Pixels = col_boxes.iter().copied().fold(px(0.0), |a, b| a + b);
    let p = crate::theme::palette();
    let table_style = cfg.table_style;
    let is_plain = matches!(table_style, crate::settings::TableStyle::Plain);
    let is_grid = matches!(table_style, crate::settings::TableStyle::Grid);
    let row_divider = if is_grid { p.line } else { table_row_line_color() };
    let is_read = RAW_DOC_CTX.with(|c| c.borrow().is_read);
    let head = crate::tablecell::HeadLook::of(&table.source, is_read, table_style);

    // The body rows in the order shown (`tablesort.rs`), each with the slot
    // of its first cell: find's hits are numbered in the rows' own order.
    let order: Vec<usize> = match order {
        Some(o) if o.len() == body_cells.len() => o.to_vec(),
        _ => (0..body_cells.len()).collect(),
    };
    let first_slot = *slot;
    let header_slots = header_cells.len().min(ncols);
    let mut row_slot = Vec::with_capacity(body_cells.len());
    let mut next = first_slot + header_slots;
    for row in body_cells.iter() {
        row_slot.push(next);
        next += row.len().min(ncols);
    }
    *slot = next;

    // Table frame and flex-row cell grid adapted from `gpui-kit`
    // (`crates/base/src/text/node.rs:4388-4554`, Apache-2.0) and
    // `Ely-GPUI-Components` (`crates/ely-documents/src/render/table.rs:29-105`, MIT).
    let mut frame = div()
        .w(total_w + border_extra)
        .max_w_full()
        .flex()
        .flex_col()
        .overflow_hidden();
    // A blank header-only table shows nothing when reading, not even its frame.
    let shows_nothing = head.hides_header() && body_cells.is_empty();
    frame = match table_style {
        _ if shows_nothing => frame,
        crate::settings::TableStyle::Soft => frame
            .rounded(px(8.0))
            .border_1()
            .border_color(table_border_color())
            .bg(table_paper_bg()),
        crate::settings::TableStyle::Plain => frame
            .border_t_1()
            .border_b_1()
            .border_color(table_border_color()),
        crate::settings::TableStyle::Grid => frame
            .border_1()
            .border_color(table_border_color())
            .bg(table_paper_bg()),
    };

    // `row` is the row as written (0: the header).
    let mut render_row_cells = |row: usize, prepared: &[PreparedCell], raw_cells: &[Vec<Inline>], cstyle: &TextStyle, first: usize| -> Vec<AnyElement> {
        let mut slot = first;
        (0..ncols)
            .map(|j| {
                let align = html::table_cell_align(row, table.align.get(j).copied().unwrap_or(Align::None));
                // A header cell keeps room at its end for the sort button.
                let end = if row == 0 { pad_end } else { pad_x };
                let mut cell_div = div()
                    .flex_none()
                    .w(col_boxes[j])
                    .min_w_0()
                    .pl(pad_x)
                    .pr(end)
                    .py(pad_y)
                    .overflow_hidden();
                if is_grid && j + 1 < ncols {
                    cell_div = cell_div.border_r_1().border_color(p.line);
                }
                cell_div = head.body_cell(cell_div, row, j, &order);
                if let Some(cell) = prepared.get(j) {
                    let cell_hits = hits.and_then(|m| m.get(&slot)).map(Vec::as_slice);
                    let cell_marks = if cells.is_none() { slot_marks(marks, slot) } else { None };
                    slot += 1;
                    // A cell of the note's table: its text takes a caret.
                    cell_div = cell_div.child(match cells {
                        Some(f) => f(row, j, cstyle, align_to_text_align(align), (pad_x, pad_y, end)),
                        None => {
                            let cell_path = TextPath { cell: Some((row, j)), ..path.clone() };
                            render_prepared_cell(cell, raw_cells.get(j).map(Vec::as_slice), &cell_path, fn_occ, cstyle, formulas, align, cell_hits, cell_marks, cell_images)
                        }
                    });
                }
                cell_div.into_any_element()
            })
            .collect()
    };

    let header = (!header_cells.is_empty()).then(|| {
        let hrow = head.header_row(div().w(total_w).flex_none().flex().flex_row(), !body_cells.is_empty(), row_divider);
        hrow.when(!head.hides_header(), |r| r.children(render_row_cells(0, &header_cells, &table.header, &header_style, first_slot)))
    });

    let scope = record.as_ref().map_or(0usize, |(sink, _)| sink.scope_id());
    let motion_id = record.as_ref().map(|(_, path)| table_motion_id(scope, path));
    let last_row = order.len().saturating_sub(1);
    let mut rows = Vec::with_capacity(order.len());
    for (shown, &r_ix) in order.iter().enumerate() {
        let mut rdiv = div().w(total_w).flex_none().flex().flex_row();
        if shown < last_row {
            rdiv = rdiv.border_b_1().border_color(row_divider);
        }
        let row = rdiv.children(render_row_cells(r_ix + 1, &body_cells[r_ix], &table.rows[r_ix], &cell_style, row_slot[r_ix]));
        rows.push((r_ix, row));
    }

    let scroll = (total_w + border_extra > max_width + px(0.5)).then(|| {
        let key = format!("table:{scope}:{path:?}");
        (ElementId::from(format!("table-scroll:{key}")), key, total_w)
    });
    let record_data = record.map(|(sink, path)| (sink, path, col_boxes.clone(), order));

    let frame = if let Some(id) = motion_id {
        TableFrame { id, frame, header, rows, soft: !is_plain && !is_grid, scroll, record: record_data }.into_any_element()
    } else {
        let rows = rows.into_iter().map(|(_, r)| r.into_any_element()).collect();
        attach_table_body(frame, header, rows, scroll, None).into_any_element()
    };
    html::aligned_table_box(frame)
}

fn attach_table_body(
    frame: gpui::Div,
    header: Option<gpui::Div>,
    rows: Vec<AnyElement>,
    scroll: Option<(ElementId, String, Pixels)>,
    record: Option<(TableHits, TextPath, Rc<Vec<Pixels>>, Vec<usize>)>,
) -> gpui::Div {
    let clip = record.as_ref().map(|(sink, path, ..)| (sink.clone(), path.clone()));
    let rec = |d: gpui::Div| match record {
        Some((sink, path, cols, order)) => d.on_children_prepainted(move |boxes, _, _| {
            sink.record(path.clone(), TableBoxes { rows: boxes, cols: cols.to_vec(), order: order.clone(), view: None });
        }),
        None => d,
    };
    if let Some((scroll_id, shot_key, inner_w)) = scroll {
        let inner = rec(div().w(inner_w).flex_none().flex().flex_col().children(header).children(rows));
        let ink = crate::theme::palette().reading_ink;
        frame.child(hscroll::TableScrollFrame {
            scroll_id,
            shot_key,
            inner_w,
            inner: inner.into_any_element(),
            ink,
            clip,
        })
    } else {
        rec(frame.children(header).children(rows))
    }
}

#[derive(IntoElement)]
struct TableFrame {
    id: ElementId,
    frame: gpui::Div,
    header: Option<gpui::Div>,
    rows: Vec<(usize, gpui::Div)>,
    soft: bool,
    scroll: Option<(ElementId, String, Pixels)>,
    record: Option<(TableHits, TextPath, Rc<Vec<Pixels>>, Vec<usize>)>,
}

/// Hover overlay element id of a table frame: scoped by `TableHits` so
/// separate renderers (editor, split panes, link previews) do not collide.
fn table_motion_id(scope: usize, path: &TextPath) -> ElementId {
    ElementId::from(format!("table:{scope}:{path:?}"))
}

/// Hover overlay key of a table row: overlays are keyed per view, so the
/// row index alone would make row N of every table share one hover wash.
fn table_row_key(table: &ElementId, ix: usize) -> crate::motion::OverlayKey {
    crate::motion::OverlayKey::Id(ElementId::NamedChild(Arc::new(table.clone()), format!("row-{ix}").into()))
}

impl RenderOnce for TableFrame {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self { id, frame, header, rows, soft, scroll, record } = self;
        let p = crate::theme::palette();
        let overlay = crate::motion::current_hover_overlay(window);
        let row_els: Vec<AnyElement> = rows
            .into_iter()
            .map(|(ix, row)| {
                let row_id: ElementId = ("table-row", ix).into();
                if let Some(overlay) = &overlay {
                    return crate::motion::attach_note_hover(
                        row.id(row_id),
                        overlay,
                        table_row_key(&id, ix),
                        crate::motion::HoverVisual::Wash {
                            color: p.accent,
                            max_alpha: 0.06,
                            radius: 0.0,
                            expand_x: 0.0,
                            inset: 0.0,
                        },
                        crate::motion::BUTTON_TINT,
                        true,
                        false,
                    )
                    .into_any_element();
                }
                row.id(row_id).hover(move |style| style.bg(p.table_row_hover)).into_any_element()
            })
            .collect();
        let mut frame = attach_table_body(frame, header, row_els, scroll, record).id(id.clone());
        let plain_tb = frame.style().border_widths.left.is_none();
        if let Some(overlay) = overlay {
            frame = frame.when(soft, |el| el.shadow(prose_shadow(0.0, 8.0, 2.0, 8.0)));
            return crate::motion::attach_note_hover(
                frame,
                &overlay,
                crate::motion::OverlayKey::Id(id),
                crate::motion::HoverVisual::Frame {
                    idle_border: p.table_border,
                    hover_border: p.table_hover_border,
                    radius: if soft { 8.0 } else { 0.0 },
                    plain_tb,
                    soft_shadow: soft,
                    details_shadow: false,
                },
                crate::shell_style::motion::BASE,
                false,
                false,
            )
            .into_any_element();
        }
        frame
            .when(soft, |el| el.shadow(prose_shadow(0.0, 8.0, 2.0, 8.0)))
            .hover(move |style| {
                let style = style.border_color(p.table_hover_border);
                if soft { style.shadow(prose_shadow(1.0, 8.0, 2.0, 8.0)) } else { style }
            })
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Which cell of a drawn table is under the pointer (the context menu's table
// entries act on it, as Electron's act on the cell the right-click put the
// caret in)
// ---------------------------------------------------------------------------

/// A drawn table's rows (window bounds, header first) and column widths, as
/// laid out in the last frame.
#[derive(Debug, Clone)]
pub struct TableBoxes {
    pub rows: Vec<Bounds<Pixels>>,
    pub cols: Vec<Pixels>,
    /// The body rows in the order drawn (`order[i]`: the body row, 0 the
    /// first under the header, drawn `i`-th; `tablesort.rs`).
    pub order: Vec<usize>,
    /// The part shown, when the rows (drawn scrolled) run on past it.
    pub(crate) view: Option<Bounds<Pixels>>,
}

impl TableBoxes {
    /// The row as written (0: the header) drawn as row `shown`.
    pub fn written_row(&self, shown: usize) -> usize {
        crate::tablesort::written_row(&self.order, shown)
    }

    /// Where row `row` as written (0: the header) is drawn.
    pub fn shown_row(&self, row: usize) -> usize {
        crate::tablesort::shown_row(&self.order, row)
    }

    /// Whether `pos` is on the part shown: the one check (`Editor::painted_for`).
    fn shows(&self, pos: gpui::Point<Pixels>) -> bool { self.view.is_none_or(|v| v.contains(&pos)) }
}

/// The tables drawn in the last frame, by the path of their block.
#[derive(Clone, Default)]
pub struct TableHits(Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>>);

impl TableHits {
    /// Called as the note is drawn again (with the painted text blocks).
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    fn record(&self, path: TextPath, boxes: TableBoxes) {
        self.0.borrow_mut().insert(path, boxes);
    }

    pub(crate) fn scope_id(&self) -> usize {
        Rc::as_ptr(&self.0) as usize
    }

    pub(crate) fn inner(&self) -> &Rc<RefCell<std::collections::BTreeMap<TextPath, TableBoxes>>> { &self.0 }

    pub(crate) fn clip(&self, path: &TextPath, view: Option<Bounds<Pixels>>) {
        self.0.borrow_mut().get_mut(path).into_iter().for_each(|b| b.view = view);
    }

    /// The table, row and column under `pos` (the row as written), if shown.
    pub fn cell_at(&self, pos: gpui::Point<Pixels>) -> Option<(TextPath, usize, usize)> {
        self.0.borrow().iter().find_map(|(path, b)| {
            let (r, c) = table_cell_at(&b.rows, &b.cols, pos).filter(|_| b.shows(pos))?;
            Some((path.clone(), b.written_row(r), c))
        })
    }

    /// Whether `pos` is on a part of cell `path` scrolled out of view.
    pub fn hides(&self, path: &TextPath, pos: gpui::Point<Pixels>) -> bool {
        if path.cell.is_none() { return false; }
        let table = TextPath { cell: None, ..path.clone() };
        self.0.borrow().get(&table).is_some_and(|b| !b.shows(pos))
    }

    /// The drawn tables in reading order.
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn tables(&self) -> Vec<(TextPath, TableBoxes)> {
        self.0.borrow().iter().map(|(p, b)| (p.clone(), b.clone())).collect()
    }
}

/// Row and column of a table under `pos`: the row whose bounds hold it, the
/// column by the widths laid out from the row's left edge.
pub fn table_cell_at(rows: &[Bounds<Pixels>], cols: &[Pixels], pos: gpui::Point<Pixels>) -> Option<(usize, usize)> {
    let r = rows.iter().position(|b| b.contains(&pos))?;
    let mut right = rows[r].left();
    for (c, w) in cols.iter().enumerate() {
        right += *w;
        if pos.x < right {
            return Some((r, c));
        }
    }
    cols.len().checked_sub(1).map(|c| (r, c))
}

/// The middle of cell `(row, col)`.
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn table_cell_center(b: &TableBoxes, row: usize, col: usize) -> Option<gpui::Point<Pixels>> {
    let r = b.rows.get(row)?;
    let left: Pixels = b.cols.iter().take(col).copied().fold(r.left(), |a, w| a + w);
    let w = *b.cols.get(col)?;
    Some(gpui::point(left + w / 2.0, r.center().y))
}

// ---------------------------------------------------------------------------
// Blockquote rendering
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) fn render_quote(
    max_width: Pixels,
    path: &TextPath,
    blocks: &[PreparedQuoteBlock],
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let pad_y = px(sz * 0.6);
    let pad_x = px(sz * 1.15);
    let gap = px(sz * 0.55);
    let inner_max_w = (max_width - px(4.0) - pad_x * 2.0).max(px(40.0));

    let mut content = div()
        .flex_1()
        .min_w(px(0.0))
        .py(pad_y)
        .px(pad_x)
        .flex()
        .flex_col()
        .gap(gap);

    if blocks.is_empty() {
        content = content.child(div().h(style.size * style.line_height));
    } else {
        for (i, b) in blocks.iter().enumerate() {
            let mut cp = path.clone();
            cp.steps.push(marklore_core::edit::Step::Quote(i));
            let el = match b {
                PreparedQuoteBlock::Paragraph {
                    inlines,
                    math_flat: Some(flat),
                } => {
                    let seg_slot = *slot;
                    let seg_hits = hits.and_then(|m| m.get(slot)).cloned().unwrap_or_default();
                    let seg_marks = slot_marks(marks, seg_slot);
                    *slot += 1;
                    let occ = fn_occ_for_flat(flat, &cp, fn_occ);
                    let img = images
                        .filter(|_| crate::tablewidths::holds_image(inlines))
                        .map(|c| (c, TextPath { cell: Some((seg_slot, 0)), ..cp.clone() }));
                    let mut el = MathInlineElement::new(
                        Rc::clone(flat),
                        style.clone(),
                        formulas.clone(),
                        TextAlign::Left,
                    )
                    .with_images(img)
                    .with_fn_occ(occ)
                    .with_hits(seg_hits);
                    if let Some((ai_marks, click)) = seg_marks {
                        el = el.with_ai_marks(ai_marks.to_vec(), click);
                    }
                    el.into_any_element()
                }
                PreparedQuoteBlock::Paragraph {
                    inlines,
                    math_flat: None,
                } => {
                    let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
                    let seg_marks = slot_marks(marks, *slot);
                    *slot += 1;
                    if let Some((ai_marks, click)) = seg_marks {
                        let flat = Rc::new(Flat::from_inlines(inlines));
                        let occ = fn_occ_for_flat(&flat, &cp, fn_occ);
                        MathInlineElement::new(
                            flat,
                            style.clone(),
                            formulas.clone(),
                            TextAlign::Left,
                        )
                        .with_fn_occ(occ)
                        .with_hits(seg_hits.unwrap_or(&[]).to_vec())
                        .with_ai_marks(ai_marks.to_vec(), click)
                        .into_any_element()
                    } else {
                        let (text, runs) = inlines_to_runs(inlines, style);
                        let runs = seg_hits
                            .filter(|h| !h.is_empty())
                            .map(|h| apply_highlights_to_runs(&runs, h))
                            .unwrap_or(runs);
                        styled_text_from_runs(text, runs, style, Align::Left)
                    }
                }
                PreparedQuoteBlock::Other(inner) => {
                    render_inner_block(inner_max_w, &cp, inner, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
                }
            };
            content = content.child(el);
        }
    }

    div()
        .w_full()
        .flex()
        .flex_row()
        .bg(quote_bg())
        .rounded_r(px(4.0))
        .overflow_hidden()
        .child(div().w(px(4.0)).flex_none().bg(accent_color()))
        .child(content)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_inner_block(
    max_width: Pixels,
    path: &TextPath,
    block: &Block,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    match block {
        Block::Paragraph(inlines) => {
            let seg_slot = *slot;
            let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
            let seg_marks = slot_marks(marks, seg_slot);
            *slot += 1;
            let img = images.map(|c| (c, TextPath { cell: Some((seg_slot, 0)), ..path.clone() }));
            inline_element(inlines, style, formulas, seg_hits, seg_marks, Some((path, fn_occ)), img)
        }
        Block::Heading { level, content } => {
            let seg_slot = *slot;
            let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
            let seg_marks = slot_marks(marks, seg_slot);
            *slot += 1;
            let img = images.map(|c| (c, TextPath { cell: Some((seg_slot, 0)), ..path.clone() }));
            inline_element(content, &style.heading(*level), formulas, seg_hits, seg_marks, Some((path, fn_occ)), img)
        }
        Block::MathDisplay { tex } => match formula(formulas, tex, true) {
            Some(f) => div()
                .w_full()
                .flex()
                .justify_center()
                .py(px(f32::from(style.size) * 0.125))
                .child(formula_element(f, f32::from(style.size), true, style.color, style.cjk.clone()))
                .into_any_element(),
            None => crate::formula::render_math_error_block(tex, style),
        },
        Block::List {
            start,
            marker,
            items,
            ..
        } => render_inner_list(max_width, path, items, *start, *marker, style, formulas, images, depth, hits, marks, slot, fn_occ, window),
        Block::Quote(children) => {
            let prepared = prepare_quote_blocks(children.clone());
            render_quote(max_width, path, &prepared, style, formulas, images, depth + 1, hits, marks, slot, fn_occ, window)
        }
        // A fold in HTML blocks or deep quotes: respects `fold.folded`, borderless prose look.
        Block::Details { fold, children } => {
            let n = f32::from(style.size);
            let inner_w = (max_width - px(crate::detailsedit::DETAILS_INSET)).max(px(40.0));
            let base_key = format!("quote-details:{}:{slot}", images.map_or(0, |ctx| ctx.block_ix));
            let marker_id: ElementId = SharedString::from(format!("{base_key}:btn")).into();
            let (first, rest) = children.split_first().map_or((None, &[][..]), |(first, rest)| (Some(first), rest));
            let summary_el = first.map(|child| {
                let mut cp = path.clone();
                cp.steps.push(marklore_core::edit::Step::Details(0));
                render_inner_block(inner_w, &cp, child, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
            });
            let body = if !fold.folded {
                rest.iter()
                    .enumerate()
                    .map(|(k, child)| {
                        let mut cp = path.clone();
                        cp.steps.push(marklore_core::edit::Step::Details(k + 1));
                        render_inner_block(inner_w, &cp, child, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            crate::detailsedit::render_static_details(
                marker_id,
                base_key.into(),
                fold.folded,
                px(n * style.line_height),
                style.muted,
                crate::theme::palette().accent,
                None,
                None,
                summary_el,
                body,
                crate::detailsedit::details_body_gap(n),
            )
        }
        Block::Columns(cols) => {
            let mapped: Vec<_> = cols.iter().map(|c| (c.width_share(), c.blocks.clone())).collect();
            render_columns(max_width, path, &mapped, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
        }
        Block::Raw { kind, source } => {
            if depth >= MAX_QUOTE_DEPTH && nests(*kind) {
                let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
                let seg_marks = slot_marks(marks, *slot);
                *slot += 1;
                return render_raw_fallback_lines(source, style, formulas, seg_hits, seg_marks);
            }
            render_with_ctx(max_width, path, *kind, source, style, formulas, images, depth + 1, hits, marks, slot, fn_occ, window)
                .unwrap_or_else(|| {
                    let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
                    let seg_marks = slot_marks(marks, *slot);
                    *slot += 1;
                    render_raw_fallback_lines(source, style, formulas, seg_hits, seg_marks)
                })
        }
    }
}

/// A paragraph of images only, as a line of HTML images: drawn as Electron
/// draws `.image-line` / `.image-row`.
pub(super) fn image_line_flow(block: &Block) -> Option<Vec<HtmlInline>> {
    let Block::Paragraph(inlines) = block else { return None };
    if !marklore_core::images::is_image_line(inlines) { return None; }
    let spec = |i: &Inline| match i {
        Inline::Raw { source } => marklore_core::images::parse_inline_image(source),
        _ => None,
    };
    Some(
        inlines
            .iter()
            .filter_map(spec)
            .map(|s| HtmlInline::Img { src: s.src, alt: s.alt, title: s.title, width: s.width })
            .collect(),
    )
}

/// Blocks side by side (Electron's `.columns`): each column its share of the
/// width after gaps of 4%, stacked when 480px or narrower; in a column, no
/// space above the first block or below the last (an image keeps its own).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_columns(
    max_width: Pixels,
    path: &TextPath,
    columns: &[(Option<f32>, Vec<Block>)],
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let room = f32::from(max_width);
    let layout = images.filter(|c| depth == 1 && c.layout.is_some());
    let mut shares: Vec<Option<f32>> = columns.iter().map(|c| c.0).collect();
    if let Some(ctx) = layout {
        if let Some((left, pair)) = ctx.hits.as_ref().and_then(|h| h.column_preview(ctx.block_ix)) {
            shares[left..left + 2].copy_from_slice(&pair.map(Some));
        }
    }
    let (widths, stacked) = marklore_core::columns::widths(&shares, room);
    let total_share: f32 = shares.iter().map(|s| s.unwrap_or(50.0).max(0.0)).sum();
    let mut row = div().w_full().flex().items_start().map(|r| if stacked { r.flex_col() } else { r.flex_row().gap_x(px(room * 0.04)) });
    for (column, ((_, blocks), w)) in columns.iter().zip(widths).enumerate() {
        let width = px(w);
        let grow = if total_share > 0.0 { shares[column].unwrap_or(50.0).max(0.0) } else { 1.0 };
        let mut col = if stacked { div().w_full() } else { div().flex_grow(grow).flex_shrink_1().flex_basis(px(0.0)) }.min_w(px(0.0)).flex().flex_col();
        let last = blocks.len().saturating_sub(1);
        let mut below = 0.0f32;
        for (i, b) in blocks.iter().enumerate() {
            let flow = image_line_flow(b);
            let image = flow.is_some()
                || matches!(b, Block::Raw { kind: RawKind::Html, source } if crate::sections::is_html_image_block(source));
            let (mt, mb) = if image { (crate::images::IMG_GAP_Y, crate::images::IMG_GAP_Y) } else { (0.0, sz) };
            let top = if i == 0 { 0.0 } else { mt.max(below) };
            let child_images = layout.map(|ctx| {
                let mut ctx = ctx.clone();
                ctx.layout = marklore_core::imglayout::line_of(b).map(|_| {
                    marklore_core::imglayout::ImagePlace {
                        line: marklore_core::imglayout::ImageLine {
                            block: ctx.block_ix,
                            steps: vec![marklore_core::edit::Step::Column(column, i)],
                            cell: None,
                        },
                        index: 0,
                    }
                });
                ctx
            });
            let images = child_images.as_ref().or(images);
            let el = match flow {
                Some(flow) => {
                    let flow_ix = *slot;
                    let seg_hits = hits.and_then(|m| m.get(&flow_ix)).map(Vec::as_slice);
                    let seg_marks = slot_marks(marks, flow_ix);
                    *slot += 1;
                    let bx = HtmlBox { room: width, margins: false };
                    render_html_flow(&flow, Align::None, bx, style, formulas, images, seg_hits, seg_marks, flow_ix)
                }
                None => render_inner_block(width, path, b, style, formulas, images, depth, hits, marks, slot, fn_occ, window),
            };
            col = col.child(div().w_full().mt(px(top)).child(el));
            below = if i == last && !image { 0.0 } else { mb };
        }
        if below > 0.0 {
            col = col.child(div().w_full().h(px(below)));
        }
        row = row.child(col);
    }
    if let Some((block, sink)) = layout.and_then(|c| Some((c.block_ix, c.hits.clone()?))) {
        row = row.on_children_prepainted(move |boxes, _, _| {
            sink.record_columns(block, boxes, !stacked);
        });
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_inner_list(
    max_width: Pixels,
    path: &TextPath,
    items: &[marklore_core::ListItem],
    start: Option<u64>,
    _marker: char,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let marker_w = px(sz * 1.5);
    let child_max_w = (max_width - marker_w).max(px(40.0));
    let mut col = div().w_full().flex().flex_col().gap(px(sz * 0.35));

    for (ix, item) in items.iter().enumerate() {
        let label = match (start, item.task) {
            (_, Some(true)) => "[x]".to_string(),
            (_, Some(false)) => "[ ]".to_string(),
            (Some(s), None) => format!("{}.", s + ix as u64),
            (None, None) => "•".to_string(),
        };
        let mut body = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(sz * 0.3));
        for (c, b) in item.blocks.iter().enumerate() {
            let mut cp = path.clone();
            cp.steps.push(marklore_core::edit::Step::List(ix, c));
            body = body.child(render_inner_block(
                child_max_w,
                &cp,
                b,
                style,
                formulas,
                images,
                depth,
                hits,
                marks,
                slot,
                fn_occ,
                window,
            ));
        }
        col = col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .child(
                    div()
                        .flex_none()
                        .w(marker_w)
                        .h(style.size * style.line_height)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font(style.font.clone()).text_size(style.size)
                        .text_color(if start.is_some() || item.task.is_some() {
                            style.muted
                        } else {
                            style.color
                        })
                        .child(label),
                )
                .child(body),
        );
    }
    col.into_any_element()
}

fn render_raw_fallback_lines(
    source: &str,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
) -> AnyElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .font(style.mono.clone())
        .text_size(style.size * 0.85)
        .text_color(style.muted)
        .bg(style.code_bg)
        .px(px(8.0))
        .py(px(4.0));
    if hits.is_some_and(|h| !h.is_empty()) || marks.is_some() {
        let mut mono_style = style.clone();
        mono_style.font = style.mono.clone();
        mono_style.size = style.size * 0.85;
        mono_style.color = style.muted;
        let mut offset = 0usize;
        for raw_line in source.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let line_start = offset;
            let line_end = line_start + line.len();
            offset += raw_line.len() + 1;
            if line.is_empty() {
                col = col.child(div().child(" "));
                continue;
            }
            let local: Vec<(Vec<HitSpan>, bool)> = hits
                .unwrap_or(&[])
                .iter()
                .filter_map(|(spans, cur)| {
                    let parts: Vec<HitSpan> = spans
                        .iter()
                        .filter_map(|s| match s {
                            HitSpan::Flat(r) => {
                                let a = r.start.max(line_start);
                                let b = r.end.min(line_end);
                                (a < b).then(|| HitSpan::Flat((a - line_start)..(b - line_start)))
                            }
                            _ => None,
                        })
                        .collect();
                    (!parts.is_empty()).then_some((parts, *cur))
                })
                .collect();
            let local_marks: Vec<crate::aimarks::Span> = marks
                .as_ref()
                .map(|(spans, _)| {
                    spans
                        .iter()
                        .filter_map(|s| {
                            let a = s.range.start.max(line_start);
                            let b = s.range.end.min(line_end);
                            (a < b).then(|| crate::aimarks::Span {
                                range: (a - line_start)..(b - line_start),
                                id: s.id.clone(),
                                taken: s.taken,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if let (false, Some((_, click))) = (local_marks.is_empty(), &marks) {
                col = col.child(
                    MathInlineElement::new(
                        Rc::new(Flat::from_code(line)),
                        mono_style.clone(),
                        formulas.clone(),
                        TextAlign::Left,
                    )
                    .with_hits(local)
                    .with_ai_marks(local_marks, click.clone()),
                );
            } else if local.is_empty() {
                col = col.child(div().child(line.to_string()));
            } else {
                let base = TextRun {
                    len: line.len(),
                    font: style.mono.clone(),
                    color: style.muted,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let runs = apply_highlights_to_runs(&[base], &local);
                col = col.child(div().child(StyledText::new(SharedString::from(line.to_string())).with_runs(runs)));
            }
        }
        return col.into_any_element();
    }
    for line in source.lines() {
        col = col.child(div().child(if line.is_empty() {
            " ".to_string()
        } else {
            line.to_string()
        }));
    }
    col.into_any_element()
}

// ---------------------------------------------------------------------------
// Code block rendering (matching Electron `code-blocks.css` with `code-wrap`)
// ---------------------------------------------------------------------------

pub(crate) use codetoolbar::render_code_card;

fn render_code(
    path: &TextPath,
    code_slot: usize,
    lang: Option<&str>,
    code: &SharedString,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
) -> AnyElement {
    let p = crate::theme::palette();
    let code_fg = p.code_ink;
    let lh = crate::settings::current().code_line_height();
    let box_style = |d: gpui::Div| {
        d.px(px(16.0)).pt(px(12.0)).pb(px(14.0))
            .font(style.mono.clone()).text_size(style.size * 0.84).line_height(relative(lh)).text_color(code_fg)
    };
    let allow_unwrapped = marks.is_none();
    let code_body = if code.is_empty() {
        div().child(SharedString::from(" "))
    } else if let Some((ai_marks, click)) = marks {
        let mut mono_style = style.clone();
        mono_style.font = style.mono.clone();
        mono_style.size = style.size * 0.84;
        mono_style.line_height = lh;
        mono_style.color = code_fg;
        div().child(
            MathInlineElement::new(Rc::new(Flat::from_code(code.as_ref())), mono_style, formulas.clone(), TextAlign::Left)
                .with_hits(hits.unwrap_or(&[]).to_vec()).with_ai_marks(ai_marks.to_vec(), click),
        )
    } else if let Some(hits) = hits.filter(|h| !h.is_empty()) {
        let base = TextRun { len: code.len(), font: style.mono.clone(), color: code_fg, background_color: None, underline: None, strikethrough: None };
        div().child(StyledText::new(code.clone()).with_runs(apply_highlights_to_runs(&[base], hits)))
    } else {
        div().child(code.clone())
    };
    let ro_unwrapped = allow_unwrapped.then(|| {
        let mut col = box_style(div().min_w_full().flex_none().flex().flex_col());
        if code.is_empty() {
            col = col.child(" ");
        } else {
            for line in code.as_ref().split('\n') {
                col = col.child(div().whitespace_nowrap().child(if line.is_empty() { " ".to_string() } else { line.to_string() }));
            }
        }
        col.into_any_element()
    });
    let mut ro_path = path.clone();
    ro_path.steps.push(marklore_core::edit::Step::Quote(code_slot));
    codetoolbar::CodeCard {
        editor: None,
        path: ro_path,
        editable: false,
        paint_rev: 0,
        cb: marklore_core::codeblock::CodeBlock {
            markup: "```".to_string(),
            params: lang.unwrap_or("").to_string(),
            text: code.to_string(),
        },
        flat: Flat::from_code(code.as_ref()),
        highlights: Rc::new(Vec::new()),
        style: style.clone(),
        ro_body: Some(box_style(code_body.w_full()).into_any_element()),
        ro_unwrapped_body: ro_unwrapped,
    }
    .into_any_element()
}

// ---------------------------------------------------------------------------
// Horizontal rule & FrontMatter collapsed summary
// ---------------------------------------------------------------------------

/// The bend of a section guide into the break that ends its section
/// (`sectionfold.rs`), drawn by the break itself.
#[derive(Clone, Copy)]
pub(crate) struct RuleJoin {
    /// How far left of the break the guide's 1 px line starts.
    pub reach: f32,
    pub radius: f32,
    /// How far above the break's stroke the bend starts: over the end of
    /// the guide's line, which stops `radius` above the stroke.
    pub rise: f32,
    /// Opaque: the guide's colour as it shows on the page.
    pub ink: Hsla,
    /// The break's colour on the page, where the fade along it ends.
    pub hr_ink: Hsla,
    pub fade: f32,
}

thread_local! {
    /// Set by the editor around rendering the one block whose break joins a guide.
    pub(crate) static RULE_JOIN: Cell<Option<RuleJoin>> = const { Cell::new(None) };
}

pub(super) fn render_rule(style: &TextStyle) -> AnyElement {
    let sz = f32::from(style.size);
    let hr = crate::theme::palette().hr;
    let stroke = div().w_full().h(px(1.0));
    let stroke = match RULE_JOIN.with(Cell::get) {
        None => stroke.bg(hr).into_any_element(),
        Some(j) => canvas(|_, _, _| (), move |b, _, window, _| paint_rule_join(b, j, Some(hr), window))
            .w_full()
            .h(px(1.0))
            .into_any_element(),
    };
    div().w_full().py(px(sz * 0.35)).child(stroke).into_any_element()
}

/// The break's stroke with the guide's bend into it and the fade along its
/// start, painted at once in whole device pixels: each edge is rounded once,
/// the way a 1 px box at the same place would be (`Window::snap_bounds`), and
/// the parts reuse those edges, so the guide's line, the bend and the stroke
/// meet without a step at any display scaling. (Laid out as separate boxes,
/// their edges are rounded one by one and land a pixel apart where a scaled
/// edge falls on half a pixel.)
pub(crate) fn paint_rule_join(b: Bounds<Pixels>, j: RuleJoin, hr: Option<Hsla>, window: &mut Window) {
    let s = window.scale_factor();
    // Device pixel of a logical coordinate, rounded as GPUI rounds bounds.
    let dev = |v: f32| {
        let x = v * s;
        (x.abs() - 0.5).ceil().copysign(x)
    };
    let log = |d: f32| px(d / s);
    let (left, right, top) = (f32::from(b.left()), f32::from(b.right()), f32::from(b.top()));
    // The stroke's rows and the guide line's columns, as a 1 px box there.
    let (y0, y1) = (dev(top), dev(top + 1.0).max(dev(top) + 1.0));
    let line_x = left - j.reach;
    let (x0, x1) = (dev(line_x), dev(line_x + 1.0).max(dev(line_x) + 1.0));
    let start = dev(left);
    let rows = |a: f32, b: f32| (log(a), log(b));
    let (ty, by) = rows(y0, y1);
    if let Some(hr) = hr {
        window.paint_quad(fill(Bounds::from_corners(point(log(start), ty), point(log(dev(right)), by)), hr));
    }
    // The bend: the line's width down, the stroke's height across.
    let rise = (j.rise * s).round();
    window.paint_quad(
        gpui::quad(
            Bounds::from_corners(point(log(x0), log(y0 - rise)), point(log(start), by)),
            gpui::Corners { bottom_left: px(j.radius), ..Default::default() },
            gpui::transparent_black(),
            gpui::Edges { left: log(x1 - x0), bottom: log(y1 - y0), ..Default::default() },
            j.ink,
            gpui::BorderStyle::Solid,
        ),
    );
    // The fade, opaque, over the start of the stroke.
    window.paint_quad(fill(
        Bounds::from_corners(point(log(start), ty), point(log(dev(left + j.fade)), by)),
        gpui::linear_gradient(90., gpui::linear_color_stop(j.ink, 0.), gpui::linear_color_stop(j.hr_ink, 1.)),
    ));
}

fn render_frontmatter(keys: usize, style: &TextStyle) -> AnyElement {
    // Electron `properties.js` + `style.css`: muted collapsed summary `N 项属性 ›`
    div()
        .relative()
        .w_full()
        .py(px(2.0))
        .text_size(px(12.5))
        .text_color(style.muted)
        .child(marklore_core::i18n::t_plural(keys, "{n} 项属性 ›", "{n} property ›", "{n} properties ›"))
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("frontmatter-collapsed"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .into_any_element()
}

// Restricted HTML subset rendering, horizontal scrollbars, and code toolbars.
pub(crate) mod html;
pub(crate) mod hscroll;
pub(crate) mod codetoolbar;
use html::{HtmlBox, render_html_blocks, render_html_flow};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_row_hover_keys_differ_between_tables() {
        let a: ElementId = ("table", 1usize).into();
        let b: ElementId = ("table", 2usize).into();
        assert_ne!(table_row_key(&a, 2).to_string(), table_row_key(&b, 2).to_string());
        assert_ne!(table_row_key(&a, 1).to_string(), table_row_key(&a, 2).to_string());
    }

    #[test]
    fn table_hover_keys_differ_across_scopes_and_nested_paths() {
        let top = TextPath::top(2);
        let quote = TextPath { block: 6, steps: vec![marklore_core::edit::Step::Quote(1)], cell: None };
        let list = TextPath { block: 7, steps: vec![marklore_core::edit::Step::List(0, 1)], cell: None };
        let t_s1 = table_motion_id(1, &top);
        let t_s2 = table_motion_id(2, &top);
        assert_ne!(t_s1.to_string(), t_s2.to_string());
        assert_ne!(table_row_key(&t_s1, 0).to_string(), table_row_key(&t_s2, 0).to_string());
        assert_ne!(table_motion_id(1, &quote).to_string(), table_motion_id(1, &list).to_string());
        assert_ne!(
            table_row_key(&table_motion_id(1, &quote), 0).to_string(),
            table_row_key(&table_motion_id(1, &list), 0).to_string()
        );
    }

    #[test]
    fn inlines_to_runs_matches_text_byte_length() {
        let p = crate::theme::palette_for(crate::theme::Theme::Light);
        let style = TextStyle {
            font: gpui::font("Microsoft YaHei"),
            mono: gpui::font("Consolas"),
            size: px(16.0),
            color: p.reading_ink,
            muted: p.muted,
            link: p.accent,
            code_bg: p.inline_code_bg,
            caret: p.accent,
            selection: p.selection,
            line_height: 1.8,
            cjk: "Microsoft YaHei".into(),
            dpr: 1.0,
        };
        let inlines = vec![
            Inline::Text {
                text: "Hello ".to_string(),
                marks: Marks::default(),
            },
            Inline::Code {
                text: "a|b".to_string(),
                marks: Marks::default(),
            },
            Inline::SoftBreak,
            Inline::Link {
                dest: "https://example.com".to_string(),
                title: String::new(),
                ref_label: None,
                children: vec![Inline::Text {
                    text: "link".to_string(),
                    marks: Marks::default(),
                }],
            },
            Inline::HardBreak,
            Inline::Raw {
                source: "<a id=\"x\">".to_string(),
            },
            Inline::Raw {
                source: "</a>".to_string(),
            },
            Inline::Raw {
                source: "<kbd>k</kbd>".to_string(),
            },
        ];
        let (text, runs) = inlines_to_runs(&inlines, &style);
        let sum_len: usize = runs.iter().map(|r| r.len).sum();
        assert_eq!(sum_len, text.len());
        assert_eq!(text.as_ref(), "Hello a|b link\n<kbd>k</kbd>");
    }

    #[test]
    fn deep_quotes_still_lay_out_their_tables() {
        // Past the nesting guard a table still reads as cells, not as its source.
        for n in 1..=9 {
            let p = ">".repeat(n);
            let src = format!("{p} | a | b |\n{p} | - | - |\n{p} | 1 | 2 |\n");
            let segs = extract_raw_mark_segments(RawKind::Quote, &src);
            assert!(segs.iter().any(|(_, t)| t == "a"), "{n}: {segs:?}");
            assert!(!segs.iter().any(|(_, t)| t.contains('|')), "{n}: {segs:?}");
        }
    }

    #[test]
        fn needs_rich_layout_detects_math_and_inline_code() {
        assert!(!needs_rich_layout(&[
            Inline::Text {
                text: "plain".into(),
                marks: Marks::default(),
            },
        ]));
        assert!(needs_rich_layout(&[Inline::Code {
            text: "x".into(),
            marks: Marks::default(),
        }]));
        assert!(needs_rich_layout(&[Inline::math("x^2")]));
        assert!(needs_rich_layout(&[Inline::Html {
            mark: marklore_core::HtmlMark {
                tag: "sub".into(),
                open: "<sub>".into(),
                close: "</sub>".into(),
            },
            children: vec![Inline::Text {
                text: "2".into(),
                marks: Marks::default(),
            }],
        }]));
        assert!(needs_rich_layout(&[
            Inline::Text { text: "Status ".into(), marks: Marks::default() },
            Inline::Raw { source: "![icon](icon.svg)".into() },
        ]));
        assert!(needs_rich_layout(&[
            Inline::Text { text: "Status ".into(), marks: Marks::default() },
            Inline::Raw { source: "<img src=\"icon.svg\">".into() },
        ]));
    }

    #[test]
    fn table_cell_under_the_pointer() {
        let row = |y: f32, h: f32| Bounds::new(gpui::point(px(101.0), px(y)), size(px(300.0), px(h)));
        let rows = [row(50.0, 40.0), row(90.0, 64.0), row(154.0, 40.0)];
        let cols = [px(80.0), px(140.0), px(80.0)];
        let at = |x: f32, y: f32| table_cell_at(&rows, &cols, gpui::point(px(x), px(y)));
        assert_eq!(at(110.0, 60.0), Some((0, 0)));
        assert_eq!(at(181.0, 100.0), Some((1, 1)));
        assert_eq!(at(330.0, 193.0), Some((2, 2)));
        assert_eq!(at(320.0, 193.0), Some((2, 1)));
        assert_eq!(at(110.0, 40.0), None);
        assert_eq!(at(90.0, 100.0), None);
        let b = TableBoxes { rows: rows.to_vec(), cols: cols.to_vec(), order: Vec::new(), view: None };
        let c = table_cell_center(&b, 1, 1).unwrap();
        assert_eq!(at(f32::from(c.x), f32::from(c.y)), Some((1, 1)));
    }

    #[test]
    fn table_hits_only_on_the_part_shown() {
        // Three 100px columns in a frame showing x 100..250, scrolled 120px
        // sideways: the rows are drawn from x -20.
        let row = |y: f32| Bounds::new(gpui::point(px(-20.0), px(y)), size(px(300.0), px(40.0)));
        let hits = TableHits::default();
        let table = TextPath::top(2);
        hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
        hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        let at = |x: f32, y: f32| hits.cell_at(gpui::point(px(x), px(y))).map(|(_, r, c)| (r, c));
        // Scrolled, the second column is drawn from 80 and the third from 180.
        assert_eq!(at(110.0, 100.0), Some((1, 1)));
        assert_eq!(at(200.0, 60.0), Some((0, 2)));
        // Level with a row beside the frame, and left of it: scrolled out.
        assert_eq!(at(270.0, 100.0), None);
        assert_eq!(at(50.0, 100.0), None);
        let cell = TextPath { cell: Some((1, 2)), ..table.clone() };
        assert!(hits.hides(&cell, gpui::point(px(270.0), px(100.0))));
        assert!(!hits.hides(&cell, gpui::point(px(200.0), px(100.0))));
        assert!(!hits.hides(&table, gpui::point(px(270.0), px(100.0))));
        // Scrolled 220px: the third column is drawn from 80, the first two
        // are out of view; back at the start, the first is under x 110.
        let scrolled = |left: f32| {
            let row = |y: f32| Bounds::new(gpui::point(px(left), px(y)), size(px(300.0), px(40.0)));
            hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
            hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        };
        scrolled(-120.0);
        assert_eq!(at(110.0, 100.0), Some((1, 2)));
        assert_eq!((at(90.0, 100.0), at(270.0, 100.0)), (None, None));
        scrolled(100.0);
        assert_eq!(at(110.0, 100.0), Some((1, 0)));
        assert!(hits.hides(&cell, gpui::point(px(260.0), px(60.0))));
    }

    #[test]
    fn a_drag_past_the_frame_keeps_its_last_shown_point() {
        // Cell (1, 2) drawn from x 180 in a frame showing x 100..250: a drag
        // level with it, out past the frame, extends only while shown (the
        // drag handler in `textblock.rs` skips the moves `hides` rejects).
        let hits = TableHits::default();
        let table = TextPath::top(0);
        let row = |y: f32| Bounds::new(gpui::point(px(-20.0), px(y)), size(px(300.0), px(40.0)));
        hits.record(table.clone(), TableBoxes { rows: vec![row(50.0), row(90.0)], cols: vec![px(100.0); 3], order: vec![0], view: None });
        hits.clip(&table, Some(Bounds::new(gpui::point(px(100.0), px(50.0)), size(px(150.0), px(80.0)))));
        let cell = TextPath { cell: Some((1, 2)), ..table };
        let moves = (0..15).map(|i| gpui::point(px(190.0 + 10.0 * i as f32), px(100.0)));
        let last = moves.filter(|&p| !hits.hides(&cell, p)).last().map(|p| f32::from(p.x));
        assert_eq!(last, Some(240.0));
    }

    #[test]
    fn fn_occ_for_flat_assigns_distinct_offsets_for_identical_inline_footnotes() {
        let mut tracker = HashMap::new();
        let path = TextPath::top(1);
        let f1 = Flat::from_inlines(&[Inline::Raw {
            source: "^[Same]".into(),
        }]);
        let f2 = Flat::from_inlines(&[Inline::Raw {
            source: "^[Same]".into(),
        }]);
        let occ1 = fn_occ_for_flat(&f1, &path, &mut tracker);
        let occ2 = fn_occ_for_flat(&f2, &path, &mut tracker);
        assert_eq!(occ1, (Some(path.clone()), vec![("^[Same]".to_string(), 0)]));
        assert_eq!(occ2, (Some(path), vec![("^[Same]".to_string(), 1)]));
        assert_ne!(occ1, occ2);
    }

    #[test]
    fn column_footnotes_beside_an_image_number_by_their_own_path() {
        // What `layout_math_inline` now passes for an image-holding paragraph:
        // the block's footnote path and occurrence offsets, not the image path.
        let doc = marklore_core::doc::Document::open(concat!(
            "<div class=\"columns\">\n<div class=\"column\">\n\nOne.^[same]\n\n</div>\n",
            "<div class=\"column\">\n\nTwo ![icon](icon.svg).^[same]\n\n</div>\n</div>\n",
        ));
        let idx = FootnoteIndex::build(&doc);
        let path = TextPath::top(0);
        let mut tracker = HashMap::new();
        let flat = |text: &str| Flat::from_inlines(&[
            Inline::Text { text: text.into(), marks: Marks::default() },
            Inline::Raw { source: "^[same]".into() },
        ]);
        let numbers: Vec<_> = [flat("One."), flat("Two.")]
            .iter()
            .map(|f| {
                let (p, occ) = fn_occ_for_flat(f, &path, &mut tracker);
                idx.number_for_raw(p.as_ref(), "^[same]", occ[0].1)
            })
            .collect();
        assert_eq!(numbers, [Some(1), Some(2)]);
        // The image controls' path finds no footnote of its own: the second
        // reference would repeat the first number.
        let image_path = TextPath { cell: Some((1, 0)), ..path };
        assert_eq!(idx.number_for_raw(Some(&image_path), "^[same]", 0), Some(1));
    }

    #[test]
    fn font_for_marks_uses_passed_settings() {
        let p = crate::theme::palette_for(crate::theme::Theme::Light);
        let style = TextStyle {
            font: gpui::font("Microsoft YaHei"),
            mono: gpui::font("Consolas"),
            size: px(16.0),
            color: p.reading_ink,
            muted: p.muted,
            link: p.accent,
            code_bg: p.inline_code_bg,
            caret: p.accent,
            selection: p.selection,
            line_height: 1.8,
            cjk: "Microsoft YaHei".into(),
            dpr: 1.0,
        };
        let mut yahei = crate::settings::Settings::default();
        yahei.typeface = crate::settings::Typeface::Yahei;
        yahei.weight = crate::settings::TextWeight::Auto;
        let mut light = yahei.clone();
        light.weight = crate::settings::TextWeight::Step(300);

        let marks = Marks { strong: true, em: true, ..Marks::default() };
        let f_bold = font_for_marks(&style, marks, &yahei);
        let f_light = font_for_marks(&style, marks, &light);
        assert_eq!(f_bold.weight, gpui::FontWeight::BOLD);
        assert_ne!(f_bold.weight, f_light.weight);
        assert_eq!(f_light.style, gpui::FontStyle::Italic);
    }
}
