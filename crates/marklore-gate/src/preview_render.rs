//! Read-only block and inline element renderer for the floating link preview
//! card (`linkpreview.rs`), kept separate so `linkpreview.rs` stays within the
//! file-size budget and without `impl Editor` methods.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, CursorStyle, FontWeight, MouseButton, Pixels, TextAlign, WeakEntity,
    Window, canvas, div, fill, point, px, size,
};
use marklore_core::edit::{Flat, Step, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::{Block, Document, ListItem};

use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget};
use crate::links::{ResolvedLink, resolve_link};
use crate::rawdraw;
use crate::shell_style::{radius, space};
use crate::textblock::{BlockLayout, Formulas, TextStyle};

use super::interact;


#[derive(Clone)]
struct CardSelect {
    selection: Rc<RefCell<Option<interact::PreviewSelection>>>,
    painted_flats: Rc<RefCell<interact::PaintedFlats>>,
    peek_weak: Option<WeakEntity<super::NotePeek>>,
    hit_highlight: Option<(TextPath, Arc<super::prep::PeekHitHighlight>)>,
}

thread_local! {
    static CARD_SELECT: RefCell<Option<CardSelect>> = const { RefCell::new(None) };
}

struct CardSelectGuard(Option<CardSelect>);

impl CardSelectGuard {
    fn set(next: Option<CardSelect>) -> Self {
        let prev = CARD_SELECT.with(|c| c.borrow_mut().replace_opt(next));
        Self(prev)
    }
}

impl Drop for CardSelectGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        CARD_SELECT.with(|c| *c.borrow_mut() = prev);
    }
}

trait ReplaceOpt<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> ReplaceOpt<T> for Option<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}

fn current_card_select() -> Option<CardSelect> {
    CARD_SELECT.with(|c| c.borrow().clone())
}

fn path_matches_hit(flat_path: &TextPath, target: &TextPath) -> bool {
    flat_path.block == target.block
        && (target.steps.is_empty() || flat_path.steps.starts_with(&target.steps))
}

fn flat_hit_highlight(
    flat_path: &TextPath,
    hit: Option<&(TextPath, Arc<super::prep::PeekHitHighlight>)>,
) -> Option<(Arc<super::prep::PeekHitHighlight>, gpui::Hsla)> {
    let (tp, hl) = hit?;
    if !path_matches_hit(flat_path, tp) {
        return None;
    }
    let p = crate::theme::palette();
    let bg = match hl.as_ref() {
        super::prep::PeekHitHighlight::Backlink { .. } => p.backlink_hit_bg,
        super::prep::PeekHitHighlight::Terms(_) | super::prep::PeekHitHighlight::Quote(_) => {
            p.accent_soft
        }
    };
    Some((Arc::clone(hl), bg))
}

pub(super) fn preview_target_wash(
    hit: Option<&super::prep::PeekHitHighlight>,
) -> Option<gpui::Hsla> {
    let p = crate::theme::palette();
    match hit {
        Some(super::prep::PeekHitHighlight::Backlink { .. }) | None => {
            Some(p.accent_soft.opacity(0.4))
        }
        _ => None,
    }
}

pub(super) fn anchor_target_tint(
    flat_path: &TextPath,
    target_path: Option<&TextPath>,
    hit_highlight: Option<&(TextPath, Arc<super::prep::PeekHitHighlight>)>,
) -> Option<gpui::Hsla> {
    if hit_highlight.is_some() {
        return None;
    }
    let tp = target_path?;
    path_matches_hit(flat_path, tp).then(|| crate::theme::palette().backlink_hit_bg)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_preview_block_selectable(
    block: &Block,
    path: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    selection: Rc<RefCell<Option<interact::PreviewSelection>>>,
    painted_flats: Rc<RefCell<interact::PaintedFlats>>,
    peek_weak: Option<WeakEntity<super::NotePeek>>,
    hit_highlight: Option<(TextPath, Arc<super::prep::PeekHitHighlight>)>,
    window: &mut Window,
) -> AnyElement {
    let _guard = CardSelectGuard::set(Some(CardSelect {
        selection,
        painted_flats,
        peek_weak,
        hit_highlight,
    }));
    render_preview_block_with(block, path, max_width, style, ctx, window)
}

#[allow(clippy::too_many_arguments, dead_code)]
pub(crate) fn render_preview_block(
    doc: &Document,
    block: &Block,
    path: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    formulas: &Formulas,
    note_path: &Path,
    ed_weak: &WeakEntity<Editor>,
    window: &mut Window,
) -> AnyElement {
    let empty_folds = HashMap::new();
    let ctx = PreviewRenderCtx {
        doc,
        formulas,
        note_path,
        ed_weak,
        images: None,
        footnotes: None,
        details_folds: &empty_folds,
        prop_unfolded: false,
        prop_more_open: false,
        interactive: false,
        viewport_h: 0.0,
        target_path: None,
        target_bounds: None,
        align_pending: None,
    };
    render_preview_block_with(block, path, max_width, style, &ctx, window)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_editor_footnotes_section(
    doc: &Document,
    max_width: Pixels,
    style: &TextStyle,
    formulas: &Formulas,
    note_path: &Path,
    ed_weak: &WeakEntity<Editor>,
    images: &crate::images::ImageContext,
    footnotes: &Arc<FootnoteIndex>,
    footnote_bounds: &Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    window: &mut Window,
) -> AnyElement {
    render_standalone_footnotes_section(
        doc,
        max_width,
        style,
        formulas,
        note_path,
        ed_weak,
        Some(images),
        footnotes,
        Some(footnote_bounds),
        window,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_preview_footnotes_section_standalone(
    doc: &Document,
    max_width: Pixels,
    style: &TextStyle,
    formulas: &Formulas,
    note_path: &Path,
    ed_weak: &WeakEntity<Editor>,
    footnotes: &Arc<FootnoteIndex>,
    window: &mut Window,
) -> AnyElement {
    render_standalone_footnotes_section(
        doc,
        max_width,
        style,
        formulas,
        note_path,
        ed_weak,
        None,
        footnotes,
        None,
        window,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_standalone_footnotes_section(
    doc: &Document,
    max_width: Pixels,
    style: &TextStyle,
    formulas: &Formulas,
    note_path: &Path,
    ed_weak: &WeakEntity<Editor>,
    images: Option<&crate::images::ImageContext>,
    footnotes: &Arc<FootnoteIndex>,
    footnote_bounds: Option<&Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>>,
    window: &mut Window,
) -> AnyElement {
    let empty_folds = HashMap::new();
    let ctx = PreviewRenderCtx {
        doc,
        formulas,
        note_path,
        ed_weak,
        images,
        footnotes: Some(footnotes),
        details_folds: &empty_folds,
        prop_unfolded: false,
        prop_more_open: false,
        interactive: false,
        viewport_h: images.map_or(0.0, |i| i.viewport_h),
        target_path: None,
        target_bounds: None,
        align_pending: None,
    };
    render_footnotes_section_inner(max_width, style, &ctx, footnote_bounds, window)
}

pub(crate) struct PreviewRenderCtx<'a> {
    pub doc: &'a Document,
    pub formulas: &'a Formulas,
    pub note_path: &'a Path,
    pub ed_weak: &'a WeakEntity<Editor>,
    pub images: Option<&'a crate::images::ImageContext>,
    pub footnotes: Option<&'a Arc<FootnoteIndex>>,
    pub details_folds: &'a HashMap<TextPath, bool>,
    pub prop_unfolded: bool,
    pub prop_more_open: bool,
    pub interactive: bool,
    pub viewport_h: f32,
    pub target_path: Option<&'a TextPath>,
    pub target_bounds: Option<&'a Rc<Cell<Option<Bounds<Pixels>>>>>,
    pub align_pending: Option<&'a Rc<Cell<bool>>>,
}

pub(crate) fn render_preview_footnotes_section(
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    render_footnotes_section_inner(max_width, style, ctx, None, window)
}

fn render_footnotes_section_inner(
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    footnote_bounds: Option<&Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>>,
    window: &mut Window,
) -> AnyElement {
    let _guard = CardSelectGuard::set(None);
    let Some(footnotes) = ctx.footnotes else {
        return div().into_any_element();
    };
    let p = crate::theme::palette();
    let n = f32::from(style.size);
    let fn_n = n * 0.88;
    let mut fn_style = style.clone();
    fn_style.size = px(fn_n);
    fn_style.line_height = 1.65;
    fn_style.color = p.muted;
    let gap_section = n * 1.55;
    let gap_block = n * 0.95;
    let num_w = fn_n * 1.6;
    let body_w = (max_width - px(num_w + fn_n * 0.4)).max(px(120.0));
    let empty_folds = HashMap::new();

    let mut list_col = div()
        .w_full()
        .mt(px(gap_section))
        .pt(px(gap_block))
        .border_t_1()
        .border_color(p.reading_ink.opacity(0.12))
        .flex()
        .flex_col()
        .gap(px(fn_n * 0.28));

    for entry in &footnotes.entries {
        let mut body_col = div().flex_1().min_w_0().flex().flex_col().gap(px(fn_n * 0.45));
        let backlink_inlines = || -> Vec<marklore_core::Inline> {
            use marklore_core::Inline;
            let mut out = Vec::new();
            for k in 0..entry.refs.len() {
                out.push(Inline::Text {
                    text: " ".into(),
                    marks: Default::default(),
                });
                let dest = if k == 0 {
                    format!("#fnref{}", entry.num)
                } else {
                    format!("#fnref{}:{k}", entry.num)
                };
                let label = if k == 0 {
                    "↩".to_string()
                } else {
                    format!("↩{}", k + 1)
                };
                out.push(Inline::Link {
                    dest,
                    title: String::new(),
                    ref_label: None,
                    children: vec![Inline::Text {
                        text: label,
                        marks: Default::default(),
                    }],
                });
            }
            out
        };
        let last_is_para = matches!(entry.blocks.last(), Some(Block::Paragraph(_)));
        if entry.blocks.is_empty() {
            let flat = Flat::from_inlines(&backlink_inlines());
            body_col = body_col.child(render_read_only_flat(
                flat,
                &fn_style,
                ctx.formulas,
                ctx.note_path,
                ctx.ed_weak,
                Some(footnotes),
            ));
        } else {
            let fn_doc = Document::from_blocks_with_refs(
                entry.blocks.clone(),
                Arc::clone(ctx.doc.ref_defs_arc()),
            );
            let fn_ctx = PreviewRenderCtx {
                doc: &fn_doc,
                formulas: ctx.formulas,
                note_path: ctx.note_path,
                ed_weak: ctx.ed_weak,
                images: ctx.images,
                footnotes: Some(footnotes),
                details_folds: &empty_folds,
                prop_unfolded: false,
                prop_more_open: false,
                interactive: false,
                viewport_h: ctx.viewport_h,
                target_path: None,
                target_bounds: None,
                align_pending: None,
            };
            for (bi, blk) in fn_doc.blocks.iter().enumerate() {
                let is_last = bi + 1 == fn_doc.blocks.len();
                if is_last
                    && last_is_para
                    && let Block::Paragraph(inlines) = &blk.block
                {
                    let mut with_back = inlines.clone();
                    with_back.extend(backlink_inlines());
                    let flat = Flat::from_inlines_with_refs(&with_back, ctx.doc.ref_defs());
                    body_col = body_col.child(PreviewFlatElement {
                        flat,
                        path: TextPath::top(bi),
                        style: fn_style.clone(),
                        formulas: ctx.formulas.clone(),
                        note_path: ctx.note_path.to_path_buf(),
                        ed_weak: ctx.ed_weak.clone(),
                        images: ctx.images.cloned(),
                        code_highlights: None,
                        footnotes: Some(footnotes.clone()),
                        ref_defs: Some(Arc::clone(ctx.doc.ref_defs_arc())),
                        align: TextAlign::Left,
                        no_wrap: false,
                        selection: None,
                        painted_flats: None,
                        hit_highlight: None,
                        target_tint: None,
                        cell: Rc::new(RefCell::new(None)),
                    });
                    continue;
                }
                body_col = body_col.child(render_preview_block_with(
                    &blk.block,
                    &TextPath::top(bi),
                    body_w,
                    &fn_style,
                    &fn_ctx,
                    window,
                ));
            }
            if !last_is_para {
                let flat = Flat::from_inlines(&backlink_inlines());
                body_col = body_col.child(render_read_only_flat(
                    flat,
                    &fn_style,
                    ctx.formulas,
                    ctx.note_path,
                    ctx.ed_weak,
                    Some(footnotes),
                ));
            }
        }
        let fn_num = entry.num;
        let mut row = div()
            .w_full()
            .relative()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(fn_n * 0.4))
            .child(
                div()
                    .flex_none()
                    .w(px(num_w))
                    .flex()
                    .justify_end()
                    .font(style.font.clone())
                    .text_size(px(fn_n))
                    .line_height(px(fn_n * 1.65))
                    .text_color(p.muted)
                    .child(format!("{fn_num}.")),
            )
            .child(body_col);
        if let Some(bounds_map) = footnote_bounds {
            let bounds_map = bounds_map.clone();
            row = row.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        bounds_map.borrow_mut().insert(fn_num, bounds);
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        list_col = list_col.child(row);
    }
    list_col.into_any_element()
}

pub(crate) fn render_preview_block_with(
    block: &Block,
    path: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    crate::rawdraw::with_doc_ctx(
        Some(Arc::clone(ctx.doc.ref_defs_arc())),
        ctx.footnotes.map(Arc::clone),
        true,
        || render_preview_block_inner(block, path, max_width, style, ctx, window),
    )
}

pub(super) fn wrap_preview_target(
    el: AnyElement,
    accent: gpui::Hsla,
    paragraph_wash: Option<gpui::Hsla>,
    align_pending: Option<&Rc<Cell<bool>>>,
    target_bounds: Option<&Rc<Cell<Option<Bounds<Pixels>>>>>,
) -> AnyElement {
    let mut wrapped = div()
        .w_full()
        .relative()
        .border_l_2()
        .border_color(accent)
        .when_some(paragraph_wash, |d, wash| d.bg(wash))
        .pl(px(space::S2))
        .child(el);
    if align_pending.is_some() || target_bounds.is_some() {
        let align_flag = align_pending.cloned();
        let tb = target_bounds.cloned();
        wrapped = wrapped.child(
            canvas(
                move |bounds, window, _| {
                    if let Some(cell) = &tb {
                        cell.set(Some(bounds));
                    }
                    if let Some(flag) = &align_flag
                        && flag.get()
                    {
                        let vb = window.content_mask().bounds;
                        if vb.size.height > px(0.0) {
                            flag.set(false);
                            let desired_top = bounds.origin.y - px(space::S4);
                            if f32::from(desired_top - vb.origin.y).abs() > 1.0 {
                                window.request_autoscroll(Bounds {
                                    origin: point(bounds.origin.x, desired_top),
                                    size: size(bounds.size.width, vb.size.height),
                                });
                            }
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        );
    }
    wrapped.into_any_element()
}

fn render_preview_block_inner(
    block: &Block,
    path: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let el = render_preview_block_node(block, path, max_width, style, ctx, window);
    if !path.steps.is_empty() && ctx.target_path == Some(path) {
        let p = crate::theme::palette();
        let hit = current_card_select().and_then(|c| c.hit_highlight);
        let wash = preview_target_wash(hit.as_ref().map(|(_, h)| h.as_ref()));
        return wrap_preview_target(
            el,
            p.accent,
            wash,
            ctx.align_pending,
            ctx.target_bounds,
        );
    }
    el
}

fn render_preview_block_node(
    block: &Block,
    path: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    match block {
        Block::Paragraph(_) => render_preview_flat_with(path, style, ctx),
        Block::Heading { level, .. } => render_preview_flat_with(path, &style.heading(*level), ctx),
        Block::List { start, items, .. } => {
            render_preview_list(items, *start, path, max_width, style, ctx, window)
        }
        Block::Quote(children) => {
            let p = crate::theme::palette();
            let sz = f32::from(style.size);
            let pad_y = px(sz * 0.6);
            let pad_x = px(sz * 1.15);
            let gap = px(sz * 0.55);
            let child_w = (max_width - px(space::S1) - pad_x * 2.0).max(px(120.0));
            let mut content = div()
                .flex_1()
                .min_w(px(0.0))
                .py(pad_y)
                .px(pad_x)
                .flex()
                .flex_col()
                .gap(gap);
            if children.is_empty() {
                content = content.child(div().h(style.size * style.line_height));
            } else {
                for (ci, child) in children.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Quote(ci));
                    content = content.child(render_preview_block_inner(
                        child, &cp, child_w, style, ctx, window,
                    ));
                }
            }
            div()
                .w_full()
                .flex()
                .flex_row()
                .bg(p.bq_bg)
                .rounded_r(px(radius::SM))
                .overflow_hidden()
                .child(div().w(px(space::S1)).flex_none().bg(p.accent))
                .child(content)
                .into_any_element()
        }
        Block::Details { fold, children } => {
            let n = f32::from(style.size);
            let inner_w = (max_width - px(crate::detailsedit::DETAILS_INSET)).max(px(120.0));
            let folded = ctx.details_folds.get(path).copied().unwrap_or(fold.folded);
            let line = px(n * style.line_height);
            let p_colors = crate::theme::palette();
            let peek_weak = current_card_select().and_then(|c| c.peek_weak);
            let click_path = path.clone();
            let default_folded = fold.folded;
            let on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>> = ctx.interactive.then(|| {
                Rc::new(move |_: &mut Window, cx: &mut App| {
                    if let Some(pk) = peek_weak.as_ref().and_then(WeakEntity::upgrade) {
                        pk.update(cx, |p, cx| p.toggle_details(&click_path, default_folded, cx));
                    }
                }) as Rc<dyn Fn(&mut Window, &mut App)>
            });
            let summary_el = children.first().map(|sum_blk| {
                let mut sp = path.clone();
                sp.steps.push(Step::Details(0));
                render_preview_block_inner(sum_blk, &sp, inner_w, style, ctx, window)
            });
            let mut body = Vec::new();
            if !folded {
                for (ci, child) in children.iter().enumerate().skip(1) {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Details(ci));
                    body.push(render_preview_block_inner(child, &cp, inner_w, style, ctx, window));
                }
            }
            let base_key = format!("preview-details:{}:{path:?}", ctx.note_path.display());
            let marker_id: gpui::ElementId = gpui::SharedString::from(format!("{base_key}:btn")).into();
            crate::detailsedit::render_static_details(
                marker_id,
                base_key.into(),
                folded,
                line,
                style.muted,
                p_colors.accent,
                on_toggle,
                None,
                summary_el,
                body,
                crate::detailsedit::details_body_gap(n),
            )
        }
        Block::Columns(cols) => {
            let shares: Vec<Option<f32>> = cols.iter().map(|c| c.width_share()).collect();
            let room = f32::from(max_width);
            let (widths, stacked) = marklore_core::columns::widths(&shares, room);
            let mut row = div().w_full().flex().items_start();
            row = if stacked { row.flex_col() } else { row.flex_row().gap_x(px(room * 0.04)) };
            for (ci, (col_blk, w)) in cols.iter().zip(widths).enumerate() {
                let mut col = div().w(px(w)).flex_none().min_w(px(0.0)).flex().flex_col().gap(px(f32::from(style.size)));
                for (bi, child) in col_blk.blocks.iter().enumerate() {
                    let mut cp = path.clone();
                    cp.steps.push(Step::Column(ci, bi));
                    col = col.child(render_preview_block_inner(child, &cp, px(w), style, ctx, window));
                }
                row = row.child(col);
            }
            row.into_any_element()
        }
        Block::MathDisplay { tex } => {
            if let Some(f) = crate::textblock::formula(ctx.formulas, tex, true) {
                let id = format!("preview-math:{}:{path:?}", ctx.note_path.display());
                crate::formula::display_formula(f, style, max_width, id)
                    .py(px(f32::from(style.size) * 0.125))
                    .into_any_element()
            } else {
                crate::formula::render_math_error_block(tex, style)
            }
        }
        Block::Raw { kind: marklore_core::RawKind::FrontMatter, source } => {
            let block_ix = path.block;
            let peek_weak = current_card_select().and_then(|c| c.peek_weak);
            let (on_toggle, on_more, on_open_url) = if ctx.interactive {
                let pk1 = peek_weak.clone();
                let pk2 = peek_weak.clone();
                let pk3 = peek_weak;
                let ed3 = ctx.ed_weak.clone();
                (
                    Some(Rc::new(move |_: &mut Window, cx: &mut App| {
                        if let Some(pk) = pk1.as_ref().and_then(WeakEntity::upgrade) {
                            pk.update(cx, |p, cx| p.toggle_prop_unfolded(block_ix, cx));
                        }
                    }) as Rc<dyn Fn(&mut Window, &mut App)>),
                    Some(Rc::new(move |_: &mut Window, cx: &mut App| {
                        if let Some(pk) = pk2.as_ref().and_then(WeakEntity::upgrade) {
                            pk.update(cx, |p, cx| p.toggle_prop_more(block_ix, cx));
                        }
                    }) as Rc<dyn Fn(&mut Window, &mut App)>),
                    Some(Rc::new(move |url: String, window: &mut Window, cx: &mut App| {
                        if let Some(pk) = pk3.as_ref().and_then(WeakEntity::upgrade) {
                            let path = pk.read(cx).active_path().map(Path::to_path_buf).unwrap_or_default();
                            pk.update(cx, |p, cx| p.open_link_dest(path, &url, OpenDisposition::Default, window, cx));
                        } else if let Some(ed) = ed3.upgrade() {
                            ed.update(cx, |e, cx| {
                                e.dismiss_link_preview(true, cx);
                                e.confirm_external_link(url, window, cx);
                            });
                        }
                    }) as Rc<dyn Fn(String, &mut Window, &mut App)>),
                )
            } else {
                (None, None, None)
            };
            crate::propcard::render_frontmatter_readonly(
                source,
                ctx.doc.frontmatter_has_leading_h1(block_ix),
                ctx.prop_unfolded,
                ctx.prop_more_open,
                style,
                on_toggle,
                on_more,
                on_open_url,
            )
        }
        Block::Raw { kind, source } => {
            let peek_weak = current_card_select().and_then(|c| c.peek_weak);
            let diagram = if ctx.viewport_h > 0.0 {
                if let Some(pk) = peek_weak.as_ref() {
                    crate::diagram_view::render_static_in_peek(
                        *kind,
                        source,
                        style,
                        max_width,
                        ctx.viewport_h,
                        pk,
                        path,
                    )
                } else {
                    crate::diagram_view::render_static_in_preview(
                        *kind,
                        source,
                        style,
                        max_width,
                        ctx.viewport_h,
                        ctx.ed_weak,
                        path,
                    )
                }
            } else {
                crate::diagram_view::render_static(*kind, source, style, max_width, path)
            };
            if let Some(el) = diagram {
                return el;
            }
            let cells = if *kind == marklore_core::RawKind::Table {
                preview_cell_renderer(path, ctx)
            } else {
                None
            };
            let code_box: Option<Box<dyn Fn(&TextStyle) -> AnyElement>> =
                if *kind == marklore_core::RawKind::Code {
                    ctx.doc.code_at(path).map(|cb| {
                        let hl = crate::codeedit::highlight_code(cb.lang(), &cb.text);
                        let flat = Flat::from_code(&cb.text);
                        let p = path.clone();
                        let cb_cloned = cb.clone();
                        let formulas = ctx.formulas.clone();
                        let note_path = ctx.note_path.to_path_buf();
                        let ed_weak = ctx.ed_weak.clone();
                        let card = current_card_select();
                        let sel = card.as_ref().map(|c| c.selection.clone());
                        let pf = card.as_ref().map(|c| c.painted_flats.clone());
                        let hl_ref = card.as_ref().and_then(|c| c.hit_highlight.as_ref());
                        let hl_spec = flat_hit_highlight(&p, hl_ref);
                        let tint = anchor_target_tint(&p, ctx.target_path, hl_ref);
                        let box_fn: Box<dyn Fn(&TextStyle) -> AnyElement> =
                            Box::new(move |cs: &TextStyle| {
                                let code_style = crate::codeedit::readonly_code_style(cs);
                                let make_el = |no_wrap: bool| {
                                    PreviewFlatElement {
                                        flat: flat.clone(),
                                        path: p.clone(),
                                        style: code_style.clone(),
                                        formulas: formulas.clone(),
                                        note_path: note_path.clone(),
                                        ed_weak: ed_weak.clone(),
                                        images: None,
                                        code_highlights: Some(Rc::clone(&hl)),
                                        footnotes: None,
                                        ref_defs: None,
                                        align: TextAlign::Left,
                                        no_wrap,
                                        selection: sel.clone(),
                                        painted_flats: pf.clone(),
                                        hit_highlight: hl_spec.clone(),
                                        target_tint: tint,
                                        cell: Rc::new(RefCell::new(None)),
                                    }
                                    .into_any_element()
                                };
                                let ro_body = crate::codeedit::code_body_box(make_el(false)).into_any_element();
                                let ro_unwrapped = crate::codeedit::code_body_box_unwrapped(make_el(true)).into_any_element();
                                crate::rawdraw::codetoolbar::CodeCard {
                                    editor: None,
                                    path: p.clone(),
                                    editable: false,
                                    paint_rev: 0,
                                    cb: cb_cloned.clone(),
                                    flat: flat.clone(),
                                    highlights: Rc::clone(&hl),
                                    style: cs.clone(),
                                    ro_body: Some(ro_body),
                                    ro_unwrapped_body: Some(ro_unwrapped),
                                }
                                .into_any_element()
                            });
                        box_fn
                    })
                } else {
                    None
                };
            rawdraw::render_with_hits(
                max_width,
                path,
                *kind,
                source,
                style,
                ctx.formulas,
                ctx.images,
                None,
                None,
                cells,
                None,
                code_box.as_deref(),
                window,
            )
            .unwrap_or_else(|| {
                div()
                    .font(style.mono.clone())
                    .text_size(style.size * 0.85)
                    .text_color(style.muted)
                    .child(source.clone())
                    .into_any_element()
            })
        }
    }
}

fn preview_cell_renderer(
    table: &TextPath,
    ctx: &PreviewRenderCtx<'_>,
) -> Option<crate::tablecell::CellBox> {
    let (rows, cols) = ctx.doc.table_cells(table)?;
    let flats: Vec<Vec<Option<Flat>>> = (0..rows)
        .map(|r| {
            (0..cols)
                .map(|c| ctx.doc.flat(&TextPath { cell: Some((r, c)), ..table.clone() }))
                .collect()
        })
        .collect();
    let table = table.clone();
    let formulas = ctx.formulas.clone();
    let note_path = ctx.note_path.to_path_buf();
    let ed_weak = ctx.ed_weak.clone();
    let images = ctx.images.cloned();
    let footnotes = ctx.footnotes.cloned();
    let ref_defs = Some(Arc::clone(ctx.doc.ref_defs_arc()));
    let card = current_card_select();
    let sel = card.as_ref().map(|c| c.selection.clone());
    let pf = card.as_ref().map(|c| c.painted_flats.clone());
    let hit_spec = card.and_then(|c| c.hit_highlight);
    let target_path = ctx.target_path.cloned();
    Some(Box::new(move |row, col, style, align, _| {
        let flat = flats
            .get(row)
            .and_then(|r| r.get(col))
            .and_then(|o| o.clone())
            .unwrap_or_else(|| Flat::from_inlines(&[]));
        let cell_path = TextPath { cell: Some((row, col)), ..table.clone() };
        PreviewFlatElement {
            flat,
            path: cell_path.clone(),
            style: style.clone(),
            formulas: formulas.clone(),
            note_path: note_path.clone(),
            ed_weak: ed_weak.clone(),
            images: images.clone(),
            code_highlights: None,
            footnotes: footnotes.clone(),
            ref_defs: ref_defs.clone(),
            align,
            no_wrap: false,
            selection: sel.clone(),
            painted_flats: pf.clone(),
            hit_highlight: flat_hit_highlight(&cell_path, hit_spec.as_ref()),
            target_tint: anchor_target_tint(&cell_path, target_path.as_ref(), hit_spec.as_ref()),
            cell: Rc::new(RefCell::new(None)),
        }
        .into_any_element()
    }))
}

fn preview_task_box(style: &TextStyle, done: bool) -> AnyElement {
    let n = f32::from(style.size);
    let side = px(0.95 * n);
    let b = div()
        .flex_none()
        .size(side)
        .rounded(px((0.15 * n).max(2.0)))
        .border_1()
        .flex()
        .items_center()
        .justify_center();
    if done {
        b.bg(style.caret)
            .border_color(style.caret)
            .font(style.font.clone())
            .text_color(crate::theme::palette().task_check_ink)
            .text_size(side * 0.8)
            .font_weight(FontWeight::BOLD)
            .child("✓")
            .into_any_element()
    } else {
        let p = crate::theme::palette();
        b.bg(p.task_box_bg)
            .border_color(p.task_box_border)
            .into_any_element()
    }
}

fn render_preview_list(
    items: &[ListItem],
    start: Option<u64>,
    base: &TextPath,
    max_width: Pixels,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let n = f32::from(style.size);
    let rs = crate::settings::current().reading_style;
    let nesting = base
        .steps
        .iter()
        .filter(|s| matches!(s, Step::List(_, _)))
        .count();
    let child_max_w = (max_width - px(1.6 * n)).max(px(120.0));
    let line = px(n * style.line_height);
    let mut col = div().flex().flex_col();
    for (i, item) in items.iter().enumerate() {
        let marker = match (item.task, start) {
            (Some(done), _) => preview_task_box(style, done),
            (None, Some(k)) => format!("{}.", k + i as u64).into_any_element(),
            (None, None) => ["•", "◦", "▪"][nesting.min(2)].into_any_element(),
        };
        let mut body = div().flex_1().min_w(px(0.0)).flex().flex_col();
        for (c, b) in item.blocks.iter().enumerate() {
            let mut p = base.clone();
            p.steps.push(Step::List(i, c));
            let gap = if c == 0 {
                0.0
            } else {
                crate::sections::list_child_gap(&item.blocks[c - 1], b, rs, n)
            };
            body = body.child(div().pt(px(gap)).child(render_preview_block_inner(
                b,
                &p,
                child_max_w,
                style,
                ctx,
                window,
            )));
        }
        col = col.child(
            div()
                .pt(px(if i == 0 {
                    0.0
                } else {
                    crate::sections::list_item_gap(&items[i - 1], item, rs, n)
                }))
                .flex()
                .flex_row()
                .items_start()
                .child(
                    div()
                        .flex_none()
                        .w(px(1.6 * n))
                        .h(line)
                        .pr(px(0.35 * n))
                        .flex()
                        .items_center()
                        .when(item.task.is_none(), |d| d.justify_end())
                        .when(item.task.is_some(), |d| d.pl(px((0.18 * n).max(2.0))))
                        .font(style.font.clone())
                        .text_size(style.size)
                        .text_color(style.color)
                        .child(marker),
                )
                .child(body),
        );
    }
    col.into_any_element()
}

fn render_read_only_flat(
    flat: Flat,
    style: &TextStyle,
    formulas: &Formulas,
    note_path: &Path,
    ed_weak: &WeakEntity<Editor>,
    footnotes: Option<&Arc<FootnoteIndex>>,
) -> AnyElement {
    PreviewFlatElement {
        flat,
        path: TextPath::top(0),
        style: style.clone(),
        formulas: formulas.clone(),
        note_path: note_path.to_path_buf(),
        ed_weak: ed_weak.clone(),
        images: None,
        code_highlights: None,
        footnotes: footnotes.cloned(),
        ref_defs: None,
        align: TextAlign::Left,
        no_wrap: false,
        selection: None,
        painted_flats: None,
        hit_highlight: None,
        target_tint: None,
        cell: Rc::new(RefCell::new(None)),
    }
    .into_any_element()
}

fn render_preview_flat_with(
    path: &TextPath,
    style: &TextStyle,
    ctx: &PreviewRenderCtx<'_>,
) -> AnyElement {
    let flat = ctx
        .doc
        .flat(path)
        .unwrap_or_else(|| Flat::from_inlines(&[]));
    let card = current_card_select();
    let hl_ref = card.as_ref().and_then(|c| c.hit_highlight.as_ref());
    let hit_highlight = flat_hit_highlight(path, hl_ref);
    let target_tint = anchor_target_tint(path, ctx.target_path, hl_ref);
    let (selection, painted_flats) = card
        .map_or((None, None), |c| (Some(c.selection), Some(c.painted_flats)));
    PreviewFlatElement {
        flat,
        path: path.clone(),
        style: style.clone(),
        formulas: ctx.formulas.clone(),
        note_path: ctx.note_path.to_path_buf(),
        ed_weak: ctx.ed_weak.clone(),
        images: ctx.images.cloned(),
        code_highlights: None,
        footnotes: ctx.footnotes.cloned(),
        ref_defs: Some(Arc::clone(ctx.doc.ref_defs_arc())),
        align: TextAlign::Left,
        no_wrap: false,
        selection,
        painted_flats,
        hit_highlight,
        target_tint,
        cell: Rc::new(RefCell::new(None)),
    }
    .into_any_element()
}

struct PreviewFlatElement {
    flat: Flat,
    path: TextPath,
    style: TextStyle,
    formulas: Formulas,
    note_path: PathBuf,
    ed_weak: WeakEntity<Editor>,
    images: Option<crate::images::ImageContext>,
    code_highlights: Option<Rc<Vec<crate::textblock::CodeSpan>>>,
    footnotes: Option<Arc<FootnoteIndex>>,
    ref_defs: Option<Arc<marklore_core::refdefs::RefDefs>>,
    align: TextAlign,
    no_wrap: bool,
    selection: Option<Rc<RefCell<Option<interact::PreviewSelection>>>>,
    painted_flats: Option<Rc<RefCell<interact::PaintedFlats>>>,
    hit_highlight: Option<(Arc<super::prep::PeekHitHighlight>, gpui::Hsla)>,
    target_tint: Option<gpui::Hsla>,
    cell: Rc<RefCell<Option<Rc<BlockLayout>>>>,
}

impl Element for PreviewFlatElement {
    type RequestLayoutState = ();
    /// The layout, the images' cards, and where the cursor changes: the text to select, then each link.
    type PrepaintState = Option<(Rc<BlockLayout>, Vec<AnyElement>, Vec<(CursorStyle, gpui::Hitbox)>)>;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        let mut st = gpui::Style::default();
        let no_wrap = self.no_wrap;
        if no_wrap {
            st.size.width = gpui::Length::Auto;
            st.flex_shrink = 0.0;
        } else {
            st.size.width = gpui::relative(1.0).into();
        }
        let flat = self.flat.clone();
        let path = self.path.clone();
        let style = self.style.clone();
        let formulas = self.formulas.clone();
        let images = self.images.clone();
        let code_hl = self.code_highlights.clone();
        let footnotes = self.footnotes.clone();
        let ref_defs = self.ref_defs.clone();
        let align = self.align;
        let cell = self.cell.clone();
        let id = window.request_measured_layout(st, move |known, available, window, cx| {
            let lay = if no_wrap {
                Rc::new(crate::textblock::layout_read_only_code_unwrapped(
                    &flat,
                    &style,
                    &formulas,
                    code_hl.as_deref().map(Vec::as_slice),
                    window,
                ))
            } else {
                let width = match known.width {
                    Some(w) => w,
                    None => match available.width {
                        gpui::AvailableSpace::Definite(w) => w,
                        _ => return size(px(0.0), px(0.0)),
                    },
                };
                let fn_ref = footnotes.as_deref().map(|f| (f, true));
                let mut do_layout = || {
                    crate::textblock::layout_read_only_at(
                        &flat,
                        Some(&path),
                        &style,
                        width,
                        &formulas,
                        images.as_ref().map(|c| (c, &*cx)),
                        code_hl.as_deref().map(Vec::as_slice),
                        fn_ref,
                        &[],
                        align,
                        window,
                    )
                };
                Rc::new(match ref_defs.as_ref() {
                    Some(r) => marklore_core::read::with_ref_defs_arc(r, do_layout),
                    None => do_layout(),
                })
            };
            let h = lay.height;
            let measured_w = if no_wrap {
                lay.content_width()
            } else {
                lay.width
            };
            *cell.borrow_mut() = Some(lay);
            size(measured_w, h)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let current = self.cell.borrow().clone();
        let lay = match current {
            Some(l) if self.no_wrap || l.width == bounds.size.width => l,
            _ if self.no_wrap => Rc::new(crate::textblock::layout_read_only_code_unwrapped(
                &self.flat,
                &self.style,
                &self.formulas,
                self.code_highlights.as_deref().map(Vec::as_slice),
                window,
            )),
            _ => {
                let fn_ref = self.footnotes.as_deref().map(|f| (f, true));
                let mut do_layout = || {
                    crate::textblock::layout_read_only_at(
                        &self.flat,
                        Some(&self.path),
                        &self.style,
                        bounds.size.width,
                        &self.formulas,
                        self.images.as_ref().map(|c| (c, &*cx)),
                        self.code_highlights.as_deref().map(Vec::as_slice),
                        fn_ref,
                        &[],
                        self.align,
                        window,
                    )
                };
                Rc::new(match self.ref_defs.as_ref() {
                    Some(r) => marklore_core::read::with_ref_defs_arc(r, do_layout),
                    None => do_layout(),
                })
            }
        };
        let mut cursors = Vec::new();
        if self.selection.is_some() {
            let hb = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
            cursors.push((CursorStyle::IBeam, hb));
        }
        for (range, _) in &lay.links {
            for r in lay.rects(range.clone()) {
                let hb = window.insert_hitbox(
                    Bounds {
                        origin: bounds.origin + r.origin,
                        size: r.size,
                    },
                    gpui::HitboxBehavior::Normal,
                );
                cursors.push((CursorStyle::PointingHand, hb));
            }
        }
        let cards = self
            .images
            .as_ref()
            .map(|ctx| lay.prepaint_images(&ctx.store, &self.path, bounds.origin, window, cx))
            .unwrap_or_default();
        Some((lay, cards, cursors))
    }

    fn paint(
        &mut self,
        _id: Option<&gpui::GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _rl: &mut Self::RequestLayoutState,
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((lay, cards, cursors)) = state else {
            return;
        };
        let lay = lay.clone();
        for (style, hb) in cursors.iter() {
            window.set_cursor_style(*style, hb);
        }
        if let Some(pf) = &self.painted_flats {
            pf.borrow_mut().record((self.path.clone(), bounds, lay.clone()));
        }
        lay.paint_backgrounds(bounds.origin, lay.width, TextAlign::Left, window, cx);
        if let Some((hl, bg)) = &self.hit_highlight {
            for r in super::prep::find_inline_hit_ranges(&self.flat, hl) {
                for b in lay.rects(r) {
                    window.paint_quad(fill(
                        Bounds { origin: bounds.origin + b.origin, size: b.size },
                        *bg,
                    ));
                }
            }
        } else if let Some(bg) = self.target_tint {
            for b in lay.rects(0..self.flat.text.len()) {
                window.paint_quad(fill(
                    Bounds { origin: bounds.origin + b.origin, size: b.size },
                    bg,
                ));
            }
        }
        if let Some(sel_rc) = &self.selection
            && let Some(sel) = sel_rc.borrow().as_ref()
            && let Some(r) = sel.range_for(&self.path, lay.len())
        {
            for b in lay.rects(r) {
                window.paint_quad(fill(
                    Bounds { origin: bounds.origin + b.origin, size: b.size },
                    self.style.selection,
                ));
            }
        }
        lay.paint_foregrounds(bounds.origin, lay.width, TextAlign::Left, window, cx);
        for card in cards {
            card.paint(window, cx);
        }
        if self.painted_flats.is_some() {
            return;
        }
        let note_path = self.note_path.clone();
        let ed_weak = self.ed_weak.clone();
        // Only the part shown takes a click (not a table's part scrolled out
        // of view or past the card's edge, nor one under a panel); drawn with
        // the card showing, a press after the card went (the editor's capture)
        // does nothing.
        let shown = bounds.intersect(&window.content_mask().bounds);
        let links: Vec<_> =
            cursors.iter().filter(|(style, _)| *style == CursorStyle::PointingHand).map(|(_, hit)| hit.clone()).collect();
        let card_shown = ed_weak.upgrade().is_some_and(|ed| ed.read(cx).is_preview_visible(cx));
        window.on_mouse_event(move |ev: &gpui::MouseDownEvent, phase, window, cx| {
            if phase == gpui::DispatchPhase::Bubble
                && matches!(ev.button, MouseButton::Left | MouseButton::Middle)
                && shown.contains(&ev.position)
                && links.iter().any(|link| link.is_hovered_at(ev.position, window))
            {
                if let Some((_, meta, _)) = lay.link_at(ev.position - bounds.origin) {
                    let dest = meta.dest.clone();
                    let note_path = note_path.clone();
                    let disposition = OpenDisposition::of_press(ev);
                    if let Some(ed) = ed_weak.upgrade() {
                        ed.update(cx, |e, cx| {
                            if !e.is_preview_visible(cx) {
                                if !card_shown {
                                    e.open_link(&dest, disposition, window, cx);
                                }
                                return;
                            }
                            e.dismiss_link_preview(true, cx);
                            match resolve_link(&note_path, &dest) {
                                ResolvedLink::Web(url) => e.confirm_external_link(url, window, cx),
                                ResolvedLink::Heading { anchor } => {
                                    let target = OpenTarget::Note { path: note_path.clone(), anchor: Some(anchor) };
                                    e.emit_event(EditorEvent::Open { target, disposition }, cx);
                                }
                                resolved @ (ResolvedLink::Note { .. }
                                | ResolvedLink::Folder { .. }
                                | ResolvedLink::LocalFile { .. }
                                | ResolvedLink::MissingLocalFile { .. }
                                | ResolvedLink::BlockedExecutable { .. }) => {
                                    e.open_resolved_link(resolved, disposition, window, cx);
                                }
                                _ => {}
                            }
                        });
                    }
                }
            }
        });
    }
}
