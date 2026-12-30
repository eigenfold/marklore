//! Drawing the restricted HTML subset of a raw block (`rawview::HtmlBlock`):
//! flows of text and images, aligned groups; and the host of the note's own
//! blocks read from a raw block, which `blockdraw.rs` draws as it does outside.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::Entity;
use marklore_core::details::Fold;
use marklore_core::doc::Document;
use marklore_core::edit::Step;
use marklore_core::images::ImageAlign;
use marklore_core::rawview::{HtmlTextSlot, RawTexts, WrapAlign, block_wrapper_aligns};

use super::*;
use crate::blockdraw::{BlockHost, DETAILS_INSET, DetailsFrame, DrawCtx, RawParts, details_frame, draw_block, nested_width};
use crate::tablecell::CellBox;
use crate::textblock::TextBlock;

pub(super) fn table_cell_align(row: usize, col_align: Align, wrap: WrapAlign) -> Align {
    if row > 0 && col_align == Align::None { wrap.text } else { col_align }
}

pub(super) fn aligned_table_box(frame: AnyElement, wrap: WrapAlign) -> AnyElement {
    let d = div().w_full().flex();
    let d = match wrap.block {
        Align::Center => d.justify_center(),
        Align::Right => d.justify_end(),
        Align::None | Align::Left => d,
    };
    d.child(frame).into_any_element()
}

/// What the editor adds to every raw block that shows texts: its folds and its
/// code open and close, its HTML texts optionally take a selection, and each
/// text says where it is drawn.
#[derive(Clone)]
pub(crate) struct RawEditor {
    pub(crate) editor: Entity<crate::editor::Editor>,
    pub(crate) raw_path: TextPath,
    pub(crate) paint_rev: u64,
    /// Whether this raw block's slots take a caret/selection (HTML blocks with text slots).
    pub(crate) selectable: bool,
    /// The folds around the caret.
    pub(crate) active: Rc<Vec<usize>>,
    pub(crate) fold_hits: Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>,
    pub(crate) drawn: DrawnTexts,
}

impl RawEditor {
    /// The text `number` of `texts`; `None` when not selectable or for a line of images.
    pub(crate) fn text(&self, texts: &RawTexts, number: usize, style: &TextStyle, align: TextAlign) -> Option<TextBlock> {
        if !self.selectable {
            return None;
        }
        let slot = texts.slots.get(number)?;
        let path = Document::raw_html_path(&self.raw_path, number);
        let text = TextBlock::new(self.editor.clone(), path, style.clone()).with_flat(Rc::clone(&slot.flat));
        Some(text.with_fn_occ(slot.notes_in(&self.raw_path)).aligned(align))
    }
}

/// The view of the blocks read from the raw block at `raw_path`: `around` with
/// the block's own texts, their hits and marks, and what its folds do.
pub(crate) struct RawHost<'a> {
    pub(super) around: &'a dyn BlockHost,
    pub(super) raw_path: &'a TextPath,
    pub(super) parts: &'a RawParts<'a>,
    pub(super) texts: Rc<RawTexts>,
}

impl RawHost<'_> {
    pub(super) fn text_at(&self, path: &TextPath) -> Option<(usize, &HtmlTextSlot)> {
        self.texts.at(self.raw_path, path)
    }

    pub(super) fn hits(&self, number: usize) -> Option<&[(Vec<HitSpan>, bool)]> {
        self.parts.hits.and_then(|hits| hits.get(&number)).map(Vec::as_slice)
    }

    pub(super) fn marks(&self, number: usize) -> Option<(&[crate::aimarks::Span], RawMarkClick)> {
        slot_marks(self.parts.marks.as_ref(), number)
    }

    /// Where the text `number` says it is drawn; one that takes a selection
    /// says so itself (`Editor::painted`).
    pub(super) fn drawn(&self, number: usize) -> Option<DrawnAt> {
        let texts = self.parts.editor.as_ref()?.drawn.clone();
        Some(DrawnAt { texts, path: Document::raw_html_path(self.raw_path, number) })
    }

    pub(super) fn selectable(&self, number: usize, style: &TextStyle, align: TextAlign) -> Option<TextBlock> {
        self.parts.editor.as_ref()?.text(&self.texts, number, style, align)
    }

    /// Draws the cells of the table at `path` where they take a selection.
    pub(super) fn cells(&self, path: &TextPath) -> Option<CellBox> {
        let editor = self.parts.editor.as_ref().filter(|e| e.selectable)?.clone();
        let (texts, table) = (Rc::clone(&self.texts), path.clone());
        Some(Box::new(move |row, col, style, align, _| {
            let cell = TextPath { cell: Some((row, col)), ..table.clone() };
            let text = texts.at(&editor.raw_path, &cell).and_then(|(number, _)| editor.text(&texts, number, style, align));
            text.map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
        }))
    }

    /// The fold at `path`, which the source opens or not.
    fn fold<'s>(&self, path: &TextPath, open: bool, style: &'s TextStyle) -> DetailsFrame<'s> {
        let number = self.texts.fold_at(self.raw_path, path);
        let folds = self.parts.editor.as_ref().zip(number);
        DetailsFrame {
            key: format!("fold:{}", self.math_id(path)),
            style,
            folded: number.map_or(!open, |number| !self.doc().html_details_is_open(self.raw_path, number, open)),
            active: folds.is_some_and(|(folds, number)| folds.active.contains(&number)),
            on_toggle: folds.map(|(folds, number)| {
                let folds = folds.clone();
                let toggle: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
                    folds.editor.update(cx, |e, cx| {
                        if !e.preview_hit_is_stale(folds.paint_rev) {
                            e.toggle_html_details(&folds.raw_path, number, open, cx);
                        }
                    });
                });
                toggle
            }),
            marker_hits: folds.and_then(|(folds, _)| {
                let mut summary = path.clone();
                summary.steps.push(Step::Details(0));
                let (text, _) = self.text_at(&summary)?;
                Some((folds.fold_hits.clone(), Document::raw_html_path(self.raw_path, text)))
            }),
            motion: None,
            on_rows: None,
        }
    }

    /// The flow of inline HTML whose text is at `path`.
    fn flow(&self, flow: &[HtmlInline], path: &TextPath, bx: HtmlBox, ctx: DrawCtx<'_>) -> AnyElement {
        let align = align_to_text_align(ctx.wrap.text);
        if !html_flow_is_special(flow) {
            return self.text(path, ctx.style.clone(), align, None);
        }
        let Some((number, text)) = self.text_at(path) else { return div().into_any_element() };
        match self.selectable(number, ctx.style, align) {
            Some(text) => div().w_full().py(px(f32::from(ctx.style.size) * 0.1)).child(text).into_any_element(),
            None => {
                let images = self.parts.images.as_deref();
                render_html_flow(
                    flow, &text.flat, ctx.wrap.text, bx, ctx.style, images, self.hits(number), self.marks(number), number,
                    self.drawn(number),
                )
            }
        }
    }
}

impl BlockHost for RawHost<'_> {
    fn doc(&self) -> &Document {
        self.around.doc()
    }
    fn formulas(&self) -> &Formulas {
        self.around.formulas()
    }
    fn footnotes(&self) -> Option<&Arc<FootnoteIndex>> {
        self.around.footnotes()
    }
    fn raw_texts(&self, path: &TextPath, kind: RawKind, source: &str) -> Rc<marklore_core::rawview::RawTexts> {
        self.around.raw_texts(path, kind, source)
    }
    fn is_read(&self) -> bool {
        self.around.is_read()
    }
    fn hide_footnote_defs(&self) -> bool {
        self.around.hide_footnote_defs()
    }
    fn footnote_owner(&self) -> Option<usize> {
        self.around.footnote_owner()
    }

    fn text(&self, path: &TextPath, style: TextStyle, align: TextAlign, image_align: Option<ImageAlign>) -> AnyElement {
        let Some((number, text)) = self.text_at(path) else { return div().into_any_element() };
        if let Some(block) = self.selectable(number, &style, align) {
            return block.with_image_align(image_align).into_any_element();
        }
        let images = self.parts.images.as_deref().filter(|_| crate::textblock::has_image_atom(&text.flat));
        // Only a line of images of the note itself is arranged by dragging.
        let images = images.map(|images| ImageContext { layout: None, ..images.clone() });
        let mut el = MathInlineElement::new(Rc::clone(&text.flat), style, self.formulas().clone(), align)
            .with_images(images.as_ref().map(|images| (images, path.clone())))
            .with_image_align(image_align)
            .with_fn_occ(text.notes_in(self.raw_path))
            .with_fn_owner(self.footnote_owner())
            .with_drawn(self.drawn(number))
            .with_hits(self.hits(number).unwrap_or(&[]).to_vec());
        if let Some((spans, click)) = self.marks(number) {
            el = el.with_ai_marks(spans.to_vec(), click);
        }
        el.into_any_element()
    }

    fn details<'a>(&self, path: &TextPath, fold: &Fold, style: &'a TextStyle) -> DetailsFrame<'a> {
        self.fold(path, fold.open, style)
    }

    fn code_look(
        &self,
        path: &TextPath,
        block: &marklore_core::codeblock::CodeBlock,
        _id: Option<marklore_core::BlockId>,
        style: &TextStyle,
    ) -> crate::rawdraw::codetoolbar::CodeLook {
        let raw_path = self
            .text_at(path)
            .map_or_else(|| path.clone(), |(number, _)| Document::raw_html_path(self.raw_path, number));
        self.around.raw_code_look(&raw_path, block, style)
    }

    fn details_folded(&self, path: &TextPath, default_folded: bool) -> bool {
        self.texts
            .fold_at(self.raw_path, path)
            .map_or(default_folded, |number| !self.doc().html_details_is_open(self.raw_path, number, !default_folded))
    }

    fn preview_peek(&self) -> Option<gpui::WeakEntity<crate::linkpreview::NotePeek>> {
        self.around.preview_peek()
    }

    fn math_id(&self, path: &TextPath) -> String {
        self.around.math_id(path)
    }

    fn frontmatter(&self, path: &TextPath, source: &str, style: &TextStyle, _window: &Window) -> AnyElement {
        let view = if let Some((hits, doc_rev)) = self.parts.table_hits.zip(self.parts.doc_rev) {
            let tag = kind_tag(RawKind::FrontMatter) | if marklore_core::read::cjk_emphasis() { 0x80 } else { 0 };
            let ref_hash = active_ref_defs_hash();
            table::note_raw_view(hits, path, (doc_rev, tag, ref_hash), || cached_view(RawKind::FrontMatter, source))
        } else {
            cached_view(RawKind::FrontMatter, source)
        };
        match &*view {
            PreparedView::FrontMatter(keys) => render_frontmatter(*keys, style),
            _ => div().into_any_element(),
        }
    }

    fn diagram(
        &self,
        _path: &TextPath,
        _kind: RawKind,
        _source: &str,
        _ctx: DrawCtx<'_>,
        _window: &mut Window,
    ) -> Result<AnyElement, Option<String>> {
        Err(None)
    }

    /// Of the parts of the block around it a block inside has a place of its
    /// own for one: where a table's rows are.
    fn raw_parts(&self, _path: &TextPath, _kind: RawKind, _style: &TextStyle) -> RawParts<'_> {
        RawParts { table_hits: self.parts.table_hits, doc_rev: self.parts.doc_rev, ..RawParts::default() }
    }

    fn table_pins(&self, path: &TextPath) -> TablePins {
        self.around.table_pins(path)
    }

    fn within_raw(&self) -> Option<&RawHost<'_>> {
        Some(self)
    }
}

/// Where restricted HTML is drawn: the width it has (what an image's
/// percentage is of) and whether lines of images keep their own space above
/// and below (not when the block is only such lines: `sections.rs` gives it).
#[derive(Clone, Copy)]
pub(super) struct HtmlBox {
    pub(super) room: Pixels,
    pub(super) margins: bool,
}

/// The restricted HTML whose blocks are the steps below `path`.
pub(super) fn render_html_blocks(
    inside: &RawHost<'_>,
    blocks: &[HtmlBlock],
    path: &TextPath,
    bx: HtmlBox,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    if blocks.len() == 1 && matches!(blocks[0], HtmlBlock::CommentOnly) {
        return div().w_full().h(px(4.0)).into_any_element();
    }

    let mut col = div().w_full().flex().flex_col().gap(px(f32::from(ctx.style.size) * 0.45));
    for (i, block) in blocks.iter().enumerate() {
        let mut here = path.clone();
        here.steps.push(Step::Quote(i));
        col = match block {
            HtmlBlock::CommentOnly => col.child(div().w_full().h(px(4.0))),
            HtmlBlock::Flow(flow) => col.child(inside.flow(flow, &here, bx, ctx)),
            HtmlBlock::Aligned { align, blocks } => {
                let wrap = WrapAlign { text: *align, block: *align };
                col.child(render_html_blocks(inside, blocks, &here, bx, DrawCtx { wrap, ..ctx }, window))
            }
            HtmlBlock::Details { open, summary, summary_inlines, body } => {
                let bx = HtmlBox { room: nested_width(bx.room, px(DETAILS_INSET)), margins: true };
                let ctx = DrawCtx { max_width: bx.room, ..ctx };
                let frame = inside.fold(&here, *open, ctx.style);
                let mut at = here.clone();
                at.steps.push(Step::Details(0));
                let summary = if summary_inlines.is_some() {
                    inside.text(&at, ctx.style.clone(), align_to_text_align(ctx.wrap.text), None)
                } else {
                    inside.flow(summary, &at, bx, ctx)
                };
                col.child(details_frame(frame, Some(summary), |_| {
                    if body.is_empty() {
                        return Vec::new();
                    }
                    here.steps.push(Step::Details(1));
                    vec![render_html_blocks(inside, body, &here, bx, ctx, window)]
                }))
            }
            HtmlBlock::Blocks(inner) => {
                let wraps = block_wrapper_aligns(inner, ctx.wrap);
                col.children(inner.iter().zip(wraps).enumerate().filter_map(|(j, (block, wrap))| {
                    let mut child_path = here.clone();
                    child_path.steps.push(Step::Quote(j));
                    if crate::blockdraw::is_hidden_footnote_def(inside, block, &child_path) {
                        return None;
                    }
                    let ctx = DrawCtx { max_width: bx.room, wrap, ..ctx };
                    Some(draw_block(inside, block, &child_path, ctx, window))
                }))
            }
        };
    }
    col.into_any_element()
}

fn push_span_cuts(cuts: &mut Vec<usize>, piece: &str, base: usize, range: &Range<usize>) {
    let end = base + piece.len();
    for pos in [range.start, range.end] {
        if pos > base && pos < end && piece.is_char_boundary(pos - base) {
            cuts.push(pos);
        }
    }
}

fn split_piece_by_hits_and_marks<'a>(
    piece: &'a str,
    start: usize,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<&[crate::aimarks::Span]>,
) -> Vec<(&'a str, Option<Hsla>, Option<(String, bool)>)> {
    let hit_parts = split_piece_by_hits(piece, start, hits);
    let Some(marks) = marks.filter(|m| !m.is_empty()) else {
        return hit_parts.into_iter().map(|(s, bg)| (s, bg, None)).collect();
    };
    let mut out = Vec::new();
    let mut cursor = start;
    for (part, bg) in hit_parts {
        let p_end = cursor + part.len();
        let mut cuts = vec![cursor, p_end];
        for m in marks {
            if m.range.start < p_end && cursor < m.range.end {
                push_span_cuts(&mut cuts, part, cursor, &m.range);
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            let mark = marks
                .iter()
                .find(|m| m.range.start < b && a < m.range.end)
                .map(|m| (m.id.clone(), m.taken));
            out.push((&part[a - cursor..b - cursor], bg, mark));
        }
        cursor = p_end;
    }
    out
}

fn split_piece_by_hits<'a>(
    piece: &'a str,
    start: usize,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
) -> Vec<(&'a str, Option<Hsla>)> {
    let Some(hits) = hits.filter(|h| !h.is_empty()) else {
        return vec![(piece, None)];
    };
    let end = start + piece.len();
    let mut cuts = vec![start, end];
    let mut intervals = Vec::new();
    for (spans, cur) in hits {
        for s in spans {
            if let HitSpan::Flat(r) = s {
                if r.start < end && start < r.end {
                    push_span_cuts(&mut cuts, piece, start, r);
                    intervals.push((r.clone(), *cur));
                }
            }
        }
    }
    if intervals.is_empty() {
        return vec![(piece, None)];
    }
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter(|w| w[0] < w[1])
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let mut has_match = false;
            let mut has_cur = false;
            for (iv, cur) in &intervals {
                if iv.start < b && a < iv.end {
                    has_match = true;
                    if *cur {
                        has_cur = true;
                        break;
                    }
                }
            }
            let bg = if has_cur {
                Some(current_match_bg())
            } else if has_match {
                Some(match_bg())
            } else {
                None
            };
            (&piece[a - start..b - start], bg)
        })
        .collect()
}

/// What a hit in the caption of the image at `at` of its text puts behind the caption.
fn caption_wash(hits: Option<&[(Vec<HitSpan>, bool)]>, at: usize) -> Option<Hsla> {
    let in_caption = |spans: &[HitSpan]| spans.iter().any(|s| matches!(s, HitSpan::Atom { flat_at, .. } if *flat_at == at));
    let mut hits = hits.unwrap_or(&[]).iter().filter(|(spans, _)| in_caption(spans)).map(|(_, current)| *current).peekable();
    hits.peek()?;
    Some(if hits.any(|current| current) { current_match_bg() } else { match_bg() })
}

/// `row`, whose children are the parts `parts` of a text, says for the text
/// where it is drawn.
pub(super) fn drawn_in_children(row: gpui::Div, drawn: Option<DrawnAt>, parts: Vec<Range<usize>>) -> gpui::Div {
    let Some(drawn) = drawn else { return row };
    row.on_children_prepainted(move |boxes, _, _| {
        if let Some(text) = DrawnText::pieces(parts.iter().cloned().zip(boxes)) {
            drawn.record(text);
        }
    })
}

/// The flow whose text is `flat`, the text `flow_ix` of its raw block.
#[allow(clippy::too_many_arguments)]
fn render_html_flow(
    flow: &[HtmlInline],
    flat: &Flat,
    align: Align,
    bx: HtmlBox,
    style: &TextStyle,
    images: Option<&ImageContext>,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    flow_ix: usize,
    drawn: Option<DrawnAt>,
) -> AnyElement {
    // Pure-image HTML line: single block image or side-by-side `.image-row`.
    if rawview::html_flow_is_pure_images(flow) {
        let imgs = flow.iter().filter_map(|node| match node {
            HtmlInline::Img { src, alt, title, width } => Some((src, alt.as_str(), title.as_deref(), *width)),
            _ => None,
        });
        let places: Vec<usize> = flat.objects().map(|(at, _)| at).collect();
        let only_imgs: Vec<_> = imgs
            .zip(&places)
            .map(|((src, alt, title, width), &at)| (src, alt, title, width, caption_wash(hits, at)))
            .collect();
        let parts = places.iter().map(|&at| at..at + ATOM.len_utf8()).collect();
        let for_image = |index| images.filter(|ctx| index != 0 && ctx.layout.is_some()).map(|ctx| {
            let mut ctx = ctx.clone();
            if let Some(layout) = ctx.layout.as_mut() {
                layout.index = index;
            }
            ctx
        });
        if only_imgs.len() > 1 && only_imgs.iter().all(|(_, _, _, w, _)| w.is_some()) {
            // `.image-row`: `gap: 12px 1.9%`; each image the whole width
            // when the row is 420px or narrower.
            let room = f32::from(bx.room);
            let stacked = room <= crate::images::ROW_STACK_MAX_W;
            let row = div()
                .w_full()
                .when(bx.margins, |d| d.my(px(crate::images::IMG_GAP_Y)))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap_x(px(if stacked { 0.0 } else { room * crate::images::ROW_GAP_X_RATIO }))
                .gap_y(px(crate::images::ROW_GAP_Y));
            let mut row = match align {
                Align::Left => row.justify_start(),
                Align::Right => row.justify_end(),
                Align::Center | Align::None => row.justify_center(),
            };
            let preview = images.and_then(|ctx| ctx.hits.as_ref()?.row_preview(&ctx.layout.as_ref()?.line));
            for (index, (src, alt, title, width, wash)) in only_imgs.into_iter().enumerate() {
                let width = if stacked { Some(marklore_core::images::ImageWidth::Percent(100.0)) } else { width };
                let width = preview.and_then(|(left, pair)| pair.get(index.checked_sub(left)?).copied())
                    .map(marklore_core::images::ImageWidth::Percent).or(width);
                row = row.child(crate::images::render_html_image(
                    src, alt, title, wash, width, align, true, room, false, style, for_image(index).as_ref().or(images), (flow_ix, index),
                ));
            }
            return drawn_in_children(row, drawn, parts).into_any_element();
        }
        let mut col = div().w_full().flex().flex_col();
        for (index, (src, alt, title, width, wash)) in only_imgs.into_iter().enumerate() {
            col = col.child(crate::images::render_html_image(
                src, alt, title, wash, width, align, false, f32::from(bx.room), bx.margins, style, for_image(index).as_ref().or(images), (flow_ix, index),
            ));
        }
        return drawn_in_children(col, drawn, parts).into_any_element();
    }

    let sz = f32::from(style.size);
    let wrap = div()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .py(px(sz * 0.1));
    let mut wrap = match align {
        Align::Center => wrap.justify_center(),
        Align::Right => wrap.justify_end(),
        Align::None | Align::Left => wrap,
    };

    let mut cur_cluster: Vec<AnyElement> = Vec::new();
    // Which part of the text each child of `wrap` shows.
    let mut parts: Vec<Range<usize>> = Vec::new();
    let flush_cluster = |wrap: gpui::Div, cluster: &mut Vec<AnyElement>, parts: &mut Vec<Range<usize>>, end: usize| -> gpui::Div {
        if cluster.is_empty() {
            return wrap;
        }
        let start = parts.last().map_or(0, |part| part.end);
        parts.push(start..end);
        let mut row = div().flex().flex_row().items_baseline();
        for el in cluster.drain(..) {
            row = row.child(el);
        }
        wrap.child(row)
    };

    let cfg = crate::settings::current();
    let mark_spans = marks.as_ref().map(|(s, _)| *s);
    let mark_click = marks.as_ref().map(|(_, c)| c);
    let mut cursor = 0usize;
    for node in flow {
        match node {
            HtmlInline::Break => {
                wrap = flush_cluster(wrap, &mut cur_cluster, &mut parts, cursor);
                parts.push(cursor..cursor + ATOM.len_utf8());
                cursor += ATOM.len_utf8();
                wrap = wrap.child(div().w_full().h(px(0.0)));
            }
            HtmlInline::Img {
                src, alt, width, ..
            } => {
                wrap = flush_cluster(wrap, &mut cur_cluster, &mut parts, cursor);
                parts.push(cursor..cursor + ATOM.len_utf8());
                cursor += ATOM.len_utf8();
                wrap = wrap.child(crate::images::render_html_image(
                    src, alt, None, None, *width, align, false, f32::from(bx.room), true, style, images, (flow_ix, cursor),
                ));
            }
            HtmlInline::Text {
                text,
                marks,
                sub,
                sup,
            } => {
                let mut rest = text.as_str();
                while !rest.is_empty() {
                    if let Some(sp) = rest.find(' ') {
                        let (piece, tail) = rest.split_at(sp + 1);
                        let p_start = cursor;
                        cursor += piece.len();
                        if !(piece == " " && cur_cluster.is_empty()) {
                            for (frag, bg, m) in split_piece_by_hits_and_marks(piece, p_start, hits, mark_spans) {
                                let m = m.and_then(|(id, taken)| mark_click.map(|c| (id, taken, c.clone())));
                                cur_cluster.push(render_html_span(frag, *marks, *sub, *sup, bg, m, style, &cfg, sz));
                            }
                            wrap = flush_cluster(wrap, &mut cur_cluster, &mut parts, cursor);
                        }
                        rest = tail;
                    } else {
                        let p_start = cursor;
                        cursor += rest.len();
                        for (frag, bg, m) in split_piece_by_hits_and_marks(rest, p_start, hits, mark_spans) {
                            let m = m.and_then(|(id, taken)| mark_click.map(|c| (id, taken, c.clone())));
                            cur_cluster.push(render_html_span(frag, *marks, *sub, *sup, bg, m, style, &cfg, sz));
                        }
                        break;
                    }
                }
            }
        }
    }
    wrap = flush_cluster(wrap, &mut cur_cluster, &mut parts, cursor);
    drawn_in_children(wrap, drawn, parts).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_span(
    text: &str,
    marks: Marks,
    sub: bool,
    sup: bool,
    bg: Option<Hsla>,
    ai_mark: Option<(String, bool, RawMarkClick)>,
    style: &TextStyle,
    cfg: &crate::settings::Settings,
    sz: f32,
) -> AnyElement {
    let mut font = style.font.clone();
    let weight = if marks.strong {
        if cfg.typeface.is_serif_pairing() {
            crate::textblock::apply_strong_font(&mut font, style.dpr, &cfg);
            font.weight
        } else {
            FontWeight::BOLD
        }
    } else {
        font.weight
    };
    let mut el = div()
        .font(font)
        .text_color(style.color)
        .text_size(if sub || sup { style.size * 0.72 } else { style.size })
        .font_weight(weight);
    if marks.em {
        el = el.italic();
    }
    let wash = bg.or_else(|| {
        ai_mark
            .as_ref()
            .filter(|(_, taken, _)| !*taken)
            .map(|_| crate::textblock::ai_mark_ink().opacity(0.12))
    });
    if let Some(bg) = wash {
        el = el.bg(bg);
    }
    if sub {
        el = el.relative().top(px(sz * 0.24));
    } else if sup {
        // Raise superscript cleanly above midline (matching browser `vertical-align: super`).
        el = el.relative().top(px(-sz * 0.45));
    }
    if let Some((id, taken, click)) = ai_mark {
        el = el.relative().child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    if bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
                        return;
                    }
                    let ink = crate::textblock::ai_mark_ink();
                    let y = (bounds.bottom() - px(2.0)).max(bounds.top());
                    let left = bounds.left();
                    let right = bounds.right();
                    if taken {
                        let mut x = left;
                        while x < right {
                            window.paint_quad(fill(
                                Bounds::new(point(x, y), size(px(2.0).min(right - x), px(2.0))),
                                ink.opacity(0.70),
                            ));
                            x += px(4.0);
                        }
                    } else {
                        window.paint_quad(fill(
                            Bounds::new(point(left, y), size(right - left, px(2.0))),
                            ink.opacity(0.75),
                        ));
                    }
                    let hits = vec![(bounds, id.clone())];
                    record_raw_mark_rects(&click.rects, &hits);
                    if !click.has_dialog {
                        register_raw_mark_clicks(hits, click.clone(), |_| false, window, cx);
                    }
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    el.child(text.to_string()).into_any_element()
}

#[cfg(all(test, feature = "shot"))]
#[path = "html_tests.rs"]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hit_in_the_caption_of_an_image_is_washed_behind_that_caption_alone() {
        let atom = |flat_at| vec![HitSpan::Atom { flat_at, sub: 0..2 }];
        let hits = vec![(atom(0), false), (atom(4), false), (atom(4), true), (vec![HitSpan::Flat(3..4)], true)];
        assert_eq!(caption_wash(Some(&hits), 0), Some(match_bg()));
        assert_eq!(caption_wash(Some(&hits), 4), Some(current_match_bg()));
        assert_eq!(caption_wash(Some(&hits), 3), None);
        assert_eq!(caption_wash(None, 0), None);
    }

    #[test]
    fn split_piece_ignores_mid_char_cjk_cuts() {
        let piece = "中文测试";
        let hits = vec![(vec![HitSpan::Flat(11..14)], false)];
        let hit_parts = split_piece_by_hits(piece, 10, Some(&hits));
        assert_eq!(hit_parts.len(), 1);
        assert_eq!(hit_parts[0].0, piece);

        let marks = vec![crate::aimarks::Span {
            range: 12..15,
            id: "m1".to_string(),
            taken: false,
        }];
        let both = split_piece_by_hits_and_marks(piece, 10, Some(&hits), Some(&marks));
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].0, piece);

        let valid_hits = vec![(vec![HitSpan::Flat(13..19)], true)];
        let valid_marks = vec![crate::aimarks::Span {
            range: 10..16,
            id: "m2".to_string(),
            taken: true,
        }];
        let split = split_piece_by_hits_and_marks(piece, 10, Some(&valid_hits), Some(&valid_marks));
        assert_eq!(split.iter().map(|(s, _, _)| *s).collect::<String>(), piece);
    }
}
