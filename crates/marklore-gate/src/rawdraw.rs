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
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, Font, FontStyle,
    FontWeight, GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, SharedString, StrikethroughStyle, StyledText, TextAlign,
    TextRun, UnderlineStyle, Window, canvas, div, fill, point, px, relative, size,
};
use marklore_core::edit::{ATOM, Flat, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::htmltarget::is_bare_target;
use marklore_core::images::ImageAlign;
use marklore_core::model::plain;
use marklore_core::rawview::{self, Align, HtmlBlock, HtmlInline, RawView};
use marklore_core::refdefs::RefDefs;
use marklore_core::{Block, Inline, Marks, RawKind};

use crate::blockdraw::{BlockHost, DrawCtx, draw_columns, draw_quote};
use crate::find::{HitSpan, current_match_bg, match_bg};
use crate::images::ImageContext;
use crate::textblock::{BlockLayout, Formulas, ShownNotes, TextStyle, layout_with_notes};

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
    Quote(Vec<Block>),
    /// Its text and language are those of the raw block (`RawTexts`).
    Code,
    Rule,
    Html(Vec<HtmlBlock>),
    /// Blocks side by side: each column's share and blocks.
    Columns(Vec<(Option<f32>, Vec<Block>)>),
    FrontMatter(usize),
    Fallback,
}

#[derive(Clone)]
pub(super) enum PreparedCell {
    Runs(SharedString, Vec<TextRun>),
    Math(Rc<Flat>),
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
    notes: ShownNotes,
    lay: Rc<BlockLayout>,
}

struct CacheEntry {
    kind: u8,
    ref_hash: u64,
    source: String,
    prepared: Rc<PreparedView>,
}

#[derive(Clone, Default)]
pub(super) struct RawDocCtx {
    pub(super) ref_defs: Option<Arc<RefDefs>>,
    pub(super) footnotes: Option<Arc<FootnoteIndex>>,
    pub(super) is_read: bool,
}

thread_local! {
    static VIEW_CACHE: RefCell<HashMap<u64, CacheEntry>> = RefCell::new(HashMap::new());
    static INLINE_CACHE: RefCell<HashMap<u64, CachedInline>> = RefCell::new(HashMap::new());
    pub(super) static RAW_DOC_CTX: RefCell<RawDocCtx> = RefCell::new(RawDocCtx::default());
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
    table::clear_cache();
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

fn build_prepared(kind: RawKind, source: &str) -> PreparedView {
    // A table is read once, for its cells (`cell::grid`) and its drawing.
    if kind == RawKind::Table
        && let Some(grid) = with_active_ref_defs(|| marklore_core::cell::grid(source))
        && let Some(view) = &grid.view
    {
        return PreparedView::Table(Rc::new(PreparedTable::new(Rc::clone(view), Some(&grid.table))));
    }
    with_active_ref_defs(|| match rawview::parse(kind, source) {
        RawView::Table(view) => {
            let shape = marklore_core::table::Table::parse(source);
            PreparedView::Table(Rc::new(PreparedTable::new(Rc::new(view), shape.as_ref())))
        }
        RawView::Quote(blocks) => PreparedView::Quote(blocks),
        RawView::Code { .. } => PreparedView::Code,
        RawView::Rule => PreparedView::Rule,
        RawView::Html(blocks) => PreparedView::Html(blocks),
        RawView::Columns(columns) => PreparedView::Columns(columns),
        RawView::FrontMatter(keys) => PreparedView::FrontMatter(keys),
        RawView::Fallback => PreparedView::Fallback,
    })
}

pub(super) fn cached_view(kind: RawKind, source: &str) -> Rc<PreparedView> {
    #[cfg(test)]
    marklore_core::edit::raw_source_lookups::count();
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

/// Context for painting and hit-testing AI marks inside a `Block::Raw`.
pub struct RawMarksCtx<'a> {
    pub raw_path: TextPath,
    pub spans: &'a crate::aimarks::RawMarkMap,
    pub editor: gpui::Entity<crate::editor::Editor>,
    pub popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pub pressed: Rc<RefCell<Option<String>>>,
    pub has_dialog: bool,
}

#[derive(Clone)]
pub(super) struct RawMarkClick {
    path: TextPath,
    editor: gpui::Entity<crate::editor::Editor>,
    popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pressed: Rc<RefCell<Option<String>>>,
    has_dialog: bool,
}

impl RawMarkClick {
    pub(super) fn at_slot(&self, raw_path: &TextPath, slot: usize) -> Self {
        Self {
            path: marklore_core::Document::raw_html_path(raw_path, slot),
            ..self.clone()
        }
    }
}

impl<'a> RawMarksCtx<'a> {
    pub(super) fn base_click(&self) -> RawMarkClick {
        RawMarkClick {
            path: self.raw_path.clone(),
            editor: self.editor.clone(),
            popup: self.popup.clone(),
            rects: self.rects.clone(),
            pressed: self.pressed.clone(),
            has_dialog: self.has_dialog,
        }
    }

    fn for_slot(&self, slot: usize) -> Option<(&'a [crate::aimarks::Span], RawMarkClick)> {
        let spans = self.spans.get(&slot).filter(|s| !s.is_empty())?;
        Some((spans.as_slice(), self.base_click().at_slot(&self.raw_path, slot)))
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
    cx: &App,
) {
    if hits.is_empty() || click.has_dialog {
        return;
    }
    // A retained row moves with the list, but its mouse listeners keep the
    // coordinates from paint. Test both events in that same coordinate space.
    let drawn = click.editor.read(cx).drawn_texts_sink();
    let Some(origin) = drawn.borrow().get(&click.path).map(|text| text.bounds.origin) else {
        return;
    };
    let hit_at = Rc::new(move |click: &RawMarkClick, pos: Point<Pixels>, window: &Window, cx: &mut App| {
        let ed = click.editor.read(cx);
        if !ed.takes_press_at(pos, window)
            || click.popup.get().is_some_and(|b| b.contains(&pos))
            || ed.preview_paint_is_stale()
        {
            return None;
        }
        click.editor.update(cx, |e, _| e.sync_cached_hit_positions());
        let ed = click.editor.read(cx);
        let live = ed.drawn_text(&click.path)?;
        let at = pos - (live.bounds.origin - origin);
        let (_, id) = hits.iter().find(|(hit, _)| hit.contains(&at))?;
        (!on_link(at) && !ed.table_hides(&click.path, pos) && !ed.code_hides(&click.path, pos))
            .then(|| id.clone())
    });
    {
        let click = click.clone();
        let hit_at = Rc::clone(&hit_at);
        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || ev.button != MouseButton::Left
                || ev.modifiers.shift
                || ev.modifiers.control
                || ev.modifiers.alt
                || ev.modifiers.platform
            {
                return;
            }
            if let Some(id) = hit_at(&click, ev.position, window, cx) {
                // A raw text has no caret hit. Do not let the page treat this
                // press as blank space and clear it before mouse-up.
                cx.stop_propagation();
                *click.pressed.borrow_mut() = Some(id);
                click.editor.update(cx, |ed, cx| {
                    if !ed.has_l3_modal() && (ed.anchor.is_some() || ed.cells.sel.is_some()) {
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
        {
            return;
        }
        if let Some(id) = hit_at(&click, ev.position, window, cx) {
            if click.pressed.borrow().as_deref() == Some(id.as_str()) {
                *click.pressed.borrow_mut() = None;
                let ed = click.editor.read(cx);
                if ed.sel().is_none() && ed.cells.sel.is_none() && !ed.has_l3_modal() {
                    let shell = ed.ai_marks.shell.clone();
                    crate::aimarks::EditorMarks::open(shell, id, window, cx);
                }
            }
        }
    });
}

/// Draws a footnote definition block's source text using its raw hits, AI marks,
/// and recorded drawn geometry (Edit mode).
pub(crate) fn render_footnote_def_text(
    host: &dyn BlockHost,
    path: &TextPath,
    source: &str,
    style: TextStyle,
) -> AnyElement {
    let parts = host.raw_parts(path, RawKind::Other, &style);
    let texts = host.raw_texts(path, RawKind::Other, source);
    let flat = texts
        .get(0)
        .map(|t| Rc::clone(&t.flat))
        .unwrap_or_else(|| Rc::new(Flat::from_code(source)));
    let ed = parts
        .editor
        .as_ref()
        .or_else(|| host.within_raw().and_then(|r| r.parts.editor.as_ref()));
    let drawn = ed.map(|ed| DrawnAt {
        texts: ed.drawn.clone(),
        path: marklore_core::Document::raw_html_path(path, 0),
    });
    let hits = parts.hits.and_then(|h| h.get(&0)).cloned().unwrap_or_default();
    let text = MathInlineElement::new(flat, style, host.formulas().clone(), TextAlign::Left)
        .with_hits(hits)
        .with_drawn(drawn);
    match slot_marks(parts.marks.as_ref(), 0) {
        Some((spans, click)) => text.with_ai_marks(spans.to_vec(), click).into_any_element(),
        None => text.into_any_element(),
    }
}

/// The raw block at `path`, whose blocks `host` or a host inside it draws.
pub(crate) fn draw_raw(
    host: &dyn BlockHost,
    path: &TextPath,
    kind: RawKind,
    source: &str,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    // A block inside another one is timed with it, and reads what is in force around it.
    if host.within_raw().is_some() {
        return draw_raw_view(host, path, kind, source, ctx, window);
    }
    let t = crate::trace::begin();
    let out = with_active_ref_defs(|| draw_raw_view(host, path, kind, source, ctx, window));
    crate::trace::end(t, "raw_render", "");
    out
}

fn draw_raw_view(
    host: &dyn BlockHost,
    path: &TextPath,
    kind: RawKind,
    source: &str,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let DrawCtx { style, max_width, wrap, .. } = ctx;
    let mut parts = host.raw_parts(path, kind, style);
    let (note, cells, code_box) = (parts.note.take(), parts.cells.take(), parts.code.take());
    let view = match &note {
        Some(note) => Rc::clone(&note.view),
        None => {
            if let Some((hits, doc_rev)) = parts.table_hits.zip(parts.doc_rev) {
                let tag = kind_tag(kind) | if marklore_core::read::cjk_emphasis() { 0x80 } else { 0 };
                let ref_hash = active_ref_defs_hash();
                table::note_raw_view(hits, path, (doc_rev, tag, ref_hash), || cached_view(kind, source))
            } else {
                cached_view(kind, source)
            }
        }
    };
    let read_texts = || host.raw_texts(path, kind, source);
    // Where a table's rows and columns are laid out is kept for the context menu (`TableHits`).
    let record = parts.table_hits.map(|sink| (sink.clone(), path.clone()));
    // A table or a code block of the note shows its own texts.
    match (&*view, code_box) {
        (PreparedView::Code, Some(code_box)) => return code_box(style),
        (PreparedView::Table(table), _) if kind == RawKind::Table && host.within_raw().is_none() => {
            let order = note.as_ref().and_then(|note| note.sorted.as_ref()).map(|sorted| Rc::clone(&sorted.order));
            let numbered = cells.is_none().then(|| TableTexts {
                texts: read_texts(),
                raw: path.clone(),
                drawn: parts.editor.as_ref().map(|editor| editor.drawn.clone()),
            });
            return render_table(
                max_width, table, path, style, host.formulas(), parts.hits, parts.marks.as_ref(),
                numbered, record, cells, order,
                cell_images(table, parts.images.as_deref()).as_ref(), host.table_pins(path),
                host.footnote_owner(), wrap,
            );
        }
        _ => {}
    }
    let own;
    let inside = match host.within_raw() {
        Some(inside) => inside,
        None => {
            own = RawHost { around: host, raw_path: path, parts: &parts, texts: read_texts() };
            &own
        }
    };
    match (&*view, inside.text_at(path)) {
        (PreparedView::Code, Some((number, text))) => render_code(inside, number, path, text, style),
        // No form of its own, or nested too deep.
        (_, Some((number, text))) => render_source(inside, number, &text.flat, style),
        (PreparedView::Table(table), None) => render_table(
            max_width, table, path, style, inside.formulas(), inside.parts.hits, inside.parts.marks.as_ref(),
            Some(TableTexts {
                texts: Rc::clone(&inside.texts),
                raw: inside.raw_path.clone(),
                drawn: inside.parts.editor.as_ref().map(|editor| editor.drawn.clone()),
            }),
            record, inside.cells(path), None,
            cell_images(table, inside.parts.images.as_deref()).as_ref(), host.table_pins(path),
            inside.footnote_owner(), wrap,
        ),
        (PreparedView::Quote(blocks), None) => draw_quote(inside, blocks, path, ctx, window),
        (PreparedView::Html(blocks), None) => {
            // A line of images alone: the space around it is the block's own (`sections.rs`).
            let bx = HtmlBox { room: max_width, margins: !crate::sections::only_images(blocks) };
            render_html_blocks(inside, blocks, path, bx, ctx, window)
        }
        (PreparedView::Columns(columns), None) => {
            let columns: Vec<_> = columns.iter().map(|(share, blocks)| (*share, blocks.as_slice())).collect();
            draw_columns(inside, &columns, path, ctx, window)
        }
        (PreparedView::Rule, None) => render_rule(style),
        (PreparedView::FrontMatter(keys), None) => render_frontmatter(*keys, style),
        (PreparedView::Code | PreparedView::Fallback, None) => div().into_any_element(),
    }
}

const RAW_SOURCE_SCALE: f32 = 0.85;
const RAW_SOURCE_PAD_X_EM: f32 = 0.5;
const RAW_SOURCE_PAD_Y_EM: f32 = 0.25;

/// Height of a raw block drawn as plain monospace source (`render_source`).
pub(crate) fn raw_source_height(source: &str, font_px: f32, line_height: f32, width: f32) -> f32 {
    let size = font_px * RAW_SOURCE_SCALE;
    let inner_w = (width - 2.0 * RAW_SOURCE_PAD_X_EM * font_px).max(size);
    let rows = crate::sections::code_rows(source, Some(inner_w / size.max(1.0))) as f32;
    2.0 * RAW_SOURCE_PAD_Y_EM * font_px + rows * size * line_height
}

/// A raw block as its source `flat`, the text `number` of the raw block it is in.
fn render_source(inside: &RawHost<'_>, number: usize, flat: &Rc<Flat>, style: &TextStyle) -> AnyElement {
    let n = f32::from(style.size);
    let mut mono_style = style.clone();
    mono_style.font = style.mono.clone();
    mono_style.size = style.size * RAW_SOURCE_SCALE;
    mono_style.color = style.muted;
    let frame = div()
        .w_full()
        .flex()
        .flex_col()
        .bg(style.code_bg)
        .px(px(RAW_SOURCE_PAD_X_EM * n))
        .py(px(RAW_SOURCE_PAD_Y_EM * n));
    match inside.selectable(number, &mono_style, TextAlign::Left) {
        Some(text) => frame.child(text.as_code(Rc::default())).into_any_element(),
        None => frame.child(code_text(inside, number, Rc::clone(flat), mono_style)).into_any_element(),
    }
}

/// The source or code `flat`, the text `number` of `inside`, which takes no
/// selection there.
fn code_text(inside: &RawHost<'_>, number: usize, flat: Rc<Flat>, style: TextStyle) -> MathInlineElement {
    let text = MathInlineElement::new(flat, style, inside.formulas().clone(), TextAlign::Left)
        .with_hits(inside.hits(number).unwrap_or(&[]).to_vec())
        .with_drawn(inside.drawn(number));
    match inside.marks(number) {
        Some((spans, click)) => text.with_ai_marks(spans.to_vec(), click),
        None => text,
    }
}

/// Color lookups aligned with Electron `style.css` / `tables.css` / `code-blocks.css`.
fn table_border_color() -> Hsla {
    crate::theme::palette().table_border
}

fn table_row_line_color() -> Hsla {
    crate::theme::palette().table_row_line
}

fn table_paper_bg() -> Hsla {
    crate::theme::palette().reading_paper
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
#[allow(clippy::too_many_arguments)]
fn push_inlines_to_runs<'a>(
    inlines: &'a [Inline],
    html_stack: &[marklore_core::HtmlMark],
    style: &TextStyle,
    cfg: &crate::settings::Settings,
    dark: bool,
    thick: Pixels,
    fn_place: Option<&marklore_core::footnotes::RefPlace>,
    fn_seen: &mut HashMap<&'a str, usize>,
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
                push_inlines_to_runs(children, &next, style, cfg, dark, thick, fn_place, fn_seen, text, runs);
            }
            Inline::Text { text: t, marks } => {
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
            }
            Inline::Code { text: c, marks } => {
                let clean = c.replace('\n', " ");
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
            }
            Inline::Link { children, .. } => {
                let clean = plain(children).replace('\n', " ");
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
            }
            // A link target (`<a id=…></a>`) draws nothing, as Electron's page.
            Inline::Raw { source } if is_bare_target(source) || source.eq_ignore_ascii_case("</a>") => {}
            // Inline HTML as the sanitized page shows it (`rawview::inline_atom`).
            Inline::Raw { source } if rawview::inline_atom(source) != rawview::InlineAtom::Source => {
                let (shown, link) = match rawview::inline_atom(source) {
                    rawview::InlineAtom::Break => ("
".to_string(), false),
                    rawview::InlineAtom::Autolink { text, dest } => (text, dest.is_some()),
                    _ => continue,
                };
                let color = if link { style.link } else { style.color };
                let underline = link.then_some(UnderlineStyle { color: Some(color), thickness: thick, wavy: false });
                push_styled_segment(text, runs, &shown, style.font.clone(), color, None, underline, None);
            }
            Inline::Raw { source } => {
                let fn_shown = fn_place.and_then(|place| {
                    with_active_footnotes(|fns| {
                        let (idx, is_read) = fns?;
                        if !marklore_core::footnotes::is_any_footnote_ref(source) {
                            return None;
                        }
                        let slot = fn_seen.entry(source.as_str()).or_insert(0);
                        let occ = *slot;
                        *slot += 1;
                        let num = idx.ref_at(place, source, occ)?.num;
                        if let Some(label) = marklore_core::footnotes::parse_footnote_ref(source) {
                            return Some(if is_read { format!("[{num}]") } else { format!("^{label}") });
                        }
                        Some(if is_read { format!("[{num}]") } else { format!("^{num}") })
                    })
                });
                if let Some(shown) = fn_shown {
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
                    continue;
                }
                let clean = source.replace('\n', " ");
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
            }
            Inline::SoftBreak => {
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
            }
            Inline::HardBreak => {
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
            }
            Inline::Math { tex, .. } => {
                let fallback = crate::formula::math_error_inline_text(tex);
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
            }
        }
    }
}

pub(crate) fn inlines_to_runs(
    inlines: &[Inline],
    style: &TextStyle,
    fn_place: Option<&marklore_core::footnotes::RefPlace>,
) -> (SharedString, Vec<TextRun>) {
    let cfg = crate::settings::current();
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let mut fn_seen = HashMap::new();
    let dark = crate::theme::current().is_dark();
    push_inlines_to_runs(inlines, &[], style, &cfg, dark, stroke_thickness(style), fn_place, &mut fn_seen, &mut text, &mut runs);
    let text = SharedString::from(text);
    let runs = crate::fonts::apply_serif_cjk_weights(&text, &runs, cfg.serif_weights_active()).unwrap_or(runs);
    (text, runs)
}

#[cfg(all(test, feature = "shot"))]
pub(super) fn clear_inline_cache() {
    INLINE_CACHE.with(|c| c.borrow_mut().clear());
}

#[cfg(all(test, feature = "shot"))]
pub(super) fn inline_cache_links_for(needle: &str) -> Vec<String> {
    INLINE_CACHE.with(|c| {
        c.borrow()
            .values()
            .filter(|entry| entry.flat.text.contains(needle))
            .flat_map(|entry| entry.lay.links.iter().map(|(_, meta)| meta.dest.clone()))
            .collect()
    })
}

fn styled_text_from_runs(
    text: SharedString,
    runs: Vec<TextRun>,
    style: &TextStyle,
    align: Align,
) -> gpui::Div {
    if text.is_empty() {
        return div().w_full().h(style.size * style.line_height);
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
}

// ---------------------------------------------------------------------------
// Inline layout element for cells/blocks containing `Inline::Math`
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_inline_cached(
    flat: &Flat,
    style: &TextStyle,
    width: Pixels,
    formulas: &Formulas,
    footnotes: Option<(&FootnoteIndex, bool)>,
    fn_path: Option<&TextPath>,
    fn_owner: Option<usize>,
    fn_occ_offsets: &[(String, usize)],
    window: &mut Window,
) -> Rc<BlockLayout> {
    let dark = crate::theme::current().is_dark();
    let notes = ShownNotes::of_in(flat, footnotes, fn_path, fn_owner, fn_occ_offsets);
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
    notes.hash(&mut h);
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
                && e.notes == notes
                && e.flat == *flat)
                .then(|| Rc::clone(&e.lay))
        })
    }) {
        return hit;
    }

    let lay = Rc::new(layout_with_notes(flat, style, width, formulas, &notes, window));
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
                notes,
                lay: Rc::clone(&lay),
            },
        );
    });
    lay
}

#[derive(Clone)]
struct MathInlineElement {
    flat: Rc<Flat>,
    style: TextStyle,
    formulas: Formulas,
    footnotes: Option<(Arc<FootnoteIndex>, bool)>,
    fn_path: Option<TextPath>,
    fn_owner: Option<usize>,
    fn_occ_offsets: Vec<(String, usize)>,
    images: Option<(crate::images::ImageContext, TextPath)>,
    align: TextAlign,
    image_align: Option<ImageAlign>,
    hits: Vec<(Vec<HitSpan>, bool)>,
    ai_marks: Vec<crate::aimarks::Span>,
    mark_click: Option<RawMarkClick>,
    no_wrap: bool,
    drawn: Option<DrawnAt>,
    cell: Rc<RefCell<Option<Rc<BlockLayout>>>>,
}

impl MathInlineElement {
    fn new(flat: Rc<Flat>, style: TextStyle, formulas: Formulas, align: TextAlign) -> Self {
        Self {
            flat,
            style,
            formulas,
            footnotes: active_footnotes_pair(),
            fn_path: None,
            fn_owner: None,
            fn_occ_offsets: Vec::new(),
            images: None,
            align,
            image_align: None,
            hits: Vec::new(),
            ai_marks: Vec::new(),
            mark_click: None,
            no_wrap: false,
            drawn: None,
            cell: Rc::new(RefCell::new(None)),
        }
    }

    fn no_wrap(mut self, on: bool) -> Self {
        self.no_wrap = on;
        self
    }

    fn with_drawn(mut self, drawn: Option<DrawnAt>) -> Self {
        self.drawn = drawn;
        self
    }

    fn with_images(mut self, images: Option<(&crate::images::ImageContext, TextPath)>) -> Self {
        self.images = images.map(|(ctx, path)| (ctx.clone(), path));
        self
    }

    fn with_image_align(mut self, align: Option<ImageAlign>) -> Self {
        self.image_align = align;
        self
    }

    fn with_fn_occ(mut self, occ: (Option<TextPath>, Vec<(String, usize)>)) -> Self {
        self.fn_path = occ.0;
        self.fn_occ_offsets = occ.1;
        self
    }

    fn with_fn_owner(mut self, owner: Option<usize>) -> Self {
        self.fn_owner = owner;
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

    fn lay_out(&self, width: Pixels, window: &mut Window, cx: &App) -> Rc<BlockLayout> {
        let footnotes = self.footnotes.as_ref().map(|(index, links)| (&**index, *links));
        // The image path names the images' controls and their cell; footnotes keep theirs.
        if let Some((ctx, img_path)) = &self.images {
            return crate::textblock::layout_read_only_in(
                &self.flat,
                self.fn_path.as_ref(),
                self.fn_owner,
                &self.style,
                width,
                &self.formulas,
                Some(ctx),
                None,
                footnotes,
                &self.fn_occ_offsets,
                self.align,
                crate::textblock::effective_image_align(Some(img_path), self.align, self.image_align, true),
                window,
                cx,
            );
        }
        build_inline_cached(
            &self.flat, &self.style, width, &self.formulas, footnotes, self.fn_path.as_ref(), self.fn_owner, &self.fn_occ_offsets, window,
        )
    }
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
        let el = self.clone();
        let id = window.request_measured_layout(crate::textblock::text_element_style(self.no_wrap), move |known, available, window, cx| {
            let text = crate::textblock::measure_text(el.no_wrap, known, available, &el.cell, |width| el.lay_out(width, window, cx));
            size(text.width, text.height.max(el.style.size * el.style.line_height))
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
        let lay = crate::textblock::laid_text(self.no_wrap, bounds.size.width, &self.cell, |width| self.lay_out(width, window, cx));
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
        if let Some(drawn) = &self.drawn {
            drawn.record(DrawnText::laid(bounds, Rc::clone(lay), paint_align));
        }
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
                        cx,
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

pub(crate) fn align_to_text_align(align: Align) -> TextAlign {
    match align {
        Align::Center => TextAlign::Center,
        Align::Right => TextAlign::Right,
        Align::None | Align::Left => TextAlign::Left,
    }
}

// ---------------------------------------------------------------------------
// Code block rendering (matching Electron `code-blocks.css` with `code-wrap`)
// ---------------------------------------------------------------------------

pub(crate) use codetoolbar::render_code_card;

/// The code `text`, the text `number` of `inside`.
fn render_code(
    inside: &RawHost<'_>,
    number: usize,
    path: &TextPath,
    text: &marklore_core::rawview::HtmlTextSlot,
    style: &TextStyle,
) -> AnyElement {
    // The editor's card finds a text as the note's own code does.
    let shown = inside.parts.editor.as_ref();
    let read_text = (!shown.is_some_and(|shown| shown.selectable)).then(|| {
        let body = code_text(inside, number, Rc::clone(&text.flat), crate::codeedit::readonly_code_style(style));
        Box::new(move |wrap: bool| body.no_wrap(!wrap).into_any_element()) as codetoolbar::CodeText
    });
    codetoolbar::CodeCard {
        editor: shown.map(|shown| shown.editor.clone()),
        peek: inside.around.preview_peek(),
        path: shown.map_or_else(|| path.clone(), |shown| marklore_core::doc::Document::raw_html_path(&shown.raw_path, number)),
        editable: false,
        paint_rev: shown.map_or(0, |shown| shown.paint_rev),
        params: text.lang.clone().unwrap_or_default(),
        flat: Rc::clone(&text.flat),
        highlights: Rc::default(),
        style: style.clone(),
        read_text,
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
        .text_size(px(crate::shell_style::ui_scale().md.size))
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
mod drawn;
mod table;
use drawn::DrawnAt;
pub(crate) use drawn::{DrawnText, DrawnTexts};
use html::{HtmlBox, RawHost, render_html_blocks};
use table::{PreparedTable, TableTexts, cell_images, render_table};
pub use table::{TableBoxes, TableHits, TablePins};
pub(crate) use table::{CaretCells, FnOccMap, NoteTable, NoteVersion, note_raw_texts, note_table};
#[cfg(test)]
pub(crate) use table::table_work;
#[cfg(feature = "shot")]
pub use table::table_cell_center;

#[cfg(test)]
mod tests {
    use super::*;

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
            page_scale: 1.0,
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
        let (text, runs) = inlines_to_runs(&inlines, &style, None);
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
            let texts = rawview::raw_texts_cached(RawKind::Quote, &src);
            let texts: Vec<&str> = texts.in_order().map(|(_, t)| t.flat.text.as_str()).collect();
            assert!(texts.contains(&"a"), "{n}: {texts:?}");
            assert!(!texts.iter().any(|t| t.contains('|')), "{n}: {texts:?}");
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
    fn identical_inline_footnotes_get_distinct_offsets() {
        let mut tracker = HashMap::new();
        let path = TextPath::top(1);
        let f1 = Flat::from_inlines(&[Inline::Raw {
            source: "^[Same]".into(),
        }]);
        let f2 = Flat::from_inlines(&[Inline::Raw {
            source: "^[Same]".into(),
        }]);
        let occ1 = marklore_core::footnotes::fn_occ_for_flat(&f1, &path, &mut tracker);
        let occ2 = marklore_core::footnotes::fn_occ_for_flat(&f2, &path, &mut tracker);
        assert_eq!(occ1, (Some(path.clone()), vec![("^[Same]".to_string(), 0)]));
        assert_eq!(occ2, (Some(path), vec![("^[Same]".to_string(), 1)]));
        assert_ne!(occ1, occ2);
    }

    #[test]
    fn column_footnotes_beside_an_image_number_by_their_own_path() {
        use marklore_core::edit::Step;
        use marklore_core::footnotes::RefPlace;
        // Each column's paragraph keeps its own path; a wrong path (like an
        // image cell path) finds no footnote instead of borrowing column 0's.
        let doc = marklore_core::doc::Document::open(concat!(
            "<div class=\"columns\">\n<div class=\"column\">\n\nOne.^[same]\n\n</div>\n",
            "<div class=\"column\">\n\nTwo ![icon](icon.svg).^[same]\n\n</div>\n</div>\n",
        ));
        let idx = FootnoteIndex::build(&doc);
        let col0 = TextPath { block: 0, steps: vec![Step::Column(0, 0)], cell: None };
        let col1 = TextPath { block: 0, steps: vec![Step::Column(1, 0)], cell: None };
        let mut tracker = HashMap::new();
        let flat = |text: &str| Flat::from_inlines(&[
            Inline::Text { text: text.into(), marks: Marks::default() },
            Inline::Raw { source: "^[same]".into() },
        ]);
        let numbers: Vec<_> = [(col0, flat("One.")), (col1.clone(), flat("Two."))]
            .iter()
            .map(|(path, f)| {
                let (p, occ) = marklore_core::footnotes::fn_occ_for_flat(f, path, &mut tracker);
                idx.ref_at(&RefPlace::Body(p.unwrap()), "^[same]", occ[0].1).map(|r| r.num)
            })
            .collect();
        assert_eq!(numbers, [Some(1), Some(2)]);
        let image_path = TextPath { cell: Some((1, 0)), ..col1 };
        assert_eq!(idx.ref_at(&RefPlace::Body(image_path), "^[same]", 0), None);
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
            page_scale: 1.0,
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
