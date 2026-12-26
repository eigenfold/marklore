//! Drawing the restricted HTML subset of a raw block (`rawview::HtmlBlock`):
//! flows of text and images, aligned groups, details cards.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::Entity;
use marklore_core::doc::Document;
use marklore_core::rawview::{HtmlSlotKind, HtmlTextSlot, WrapAlign, html_flow_is_pure_images};

use super::*;
use crate::textblock::TextBlock;

thread_local! {
    static WRAP_ALIGN: Cell<WrapAlign> = const { Cell::new(WrapAlign { text: Align::None, block: Align::None }) };
}

pub(crate) fn wrap_align() -> WrapAlign {
    WRAP_ALIGN.with(Cell::get)
}

pub(crate) fn with_wrap_align<R>(align: WrapAlign, f: impl FnOnce() -> R) -> R {
    struct Guard(WrapAlign);
    impl Drop for Guard {
        fn drop(&mut self) {
            WRAP_ALIGN.with(|w| w.set(self.0));
        }
    }
    let prev = WRAP_ALIGN.with(|w| w.replace(align));
    let _g = Guard(prev);
    f()
}

pub(crate) fn wrap_text_align() -> TextAlign {
    align_to_text_align(wrap_align().text)
}

pub(super) fn table_cell_align(row: usize, col_align: Align) -> Align {
    if row > 0 && col_align == Align::None { wrap_align().text } else { col_align }
}

pub(super) fn aligned_table_box(frame: AnyElement) -> AnyElement {
    let d = div().w_full().flex();
    let d = match wrap_align().block {
        Align::Center => d.justify_center(),
        Align::Right => d.justify_end(),
        Align::None | Align::Left => d,
    };
    d.child(frame).into_any_element()
}

/// Editor context passed into HTML raw rendering so text runs use selectable `TextBlock`s.
#[derive(Clone)]
pub(crate) struct HtmlSelectCtx {
    pub(crate) editor: Entity<crate::editor::Editor>,
    pub(crate) raw_path: TextPath,
    pub(crate) paint_rev: u64,
    pub(crate) slots: Arc<Vec<HtmlTextSlot>>,
    pub(crate) open_overrides: Rc<HashMap<usize, bool>>,
    pub(crate) active_details: Rc<Vec<usize>>,
    pub(crate) fold_hits: Rc<RefCell<Vec<(TextPath, gpui::Bounds<Pixels>)>>>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_selectable_html(
    max_width: Pixels,
    path: &TextPath,
    source: &str,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    ctx: HtmlSelectCtx,
    window: &mut Window,
) -> AnyElement {
    let mut slot = 0usize;
    let mut sel_slot = 0usize;
    let mut detail_index = 0usize;
    let mut fn_occ: HashMap<(TextPath, String), usize> = HashMap::new();
    render_selectable_html_raw(
        max_width, path, RawKind::Html, source, style, formulas, images, 1,
        hits, marks, &mut slot, &ctx, &mut sel_slot, &mut detail_index, &mut fn_occ, window,
    )
}

/// Where a block read from HTML sits in the note (`render_inner_block`): its
/// path, quote depth and footnote occurrences.
pub(super) type BlockCtx<'a> = (&'a TextPath, usize, &'a mut HashMap<(TextPath, String), usize>);

/// Where restricted HTML is drawn: the width it has (what an image's
/// percentage is of) and whether lines of images keep their own space above
/// and below (not when the block is only such lines: `sections.rs` gives it).
#[derive(Clone, Copy)]
pub(super) struct HtmlBox {
    pub(super) room: Pixels,
    pub(super) margins: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_html_blocks(
    blocks: &[HtmlBlock],
    align: Align,
    bx: HtmlBox,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    detail_index: &mut usize,
    ctx: BlockCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    render_html_blocks_ctx(blocks, align, bx, style, formulas, images, hits, marks, slot, None, detail_index, ctx, window)
}

#[allow(clippy::too_many_arguments)]
fn render_html_blocks_ctx(
    blocks: &[HtmlBlock],
    align: Align,
    bx: HtmlBox,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    mut html_sel: Option<(&HtmlSelectCtx, &mut usize)>,
    detail_index: &mut usize,
    ctx: BlockCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let (path, depth, fn_occ) = ctx;
    let sz = f32::from(style.size);
    if blocks.len() == 1 && matches!(blocks[0], HtmlBlock::CommentOnly) {
        return div().w_full().h(px(4.0)).into_any_element();
    }

    let mut col = div().w_full().flex().flex_col().gap(px(sz * 0.45));
    for block in blocks {
        match block {
            HtmlBlock::CommentOnly => {
                col = col.child(div().w_full().h(px(4.0)));
            }
            HtmlBlock::Flow(flow) => {
                let flow_ix = *slot;
                let seg_hits = hits.and_then(|m| m.get(&flow_ix)).map(Vec::as_slice);
                let seg_marks = slot_marks(marks, flow_ix);
                *slot += 1;
                let sel_el = if !html_flow_is_pure_images(flow) {
                    if let Some((hctx, ref mut sel_slot)) = html_sel {
                        let ix = **sel_slot;
                        **sel_slot += 1;
                        let text_align = hctx.slots.get(ix).map_or_else(|| align_to_text_align(align), |s| match s.kind {
                            HtmlSlotKind::Flow { align: a } if a != Align::None => align_to_text_align(a),
                            _ => align_to_text_align(align),
                        });
                        slot_text_block(hctx, ix, style, text_align, false).map(|el| {
                            if html_flow_is_special(flow) {
                                div().w_full().py(px(sz * 0.1)).child(el).into_any_element()
                            } else {
                                el
                            }
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                col = col.child(sel_el.unwrap_or_else(|| {
                    render_html_flow(flow, align, bx, style, formulas, images, seg_hits, seg_marks, flow_ix)
                }));
            }
            HtmlBlock::Aligned {
                align: inner_align,
                blocks: inner,
            } => {
                let inner_wrap = WrapAlign { text: *inner_align, block: *inner_align };
                col = col.child(with_wrap_align(inner_wrap, || {
                    render_html_blocks_ctx(
                        inner,
                        *inner_align,
                        bx,
                        style,
                        formulas,
                        images,
                        hits,
                        marks,
                        slot,
                        html_sel.as_mut().map(|(c, s)| (*c, &mut **s)),
                        detail_index,
                        (path, depth, &mut *fn_occ),
                        window,
                    )
                }));
            }
            HtmlBlock::Details {
                open,
                summary,
                body,
            } => {
                col = col.child(render_html_details(
                    *open,
                    summary,
                    body,
                    bx,
                    style,
                    formulas,
                    images,
                    hits,
                    marks,
                    slot,
                    html_sel.as_mut().map(|(c, s)| (*c, &mut **s)),
                    detail_index,
                    (path, depth, &mut *fn_occ),
                    window,
                ));
            }
            HtmlBlock::Blocks(inner) => {
                let cur_wrap = WrapAlign { text: align, block: wrap_align().block };
                let els: Vec<AnyElement> = with_wrap_align(cur_wrap, || {
                    inner
                        .iter()
                        .map(|b| match html_sel.as_mut() {
                            Some((hctx, sel_slot)) => render_html_inner_block(
                                bx.room, path, b, style, formulas, images, depth, hits, marks, slot,
                                hctx, *sel_slot, detail_index, fn_occ, window,
                            ),
                            None => render_inner_block(
                                bx.room, path, b, style, formulas, images, depth, hits, marks, slot, fn_occ, window,
                            ),
                        })
                        .collect()
                });
                col = col.children(els);
            }
        }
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

/// Searchable plain text for a special HTML flow: includes captions for
/// pure-image flows (never for inline images mixed with prose).
pub(super) fn html_flow_searchable_plain(flow: &[HtmlInline]) -> String {
    let mut pure_images = true;
    let mut caps: Vec<String> = Vec::new();
    for node in flow {
        match node {
            HtmlInline::Img { title, .. } => {
                if let Some(cap) = crate::images::caption::normalize_caption(title.as_deref()) {
                    caps.push(cap);
                }
            }
            HtmlInline::Text { text, .. } if text.trim().is_empty() => {}
            _ => {
                pure_images = false;
                break;
            }
        }
    }
    if pure_images && !caps.is_empty() {
        return caps.join(" ");
    }
    super::html_flow_plain(flow)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_html_flow(
    flow: &[HtmlInline],
    align: Align,
    bx: HtmlBox,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&[(Vec<HitSpan>, bool)]>,
    marks: Option<(&[crate::aimarks::Span], RawMarkClick)>,
    flow_ix: usize,
) -> AnyElement {
    if !html_flow_is_special(flow) {
        let inlines = html_flow_to_inlines(flow);
        let cur_wrap = WrapAlign { text: align, block: wrap_align().block };
        return with_wrap_align(cur_wrap, || inline_element(&inlines, style, formulas, hits, marks, None, None));
    }

    // Pure-image HTML line: single block image or side-by-side `.image-row`.
    let mut only_imgs: Vec<(&str, &str, Option<&str>, Option<marklore_core::images::ImageWidth>)> = Vec::new();
    let mut pure_images = true;
    for node in flow {
        match node {
            HtmlInline::Img { src, alt, title, width } => only_imgs.push((src, alt, title.as_deref(), *width)),
            HtmlInline::Text { text, .. } if text.trim().is_empty() => {}
            _ => {
                pure_images = false;
                break;
            }
        }
    }
    if pure_images && !only_imgs.is_empty() {
        let for_image = |index| images.filter(|ctx| index != 0 && ctx.layout.is_some()).map(|ctx| {
            let mut ctx = ctx.clone();
            if let Some(layout) = ctx.layout.as_mut() {
                layout.index = index;
            }
            ctx
        });
        if only_imgs.len() > 1 && only_imgs.iter().all(|(_, _, _, w)| w.is_some()) {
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
            for (index, (src, alt, title, width)) in only_imgs.into_iter().enumerate() {
                let width = if stacked { Some(marklore_core::images::ImageWidth::Percent(100.0)) } else { width };
                let width = preview.and_then(|(left, pair)| pair.get(index.checked_sub(left)?).copied())
                    .map(marklore_core::images::ImageWidth::Percent).or(width);
                row = row.child(crate::images::render_html_image(
                    src, alt, title, width, align, true, room, false, style, for_image(index).as_ref().or(images), (flow_ix, index),
                ));
            }
            return row.into_any_element();
        }
        let mut col = div().w_full().flex().flex_col();
        for (index, (src, alt, title, width)) in only_imgs.into_iter().enumerate() {
            col = col.child(crate::images::render_html_image(
                src, alt, title, width, align, false, f32::from(bx.room), bx.margins, style, for_image(index).as_ref().or(images), (flow_ix, index),
            ));
        }
        return col.into_any_element();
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
    let flush_cluster = |wrap: gpui::Div, cluster: &mut Vec<AnyElement>| -> gpui::Div {
        if cluster.is_empty() {
            return wrap;
        }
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
                cursor += 1;
                wrap = flush_cluster(wrap, &mut cur_cluster);
                wrap = wrap.child(div().w_full().h(px(0.0)));
            }
            HtmlInline::Img {
                src, alt, width, ..
            } => {
                cursor += ATOM.len_utf8();
                wrap = flush_cluster(wrap, &mut cur_cluster);
                wrap = wrap.child(crate::images::render_html_image(
                    src, alt, None, *width, align, false, f32::from(bx.room), true, style, images, (flow_ix, cursor),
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
                            wrap = flush_cluster(wrap, &mut cur_cluster);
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
    wrap = flush_cluster(wrap, &mut cur_cluster);
    wrap.into_any_element()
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
                move |bounds, _, window, _| {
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
                        register_raw_mark_clicks(hits, click.clone(), |_| false, window);
                    }
                },
            )
            .absolute()
            .inset_0(),
        );
    }
    el.child(text.to_string()).into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_details(
    open: bool,
    summary: &[HtmlInline],
    body: &[HtmlBlock],
    bx: HtmlBox,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    mut html_sel: Option<(&HtmlSelectCtx, &mut usize)>,
    detail_index: &mut usize,
    ctx: BlockCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let my_ix = *detail_index;
    *detail_index += 1;
    let is_open = html_sel.as_ref().and_then(|(c, _)| c.open_overrides.get(&my_ix).copied()).unwrap_or(open);
    let active = html_sel.as_ref().is_some_and(|(c, _)| c.active_details.contains(&my_ix));
    let id = format!("html-details:{}:{slot}:{my_ix}", images.map_or(0, |ctx| ctx.block_ix));
    let inner = HtmlBox { room: (bx.room - px(crate::detailsedit::DETAILS_INSET)).max(px(40.0)), margins: true };
    let summary_ix = *slot;

    let (summary_el, summary_slot_ix) = if let Some((hctx, ref mut sel_slot)) = html_sel {
        let ix = **sel_slot;
        **sel_slot += 1;
        if !summary.is_empty() {
            *slot += 1;
        }
        (slot_text_block(hctx, ix, style, TextAlign::Left, false), Some(ix))
    } else {
        let (header_summary, summary_hits, summary_marks) = if summary.is_empty() {
            (
                vec![HtmlInline::Text {
                    text: "Details".to_string(),
                    marks: Marks::default(),
                    sub: false,
                    sup: false,
                }],
                None,
                None,
            )
        } else {
            let sh = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
            let sm = slot_marks(marks, *slot);
            *slot += 1;
            (summary.to_vec(), sh, sm)
        };
        (
            Some(render_html_flow(
                &header_summary,
                Align::Left,
                inner,
                style,
                formulas,
                images,
                summary_hits,
                summary_marks,
                summary_ix,
            )),
            None,
        )
    };

    let on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>> = html_sel.as_ref().map(|(hctx, _)| {
        let ed = hctx.editor.clone();
        let raw_path = hctx.raw_path.clone();
        let paint_rev = hctx.paint_rev;
        let f: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_, cx| {
            ed.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(paint_rev) {
                    e.toggle_html_details(&raw_path, my_ix, open, cx);
                }
            });
        });
        f
    });
    let fold_hits = html_sel.as_ref().and_then(|(hctx, _)| {
        summary_slot_ix.map(|ix| (hctx.fold_hits.clone(), Document::raw_html_path(&hctx.raw_path, ix)))
    });
    let depth = ctx.1;
    let body_els = if is_open && !body.is_empty() {
        vec![render_html_blocks_ctx(
            body, Align::Left, inner, style, formulas, images, hits, marks, slot, html_sel, detail_index, ctx, window,
        )]
    } else {
        if !body.is_empty() {
            if let Some((hctx, sel_slot)) = html_sel {
                skip_closed_slots(hctx, my_ix, sel_slot);
                *detail_index += count_html_details(body, depth);
            }
        }
        Vec::new()
    };
    let marker_id: ElementId = SharedString::from(format!("{id}:btn")).into();
    crate::detailsedit::render_static_details_active(
        marker_id,
        id.into(),
        !is_open,
        active,
        px(sz * style.line_height),
        style.muted,
        crate::theme::palette().accent,
        on_toggle,
        fold_hits,
        summary_el,
        body_els,
        crate::detailsedit::details_body_gap(sz),
    )
}

fn slot_text_block(
    ctx: &HtmlSelectCtx,
    sel_slot: usize,
    style: &TextStyle,
    align: TextAlign,
    as_code: bool,
) -> Option<AnyElement> {
    let slot = ctx.slots.get(sel_slot)?;
    let slot_path = Document::raw_html_path(&ctx.raw_path, sel_slot);
    let mut tb = TextBlock::new(ctx.editor.clone(), slot_path, style.clone())
        .with_flat(slot.flat.clone())
        .aligned(align);
    if as_code {
        tb = tb.as_code(Rc::new(Vec::new()));
    }
    Some(tb.into_any_element())
}

fn skip_closed_slots(ctx: &HtmlSelectCtx, detail_ix: usize, sel_slot: &mut usize) {
    while ctx.slots.get(*sel_slot).is_some_and(|s| s.enclosing_details.iter().any(|&(ix, _)| ix == detail_ix)) {
        *sel_slot += 1;
    }
}

fn count_html_details(blocks: &[HtmlBlock], depth: usize) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            HtmlBlock::CommentOnly | HtmlBlock::Flow(_) => 0,
            HtmlBlock::Aligned { blocks: inner, .. } => count_html_details(inner, depth),
            HtmlBlock::Details { body, .. } => 1 + count_html_details(body, depth),
            HtmlBlock::Blocks(inner) => inner.iter().map(|c| count_block_details(c, depth)).sum(),
        })
        .sum()
}

fn count_block_details(block: &Block, depth: usize) -> usize {
    match block {
        Block::Details { children, .. } => {
            1 + children.iter().skip(1).map(|b| count_block_details(b, depth)).sum::<usize>()
        }
        Block::List { items, .. } => items
            .iter()
            .flat_map(|i| &i.blocks)
            .map(|b| count_block_details(b, depth))
            .sum(),
        Block::Quote(children) => children.iter().map(|b| count_block_details(b, depth + 1)).sum(),
        Block::Columns(cols) => cols
            .iter()
            .flat_map(|c| &c.blocks)
            .map(|b| count_block_details(b, depth))
            .sum(),
        Block::Raw { kind, source } => {
            if depth >= MAX_QUOTE_DEPTH && nests(*kind) {
                return 0;
            }
            match &*cached_view(*kind, source) {
                PreparedView::Html(blocks) => count_html_details(blocks, depth + 1),
                PreparedView::Quote(blocks) => blocks
                    .iter()
                    .map(|b| match b {
                        PreparedQuoteBlock::Paragraph { .. } => 0,
                        PreparedQuoteBlock::Other(inner) => count_block_details(inner, depth + 1),
                    })
                    .sum(),
                PreparedView::Columns(cols) => cols
                    .iter()
                    .flat_map(|(_, bs)| bs)
                    .map(|b| count_block_details(b, depth + 1))
                    .sum(),
                _ => 0,
            }
        }
        Block::Paragraph(_) | Block::Heading { .. } | Block::MathDisplay { .. } => 0,
    }
}

fn render_html_code_slot(ctx: &HtmlSelectCtx, sel_slot: usize, style: &TextStyle) -> AnyElement {
    let mut mono = style.clone();
    mono.font = style.mono.clone();
    mono.size = style.size * 0.84;
    mono.line_height = crate::settings::current().code_line_height();
    mono.color = crate::theme::palette().code_ink;
    let body = slot_text_block(ctx, sel_slot, &mono, TextAlign::Left, true).unwrap_or_else(|| div().into_any_element());
    div()
        .w_full()
        .rounded(px(4.0))
        .bg(style.code_bg)
        .px(px(16.0))
        .pt(px(12.0))
        .pb(px(14.0))
        .child(body)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_table(
    max_width: Pixels,
    table: &Rc<PreparedTable>,
    path: &TextPath,
    style: &TextStyle,
    formulas: &Formulas,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    cell_images: Option<&crate::images::ImageContext>,
    window: &mut Window,
) -> AnyElement {
    let mut cell_map = HashMap::new();
    if !table.header.is_empty() {
        for col in 0..table.header.len() {
            cell_map.insert((0usize, col), *sel_slot);
            *sel_slot += 1;
        }
    }
    for (r, row) in table.rows.iter().enumerate() {
        for col in 0..row.len() {
            cell_map.insert((r + 1, col), *sel_slot);
            *sel_slot += 1;
        }
    }
    let ctx = ctx.clone();
    let cell_fn: crate::tablecell::CellBox = Box::new(move |row: usize, col: usize, cstyle: &TextStyle, align: TextAlign, _pad: (Pixels, Pixels, Pixels)| -> AnyElement {
        if let Some(&ix) = cell_map.get(&(row, col)) {
            if let Some(el) = slot_text_block(&ctx, ix, cstyle, align, false) {
                return el;
            }
        }
        div().into_any_element()
    });
    render_table(
        max_width, table, path, style, formulas, hits, marks, slot, fn_occ, None, Some(cell_fn), None, cell_images, None, window,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_selectable_html_raw(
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
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    detail_index: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let view = cached_view(kind, source);
    match &*view {
        PreparedView::Table(table) => render_html_table(
            max_width, table, path, style, formulas, hits, marks, slot, ctx, sel_slot, fn_occ, cell_images(table, images).as_ref(), window,
        ),
        PreparedView::Quote(blocks) => render_html_quote(
            max_width, path, blocks, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
        ),
        PreparedView::Code { .. } | PreparedView::Fallback => {
            *slot += 1;
            let ix = *sel_slot;
            *sel_slot += 1;
            render_html_code_slot(ctx, ix, style)
        }
        PreparedView::Rule => render_rule(style),
        PreparedView::Html(blocks) => {
            let bx = HtmlBox { room: max_width, margins: !crate::sections::only_images(blocks) };
            render_html_blocks_ctx(
                blocks, wrap_align().text, bx, style, formulas, images, hits, marks, slot,
                Some((ctx, sel_slot)), detail_index, (path, depth, fn_occ), window,
            )
        }
        PreparedView::Columns(columns) => render_html_columns(
            max_width, path, columns, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
        ),
        PreparedView::FrontMatter(_) => div().into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_html_quote(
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
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    detail_index: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let pad_y = px(sz * 0.6);
    let pad_x = px(sz * 1.15);
    let inner_max_w = (max_width - px(4.0) - pad_x * 2.0).max(px(40.0));
    let mut content = div().flex_1().min_w(px(0.0)).py(pad_y).px(pad_x).flex().flex_col().gap(px(sz * 0.55));
    if blocks.is_empty() {
        content = content.child(div().h(style.size * style.line_height));
    } else {
        for (i, b) in blocks.iter().enumerate() {
            let mut cp = path.clone();
            cp.steps.push(marklore_core::edit::Step::Quote(i));
            let el = match b {
                PreparedQuoteBlock::Paragraph { inlines, .. } => {
                    if marklore_core::images::is_image_line(inlines) {
                        let seg_slot = *slot;
                        let seg_hits = hits.and_then(|m| m.get(slot)).map(Vec::as_slice);
                        let seg_marks = slot_marks(marks, seg_slot);
                        *slot += 1;
                        let img = images.map(|c| (c, TextPath { cell: Some((seg_slot, 0)), ..cp.clone() }));
                        inline_element(inlines, style, formulas, seg_hits, seg_marks, Some((&cp, fn_occ)), img)
                    } else {
                        *slot += 1;
                        let ix = *sel_slot;
                        *sel_slot += 1;
                        slot_text_block(ctx, ix, style, TextAlign::Left, false).unwrap_or_else(|| div().into_any_element())
                    }
                }
                PreparedQuoteBlock::Other(inner) => render_html_inner_block(
                    inner_max_w, &cp, inner, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
                ),
            };
            content = content.child(el);
        }
    }
    div()
        .w_full()
        .flex()
        .flex_row()
        .bg(crate::theme::palette().bq_bg)
        .rounded_r(px(4.0))
        .overflow_hidden()
        .child(div().w(px(4.0)).flex_none().bg(crate::theme::palette().accent))
        .child(content)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_columns(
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
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    detail_index: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    let sz = f32::from(style.size);
    let room = f32::from(max_width);
    let shares: Vec<Option<f32>> = columns.iter().map(|c| c.0).collect();
    let (widths, stacked) = marklore_core::columns::widths(&shares, room);
    let total_share: f32 = shares.iter().map(|s| s.unwrap_or(50.0).max(0.0)).sum();
    let row = div().w_full().flex().items_start();
    let mut row = if stacked { row.flex_col() } else { row.flex_row().gap_x(px(room * 0.04)) };
    for (col_ix, ((_, blocks), w)) in columns.iter().zip(widths).enumerate() {
        let width = px(w);
        let grow = if total_share > 0.0 { shares[col_ix].unwrap_or(50.0).max(0.0) } else { 1.0 };
        let mut col = if stacked { div().w_full() } else { div().flex_grow(grow).flex_shrink_1().flex_basis(px(0.0)) }
            .min_w(px(0.0))
            .flex()
            .flex_col();
        let last = blocks.len().saturating_sub(1);
        let mut below = 0.0f32;
        for (i, b) in blocks.iter().enumerate() {
            let flow = image_line_flow(b);
            let image = flow.is_some()
                || matches!(b, Block::Raw { kind: RawKind::Html, source } if crate::sections::is_html_image_block(source));
            let (mt, mb) = if image { (crate::images::IMG_GAP_Y, crate::images::IMG_GAP_Y) } else { (0.0, sz) };
            let top = if i == 0 { 0.0 } else { mt.max(below) };
            let el = match flow {
                Some(flow) => {
                    let flow_ix = *slot;
                    let seg_hits = hits.and_then(|m| m.get(&flow_ix)).map(Vec::as_slice);
                    let seg_marks = slot_marks(marks, flow_ix);
                    *slot += 1;
                    let bx = HtmlBox { room: width, margins: false };
                    render_html_flow(&flow, Align::None, bx, style, formulas, images, seg_hits, seg_marks, flow_ix)
                }
                None => render_html_inner_block(
                    width, path, b, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
                ),
            };
            col = col.child(div().w_full().mt(px(top)).child(el));
            below = if i == last && !image { 0.0 } else { mb };
        }
        if below > 0.0 {
            col = col.child(div().w_full().h(px(below)));
        }
        row = row.child(col);
    }
    row.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_list(
    max_width: Pixels,
    path: &TextPath,
    items: &[marklore_core::ListItem],
    start: Option<u64>,
    style: &TextStyle,
    formulas: &Formulas,
    images: Option<&crate::images::ImageContext>,
    depth: usize,
    hits: Option<&RawHitMap>,
    marks: Option<&RawMarksCtx<'_>>,
    slot: &mut usize,
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    detail_index: &mut usize,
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
            body = body.child(render_html_inner_block(
                child_max_w, &cp, b, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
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
                        .font(style.font.clone())
                        .text_color(if start.is_some() || item.task.is_some() { style.muted } else { style.color })
                        .child(label),
                )
                .child(body),
        );
    }
    col.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_html_inner_block(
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
    ctx: &HtmlSelectCtx,
    sel_slot: &mut usize,
    detail_index: &mut usize,
    fn_occ: &mut HashMap<(TextPath, String), usize>,
    window: &mut Window,
) -> AnyElement {
    match block {
        Block::Paragraph(inlines) => {
            if marklore_core::images::is_image_line(inlines) {
                render_inner_block(max_width, path, block, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
            } else {
                *slot += 1;
                let ix = *sel_slot;
                *sel_slot += 1;
                slot_text_block(ctx, ix, style, wrap_text_align(), false).unwrap_or_else(|| div().into_any_element())
            }
        }
        Block::Heading { level, .. } => {
            *slot += 1;
            let ix = *sel_slot;
            *sel_slot += 1;
            slot_text_block(ctx, ix, &style.heading(*level), wrap_text_align(), false).unwrap_or_else(|| div().into_any_element())
        }
        Block::MathDisplay { .. } => {
            *sel_slot += 1;
            render_inner_block(max_width, path, block, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
        }
        Block::List { start, items, .. } => render_html_list(
            max_width, path, items, *start, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
        ),
        Block::Quote(children) => {
            let prepared = prepare_quote_blocks(children.clone());
            render_html_quote(
                max_width, path, &prepared, style, formulas, images, depth + 1, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
            )
        }
        Block::Details { fold, children } => {
            let n = f32::from(style.size);
            let my_ix = *detail_index;
            *detail_index += 1;
            let is_open = ctx.open_overrides.get(&my_ix).copied().unwrap_or(fold.open);
            let active = ctx.active_details.contains(&my_ix);
            let inner_w = (max_width - px(crate::detailsedit::DETAILS_INSET)).max(px(40.0));
            let base_key = format!("html-quote-details:{}:{slot}:{my_ix}", images.map_or(0, |c| c.block_ix));
            let marker_id: ElementId = SharedString::from(format!("{base_key}:btn")).into();
            let (first, rest) = children.split_first().map_or((None, &[][..]), |(f, r)| (Some(f), r));
            let mut sum_slot_ix = None;
            let summary_el = first.map(|child| {
                let ix = *sel_slot;
                *sel_slot += 1;
                sum_slot_ix = Some(ix);
                match child {
                    Block::Paragraph(_) => {
                        *slot += 1;
                        slot_text_block(ctx, ix, style, TextAlign::Left, false).unwrap_or_else(|| div().into_any_element())
                    }
                    Block::Heading { level, .. } => {
                        *slot += 1;
                        slot_text_block(ctx, ix, &style.heading(*level), TextAlign::Left, false).unwrap_or_else(|| div().into_any_element())
                    }
                    _ => {
                        let mut cp = path.clone();
                        cp.steps.push(marklore_core::edit::Step::Details(0));
                        render_inner_block(inner_w, &cp, child, style, formulas, images, depth, hits, marks, slot, fn_occ, window)
                    }
                }
            });
            let default_open = fold.open;
            let ed = ctx.editor.clone();
            let raw_path = ctx.raw_path.clone();
            let paint_rev = ctx.paint_rev;
            let on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>> = Some(Rc::new(move |_, cx| {
                ed.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.toggle_html_details(&raw_path, my_ix, default_open, cx);
                    }
                });
            }));
            let fold_hits = sum_slot_ix.map(|ix| (ctx.fold_hits.clone(), Document::raw_html_path(&ctx.raw_path, ix)));
            let body = if is_open {
                rest.iter()
                    .enumerate()
                    .map(|(k, child)| {
                        let mut cp = path.clone();
                        cp.steps.push(marklore_core::edit::Step::Details(k + 1));
                        render_html_inner_block(
                            inner_w, &cp, child, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
                        )
                    })
                    .collect()
            } else {
                skip_closed_slots(ctx, my_ix, sel_slot);
                *detail_index += rest.iter().map(|b| count_block_details(b, depth)).sum::<usize>();
                Vec::new()
            };
            crate::detailsedit::render_static_details_active(
                marker_id,
                base_key.into(),
                !is_open,
                active,
                px(n * style.line_height),
                style.muted,
                crate::theme::palette().accent,
                on_toggle,
                fold_hits,
                summary_el,
                body,
                crate::detailsedit::details_body_gap(n),
            )
        }
        Block::Columns(cols) => {
            let mapped: Vec<_> = cols.iter().map(|c| (c.width_share(), c.blocks.clone())).collect();
            render_html_columns(
                max_width, path, &mapped, style, formulas, images, depth, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
            )
        }
        Block::Raw { kind, source } => {
            if depth >= MAX_QUOTE_DEPTH && nests(*kind) {
                *slot += 1;
                let ix = *sel_slot;
                *sel_slot += 1;
                return render_html_code_slot(ctx, ix, style);
            }
            render_selectable_html_raw(
                max_width, path, *kind, source, style, formulas, images, depth + 1, hits, marks, slot, ctx, sel_slot, detail_index, fn_occ, window,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
