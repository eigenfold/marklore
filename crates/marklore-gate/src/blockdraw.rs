//! How the blocks of a note are drawn in every view: the editor, the link
//! preview, the tab preview, the review page and raw HTML. A view hands over
//! its texts and what a click does; the look and the motion are here.
//!
//! A `<details>` fold (`DESIGN.md` §15.5) is a borderless body block: a `12 px`
//! arrow in a `24×24` box at the text start, the summary and the open body
//! indented by `DETAILS_INSET`, and a faint guide line under the arrow.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Div, ElementId, EntityId, FontWeight, Hsla, MouseButton, Pixels, SharedString, TextAlign,
    Window, canvas, div, px, svg,
};
use marklore_core::codeblock::CodeBlock;
use marklore_core::edit::{Step, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::images::ImageAlign;
use marklore_core::details::Fold;
use marklore_core::rawview::{WrapAlign, block_wrapper_aligns, entry_wrapper_aligns};
use marklore_core::{Block, Document, Inline, ListItem, RawKind};

use crate::codeedit::CodeBox;
use crate::images::{IMG_GAP_Y, ImageContext};
use crate::linkpreview::{PreviewHost, wrap_preview_target};
use crate::motion::{FoldClip, FoldKey, fold_cancel, fold_record_open_height, fold_state};
use crate::rawdraw::codetoolbar::CodeLook;
use crate::rawdraw::html::{RawEditor, RawHost};
use crate::rawdraw::{self, NoteTable, RawHitMap, RawMarksCtx, TableHits, TablePins};
use crate::shell_style::{radius, space};
use crate::tablecell::CellBox;
use crate::textblock::{Formulas, TextStyle};

/// The least width of the content of a list item, a quote, a fold or a
/// footnote: nesting deeper runs out of the column instead of into nothing.
pub(crate) const NESTED_MIN_W: f32 = 40.0;

/// The width inside a block `outer` wide whose marker and padding take `taken`.
pub(crate) fn nested_width(outer: Pixels, taken: Pixels) -> Pixels {
    (outer - taken).max(px(NESTED_MIN_W))
}

/// What was painted of each text of a read-only note, for the tests.
#[cfg(all(test, feature = "shot"))]
pub(crate) mod painted {
    use super::*;
    use crate::textblock::BlockLayout;

    pub(crate) struct PaintedText {
        pub bounds: Bounds<Pixels>,
        /// The part of the window it was painted in.
        pub mask: Bounds<Pixels>,
        pub style: TextStyle,
        pub lay: Rc<BlockLayout>,
    }

    thread_local! {
        static TEXTS: RefCell<HashMap<TextPath, PaintedText>> = RefCell::new(HashMap::new());
    }

    pub(crate) fn record(path: &TextPath, bounds: Bounds<Pixels>, style: &TextStyle, lay: &Rc<BlockLayout>, window: &Window) {
        let mask = window.content_mask().bounds;
        let painted = PaintedText { bounds, mask, style: style.clone(), lay: Rc::clone(lay) };
        TEXTS.with(|texts| texts.borrow_mut().insert(path.clone(), painted));
    }

    /// The texts painted since the last call.
    pub(crate) fn take() -> HashMap<TextPath, PaintedText> {
        TEXTS.with(RefCell::take)
    }
}

const DETAILS_HIT: f32 = 24.0;
const DETAILS_HALF_HIT: f32 = DETAILS_HIT / 2.0;
/// Left indent of the summary and of the open body: the arrow's hit box.
pub(crate) const DETAILS_INSET: f32 = DETAILS_HIT;
/// Centre of the arrow and of the guide line, from the text start.
const DETAILS_AXIS: f32 = DETAILS_HALF_HIT;
const DETAILS_MARK: f32 = 12.0;
const DETAILS_GUIDE_GAP: f32 = 12.0;
const DETAILS_GUIDE_W: f32 = 1.0;
const DETAILS_TRI_RIGHT: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 12"><path fill="black" d="M4 2.5 10 6 4 9.5Z"/></svg>"#;

fn details_guide_ink(p: &crate::theme::Palette, active: bool) -> Hsla {
    p.reading_ink.opacity(if active { 0.28 } else { 0.12 })
}

/// Left and top of the guide line under an arrow on a line `line_px` high.
fn details_guide_rect(line_px: f32) -> (f32, f32) {
    (DETAILS_AXIS - DETAILS_GUIDE_W * 0.5, line_px * 0.5 + DETAILS_GUIDE_GAP)
}

/// Shared metrics of a blockquote container so drawing and height estimation agree.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuoteMetrics {
    pub bar_w: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub gap: f32,
}

impl QuoteMetrics {
    pub(crate) fn inner_w(&self, outer_w: f32) -> f32 {
        f32::from(nested_width(px(outer_w), px(self.bar_w + self.pad_x * 2.0)))
    }
}

pub(crate) fn quote_metrics(font_px: f32) -> QuoteMetrics {
    QuoteMetrics {
        bar_w: space::S1,
        pad_x: font_px * 1.15,
        pad_y: font_px * 0.6,
        gap: font_px * 0.55,
    }
}

/// Gaps above and after `child` inside a column, and whether it is a pure image block.
pub(crate) fn column_block_gaps(child: &Block, font_px: f32, html_image_line: impl FnOnce(&str) -> bool) -> (f32, f32, bool) {
    let image = matches!(child, Block::Paragraph(inl) if marklore_core::images::is_image_line(inl))
        || matches!(child, Block::Raw { kind: RawKind::Html, source, .. } if html_image_line(source));
    let (above, after) = if image { (IMG_GAP_Y, IMG_GAP_Y) } else { (0.0, font_px) };
    (above, after, image)
}

const FOOTNOTE_DEF_SCALE: f32 = 0.85;
const FOOTNOTE_DEF_LH: f32 = 1.6;
const FOOTNOTE_DEF_PAD_X: f32 = 10.0;
const FOOTNOTE_DEF_PAD_Y: f32 = 6.0;

/// Height of an inline footnote definition pill shown in Edit mode.
pub(crate) fn footnote_def_height(source: &str, font_px: f32, width: f32) -> f32 {
    let size = font_px * FOOTNOTE_DEF_SCALE;
    let inner_w = (width - 2.0 * FOOTNOTE_DEF_PAD_X).max(size);
    let rows = crate::sections::code_rows(source, Some(inner_w / size.max(1.0))) as f32;
    2.0 * FOOTNOTE_DEF_PAD_Y + rows * size * FOOTNOTE_DEF_LH
}

/// The space above each block of an open body for `style`.
pub(crate) fn details_body_gap_for(n: f32, style: crate::settings::ReadingStyle) -> f32 {
    match style {
        crate::settings::ReadingStyle::Compact => 0.95 * n,
        crate::settings::ReadingStyle::Relaxed => 1.15 * n,
        _ => n,
    }
}

/// The space above each block of an open body.
fn details_body_gap(n: f32) -> f32 {
    let style = crate::settings::with_current(|s| s.reading_style);
    details_body_gap_for(n, style)
}

/// The view whose folds move, and the revision of the note it shows: a height
/// measured in another one says nothing about this one.
#[derive(Clone, Copy)]
pub(crate) struct FoldOwner {
    pub(crate) owner: EntityId,
    pub(crate) doc_rev: u64,
}

pub(crate) type FoldToggle = Rc<dyn Fn(&mut Window, &mut App)>;
type FoldHits = Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>;

/// What a view says about a fold it draws.
pub(crate) struct DetailsFrame<'a> {
    /// Unlike that of every other fold in the same view.
    pub(crate) key: String,
    pub(crate) style: &'a TextStyle,
    pub(crate) folded: bool,
    /// The caret is in the fold: its guide line is stronger.
    pub(crate) active: bool,
    pub(crate) on_toggle: Option<FoldToggle>,
    /// Where the painted arrow is recorded, and under which path.
    pub(crate) marker_hits: Option<(FoldHits, TextPath)>,
    /// Under which key the body moves (`motion::fold_start`); `None` where a
    /// fold does not move: the body is there or not.
    pub(crate) motion: Option<(FoldOwner, TextPath)>,
    /// Told the boxes of the body's blocks whenever they are laid out at rest.
    pub(crate) on_rows: Option<Box<dyn Fn(&[Bounds<Pixels>])>>,
}

/// A fold: its arrow, the summary, the body and the guide line. `body` draws
/// the blocks of the body and is asked only when one can be seen; while the
/// fold moves it is given the height that is in view.
pub(crate) fn details_frame(
    frame: DetailsFrame<'_>,
    summary: Option<AnyElement>,
    body: impl FnOnce(Option<f32>) -> Vec<AnyElement>,
) -> AnyElement {
    let DetailsFrame { key, style, folded, active, on_toggle, marker_hits, motion, on_rows } = frame;
    let n = f32::from(style.size);
    let line = px(n * style.line_height);
    let palette = crate::theme::palette();
    let (muted, accent) = (style.muted, palette.accent);

    let marker_id: ElementId = SharedString::from(format!("{key}:btn")).into();
    let arrow_id: ElementId = SharedString::from(format!("{key}:arrow")).into();
    let group: SharedString = key.into();
    let group_hover = group.clone();
    let mut marker = div()
        .id(marker_id)
        .group(group)
        .absolute()
        .left(px(0.0))
        .top(px(f32::from(line) * 0.5 - DETAILS_HALF_HIT))
        .size(px(DETAILS_HIT))
        .child(
            div()
                .absolute()
                .left(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .top(px(DETAILS_HALF_HIT - DETAILS_MARK * 0.5))
                .size(px(DETAILS_MARK))
                .child(crate::motion::disclosure(arrow_id, !folded, move |_| {
                    svg()
                        .data(DETAILS_TRI_RIGHT)
                        .size(px(DETAILS_MARK))
                        .text_color(muted)
                        .group_hover(group_hover, move |s| s.text_color(accent))
                })),
        );
    if let Some(toggle) = on_toggle {
        marker = marker.cursor_pointer().on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            toggle(window, cx);
        });
    }
    if let Some((hits, path)) = marker_hits {
        marker = marker.child(
            canvas(|_, _, _| (), move |bounds, _, _, _| hits.borrow_mut().push((path, bounds)))
                .absolute()
                .inset_0(),
        );
    }

    let moving = motion.as_ref().and_then(|(owner, path)| {
        let fold = FoldKey::Details(path.clone());
        let step = fold_state(owner.owner, &fold)?;
        if step.target_expanded == folded {
            // Folded or unfolded since by something else than a click.
            fold_cancel(owner.owner, &fold);
            return None;
        }
        Some(step)
    });
    let in_view = moving.map_or(!folded, |step| step.cur_h > 0.5);
    let measured = moving.is_some_and(|step| step.need_measure);
    let room = moving
        .filter(|step| !step.need_measure)
        .map(|step| (step.cur_h + 48.0).min(step.viewport_h + 40.0));
    let blocks = if in_view || measured { body(room) } else { Vec::new() };

    let guide = (in_view && !blocks.is_empty()).then(|| {
        let (left, top) = details_guide_rect(f32::from(line));
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .bottom_0()
            .w(px(DETAILS_GUIDE_W))
            .bg(details_guide_ink(palette, active))
    });
    let gap = px(details_body_gap(n));
    let mut col = div()
        .w_full()
        .pl(px(DETAILS_INSET))
        .flex()
        .flex_col()
        .children(blocks.into_iter().map(|block| div().pt(gap).child(block)));
    if moving.is_none()
        && let Some(on_rows) = on_rows
    {
        col = col.on_children_prepainted(move |boxes, _, _| on_rows(&boxes));
    }
    let body = match (motion, moving) {
        (Some((owner, path)), Some(step)) => {
            Some(FoldClip::new(owner.owner, FoldKey::Details(path), step, col.into_any_element()).into_any_element())
        }
        (Some((owner, path)), None) if !folded => {
            let record = canvas(
                move |bounds, _, _| {
                    let height = f32::from(bounds.size.height);
                    fold_record_open_height(owner.owner, owner.doc_rev, FoldKey::Details(path), height);
                },
                |_, _, _, _| {},
            );
            Some(div().relative().w_full().child(col).child(record.absolute().inset_0()).into_any_element())
        }
        _ => (!folded).then(|| col.into_any_element()),
    };

    div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .relative()
                .w_full()
                .pl(px(DETAILS_INSET))
                .min_h(line)
                .children(summary)
                .child(marker),
        )
        .children(body)
        .children(guide)
        .into_any_element()
}

/// The blocks of the body of the fold at `path` (its children after the
/// summary), each drawn by `draw` with its index and its path: all of them, or
/// as many as are needed to fill `room`. Those `skip` names are left out.
fn body_blocks(
    children: &[Block],
    path: &TextPath,
    style: &TextStyle,
    width: Pixels,
    room: Option<f32>,
    view: &crate::sections::EstimateView<'_>,
    skip: impl Fn(&Block, &TextPath) -> bool,
    mut draw: impl FnMut(usize, &Block, &TextPath) -> AnyElement,
) -> Vec<AnyElement> {
    let n = f32::from(style.size);
    let est = room.map(|_| crate::sections::EstimateStyle::current(n, style.line_height));
    let gap = est.as_ref().map_or(0.0, |est| details_body_gap_for(n, est.reading_style));
    let mut out = Vec::new();
    let mut filled = 0.0f32;
    for (i, child) in children.iter().enumerate().skip(1) {
        if room.is_some_and(|room| !out.is_empty() && filled >= room) {
            break;
        }
        let mut child_path = path.clone();
        child_path.steps.push(Step::Details(i));
        if skip(child, &child_path) {
            continue;
        }
        out.push(draw(i, child, &child_path));
        if let (Some(room), Some(est)) = (room, est.as_ref()) {
            let left = (room - filled - gap).max(0.0);
            filled += gap
                + crate::sections::block_height_hint_capped(
                    child,
                    child_path,
                    est,
                    f32::from(width),
                    view,
                    Some(left),
                );
        }
    }
    out
}

/// What a block is drawn with, beside its view.
#[derive(Clone, Copy)]
pub(crate) struct DrawCtx<'a> {
    pub(crate) style: &'a TextStyle,
    pub(crate) max_width: Pixels,
    /// How the HTML tags around the block align it.
    pub(crate) wrap: WrapAlign,
    /// The height in view while what holds the block moves; `None` at rest.
    pub(crate) room: Option<f32>,
}

/// What a view adds to a raw block (code, a table, HTML).
#[derive(Default)]
pub(crate) struct RawParts<'a> {
    pub(crate) images: Option<Cow<'a, ImageContext>>,
    pub(crate) hits: Option<&'a RawHitMap>,
    pub(crate) marks: Option<RawMarksCtx<'a>>,
    pub(crate) doc_rev: Option<u64>,
    pub(crate) table_hits: Option<&'a TableHits>,
    pub(crate) note: Option<Rc<NoteTable>>,
    pub(crate) cells: Option<CellBox>,
    pub(crate) code: Option<CodeBox>,
    pub(crate) editor: Option<RawEditor>,
}

/// A view that shows blocks of a note: its texts, and what a click does. A
/// method with a body is for what only some views have; none of them says which
/// view it is.
pub(crate) trait BlockHost {
    fn doc(&self) -> &Document;
    fn formulas(&self) -> &Formulas;
    fn footnotes(&self) -> Option<&Arc<FootnoteIndex>>;
    fn raw_texts(&self, _path: &TextPath, kind: RawKind, source: &str) -> Rc<marklore_core::rawview::RawTexts> {
        #[cfg(test)]
        marklore_core::edit::raw_source_lookups::count();
        marklore_core::rawview::raw_texts_cached(kind, source)
    }
    /// Footnote numbers read as links.
    fn is_read(&self) -> bool;
    /// Whether footnote definitions are hidden where written (true in Read view
    /// and note previews; false inside the footnote list/preview itself).
    fn hide_footnote_defs(&self) -> bool {
        self.is_read()
    }
    /// `Some(num)` when drawing the body of footnote `num` (`1`-based).
    fn footnote_owner(&self) -> Option<usize> {
        None
    }

    /// The text at `path`.
    fn text(&self, path: &TextPath, style: TextStyle, align: TextAlign, image_align: Option<ImageAlign>) -> AnyElement;
    /// `face` is the box of the task `item_ix` of the list at `list_path`.
    fn task_box(&self, _list_path: &TextPath, _item_ix: usize, _done: bool, face: Div, _window: &mut Window) -> AnyElement {
        face.into_any_element()
    }
    /// The fold at `path`: whether it is folded, and what its arrow does.
    fn details<'a>(&self, path: &TextPath, fold: &Fold, style: &'a TextStyle) -> DetailsFrame<'a>;
    /// How the code block at `path` is shown.
    fn code_look(
        &self,
        _path: &TextPath,
        block: &CodeBlock,
        _id: Option<marklore_core::BlockId>,
        style: &TextStyle,
    ) -> CodeLook {
        CodeLook::read_only(block, f32::from(style.size), 0.0, style.page_scale)
    }
    /// How a code block inside raw HTML at `path` is shown (never editable or a diagram).
    fn raw_code_look(&self, path: &TextPath, block: &CodeBlock, style: &TextStyle) -> CodeLook {
        CodeLook {
            viewport_h: None,
            diagram_owner: None,
            ..self.code_look(path, block, None, style)
        }
    }
    /// Whether the `<details>` fold at `path` is currently collapsed.
    fn details_folded(&self, _path: &TextPath, default_folded: bool) -> bool {
        default_folded
    }
    /// The link preview card owning this view, if any.
    fn preview_peek(&self) -> Option<gpui::WeakEntity<crate::linkpreview::NotePeek>> {
        None
    }
    /// The divider being dragged between two columns, and their shares.
    fn dragged_column_shares(&self, _path: &TextPath) -> Option<(usize, [f32; 2])> {
        None
    }
    /// `row` holds the columns, one under the other unless `side_by_side`.
    fn wrap_columns(&self, _path: &TextPath, _side_by_side: bool, row: Div) -> Div {
        row
    }
    /// The block shown as its source, open for editing.
    fn open_source(&self, _block: &Block, _path: &TextPath, _style: &TextStyle) -> Option<AnyElement> {
        None
    }
    /// The formula being typed for the one at `path`.
    fn typed_math(&self, _path: &TextPath) -> Option<&str> {
        None
    }
    /// Unlike that of every other formula in the same view.
    fn math_id(&self, path: &TextPath) -> String;
    fn wrap_math(&self, _path: &TextPath, frame: Div) -> AnyElement {
        frame.into_any_element()
    }
    /// The card of the note's properties.
    fn frontmatter(&self, path: &TextPath, source: &str, style: &TextStyle, window: &Window) -> AnyElement;
    /// `pill` is the source of a footnote's definition where it is written.
    fn wrap_footnote_def(&self, _path: &TextPath, pill: Div) -> AnyElement {
        pill.into_any_element()
    }
    /// A block drawn as a diagram, or `Err` with the message under its source.
    fn diagram(
        &self,
        path: &TextPath,
        kind: RawKind,
        source: &str,
        ctx: DrawCtx<'_>,
        window: &mut Window,
    ) -> Result<AnyElement, Option<String>>;
    fn raw_parts(&self, path: &TextPath, kind: RawKind, style: &TextStyle) -> RawParts<'_>;
    /// The rows drawn wherever they are of the table at `path`, the note's own
    /// or one inside a raw block.
    fn table_pins(&self, _path: &TextPath) -> TablePins {
        TablePins::default()
    }
    /// The raw block these blocks are read from.
    fn within_raw(&self) -> Option<&RawHost<'_>> {
        None
    }
    fn wrap_raw(&self, _path: &TextPath, el: AnyElement) -> AnyElement {
        el
    }
    /// Any block, drawn: what lies over it or beside it in this view.
    fn wrap_node(&self, _block: &Block, _path: &TextPath, _style: &TextStyle, el: AnyElement) -> AnyElement {
        el
    }
}

/// The block at `path` and all that is in it.
pub(crate) fn render_block(
    host: &dyn BlockHost,
    block: &Block,
    path: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    in_note(host, || draw_block(host, block, path, ctx, window))
}

/// The item `i` of the list at `base` on its own, for a view with a row for each item.
pub(crate) fn render_list_item(
    host: &dyn BlockHost,
    items: &[ListItem],
    i: usize,
    start: Option<u64>,
    base: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    in_note(host, || draw_list_item(host, items, i, start, base, ctx, window))
}

/// Raw blocks look up the note's link targets and footnotes in here.
fn in_note(host: &dyn BlockHost, draw: impl FnOnce() -> AnyElement) -> AnyElement {
    let ref_defs = Arc::clone(host.doc().ref_defs_arc());
    rawdraw::with_doc_ctx(Some(ref_defs), host.footnotes().map(Arc::clone), host.is_read(), draw)
}

/// Whether the block at `path` is a footnote definition hidden at its inline
/// site (shown once in the footnote list at the end instead).
pub(crate) fn is_hidden_footnote_def_in(
    footnotes: Option<&marklore_core::footnotes::FootnoteIndex>,
    hide_footnote_defs: bool,
    block: &Block,
    path: &TextPath,
) -> bool {
    hide_footnote_defs
        && matches!(block, Block::Raw { kind: RawKind::Other, source, .. } if marklore_core::footnotes::is_footnote_def_source(source))
        && footnotes.is_some_and(|fns| fns.is_def_path(path))
}

/// Whether the block at `path` is a footnote definition hidden at its inline
/// site by `host` (shown once in the footnote list at the end instead).
pub(crate) fn is_hidden_footnote_def(host: &dyn BlockHost, block: &Block, path: &TextPath) -> bool {
    is_hidden_footnote_def_in(
        host.footnotes().map(Arc::as_ref),
        host.hide_footnote_defs(),
        block,
        path,
    )
}

/// Minimum height of a list item row (the marker box height).
pub(crate) fn list_item_min_height(font_px: f32, line_height: f32) -> f32 {
    font_px * line_height
}

/// Iterates the visible child blocks of a list item in order, skipping hidden
/// footnote definitions and passing the exact gap before each visible child.
/// Stops early if `visit` returns `false`.
pub(crate) fn for_each_visible_list_child<'a>(
    item: &'a ListItem,
    item_ix: usize,
    base: &TextPath,
    footnotes: Option<&marklore_core::footnotes::FootnoteIndex>,
    hide_footnote_defs: bool,
    reading_style: crate::settings::ReadingStyle,
    font_px: f32,
    mut visit: impl FnMut(usize, &'a Block, &TextPath, f32) -> bool,
) {
    let mut prev_shown: Option<&'a Block> = None;
    let mut child_path = base.clone();
    for (c, child) in item.blocks.iter().enumerate() {
        child_path.steps.push(Step::List(item_ix, c));
        if is_hidden_footnote_def_in(footnotes, hide_footnote_defs, child, &child_path) {
            child_path.steps.pop();
            continue;
        }
        let gap = prev_shown
            .map_or(0.0, |prev| crate::sections::list_child_gap(prev, child, reading_style, font_px));
        let go = visit(c, child, &child_path, gap);
        child_path.steps.pop();
        prev_shown = Some(child);
        if !go {
            break;
        }
    }
}

pub(crate) fn draw_block(
    host: &dyn BlockHost,
    block: &Block,
    path: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let el = draw_leaf(host, block, path, ctx, window);
    host.wrap_node(block, path, ctx.style, el)
}

/// `child`, which is at `step` in the block at `parent`.
pub(crate) fn draw_child(
    host: &dyn BlockHost,
    child: &Block,
    parent: &TextPath,
    step: Step,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let mut path = parent.clone();
    path.steps.push(step);
    draw_block(host, child, &path, ctx, window)
}

/// The quote at `path`, which holds `children`.
pub(crate) fn draw_quote(
    host: &dyn BlockHost,
    children: &[Block],
    path: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let DrawCtx { style, max_width, wrap, .. } = ctx;
    let n = f32::from(style.size);
    let p = crate::theme::palette();
    let qm = quote_metrics(n);
    let inner_w = px(qm.inner_w(f32::from(max_width)));
    let wraps = block_wrapper_aligns(children, wrap);
    let mut content = div().flex_1().min_w(px(0.0)).py(px(qm.pad_y)).px(px(qm.pad_x)).flex().flex_col().gap(px(qm.gap));
    let mut shown = 0usize;
    for (i, (child, wrap)) in children.iter().zip(wraps).enumerate() {
        let mut child_path = path.clone();
        child_path.steps.push(Step::Quote(i));
        if is_hidden_footnote_def(host, child, &child_path) {
            continue;
        }
        let ctx = DrawCtx { max_width: inner_w, wrap, ..ctx };
        content = content.child(draw_block(host, child, &child_path, ctx, window));
        shown += 1;
    }
    if shown == 0 {
        content = content.child(div().h(style.size * style.line_height));
    }
    div()
        .w_full()
        .flex()
        .flex_row()
        .bg(p.bq_bg)
        .rounded_r(px(radius::SM))
        .overflow_hidden()
        .child(div().w(px(qm.bar_w)).flex_none().bg(p.accent))
        .child(content)
        .into_any_element()
}

/// The columns at `path`: the share of the width each asks for, and its blocks.
pub(crate) fn draw_columns(
    host: &dyn BlockHost,
    cols: &[(Option<f32>, &[Block])],
    path: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let n = f32::from(ctx.style.size);
    let room = f32::from(ctx.max_width);
    let mut shares: Vec<Option<f32>> = cols.iter().map(|(share, _)| *share).collect();
    if let Some((left, pair)) = host.dragged_column_shares(path)
        && left + 1 < shares.len()
    {
        shares[left..left + 2].copy_from_slice(&pair.map(Some));
    }
    let (widths, stacked) = marklore_core::columns::widths(&shares, room);
    let total_share: f32 = shares.iter().map(|s| s.unwrap_or(50.0).max(0.0)).sum();
    let row = div().w_full().flex().items_start();
    let mut row = if stacked { row.flex_col() } else { row.flex_row().gap_x(px(room * 0.04)) };
    for (col_ix, ((_, blocks), w)) in cols.iter().zip(widths).enumerate() {
        let grow = if total_share > 0.0 { shares[col_ix].unwrap_or(50.0).max(0.0) } else { 1.0 };
        let mut col = if stacked { div().w_full() } else { div().flex_grow(grow).flex_shrink_1().flex_basis(px(0.0)) }
            .min_w(px(0.0))
            .flex()
            .flex_col();
        let wraps = block_wrapper_aligns(blocks, ctx.wrap);
        let mut below = 0.0f32;
        let mut first_shown = true;
        let last_shown = blocks
            .iter()
            .enumerate()
            .rev()
            .find(|(i, child)| {
                let mut cp = path.clone();
                cp.steps.push(Step::Column(col_ix, *i));
                !is_hidden_footnote_def(host, child, &cp)
            })
            .map(|(i, _)| i);
        for (i, (child, wrap)) in blocks.iter().zip(wraps).enumerate() {
            let mut child_path = path.clone();
            child_path.steps.push(Step::Column(col_ix, i));
            if is_hidden_footnote_def(host, child, &child_path) {
                continue;
            }
            let (above, after, image) =
                column_block_gaps(child, n, |source| host.raw_texts(&child_path, RawKind::Html, source).is_image_line());
            let top = if first_shown { 0.0 } else { above.max(below) };
            first_shown = false;
            let ctx = DrawCtx { max_width: px(w), wrap, ..ctx };
            let el = draw_block(host, child, &child_path, ctx, window);
            col = col.child(div().w_full().mt(px(top)).child(el));
            below = if Some(i) == last_shown && !image { 0.0 } else { after };
        }
        if below > 0.0 {
            col = col.child(div().w_full().h(px(below)));
        }
        row = row.child(col);
    }
    host.wrap_columns(path, !stacked, row).into_any_element()
}

fn draw_leaf(
    host: &dyn BlockHost,
    block: &Block,
    path: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    if let Some(source) = host.open_source(block, path, ctx.style) {
        return source;
    }
    let DrawCtx { style, max_width, wrap, .. } = ctx;
    let n = f32::from(style.size);
    let p = crate::theme::palette();
    match block {
        Block::Paragraph(_) => host.text(path, style.clone(), rawdraw::align_to_text_align(wrap.text), None),
        Block::Heading { level, .. } => {
            host.text(path, style.heading(*level), rawdraw::align_to_text_align(wrap.text), None)
        }
        Block::List { start, items, .. } => {
            let rows = (0..items.len()).map(|i| draw_list_item(host, items, i, *start, path, ctx, window));
            div().flex().flex_col().children(rows).into_any_element()
        }
        Block::Quote(children) => draw_quote(host, children, path, ctx, window),
        Block::Details { fold, children } => {
            let ctx = DrawCtx { max_width: nested_width(max_width, px(DETAILS_INSET)), ..ctx };
            let summary = children.first().map(|child| draw_child(host, child, path, Step::Details(0), ctx, window));
            details_frame(host.details(path, fold, style), summary, |own| {
                let room = match (own, ctx.room) {
                    (Some(own), Some(around)) => Some(own.min(around)),
                    (own, around) => own.or(around),
                };
                let wraps = block_wrapper_aligns(children.get(1..).unwrap_or_default(), wrap);
                let code_look = |path: &TextPath, block: &CodeBlock, id: Option<marklore_core::BlockId>| {
                    host.code_look(path, block, id, style)
                };
                let details_folded = |path: &TextPath, default_folded: bool| {
                    host.details_folded(path, default_folded)
                };
                let view = crate::sections::EstimateView {
                    code_look: &code_look,
                    details_folded: &details_folded,
                    hidden_footnotes: host.hide_footnote_defs().then(|| host.footnotes().map(Arc::as_ref)).flatten(),
                };
                body_blocks(
                    children,
                    path,
                    style,
                    ctx.max_width,
                    room,
                    &view,
                    |child, child_path| is_hidden_footnote_def(host, child, child_path),
                    |i, child, path| {
                        draw_block(host, child, path, DrawCtx { wrap: wraps[i - 1], ..ctx }, window)
                    },
                )
            })
        }
        Block::Columns(cols) => {
            let cols: Vec<_> = cols.iter().map(|c| (c.width_share(), c.blocks.as_slice())).collect();
            draw_columns(host, &cols, path, ctx, window)
        }
        Block::MathDisplay { tex } => {
            let tex = host.typed_math(path).unwrap_or(tex);
            let formula = if tex.trim().is_empty() {
                div().w_full().min_h(px(n * style.line_height)).into_any_element()
            } else if let Some(f) = crate::textblock::formula(host.formulas(), tex, true) {
                crate::formula::display_formula(f, style, max_width, host.math_id(path)).into_any_element()
            } else {
                crate::formula::render_math_error_block(tex, style)
            };
            // `--pad-math-y`: 0.125 em above and below.
            host.wrap_math(path, div().w_full().py(px(n * 0.125)).child(formula))
        }
        Block::Raw { kind: RawKind::FrontMatter, source, .. } => host.frontmatter(path, source, style, window),
        Block::Raw { kind: RawKind::IndexRun, .. } => div().into_any_element(),
        Block::Raw { kind: RawKind::Other, source, .. } if marklore_core::footnotes::is_footnote_def_source(source) => {
            if is_hidden_footnote_def(host, block, path) {
                return div().into_any_element();
            }
            let fn_style = TextStyle {
                font: style.mono.clone(),
                size: style.size * FOOTNOTE_DEF_SCALE,
                line_height: FOOTNOTE_DEF_LH,
                color: style.muted,
                ..style.clone()
            };
            let pill = div()
                .w_full()
                .rounded(px(radius::SM))
                .bg(p.reading_ink.opacity(0.04))
                .px(px(FOOTNOTE_DEF_PAD_X))
                .py(px(FOOTNOTE_DEF_PAD_Y))
                .child(rawdraw::render_footnote_def_text(host, path, source, fn_style));
            host.wrap_footnote_def(path, pill)
        }
        Block::Raw { kind, source, .. } => {
            if *kind == RawKind::Html
                && let Some(image_align) = host.raw_texts(path, *kind, source).image_line_align()
            {
                return host.text(path, style.clone(), TextAlign::Left, image_align);
            }
            let error = match host.diagram(path, *kind, source, ctx, window) {
                Ok(drawn) => return drawn,
                Err(error) => error,
            };
            let drawn = rawdraw::draw_raw(host, path, *kind, source, ctx, window);
            host.wrap_raw(path, crate::diagram_view::with_error(drawn, error, style))
        }
    }
}

/// The item `i` of `items` with its marker, and the gap to the item before it,
/// as `rich.css` lays a list out: items indented 1.6 em; the marker hangs in
/// that indent (disc, circle, square by depth; numbers always "N."; a task's
/// box in place of the bullet).
fn draw_list_item(
    host: &dyn BlockHost,
    items: &[ListItem],
    i: usize,
    start: Option<u64>,
    base: &TextPath,
    ctx: DrawCtx<'_>,
    window: &mut Window,
) -> AnyElement {
    let item = &items[i];
    let style = ctx.style;
    let n = f32::from(style.size);
    let rs = crate::settings::with_current(|s| s.reading_style);
    let nesting = base.steps.iter().filter(|s| matches!(s, Step::List(_, _))).count();
    let marker = match (item.task, start) {
        (Some(done), _) => {
            // As Chromium draws Electron's checkbox: 0.95 em, a grey 1 px border
            // on white; done, filled with the accent and a white tick.
            let p = crate::theme::palette();
            let side = px(0.95 * n);
            let face = div()
                .flex_none()
                .size(side)
                .rounded(px((0.15 * n).max(2.0)))
                .border_1()
                .flex()
                .items_center()
                .justify_center();
            let face = if done {
                face.bg(style.caret)
                    .border_color(style.caret)
                    .font(style.font.clone())
                    .text_color(p.task_check_ink)
                    .text_size(side * 0.8)
                    .font_weight(FontWeight::BOLD)
                    .child("✓")
            } else {
                face.bg(p.task_box_bg).border_color(p.task_box_border)
            };
            host.task_box(base, i, done, face, window)
        }
        (None, Some(k)) => format!("{}.", k + i as u64).into_any_element(),
        (None, None) => ["•", "◦", "▪"][nesting.min(2)].into_any_element(),
    };
    let max_width = nested_width(ctx.max_width, px(1.6 * n));
    let mut body = div().flex_1().min_w(px(0.0)).flex().flex_col();
    let wraps = block_wrapper_aligns(&item.blocks, ctx.wrap);
    for_each_visible_list_child(
        item,
        i,
        base,
        host.footnotes().map(Arc::as_ref),
        host.hide_footnote_defs(),
        rs,
        n,
        |c, child, child_path, gap| {
            let el = draw_block(host, child, child_path, DrawCtx { max_width, wrap: wraps[c], ..ctx }, window);
            body = body.child(div().pt(px(gap)).child(el));
            true
        },
    );
    div()
        .pt(px(if i == 0 { 0.0 } else { crate::sections::list_item_gap(&items[i - 1], item, rs, n) }))
        .flex()
        .flex_row()
        .items_start()
        .child(
            div()
                .flex_none()
                .w(px(1.6 * n))
                .h(px(list_item_min_height(n, style.line_height)))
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
        .child(body)
        .into_any_element()
}

/// The footnotes at the end of the note, each a note of its own whose last
/// paragraph ends in the links back to where the footnote stands in the text.
/// `footnote_bounds` is told where each is painted, by its number.
pub(crate) fn render_footnotes_section(
    host: &PreviewHost<'_>,
    max_width: Pixels,
    style: &TextStyle,
    footnote_bounds: Option<&Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>>,
    window: &mut Window,
) -> AnyElement {
    let Some(footnotes) = host.footnotes else {
        return div().into_any_element();
    };
    let p = crate::theme::palette();
    let n = f32::from(style.size);
    let fn_n = n * 0.88;
    let fn_style = TextStyle { size: px(fn_n), line_height: 1.65, color: p.muted, ..style.clone() };
    let num_w = fn_n * 1.6;
    let gap = fn_n * 0.4;
    let body_w = nested_width(max_width, px(num_w + gap));
    // A card opened for a definition goes to its footnote, and marks it.
    let target = host
        .target_path
        .and_then(|tp| footnotes.entry_by_def_path(tp))
        .map(|entry| entry.num);
    let mut list_col = div()
        .w_full()
        .mt(px(n * 1.55))
        .pt(px(n * 0.95))
        .border_t_1()
        .border_color(p.reading_ink.opacity(0.12))
        .flex()
        .flex_col()
        .gap(px(fn_n * 0.28));
    for entry in &footnotes.entries {
        let num = entry.num;
        let plain = |text: String| Inline::Text { text, marks: Default::default() };
        let backlinks = footnotes.backref_ids(num).into_iter().enumerate().flat_map(|(k, id)| {
            let label = if k == 0 { "↩".to_string() } else { format!("↩{}", k + 1) };
            let link = Inline::Link { dest: format!("#{id}"), title: String::new(), ref_label: None, children: vec![plain(label)] };
            [plain(" ".into()), link]
        });
        let mut blocks = entry.blocks.clone();
        match blocks.last_mut() {
            Some(Block::Paragraph(text)) => text.extend(backlinks),
            _ => blocks.push(Block::Paragraph(backlinks.collect())),
        }
        let doc = Document::from_blocks_with_refs(blocks, Arc::clone(host.doc.ref_defs_arc()));
        let body = host.in_footnote(&doc, num);
        let mut body_col = div().flex_1().min_w_0().flex().flex_col().gap(px(fn_n * 0.45));
        for (i, (blk, wrap)) in doc.blocks.iter().zip(entry_wrapper_aligns(&doc.blocks)).enumerate() {
            let ctx = DrawCtx { style: &fn_style, max_width: body_w, wrap, room: None };
            body_col = body_col.child(render_block(&body, &blk.block, &TextPath::top(i), ctx, window));
        }
        // Its blocks count from 0 like those of the note and of every other footnote.
        let row = div()
            .id(("footnote", num))
            .w_full()
            .relative()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(gap))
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
                    .child(format!("{num}.")),
            )
            .child(body_col)
            .children(footnote_bounds.cloned().map(|bounds| {
                canvas(|_, _, _| (), move |at, _, _, _| {
                    bounds.borrow_mut().insert(num, at);
                })
                .absolute()
                .inset_0()
            }))
            .into_any_element();
        list_col = list_col.child(if target == Some(num) {
            wrap_preview_target(row, host.align_pending, host.target_bounds, None)
        } else {
            row
        });
    }
    list_col.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "shot")]
    use crate::editor::{Editor, EditorHost};
    use crate::theme::{Theme, palette_for};
    #[cfg(feature = "shot")]
    use std::collections::BTreeMap;

    #[test]
    fn guide_ink_and_geometry_match_section_rails() {
        for theme in [Theme::Light, Theme::Dark] {
            let p = palette_for(theme);
            let rest = details_guide_ink(&p, false);
            let active = details_guide_ink(&p, true);
            assert!((rest.a - 0.12).abs() < 0.001);
            assert!(active.a > rest.a);
        }
        assert_eq!(DETAILS_INSET, DETAILS_HIT);
        assert_eq!(DETAILS_AXIS, DETAILS_HALF_HIT);
        assert_eq!(details_guide_rect(27.2), (11.5, 25.6));
    }

    #[test]
    fn nested_content_keeps_its_least_width() {
        assert_eq!(nested_width(px(300.0), px(24.0)), px(276.0));
        assert_eq!(nested_width(px(50.0), px(24.0)), px(NESTED_MIN_W));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_moving_fold_draws_the_blocks_its_room_shows() {
        let doc = marklore_core::Document::open(
            "<details open>\n<summary>S</summary>\n\nOne.\n\nTwo.\n\nThree.\n\n</details>\n",
        );
        let Block::Details { children, .. } = &doc.blocks[0].block else { panic!("a fold") };
        let style = crate::editor::state_tests::test_style();
        let drawn = |room: Option<f32>| {
            let mut paths = Vec::new();
            let look = |_: &TextPath, block: &CodeBlock, _: Option<marklore_core::BlockId>| {
                CodeLook::read_only(block, 16.0, 0.0, 1.0)
            };
            let view = crate::sections::EstimateView {
                code_look: &look,
                details_folded: &crate::sections::default_details_folded,
                hidden_footnotes: None,
            };
            let blocks = body_blocks(children, &TextPath::top(0), &style, px(400.0), room, &view, |_, _| false, |i, _, path| {
                assert_eq!(path.steps, vec![Step::Details(i)]);
                paths.push(i);
                div().into_any_element()
            });
            assert_eq!(blocks.len(), paths.len());
            paths
        };
        assert_eq!(drawn(None), vec![1, 2, 3], "at rest all of them");
        assert_eq!(drawn(Some(1.0)), vec![1], "the first fills what is in view");
        assert_eq!(drawn(Some(f32::MAX)), vec![1, 2, 3]);
    }

    #[cfg(feature = "shot")]
    type Boxes = Rc<RefCell<BTreeMap<TextPath, Bounds<Pixels>>>>;

    /// A view as it is, that also tells where each block is painted.
    #[cfg(feature = "shot")]
    struct Placed<'a>(&'a dyn BlockHost, &'a Boxes);

    #[cfg(feature = "shot")]
    impl BlockHost for Placed<'_> {
        fn doc(&self) -> &Document {
            self.0.doc()
        }
        fn formulas(&self) -> &Formulas {
            self.0.formulas()
        }
        fn footnotes(&self) -> Option<&Arc<FootnoteIndex>> {
            self.0.footnotes()
        }
        fn is_read(&self) -> bool {
            self.0.is_read()
        }
        fn hide_footnote_defs(&self) -> bool {
            self.0.hide_footnote_defs()
        }
        fn footnote_owner(&self) -> Option<usize> {
            self.0.footnote_owner()
        }
        fn text(&self, path: &TextPath, style: TextStyle, align: TextAlign, image_align: Option<ImageAlign>) -> AnyElement {
            self.0.text(path, style, align, image_align)
        }
        fn task_box(&self, list: &TextPath, item_ix: usize, done: bool, face: Div, window: &mut Window) -> AnyElement {
            self.0.task_box(list, item_ix, done, face, window)
        }
        fn details<'a>(&self, path: &TextPath, fold: &Fold, style: &'a TextStyle) -> DetailsFrame<'a> {
            self.0.details(path, fold, style)
        }
        fn code_look(&self, path: &TextPath, block: &CodeBlock, id: Option<marklore_core::BlockId>, style: &TextStyle) -> CodeLook {
            self.0.code_look(path, block, id, style)
        }
        fn raw_code_look(&self, path: &TextPath, block: &CodeBlock, style: &TextStyle) -> CodeLook {
            self.0.raw_code_look(path, block, style)
        }
        fn details_folded(&self, path: &TextPath, default_folded: bool) -> bool {
            self.0.details_folded(path, default_folded)
        }
        fn preview_peek(&self) -> Option<gpui::WeakEntity<crate::linkpreview::NotePeek>> {
            self.0.preview_peek()
        }
        fn dragged_column_shares(&self, path: &TextPath) -> Option<(usize, [f32; 2])> {
            self.0.dragged_column_shares(path)
        }
        fn wrap_columns(&self, path: &TextPath, side_by_side: bool, row: Div) -> Div {
            self.0.wrap_columns(path, side_by_side, row)
        }
        fn open_source(&self, block: &Block, path: &TextPath, style: &TextStyle) -> Option<AnyElement> {
            self.0.open_source(block, path, style)
        }
        fn typed_math(&self, path: &TextPath) -> Option<&str> {
            self.0.typed_math(path)
        }
        fn math_id(&self, path: &TextPath) -> String {
            self.0.math_id(path)
        }
        fn wrap_math(&self, path: &TextPath, frame: Div) -> AnyElement {
            self.0.wrap_math(path, frame)
        }
        fn frontmatter(&self, path: &TextPath, source: &str, style: &TextStyle, window: &Window) -> AnyElement {
            self.0.frontmatter(path, source, style, window)
        }
        fn wrap_footnote_def(&self, path: &TextPath, pill: Div) -> AnyElement {
            self.0.wrap_footnote_def(path, pill)
        }
        fn diagram(
            &self,
            path: &TextPath,
            kind: RawKind,
            source: &str,
            ctx: DrawCtx<'_>,
            window: &mut Window,
        ) -> Result<AnyElement, Option<String>> {
            self.0.diagram(path, kind, source, ctx, window)
        }
        fn raw_parts(&self, path: &TextPath, kind: RawKind, style: &TextStyle) -> RawParts<'_> {
            self.0.raw_parts(path, kind, style)
        }
        fn table_pins(&self, path: &TextPath) -> TablePins {
            self.0.table_pins(path)
        }
        fn wrap_raw(&self, path: &TextPath, el: AnyElement) -> AnyElement {
            self.0.wrap_raw(path, el)
        }
        fn wrap_node(&self, block: &Block, path: &TextPath, style: &TextStyle, el: AnyElement) -> AnyElement {
            let (boxes, at) = (Rc::clone(self.1), path.clone());
            let place = crate::mathedit::bounds_recorder(move |b| {
                boxes.borrow_mut().insert(at.clone(), b);
            });
            div().relative().child(self.0.wrap_node(block, path, style, el)).child(place).into_any_element()
        }
    }

    /// A note 600 px wide in the card of a link, or drawn by `editor`, and what it paints.
    #[cfg(feature = "shot")]
    struct Card {
        doc: Document,
        footnotes: Arc<FootnoteIndex>,
        flats: Rc<RefCell<crate::linkpreview::PaintedFlats>>,
        boxes: Boxes,
        editor: Option<gpui::Entity<Editor>>,
    }

    #[cfg(feature = "shot")]
    impl Card {
        fn new(text: &str) -> Self {
            let doc = Document::open(text);
            let footnotes = Arc::new(FootnoteIndex::build(&doc));
            Self { doc, footnotes, flats: Rc::default(), boxes: Rc::default(), editor: None }
        }

        /// Where the texts and the blocks are painted.
        fn places(&self, cx: &App) -> [BTreeMap<TextPath, Bounds<Pixels>>; 2] {
            let texts = match &self.editor {
                Some(editor) => editor.read(cx).painted.iter().map(|(path, (at, _))| (path.clone(), *at)).collect(),
                None => self.flats.borrow().rows.iter().map(|(path, at, ..)| (path.clone(), *at)).collect(),
            };
            [texts, self.boxes.borrow().clone()]
        }
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for Card {
        fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let style = crate::editor::state_tests::test_style();
            let (formulas, selection) = (Formulas::default(), Rc::default());
            let (editor, peek) = (gpui::WeakEntity::new_invalid(), gpui::WeakEntity::new_invalid());
            let card = crate::linkpreview::PreviewCard { selection: &selection, painted_flats: &self.flats, peek: &peek };
            let preview = PreviewHost {
                card: Some(card),
                prop_unfolded: true,
                ..PreviewHost::new(&self.doc, &formulas, "Note.md".as_ref(), &editor, None, Some(&self.footnotes))
            };
            let app: &App = cx;
            let read = self.editor.as_ref().map(|this| EditorHost { ed: this.read(app), this });
            let view: &dyn BlockHost = match &read {
                Some(read) => read,
                None => &preview,
            };
            let host = Placed(view, &self.boxes);
            let blocks: Vec<&Block> = self.doc.blocks.iter().map(|e| &e.block).collect();
            let places = crate::sections::places(&blocks, f32::from(style.size));
            let rows: Vec<_> = (0..blocks.len())
                .map(|i| {
                    let ctx = DrawCtx { style: &style, max_width: px(600.0), wrap: places[i].wrap_align, room: None };
                    render_block(&host, blocks[i], &TextPath::top(i), ctx, window)
                })
                .collect();
            div().w(px(600.0)).flex().flex_col().children(rows)
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_card_aligns_what_an_html_tag_centres() {
        let mut cx = gpui::TestAppContext::single();
        let (card, vcx) =
            cx.add_window_view(|_, _| Card::new("<div align=\"center\">\n\n- item\n\nmid\n\n</div>\n\nside\n"));
        vcx.simulate_resize(gpui::size(px(700.0), px(500.0)));
        vcx.run_until_parked();
        let flats = vcx.update(|_, cx| Rc::clone(&card.read(cx).flats));
        let from_left = |path: TextPath| {
            let flats = flats.borrow();
            let (_, at, lay, _) = flats.rows.iter().find(|(p, ..)| *p == path).expect("the text is painted");
            f32::from(at.origin.x + lay.rects(0..1)[0].origin.x)
        };
        let item = TextPath { steps: vec![Step::List(0, 0)], ..TextPath::top(1) };
        assert!(from_left(item) > 200.0, "a text in a list in the tag");
        assert!(from_left(TextPath::top(2)) > 200.0);
        assert_eq!(from_left(TextPath::top(4)), 0.0);
    }

    #[cfg(feature = "shot")]
    const EVERY_KIND: &str = r#"---
title: Every kind
tags: [one, two]
url: https://example.com
---

## Heading

A text with **bold**, `code`, $a + b$ and a note[^1], long enough that it takes more than a single line of the column it is in.

<div align="center">

A centred text.

- a centred item

> a centred quote

</div>

- item
  - nested
    - deeper

  after the nested list
- [ ] open
- [x] done

3. three

   ```rust
   let nested = 1;
   ```
4. four

> Quoted.
>
> > Deeper, with a table:
>
> | a | b |
> | --- | ---: |
> | 1 | 2 |

<details open>
<summary>Unfolded</summary>

Its body.

- an item in it

<details>
<summary>Folded in it</summary>

Not seen.

</details>

</details>

<div class="columns">
<div class="column" data-width="60%">

The wide column.

> A quote in it.

</div>
<div class="column" data-width="40%">

The narrow column, whose text takes two lines or more in it.

</div>
</div>

$$
x^2 + y^2 = z^2
$$

```rust
fn main() {}
```

| Name | Much longer name of a column |
| :--- | :---: |
| a cell | another **cell** |
| short | a cell with $x$ in it |

---

### Last

[^1]: The note.
"#;

    #[cfg(feature = "shot")]
    #[test]
    fn a_card_places_every_kind_of_block_as_read_does() {
        let kinds: [(&str, fn(&Block) -> bool); 10] = [
            ("front matter", |b| matches!(b, Block::Raw { kind: RawKind::FrontMatter, .. })),
            ("list", |b| matches!(b, Block::List { .. })),
            ("quote", |b| matches!(b, Block::Quote(_))),
            ("fold", |b| matches!(b, Block::Details { .. })),
            ("columns", |b| matches!(b, Block::Columns(_))),
            ("formula", |b| matches!(b, Block::MathDisplay { .. })),
            ("code", |b| matches!(b, Block::Raw { kind: RawKind::Code, .. })),
            ("table", |b| matches!(b, Block::Raw { kind: RawKind::Table, .. })),
            ("rule", |b| matches!(b, Block::Raw { kind: RawKind::Rule, .. })),
            ("HTML", |b| matches!(b, Block::Raw { kind: RawKind::Html, .. })),
        ];
        let doc = Document::open(EVERY_KIND);
        for (kind, is) in kinds {
            assert!(doc.blocks.iter().any(|e| is(&e.block)), "the note has a {kind}");
        }

        let mut cx = gpui::TestAppContext::single();
        let mut drawn = |in_read: bool| {
            let (view, vcx) = cx.add_window_view(|window, cx| {
                let editor = in_read.then(|| {
                    let editor = crate::editor::state_tests::test_editor("Note.md".into(), EVERY_KIND, cx);
                    editor.update(cx, |e, cx| {
                        e.prop_card.unfolded = true;
                        e.set_mode(crate::modes::Mode::Read, window, cx);
                    });
                    editor
                });
                Card { editor, ..Card::new(EVERY_KIND) }
            });
            vcx.simulate_resize(gpui::size(px(700.0), px(4000.0)));
            vcx.run_until_parked();
            vcx.update(|_, cx| view.read(cx).places(cx))
        };
        let read = drawn(true);
        crate::trace::reset();
        let card = drawn(false);
        assert_eq!(crate::trace::miss_counts()[2], 0, "the card shows the texts Read laid out");

        for (what, read, card) in [("text", &read[0], &card[0]), ("block", &read[1], &card[1])] {
            assert_eq!(read.keys().collect::<Vec<_>>(), card.keys().collect::<Vec<_>>(), "every {what} is in both");
            for (path, read) in read {
                let card = &card[path];
                let apart = [
                    read.origin.x - card.origin.x,
                    read.origin.y - card.origin.y,
                    read.size.width - card.size.width,
                    read.size.height - card.size.height,
                ];
                assert!(
                    apart.iter().all(|d| f32::from(*d).abs() <= 0.5),
                    "the {what} at {path:?}: {read:?} in Read, {card:?} in the card"
                );
            }
        }
    }

    /// What Read draws of `block` alone, 600 px wide: its texts in reading order, and its box.
    #[cfg(feature = "shot")]
    fn read_alone(block: &Block, cx: &mut gpui::TestAppContext) -> (Vec<(String, Bounds<Pixels>)>, Bounds<Pixels>) {
        let doc = Document::from_blocks(vec![block.clone()]);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let editor = crate::editor::state_tests::test_editor("Note.md".into(), "", cx);
            editor.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Read, window, cx);
                e.doc = doc.clone();
            });
            Card { doc: doc.clone(), editor: Some(editor), ..Card::new("") }
        });
        vcx.simulate_resize(gpui::size(px(700.0), px(2000.0)));
        vcx.run_until_parked();
        let [texts, boxes] = vcx.update(|_, cx| view.read(cx).places(cx));
        let texts = texts.into_iter().map(|(path, at)| (doc.flat(&path).expect("a text of the block").text.to_string(), at));
        (texts.collect(), boxes[&TextPath::top(0)])
    }

    /// The estimate of a card of code beside the card that is drawn. No line here
    /// wraps: the letters of the test font are not as wide as those of a real one.
    #[cfg(feature = "shot")]
    #[test]
    fn a_card_of_code_is_as_high_as_estimated() {
        use crate::settings::{ReadingStyle, Settings};
        let many = format!("```rust\n{}```", "a\n".repeat(40));
        let mut cx = gpui::TestAppContext::single();
        for reading_style in [ReadingStyle::Standard, ReadingStyle::Compact] {
            crate::settings::set(Settings { reading_style, ..Settings::default() });
            for source in [
                "```rust\na\n```",
                "~~~\na\nb\nc\n~~~",
                "    a\n    b\n    c",
                many.as_str(),
                "```mermaid\ngraph TD\nA-->B\n```",
            ] {
                let block = Block::raw(source.to_string(), RawKind::Code);
                let drawn = f32::from(read_alone(&block, &mut cx).1.size.height);
                let hint = crate::sections::block_height_hint(&block, 16.0, 1.7, 600.0);
                assert!((drawn - hint).abs() <= 1.0, "{reading_style:?} {source}: {drawn} drawn, {hint} estimated");
            }
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_block_in_raw_html_is_drawn_as_it_is_outside() {
        const COLUMNS: &str = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n\nThe wide column.\n\n$$\nx^2 + y^2 = z^2\n$$\n\nBelow the formula.\n\n> A quote in it.\n\n</div>\n<div class=\"column\" data-width=\"40%\">\n\n- [x] a task whose text takes two lines or more in it\n- [ ] another\n\n</div>\n</div>";
        let html = [
            (
                "list",
                "- one\n- two, with a text long enough that it takes more than a single line of the page it is on, which is narrow\n  - deeper\n    - deepest\n",
                "<div>\n<ul>\n<li>one</li>\n<li>two, with a text long enough that it takes more than a single line of the page it is on, which is narrow\n<ul><li>deeper<ul><li>deepest</li></ul></li></ul>\n</li>\n</ul>\n</div>",
            ),
            ("numbered list", "9. nine\n10. ten\n", "<div><ol start=\"9\"><li>nine</li><li>ten</li></ol></div>"),
            (
                "task",
                "- [ ] open\n- [x] done\n",
                "<div><ul><li><input type=\"checkbox\"> open</li><li><input type=\"checkbox\" checked> done</li></ul></div>",
            ),
            (
                "quote",
                "> Quoted.\n>\n> > Deeper.\n>\n> - an item in it\n",
                "<div><blockquote><p>Quoted.</p><blockquote><p>Deeper.</p></blockquote><ul><li>an item in it</li></ul></blockquote></div>",
            ),
            (
                "fold",
                "<details open>\n<summary>Unfolded</summary>\n\nIts body.\n\n- an item in it\n\n</details>\n",
                "<div><details open><summary>Unfolded</summary><p>Its body.</p><ul><li>an item in it</li></ul></details></div>",
            ),
            (
                "code",
                "```\nlet one = 1;\nlet two = 2;\n```\n",
                "<div><pre><code>let one = 1;\nlet two = 2;</code></pre></div>",
            ),
            ("columns with a formula", COLUMNS, COLUMNS),
        ];
        let read_one = |text: &str| {
            let mut blocks = Document::open(text).blocks;
            assert_eq!(blocks.len(), 1, "{text}");
            blocks.remove(0).block
        };
        let near = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            [a.origin.x - b.origin.x, a.origin.y - b.origin.y, a.size.width - b.size.width, a.size.height - b.size.height]
                .iter()
                .all(|d| f32::from(*d).abs() <= 0.5)
        };
        let mut cx = gpui::TestAppContext::single();
        for (kind, outside, inside) in html {
            let outside = read_one(outside);
            assert!(!matches!(outside, Block::Raw { kind: RawKind::Html, .. }), "the {kind} outside is not HTML");
            let (texts, frame) = read_alone(&outside, &mut cx);
            let raw = Block::raw(inside, RawKind::Html);
            let (raw_texts, raw_frame) = read_alone(&raw, &mut cx);
            assert!(!texts.is_empty(), "the {kind} has texts");
            assert_eq!(texts.len(), raw_texts.len(), "{kind}: {texts:?} outside, {raw_texts:?} inside");
            for ((text, at), (raw_text, raw_at)) in texts.iter().zip(&raw_texts) {
                assert_eq!(text, raw_text, "{kind}");
                assert!(near(*at, *raw_at), "{kind}, {text:?}: {at:?} outside, {raw_at:?} inside");
            }
            assert!(near(frame, raw_frame), "the {kind}: {frame:?} outside, {raw_frame:?} inside");
        }

        // A quote kept as raw text takes no selection, so only its box is told.
        let source = "> A text.\n>\n> - item\n>   - nested\n> - [x] task\n>\n> > Deeper.\n>\n> $$\n> x^2\n> $$\n>\n> <details open>\n> <summary>Fold</summary>\n>\n> Its body.\n>\n> </details>";
        let quote = read_one(source);
        assert!(matches!(quote, Block::Quote(_)));
        let (_, frame) = read_alone(&quote, &mut cx);
        let (_, raw_frame) = read_alone(&Block::raw(source, RawKind::Quote), &mut cx);
        assert!(near(frame, raw_frame), "a quote of every kind: {frame:?} as blocks, {raw_frame:?} as raw text");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn quotes_too_deep_in_raw_html_are_shown_as_their_source_and_found() {
        use crate::find_replace::{FindIndex, HitSpan, MatchLocation, search_document};

        let deepest = "> ".repeat(marklore_core::quote::MAX_QUOTE_DEPTH);
        let source = format!(
            "<div class=\"columns\">\n<div class=\"column\">\n\nBeside.\n\n</div>\n<div class=\"column\">\n\n{deepest}> > too deep\n\nBelow, not deep.\n\n</div>\n</div>"
        );
        let raw = Block::raw(source, RawKind::Html);
        let (texts, _) = read_alone(&raw, &mut gpui::TestAppContext::single());
        let texts: Vec<&str> = texts.iter().map(|(text, _)| text.trim_end()).collect();
        assert_eq!(texts, ["Beside.", "> > too deep", "Below, not deep."]);

        let doc = Document::from_blocks(vec![raw]);
        let (hits, _) = search_document(&doc, 1, &mut FindIndex::new(1, 1), "deep", false);
        let found: Vec<(usize, std::ops::Range<usize>)> = hits
            .iter()
            .map(|hit| match &hit.loc {
                MatchLocation::Raw { slot, spans, .. } => match spans.as_slice() {
                    [HitSpan::Flat(range)] => (*slot, range.clone()),
                    spans => panic!("one span: {spans:?}"),
                },
                loc => panic!("a text of the raw block: {loc:?}"),
            })
            .collect();
        assert_eq!(found, [(1, 8..12), (2, 11..15)]);
    }
}
