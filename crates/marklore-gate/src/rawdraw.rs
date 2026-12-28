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
    pub spans: &'a crate::aimarks::RawMarkMap,
    pub editor: gpui::Entity<crate::editor::Editor>,
    pub popup: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub rects: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pub pressed: Rc<RefCell<Option<String>>>,
    pub has_dialog: bool,
}

#[derive(Clone)]
pub(super) struct RawMarkClick {
    editor: gpui::Entity<crate::editor::Editor>,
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
        window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || ev.button != MouseButton::Left
                || ev.modifiers.shift
                || ev.modifiers.control
                || ev.modifiers.alt
                || ev.modifiers.platform
                || !click.editor.read(cx).takes_press_at(ev.position, window)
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
            || !click.editor.read(cx).takes_press_at(ev.position, window)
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
    let (note, pins, cells, code_box) = (parts.note.take(), parts.pins.take(), parts.cells.take(), parts.code.take());
    let view = note.as_ref().map_or_else(|| cached_view(kind, source), |note| Rc::clone(&note.view));
    let read_texts = || rawview::raw_texts_cached(kind, source);
    // A table or a code block of the note shows its own texts.
    match (&*view, code_box) {
        (PreparedView::Code { .. }, Some(code_box)) => return code_box(style),
        (PreparedView::Table(table), _) if parts.table_hits.is_some() || cells.is_some() => {
            // Where its rows and columns are laid out is kept for the context menu (`TableHits`).
            let record = parts.table_hits.map(|sink| (sink.clone(), path.clone()));
            let order = note.as_ref().and_then(|note| note.sorted.as_ref()).map(|sorted| Rc::clone(&sorted.order));
            let numbered = cells.is_none() && (parts.hits.is_some() || parts.marks.is_some());
            return render_table(
                max_width, table, path, style, host.formulas(), parts.hits, parts.marks.as_ref(),
                numbered.then(|| (read_texts(), path.clone())), record, cells, order,
                cell_images(table, parts.images.as_deref()).as_ref(), pins, wrap,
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
    let text = inside.text_at(path).map(|(number, _)| number);
    match (&*view, text) {
        (PreparedView::Code { lang, code }, Some(number)) => {
            let mono = crate::codeedit::readonly_code_style(style);
            let body = inside.selectable(number, &mono, TextAlign::Left).map(|text| text.as_code(Rc::default()).into_any_element());
            render_code(path, lang.as_deref(), code, body, style, inside.formulas(), inside.hits(number), inside.marks(number))
        }
        // No form of its own, or nested too deep.
        (_, Some(number)) => render_source(inside, number, source, style),
        (PreparedView::Table(table), None) => render_table(
            max_width, table, path, style, inside.formulas(), inside.parts.hits, inside.parts.marks.as_ref(),
            Some((Rc::clone(&inside.texts), inside.raw_path.clone())), None, inside.cells(path), None,
            cell_images(table, inside.parts.images.as_deref()).as_ref(), None, wrap,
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
        (PreparedView::Code { .. } | PreparedView::Fallback, None) => div().into_any_element(),
    }
}

/// A raw block as its source, the text `number` of the raw block it is in.
fn render_source(inside: &RawHost<'_>, number: usize, source: &str, style: &TextStyle) -> AnyElement {
    let n = f32::from(style.size);
    let mut mono_style = style.clone();
    mono_style.font = style.mono.clone();
    mono_style.size = style.size * 0.85;
    mono_style.color = style.muted;
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .font(mono_style.font.clone())
        .text_size(mono_style.size)
        .text_color(mono_style.color)
        .bg(style.code_bg)
        .px(px(0.5 * n))
        .py(px(0.25 * n));
    if let Some(text) = inside.selectable(number, &mono_style, TextAlign::Left) {
        return col.child(text.as_code(Rc::default())).into_any_element();
    }
    let hits = inside.hits(number);
    let slot_m = inside.marks(number);
    let mut offset = 0usize;
    for raw_line in source.split_inclusive('\n') {
        let line = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line_start = offset;
        let line_end = line_start + line.len();
        offset += raw_line.len();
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
                    inside.formulas().clone(),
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
                color: mono_style.color,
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
#[allow(clippy::too_many_arguments)]
fn push_inlines_to_runs(
    inlines: &[Inline],
    html_stack: &[marklore_core::HtmlMark],
    style: &TextStyle,
    cfg: &crate::settings::Settings,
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
                push_inlines_to_runs(children, &next, style, cfg, dark, thick, text, runs);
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
            Inline::Raw { source } if is_anchor(source) || source.eq_ignore_ascii_case("</a>") => {}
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

pub(crate) fn inlines_to_runs(inlines: &[Inline], style: &TextStyle) -> (SharedString, Vec<TextRun>) {
    let cfg = crate::settings::current();
    let mut text = String::new();
    let mut runs: Vec<TextRun> = Vec::new();
    let dark = crate::theme::current().is_dark();
    push_inlines_to_runs(inlines, &[], style, &cfg, dark, stroke_thickness(style), &mut text, &mut runs);
    let text = SharedString::from(text);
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
    let notes = ShownNotes::of(flat, footnotes, fn_path, fn_occ_offsets);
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
    fn_occ_offsets: Vec<(String, usize)>,
    images: Option<(crate::images::ImageContext, TextPath)>,
    align: TextAlign,
    image_align: Option<ImageAlign>,
    hits: Vec<(Vec<HitSpan>, bool)>,
    ai_marks: Vec<crate::aimarks::Span>,
    mark_click: Option<RawMarkClick>,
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
            fn_occ_offsets: Vec::new(),
            images: None,
            align,
            image_align: None,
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

    fn with_image_align(mut self, align: Option<ImageAlign>) -> Self {
        self.image_align = align;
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

    fn lay_out(&self, width: Pixels, window: &mut Window, cx: &App) -> Rc<BlockLayout> {
        let footnotes = self.footnotes.as_ref().map(|(index, links)| (&**index, *links));
        // The image path names the images' controls and their cell; footnotes keep theirs.
        if let Some((ctx, img_path)) = &self.images {
            return crate::textblock::layout_read_only_at(
                &self.flat,
                self.fn_path.as_ref(),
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
            &self.flat, &self.style, width, &self.formulas, footnotes, self.fn_path.as_ref(), &self.fn_occ_offsets, window,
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
        let id = window.request_measured_layout(crate::textblock::text_element_style(false), move |known, available, window, cx| {
            let text = crate::textblock::measure_text(false, known, available, &el.cell, |width| el.lay_out(width, window, cx));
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
        let lay = crate::textblock::laid_text(false, bounds.size.width, &self.cell, |width| self.lay_out(width, window, cx));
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

/// `selectable` is the code where a selection takes it.
#[allow(clippy::too_many_arguments)]
fn render_code(
    path: &TextPath,
    lang: Option<&str>,
    code: &SharedString,
    selectable: Option<AnyElement>,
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
    let allow_unwrapped = marks.is_none() && selectable.is_none();
    let code_body = if let Some(text) = selectable {
        div().child(text)
    } else if code.is_empty() {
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
    codetoolbar::CodeCard {
        editor: None,
        path: path.clone(),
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
mod table;
use html::{HtmlBox, RawHost, render_html_blocks};
use table::{PreparedTable, cell_images, render_table};
pub use table::{TableBoxes, TableHits, TablePins};
pub(crate) use table::{CaretCells, FnOccMap, NoteTable, NoteVersion, note_table};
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
                let (p, occ) = marklore_core::footnotes::fn_occ_for_flat(f, &path, &mut tracker);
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
