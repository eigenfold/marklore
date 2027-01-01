//! Resizing and aligning an image in Edit, as Electron's editor does
//! (`src/rich/image-layout.js`): a click on an image standing in a line of
//! images selects it; a handle on each side of it changes its width (a
//! share of the text column, written `width="NN%"`), and a bar below it
//! aligns an image alone on its line (left, centre, right) or gives it back
//! its own size. Each change is one undo step; what it writes is
//! `marklore_core::imglayout`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, DispatchPhase,
    Element, Entity, EntityId, FocusHandle, Focusable, GlobalElementId, InspectorElementId,
    KeyBinding, LayoutId, ListOffset, ListState, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, Subscription, Window, actions, canvas,
    Div, Stateful, div, point, px, size,
};

actions!(marklore_image_box, [ImageBoxTab, ImageBoxShiftTab]);

struct ImageBoxKeysBound;
impl gpui::Global for ImageBoxKeysBound {}

pub(crate) fn ensure_keys_bound(cx: &mut App) {
    if cx.has_global::<ImageBoxKeysBound>() {
        return;
    }
    cx.set_global(ImageBoxKeysBound);
    let ctx = Some("ImageBox > LinkInput");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", ImageBoxTab, ctx),
        KeyBinding::new("shift-tab", ImageBoxShiftTab, ctx),
    ]);
}
use marklore_core::edit::{Caret, Step, TextPath};
use marklore_core::imglayout::{self, Gap, ImageLine, ImagePlace, LayoutEdit, SideTarget};
use marklore_core::Block;

use crate::editor::Editor;
use crate::find::{FindInput, FindInputEvent};
use crate::floating::{AnchoredOverlay, FloatSlot, FloatSpec, Popup, Side, record_bounds};
use crate::icons::{self, Icon};
use crate::shell_style::{layout, radius, space, ui_font};
use crate::tooltip::Tooltip;

/// An image about to be taken out, for the caret after it.
struct RemovedImage<'a> {
    at: &'a ImagePlace,
    /// Whether its line keeps other images.
    row_stays: bool,
    /// The images before it, in a column those of the columns before it too.
    before: usize,
    /// The top-level blocks written for the one it was in.
    blocks: usize,
}

/// `.rich-image-handle`: 8 × 36 px (at most 70% of the image's height),
/// standing 6 px out from the image's side.
const HANDLE_W: f32 = 8.0;
const HANDLE_H: f32 = 36.0;
const HANDLE_OUT: f32 = 6.0;
/// The frame's outline: 1.5 px, 2 px out from the image.
const FRAME_LINE: f32 = 1.5;
const DIVIDER_LINE: f32 = 2.0;
const DIVIDER_TOP_TOLERANCE: f32 = 1.0;
const DROP_LINE: f32 = 3.0;

#[derive(Clone, PartialEq)]
enum DropTarget {
    Side(SideTarget, bool),
    Gap(Gap),
}

#[derive(Clone, PartialEq)]
struct DropMarker {
    target: DropTarget,
    line: Bounds<Pixels>,
}

struct MoveImage {
    source: ImagePlace,
    start: Point<Pixels>,
    /// Where the pointer is now.
    at: Point<Pixels>,
    active: bool,
    marker: Option<DropMarker>,
    /// The gaps the pointer came to, and whether the image can go there: each is tried on the
    /// whole note, so only once.
    tried: RefCell<HashMap<Gap, bool>>,
    doc_rev: u64,
}

impl MoveImage {
    fn new(source: ImagePlace, start: Point<Pixels>, doc_rev: u64) -> MoveImage {
        MoveImage { source, start, at: start, active: false, marker: None, tried: RefCell::default(), doc_rev }
    }
}

/// HTML images drawn in the last frame: their block, where, and the width
/// their percentage is of (`images.rs` records them as they are laid out).
#[derive(Clone, Default)]
pub struct ImageHits {
    images: Rc<RefCell<Vec<ShownImage>>>,
    columns: Rc<RefCell<Vec<ShownColumns>>>,
    folds: Rc<RefCell<Vec<ShownFold>>>,
    preview: Rc<RefCell<Option<(Divider, [f32; 2])>>>,
}

impl ImageHits {
    pub fn record(
        &self,
        place: ImagePlace,
        bounds: Bounds<Pixels>,
        caption_bounds: Option<Bounds<Pixels>>,
        room: Pixels,
        row: bool,
    ) {
        self.images.borrow_mut().push(ShownImage {
            block: place.line.block,
            steps: place.line.steps,
            index: place.index,
            bounds,
            caption_bounds,
            rel_y: px(0.0),
            caption_rel_y: px(0.0),
            room,
            row,
        });
    }

    pub fn record_columns(&self, block: usize, boxes: Vec<Bounds<Pixels>>, side_by_side: bool) {
        self.columns.borrow_mut().push(ShownColumns { block, boxes, rel_ys: Vec::new(), side_by_side });
    }

    /// The blocks drawn in the open body of the fold at `path`.
    pub fn record_fold(&self, path: ImageLine, rows: &[Bounds<Pixels>]) {
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else { return };
        let edges = rows.iter().map(|row| row.top()).chain([last.bottom()]).collect();
        self.folds.borrow_mut().push(ShownFold { path, left: first.left(), width: first.size.width, edges });
    }

    pub fn row_preview(&self, line: &ImageLine) -> Option<(usize, [f32; 2])> {
        let preview = self.preview.borrow();
        let (divider, shares) = preview.as_ref()?;
        matches!(&divider.layout, DividerLayout::Row(row) if row == line).then_some((divider.left, *shares))
    }

    pub fn column_preview(&self, block: usize) -> Option<(usize, [f32; 2])> {
        let preview = self.preview.borrow();
        let (divider, shares) = preview.as_ref()?;
        (divider.layout == DividerLayout::Columns(block)).then_some((divider.left, *shares))
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.images.borrow().is_empty() || !self.columns.borrow().is_empty() || !self.folds.borrow().is_empty()
    }
}

struct ShownColumns {
    block: usize,
    boxes: Vec<Bounds<Pixels>>,
    rel_ys: Vec<Pixels>,
    side_by_side: bool,
}

/// The open body of a fold as drawn.
struct ShownFold {
    path: ImageLine,
    left: Pixels,
    width: Pixels,
    /// The top of each block of the body and the end of the last: in the window as recorded,
    /// from the top of the top-level block once `snapshot_images` has taken them.
    edges: Vec<Pixels>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DividerLayout {
    Row(ImageLine),
    Columns(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Divider {
    layout: DividerLayout,
    left: usize,
}

impl Divider {
    fn block(&self) -> usize {
        match &self.layout {
            DividerLayout::Row(line) => line.block,
            DividerLayout::Columns(block) => *block,
        }
    }
}

#[derive(Clone, PartialEq)]
struct ShownDivider {
    divider: Divider,
    bounds: Bounds<Pixels>,
    rel_y: Pixels,
    room: Pixels,
    shares: [f32; 2],
}

struct DividerDrag {
    start: ShownDivider,
    x: Pixels,
    doc_rev: u64,
}

/// An image of a line of images as drawn: image `index` of top-level block
/// `block`, and the width of the text column.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownImage {
    pub block: usize,
    pub steps: Vec<marklore_core::edit::Step>,
    pub index: usize,
    pub bounds: Bounds<Pixels>,
    pub caption_bounds: Option<Bounds<Pixels>>,
    rel_y: Pixels,
    caption_rel_y: Pixels,
    pub room: Pixels,
    row: bool,
}

impl ShownImage {
    pub fn place(&self) -> ImagePlace {
        ImagePlace { line: ImageLine { block: self.block, steps: self.steps.clone(), cell: None }, index: self.index }
    }
}

struct Drag {
    image: ShownImage,
    x0: Pixels,
    dir: f32,
    /// A centred image alone grows on both sides at once.
    factor: f32,
    share: Option<f32>,
    doc_rev: u64,
}

pub(crate) struct ImageBoxInputs {
    src: Entity<FindInput>,
    alt: Entity<FindInput>,
    title: Entity<FindInput>,
    /// The image the fields were loaded from.
    loaded: Option<ImagePlace>,
    /// The fields' texts as loaded: a field that still reads so was not changed.
    shown: [String; 3],
    /// The fields hold what the note is being given: do not load them again.
    keep_typed: bool,
    focus_rev: u64,
    suppress_blur_apply: bool,
}

#[derive(Default)]
pub struct ImgEdit {
    pub hits: ImageHits,
    /// The selected image: its block and place in the line.
    selected: Option<ImagePlace>,
    /// What told the selected image from others when it was picked: after a
    /// change its place may hold another image (`current_image`).
    selected_id: Option<imglayout::ImageIdentity>,
    /// The images of lines of images drawn in the last frame.
    shown: Vec<ShownImage>,
    columns: Vec<ShownColumns>,
    folds: Vec<ShownFold>,
    shown_doc_rev: u64,
    shown_settings_rev: u64,
    last_paint_scroll: Rc<Cell<Option<(ListOffset, u64)>>>,
    dividers: Vec<ShownDivider>,
    hovered_divider: Option<Divider>,
    divider_drag: Option<DividerDrag>,
    moving: Option<MoveImage>,
    drag: Option<Drag>,
    drag_paused_idle: bool,
    bar: Rc<Cell<Option<Bounds<Pixels>>>>,
    layout_bar: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The image bar's measured size and kept side (`floating.rs`).
    bar_slot: FloatSlot,
    remove_btn: Rc<Cell<Option<Bounds<Pixels>>>>,
    box_inputs: Option<ImageBoxInputs>,
    /// Where the overlay starts in the window (last frame).
    origin: Rc<Cell<Option<Point<Pixels>>>>,
}

/// The two handles of an image drawn at `b`: left, right.
fn handles(b: Bounds<Pixels>) -> [Bounds<Pixels>; 2] {
    let h = px(HANDLE_H).min(b.size.height * 0.7);
    let top = b.top() + (b.size.height - h) / 2.0;
    let left = Bounds::new(point(b.left() - px(HANDLE_OUT), top), size(px(HANDLE_W), h));
    let right = Bounds::new(point(b.right() + px(HANDLE_OUT) - px(HANDLE_W), top), size(px(HANDLE_W), h));
    [left, right]
}

/// A handle's area for the pointer: a little wider than drawn.
fn grab(b: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(point(b.left() - px(space::S1), b.top()), size(b.size.width + px(space::S2), b.size.height))
}

fn divider_bounds(left: Bounds<Pixels>, right: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    if (left.top() - right.top()).abs() > px(DIVIDER_TOP_TOLERANCE) || right.left() < left.right() {
        return None;
    }
    let mid = (left.right() + right.left()) / 2.0;
    let half = ((right.left() - left.right()) / 2.0 + px(4.0)).max(px(8.0));
    let top = left.top().min(right.top());
    let bottom = left.bottom().max(right.bottom());
    Some(Bounds::new(point(mid - half, top), size(half * 2.0, bottom - top)))
}

fn image_atom_offset_in(flat: &marklore_core::edit::Flat, index: usize) -> Option<usize> {
    flat.objects()
        .filter(|(_, a)| matches!(a, marklore_core::Inline::Raw { source }
            if marklore_core::images::is_image_raw(source)
                || imglayout::read_img_tag(source).is_some()))
        .nth(index)
        .map(|(off, _)| off)
}

impl Editor {
    fn set_img_drag_fast(&mut self, pause: bool) {
        if self.img_edit.drag_paused_idle != pause {
            self.img_edit.drag_paused_idle = pause;
            self.list.pause_idle_measure(pause);
        }
    }

    pub(crate) fn image_editing(&self) -> bool {
        self.editable && self.modes.mode == crate::modes::Mode::Edit
            && !self.has_l3_modal()
    }

    /// Before the note is drawn again: the images drawn in the last frame
    /// (paragraph images from the painted text blocks, HTML ones from the
    /// hits), kept for the pointer; then the hits start over.
    pub(crate) fn snapshot_images(&mut self) {
        let mut hits_images = std::mem::take(&mut *self.img_edit.hits.images.borrow_mut());
        let mut hits_columns = std::mem::take(&mut *self.img_edit.hits.columns.borrow_mut());
        let mut hits_folds = std::mem::take(&mut *self.img_edit.hits.folds.borrow_mut());
        if self.image_editing() {
            let settings_rev = crate::settings::revision();
            let cur_rev = self.doc_rev();
            let same_epoch = self.img_edit.shown_doc_rev == cur_rev
                && self.img_edit.shown_settings_rev == settings_rev;
            // An edit while the note changed (an undo, or another edit) may move or replace the image under a gesture.
            let mut cancelled = self.img_edit.drag.take_if(|d| d.doc_rev != cur_rev).is_some();
            cancelled |= self.img_edit.moving.take_if(|d| d.doc_rev != cur_rev).is_some();
            if let Some(drag) = self.img_edit.divider_drag.take_if(|d| d.doc_rev != cur_rev) {
                self.img_edit.hits.preview.take();
                self.note_height_row(drag.start.divider.block(), false);
                cancelled = true;
            }
            if cancelled {
                self.set_img_drag_fast(false);
            }
            self.img_edit.shown_doc_rev = cur_rev;
            self.img_edit.shown_settings_rev = settings_rev;

            let prev_shown = if same_epoch {
                std::mem::take(&mut self.img_edit.shown)
            } else {
                Vec::new()
            };
            let prev_columns = if same_epoch {
                std::mem::take(&mut self.img_edit.columns)
            } else {
                Vec::new()
            };
            let prev_folds = if same_epoch {
                std::mem::take(&mut self.img_edit.folds)
            } else {
                Vec::new()
            };

            let paint_delta = self
                .img_edit
                .last_paint_scroll
                .get()
                .and_then(|(top, sgen)| self.list.scroll_delta_from_untracked(top, sgen).0)
                .unwrap_or(px(0.0));
            let rel_y_for = |block: usize, bounds: Bounds<Pixels>| -> Pixels {
                self.list
                    .item_span_snapped_untracked(block, self.style.dpr)
                    .map_or(px(0.0), |(by, _)| bounds.top() - (by + paint_delta))
            };

            let mut replaced_lines = HashSet::new();
            for s in &mut hits_images {
                s.rel_y = rel_y_for(s.block, s.bounds);
                s.caption_rel_y = s.caption_bounds.map_or(px(0.0), |cb| rel_y_for(s.block, cb));
                replaced_lines.insert(s.place().line);
            }
            let mut fresh = hits_images;
            for (path, (bounds, lay)) in &self.painted {
                if path.cell.is_some() {
                    continue;
                }
                if !matches!(self.doc.node(path), Some(Block::Paragraph(_))) && !self.is_html_image_line_cached(path) {
                    continue;
                }
                let figures = lay.image_figures(bounds.origin);
                if figures.is_empty() {
                    continue;
                }
                let Some(layout) = imglayout::document_line(&self.doc, path) else { continue };
                let matches_prev = same_epoch && {
                    let mut prev_iter = prev_shown.iter().filter(|p| p.block == path.block && p.steps == path.steps);
                    let mut count = 0usize;
                    let ok = figures.iter().all(|(r, c)| {
                        count += 1;
                        prev_iter
                            .next()
                            .is_some_and(|p| p.bounds == *r && p.caption_bounds == *c && p.room == lay.width)
                    });
                    ok && count == figures.len() && prev_iter.next().is_none()
                };
                if matches_prev {
                    continue;
                }
                replaced_lines.insert(path.clone());
                let row = layout.images.len() > 1 && layout.images.iter().all(|i| i.width.is_some());
                for (index, (bounds, caption_bounds)) in figures.into_iter().enumerate() {
                    let rel_y = rel_y_for(path.block, bounds);
                    let caption_rel_y = caption_bounds.map_or(px(0.0), |cb| rel_y_for(path.block, cb));
                    fresh.push(ShownImage { block: path.block, steps: path.steps.clone(), index, bounds, caption_bounds, rel_y, caption_rel_y, room: lay.width, row });
                }
            }
            let mut shown = merge_preserved_shown(prev_shown, fresh, &replaced_lines, &self.doc);
            shown.sort_unstable_by(|a, b| (a.block, &a.steps, a.index).cmp(&(b.block, &b.steps, b.index)));

            let mut col_blocks = HashSet::new();
            for c in &mut hits_columns {
                c.rel_ys = c.boxes.iter().map(|b| rel_y_for(c.block, *b)).collect();
                col_blocks.insert(c.block);
            }
            for c in prev_columns {
                if !col_blocks.contains(&c.block) && c.block < self.doc.blocks.len() {
                    hits_columns.push(c);
                }
            }
            hits_columns.sort_unstable_by_key(|c| c.block);
            self.img_edit.columns = hits_columns;
            for fold in &mut hits_folds {
                for y in &mut fold.edges {
                    *y = rel_y_for(fold.path.block, Bounds::new(point(fold.left, *y), size(fold.width, px(0.0))));
                }
            }
            let fold_blocks: HashSet<_> = hits_folds.iter().map(|fold| fold.path.block).collect();
            hits_folds.extend(prev_folds.into_iter().filter(|fold| {
                !fold_blocks.contains(&fold.path.block) && self.shows_body_of(&fold.path)
            }));
            self.img_edit.folds = hits_folds;
            self.img_edit.dividers = self.image_dividers(&shown);
            self.img_edit.shown = shown;
        } else {
            self.img_edit.shown.clear();
            self.img_edit.columns.clear();
            self.img_edit.folds.clear();
            self.img_edit.shown_doc_rev = 0;
            self.img_edit.shown_settings_rev = 0;
            self.img_edit.dividers.clear();
            self.img_edit.hovered_divider = None;
            self.img_edit.divider_drag = None;
            self.img_edit.hits.preview.take();
            self.set_img_drag_fast(false);
        }
        if !self.image_editing() || self.current_image().is_none() {
            self.img_edit.selected = None;
            self.img_edit.selected_id = None;
            self.img_edit.drag = None;
            self.img_edit.moving = None;
            self.set_img_drag_fast(false);
        }
    }

    /// Whether the body of the fold at `path` is open to view.
    fn shows_body_of(&self, path: &TextPath) -> bool {
        !self.is_folded_away_cached(path) && self.doc.fold(path).is_some_and(|fold| !fold.folded)
    }

    /// Forgets where the bodies of the folds of `block` were drawn: one of them opens or closes.
    pub(crate) fn forget_fold_rows(&mut self, block: usize) {
        self.img_edit.folds.retain(|fold| fold.path.block != block);
        self.invalidate_drawn_layout();
    }

    pub(crate) fn is_moving_image(&self) -> bool {
        self.img_edit.moving.as_ref().is_some_and(|drag| drag.active)
    }

    /// Puts the drop line where the image would go now that the note may have moved below the
    /// pointer. Whether that is another place than before.
    pub(crate) fn follow_note_with_drop_line(&mut self) -> bool {
        let Some(drag) = self.img_edit.moving.as_ref().filter(|drag| drag.active) else { return false };
        let marker = self.image_drop_marker(&drag.source, drag.at);
        let Some(drag) = self.img_edit.moving.as_mut().filter(|drag| drag.marker != marker) else { return false };
        drag.marker = marker;
        true
    }

    /// The selected image, as long as the image picked still stands there. The box and the bar
    /// ask this before they write; a change elsewhere in the note does not matter to them.
    pub(crate) fn current_image(&self) -> Option<&ImagePlace> {
        let at = self.img_edit.selected.as_ref()?;
        let id = imglayout::image_identity(&self.doc, at)?;
        (self.img_edit.selected_id.as_ref() == Some(&id)).then_some(at)
    }

    /// Puts `doc` in place of the whole note and gives the old one back. Which image is which is
    /// known only from their source then, so the picked one stays picked only when nothing else
    /// in either text reads like it: a twin may have come to its place.
    pub(crate) fn replace_doc_preserving_heights(
        &mut self,
        mut doc: marklore_core::Document,
    ) -> marklore_core::Document {
        doc.adopt_from(&mut self.doc);
        let old = std::mem::replace(&mut self.doc, doc);
        self.drop_stray_gap();
        if let Some((_, source, _)) = &self.img_edit.selected_id
            && [&old, &self.doc].iter().any(|d| d.save().matches(source.as_str()).take(2).count() != 1)
        {
            self.img_edit.selected = None;
            self.img_edit.selected_id = None;
        }
        old
    }

    pub(crate) fn replace_doc(&mut self, doc: marklore_core::Document) -> marklore_core::Document {
        let old = self.replace_doc_preserving_heights(doc);
        self.reset_document_heights();
        old
    }

    /// Whether the box of the picked image holds text that is not in the note yet.
    pub(crate) fn image_box_typed(&self, cx: &App) -> bool {
        self.current_image().is_some()
            && self.img_edit.box_inputs.as_ref().is_some_and(|bx| {
                [&bx.src, &bx.alt, &bx.title].into_iter().zip(&bx.shown).any(|(input, shown)| input.read(cx).text != *shown)
            })
    }

    /// Writes what is typed in the image box into the note, for a save that comes before the
    /// box loses the focus. The fields may still be typed in, so they are left as they are.
    pub(crate) fn commit_image_box(&mut self, cx: &mut Context<Self>) {
        if self.image_box_typed(cx) {
            self.write_image_box(true, cx);
        }
    }

    /// Writes what is typed in the image box before the note is left or its images stop being
    /// editable: the box hears of the lost focus only later. A composition ends as it stands.
    pub(crate) fn leave_image_box(&mut self, cx: &mut Context<Self>) {
        if let Some(bx) = &self.img_edit.box_inputs {
            for input in [&bx.src, &bx.alt, &bx.title] {
                if input.read(cx).marked.is_some() {
                    input.update(cx, |input, cx| input.end_composition(cx));
                }
            }
        }
        self.commit_image_box(cx);
    }

    fn tell_image_kept(&mut self, cx: &mut Context<Self>) {
        self.show_toast(marklore_core::i18n::t("没有删除图片：删除会改动笔记的其他内容，可在源码模式中删除"), cx);
    }

    /// Undo or redo replaced the document: end any active image gesture and
    /// drop the old image selection so a release or later action cannot hit
    /// another image that now stands at the same place.
    pub(crate) fn clear_image_on_history(&mut self, cx: &mut Context<Self>) {
        self.cancel_image_gesture(cx);
        self.img_edit.hovered_divider = None;
        let had_sel = self.img_edit.selected.take().is_some();
        self.img_edit.selected_id = None;
        if had_sel {
            cx.notify();
        }
    }

    pub(crate) fn clear_folded_image(&mut self, cx: &mut Context<Self>) {
        if self.img_edit.selected.as_ref().is_some_and(|at| self.is_folded_away_cached(&at.line)) {
            self.cancel_image_gesture(cx);
            self.img_edit.selected = None;
            self.img_edit.selected_id = None;
        }
    }

    fn image_dividers(&self, shown: &[ShownImage]) -> Vec<ShownDivider> {
        let mut dividers = Vec::new();
        for pair in shown.windows(2) {
            let [a, b] = [
                live_shown_untracked(pair[0].clone(), &self.list, self.style.dpr),
                live_shown_untracked(pair[1].clone(), &self.list, self.style.dpr),
            ];
            let line = a.place().line;
            if !a.row || !b.row || line != b.place().line || a.index + 1 != b.index {
                continue;
            }
            let Some(bounds) = divider_bounds(a.bounds, b.bounds) else { continue };
            let rel_y = self
                .list
                .item_span_snapped_untracked(a.block, self.style.dpr)
                .map_or(px(0.0), |(by, _)| bounds.top() - by);
            let room = f32::from(a.room);
            if room > 0.0 {
                dividers.push(ShownDivider {
                    divider: Divider { layout: DividerLayout::Row(line), left: a.index },
                    bounds, rel_y, room: a.room,
                    shares: [a.bounds, b.bounds].map(|r| f32::from(r.size.width) / room * 100.0),
                });
            }
        }
        for columns in &self.img_edit.columns {
            if !columns.side_by_side {
                continue;
            }
            let live_boxes: Vec<Bounds<Pixels>> = columns
                .boxes
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let ry = columns.rel_ys.get(i).copied().unwrap_or(px(0.0));
                    live_image_bounds_untracked(columns.block, ry, *b, &self.list, self.style.dpr)
                })
                .collect();
            let room: f32 = live_boxes.iter().map(|r| f32::from(r.size.width)).sum();
            if room <= 0.0 {
                continue;
            }
            for (left, pair) in live_boxes.windows(2).enumerate() {
                if let Some(bounds) = divider_bounds(pair[0], pair[1]) {
                    let rel_y = self
                        .list
                        .item_span_snapped_untracked(columns.block, self.style.dpr)
                        .map_or(px(0.0), |(by, _)| bounds.top() - by);
                    dividers.push(ShownDivider {
                        divider: Divider { layout: DividerLayout::Columns(columns.block), left },
                        bounds, rel_y, room: px(room),
                        shares: [pair[0], pair[1]].map(|r| f32::from(r.size.width) / room * 100.0),
                    });
                }
            }
        }
        dividers
    }

    /// The offset of image `at`'s inline atom inside its text block, when present.
    fn image_atom_offset(&self, at: &ImagePlace) -> Option<usize> {
        self.flat_cached(&at.line)
            .and_then(|flat| image_atom_offset_in(&flat, at.index))
    }

    /// The selected image when the current text selection covers exactly that
    /// image atom (no adjacent text, no task box, no block-edge flags).
    fn selected_image_only(&self) -> Option<ImagePlace> {
        if !self.image_editing() {
            return None;
        }
        let at = self.current_image()?;
        let range = self.selection_range()?;
        if range.start_before
            || range.end_after
            || range.task != marklore_core::select::TaskSel::None
            || range.end_task != marklore_core::select::TaskSel::None
            || range.start.path != at.line
            || range.end.path != at.line
        {
            return None;
        }
        let off = self.image_atom_offset(at)?;
        let end = off + marklore_core::edit::ATOM.len_utf8();
        (range.start.at == off && range.end.at == end).then(|| at.clone())
    }

    /// When the picked image alone is selected, as a press on it or its caption leaves it: writes
    /// what is typed in its box and puts the caret after it, for a block or formula that goes
    /// beside the image and not in its place.
    pub(crate) fn step_off_picked_image(&mut self, cx: &mut Context<Self>) {
        if self.selected_image_only().is_none() {
            return;
        }
        self.leave_image_box(cx);
        if let Some(range) = self.selection_range() {
            self.move_to(range.end, false, cx);
        }
        self.img_edit.selected = None;
        self.img_edit.selected_id = None;
    }

    /// Deletes the active selection (copying it first when `copy` is true) with
    /// one undo step. When the selection is exactly the selected image, uses
    /// `imglayout::remove_image` so result, refusal, undo and clipboard match
    /// the image bar's remove button. Returns `true` when a selection was
    /// handled (including a refused image removal).
    pub(crate) fn delete_selection_with_undo(
        &mut self,
        kind: crate::undo::Kind,
        copy: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(at) = self.selected_image_only() {
            let Some(edit) = imglayout::remove_image(&self.doc, at.clone(), |text| Self::open_doc_for_file(&self.file, text)) else {
                self.tell_image_kept(cx);
                return true;
            };
            if copy {
                self.copy_with_html(cx);
            }
            self.apply_image_removal(edit, &at, cx);
            return true;
        }
        if self.selection_range().is_none() && self.node_selection().is_none() {
            return false;
        }
        self.checkpoint(kind);
        if copy {
            self.copy_with_html(cx);
        }
        self.delete_selection_and_land(cx)
    }

    /// The selection is the one an image click installed over that image's
    /// atom: the image popover owns it, so the selection toolbar stays away.
    /// A selection that merely includes an image is an ordinary text selection.
    pub(crate) fn image_owns_selection(&self) -> bool {
        self.img_edit.selected.is_some()
            && self.anchor.as_ref().is_some_and(|a| {
                a.path == self.caret.path
                    && a.at.abs_diff(self.caret.at) <= marklore_core::edit::ATOM.len_utf8()
            })
    }

    /// The selected image resolved to current scroll position.
    pub(crate) fn selected_image(&self) -> Option<ShownImage> {
        let at = self.img_edit.selected.as_ref()?;
        self.img_edit
            .shown
            .iter()
            .find(|s| &s.place() == at)
            .cloned()
            .map(|s| live_shown(s, &self.list, self.style.dpr))
    }

    pub(crate) fn shown_images(&self) -> Vec<ShownImage> {
        self.img_edit
            .shown
            .iter()
            .cloned()
            .map(|s| live_shown(s, &self.list, self.style.dpr))
            .collect()
    }

    fn ensure_image_box_inputs(
        &mut self,
        cx: &mut Context<Self>,
    ) -> (Entity<FindInput>, Entity<FindInput>, Entity<FindInput>) {
        ensure_keys_bound(cx);
        if let Some(bx) = &self.img_edit.box_inputs {
            return (bx.src.clone(), bx.alt.clone(), bx.title.clone());
        }
        let make_field = |id: &'static str, placeholder: &'static str, cx: &mut Context<Self>| {
            let weak = cx.weak_entity();
            cx.new(|cx| {
                FindInput::new_standalone(
                    id,
                    "LinkInput",
                    placeholder,
                    self.style.clone(),
                    Rc::new(move |ev, window, cx| {
                        if let Some(ed) = weak.upgrade() {
                            ed.update(cx, |e, cx| e.on_image_box_input_event(ev, window, cx));
                        }
                    }),
                    cx,
                )
                .read_by_save()
            })
        };
        let src = make_field("image-box-src", marklore_core::i18n::t("图片地址"), cx);
        let alt = make_field("image-box-alt", marklore_core::i18n::t("替代文字"), cx);
        let title = make_field("image-box-title", marklore_core::i18n::t("图注"), cx);
        self.img_edit.box_inputs = Some(ImageBoxInputs {
            src: src.clone(),
            alt: alt.clone(),
            title: title.clone(),
            loaded: None,
            shown: Default::default(),
            keep_typed: false,
            focus_rev: 0,
            suppress_blur_apply: false,
        });
        (src, alt, title)
    }

    fn sync_image_box_inputs(&mut self, at: ImagePlace, cx: &mut Context<Self>) {
        let (src_ent, alt_ent, title_ent) = self.ensure_image_box_inputs(cx);
        let already = self
            .img_edit
            .box_inputs
            .as_ref()
            .is_some_and(|bx| bx.loaded.as_ref() == Some(&at));
        if already {
            return;
        }
        if let Some(bx) = self.img_edit.box_inputs.as_mut().filter(|bx| bx.keep_typed) {
            bx.loaded = Some(at);
            return;
        }
        let (src, alt, title) = imglayout::document_image_raw_attrs(&self.doc, &at).unwrap_or_default();
        src_ent.update(cx, |inp, cx| inp.set_text(&src, cx));
        alt_ent.update(cx, |inp, cx| inp.set_text(&alt, cx));
        title_ent.update(cx, |inp, cx| inp.set_text(&title, cx));
        let shown = [&src_ent, &alt_ent, &title_ent].map(|inp| inp.read(cx).text.clone());
        if let Some(bx) = &mut self.img_edit.box_inputs {
            bx.loaded = Some(at);
            bx.shown = shown;
        }
    }

    fn step_image_box_focus(&mut self, backward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bx) = &self.img_edit.box_inputs else {
            return;
        };
        if bx.src.read(cx).marked.is_some()
            || bx.alt.read(cx).marked.is_some()
            || bx.title.read(cx).marked.is_some()
        {
            return;
        }
        let fields = [&bx.src, &bx.alt, &bx.title];
        let cur = fields
            .iter()
            .position(|f| f.read(cx).is_focused(window))
            .unwrap_or(0);
        let next_ix = if backward { (cur + 2) % 3 } else { (cur + 1) % 3 };
        let next = fields[next_ix].read(cx).focus_handle(cx);
        window.focus(&next, cx);
        cx.notify();
    }

    fn reload_image_box_inputs(&mut self, cx: &mut Context<Self>) {
        if let Some(at) = self.img_edit.selected.clone() {
            if let Some(bx) = &mut self.img_edit.box_inputs {
                bx.loaded = None;
            }
            self.sync_image_box_inputs(at, cx);
        }
    }

    fn on_image_box_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Submit => {
                self.apply_image_box_inputs(cx);
                if let Some(bx) = &mut self.img_edit.box_inputs {
                    bx.suppress_blur_apply = true;
                }
                window.focus(&self.focus, cx);
                cx.notify();
            }
            FindInputEvent::Cancel => {
                self.reload_image_box_inputs(cx);
                if let Some(bx) = &mut self.img_edit.box_inputs {
                    bx.suppress_blur_apply = true;
                }
                window.focus(&self.focus, cx);
                cx.notify();
            }
            FindInputEvent::Tab => self.step_image_box_focus(false, window, cx),
            FindInputEvent::Changed => {
                if let Some(bx) = &mut self.img_edit.box_inputs {
                    bx.focus_rev = bx.focus_rev.wrapping_add(1);
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_image_box_blur(&mut self, cx: &mut Context<Self>) {
        let suppressed = self
            .img_edit
            .box_inputs
            .as_mut()
            .is_some_and(|bx| std::mem::take(&mut bx.suppress_blur_apply));
        if !suppressed && self.img_edit.selected.is_some() {
            // The press that took focus has already chosen the next pane.
            let pane = self.modes.last_pane();
            self.apply_image_box_inputs(cx);
            self.modes.set_last_pane(pane);
        }
    }

    /// Writes the fields the user changed to the image they were loaded from; when that image
    /// no longer stands there, what was typed is dropped.
    fn apply_image_box_inputs(&mut self, cx: &mut Context<Self>) -> bool {
        self.write_image_box(false, cx)
    }

    /// `saving`: the box stays as it is, with its cursor and selection, and a field in the middle
    /// of a composition is written by a later save or when the box is left.
    fn write_image_box(&mut self, saving: bool, cx: &mut Context<Self>) -> bool {
        let (Some(bx), Some(at)) = (&self.img_edit.box_inputs, self.current_image()) else {
            return false;
        };
        let (src, alt, title) = imglayout::document_image_raw_attrs(&self.doc, at).unwrap_or_default();
        let field = |input: &Entity<FindInput>, shown: &str, raw: String| {
            let input = input.read(cx);
            // A press can replace the fields before blur. Keep the preedit with its image.
            if input.text == shown || saving && input.marked.is_some() { raw } else { input.text.clone() }
        };
        let src = field(&bx.src, &bx.shown[0], src);
        let alt = field(&bx.alt, &bx.shown[1], alt);
        let title = field(&bx.title, &bx.shown[2], title);
        let edit = imglayout::edit_image_attrs(&self.doc, at.clone(), &src, &alt, &title);
        if let Some(bx) = &mut self.img_edit.box_inputs {
            bx.keep_typed = saving;
        }
        let applied = self.apply_image_layout(edit, cx);
        if applied {
            // Beside the source pane the note is saved from the text of the pane used last.
            self.sync_rich_to_source(cx);
        }
        if let Some(bx) = &mut self.img_edit.box_inputs {
            bx.keep_typed = false;
            if applied && saving {
                for (input, shown) in [&bx.src, &bx.alt, &bx.title].into_iter().zip(&mut bx.shown) {
                    let input = input.read(cx);
                    // A field in the middle of a composition was not written.
                    if input.marked.is_none() {
                        shown.clone_from(&input.text);
                    }
                }
            }
        }
        if !applied && !saving {
            self.reload_image_box_inputs(cx);
        }
        applied
    }

    // The floating bar gets the press instead of the preview pane. Take Source first,
    // then check that the button or field still belongs to the same image.
    fn use_image_bar(&mut self, at: &ImagePlace, cx: &mut Context<Self>) -> bool {
        self.end_source_composition(cx);
        self.commit_pending_source(cx);
        if !self.image_editing() || self.current_image() != Some(at) {
            return false;
        }
        if self.modes.last_pane() != crate::editsplit::ActivePane::Preview {
            self.modes.set_last_pane(crate::editsplit::ActivePane::Preview);
            cx.notify();
        }
        true
    }

    fn remove_image(&mut self, at: ImagePlace, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let edit = imglayout::remove_image(&self.doc, at.clone(), |text| Self::open_doc_for_file(&self.file, text));
        if edit.is_none() {
            self.tell_image_kept(cx);
        }
        let removed = edit.is_some_and(|edit| self.apply_image_removal(edit, &at, cx));
        if removed {
            window.focus(&self.focus, cx);
            cx.notify();
        }
        removed
    }

    /// Selects image `index` of block `block`; installs an editing selection
    /// over that image's inline atom (or its node when HTML-only) so Backspace/Delete
    /// deletes the selected image rather than the block before it.
    pub(crate) fn select_image(&mut self, at: ImagePlace, cx: &mut Context<Self>) {
        if self.current_image() != Some(&at) && let Some(bx) = &mut self.img_edit.box_inputs {
            bx.loaded = None;
        }
        self.img_edit.selected_id = imglayout::image_identity(&self.doc, &at);
        self.img_edit.selected = Some(at.clone());
        self.sync_image_box_inputs(at.clone(), cx);
        let path = at.line.clone();
        if let Some(flat) = self.flat_cached(&path) {
            if let Some(off) = image_atom_offset_in(&flat, at.index) {
                self.move_to(Caret { path: path.clone(), at: off }, false, cx);
                self.move_to(Caret { path, at: off + marklore_core::edit::ATOM.len_utf8() }, true, cx);
                return;
            }
            self.move_to(Caret { path, at: 0 }, false, cx);
            return;
        }
        self.apply_node_landing(path, cx);
    }

    /// Ends any open composition and writes typed image-box fields into the note before a
    /// gesture starts, so the deferred blur does not bump `doc_rev` mid-drag.
    fn commit_image_box_for_gesture(&mut self, cx: &mut Context<Self>) {
        if let Some(bx) = &self.img_edit.box_inputs {
            for input in [&bx.src, &bx.alt, &bx.title] {
                if input.read(cx).marked.is_some() {
                    input.update(cx, |input, cx| input.end_composition(cx));
                }
            }
        }
        if self.image_box_typed(cx) {
            self.apply_image_box_inputs(cx);
        }
    }

    /// Writes what was typed for the picked image before a press picks image `at` and the box
    /// loads that one. This rewrites the picked image alone, so `at` still stands at its place;
    /// `false` if it does not after all.
    fn commit_box_before_picking(&mut self, at: &ImagePlace, cx: &mut Context<Self>) -> bool {
        if self.img_edit.selected.as_ref().is_none_or(|picked| picked == at) {
            return true;
        }
        let id = imglayout::image_identity(&self.doc, at);
        self.commit_image_box_for_gesture(cx);
        imglayout::image_identity(&self.doc, at) == id
    }

    /// A press in the editor: on a handle of the selected image it starts a
    /// resize, on an image of a line of images it selects it, on a rendered
    /// caption it selects the image and focuses the caption input, elsewhere it
    /// lets the selection go. Returns the focus handle to activate when taken.
    fn image_mouse_down(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> Option<FocusHandle> {
        if self.preview_paint_is_stale() {
            return None;
        }
        if self.img_edit.bar.get().is_some_and(|b| b.contains(&pos)) {
            return None;
        }
        if !self.list.viewport_bounds().contains(&pos) {
            return None;
        }
        if let Some(start) = self.divider_at(pos) {
            self.commit_image_box_for_gesture(cx);
            self.img_edit.divider_drag = Some(DividerDrag { start, x: pos.x, doc_rev: self.doc_rev() });
            self.set_img_drag_fast(true);
            cx.notify();
            return Some(self.focus.clone());
        }
        if let Some(sel) = self.selected_image() {
            for (k, h) in handles(sel.bounds).into_iter().enumerate() {
                if grab(h).contains(&pos) {
                    self.commit_image_box_for_gesture(cx);
                    let line = imglayout::document_line(&self.doc, &sel.place().line);
                    let alone = line.as_ref().is_some_and(|l| l.images.len() == 1);
                    let centred = line.is_some_and(|l| l.images.get(sel.index).is_some_and(|i| i.align.is_none()));
                    self.img_edit.drag = Some(Drag {
                        image: sel,
                        x0: pos.x,
                        dir: if k == 1 { 1.0 } else { -1.0 },
                        factor: if alone && centred { 2.0 } else { 1.0 },
                        share: None,
                        doc_rev: self.doc_rev(),
                    });
                    self.set_img_drag_fast(true);
                    cx.notify();
                    return Some(self.focus.clone());
                }
            }
        }
        let shown = self.shown_images();
        if let Some(hit) = shown.iter().find(|s| s.bounds.contains(&pos)) {
            let source = hit.place();
            if self.img_edit.selected.as_ref() == Some(&source) {
                self.commit_image_box_for_gesture(cx);
            } else if !self.commit_box_before_picking(&source, cx) {
                return None;
            }
            self.select_image(source.clone(), cx);
            if source.can_drag() {
                self.img_edit.moving = Some(MoveImage::new(source, pos, self.doc_rev()));
                self.set_img_drag_fast(true);
            }
            return Some(self.focus.clone());
        }
        if let Some(hit) = shown
            .iter()
            .find(|s| s.caption_bounds.is_some_and(|cb| cb.contains(&pos)))
        {
            if !self.commit_box_before_picking(&hit.place(), cx) {
                return None;
            }
            self.select_image(hit.place(), cx);
            let (_, _, title_ent) = self.ensure_image_box_inputs(cx);
            self.sync_image_box_inputs(hit.place(), cx);
            return Some(title_ent.read(cx).focus_handle(cx));
        }
        if self.img_edit.selected.is_some() {
            self.apply_image_box_inputs(cx);
            self.img_edit.selected = None;
            self.img_edit.selected_id = None;
            cx.notify();
        }
        None
    }

    fn image_gesture_stale(&self) -> bool {
        self.img_edit.moving.as_ref().is_some_and(|d| d.doc_rev != self.doc_rev())
            || self.img_edit.divider_drag.as_ref().is_some_and(|d| d.doc_rev != self.doc_rev())
            || self.img_edit.drag.as_ref().is_some_and(|d| d.doc_rev != self.doc_rev())
    }

    fn image_mouse_move(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.image_gesture_stale() {
            self.cancel_image_gesture(cx);
            return;
        }
        if let Some(d) = self.img_edit.divider_drag.as_ref() {
            let divider = &d.start.divider;
            let delta = f32::from(pos.x - d.x) / f32::from(d.start.room) * 100.0;
            let preview = imglayout::divider_shares(d.start.shares, delta).map(|shares| (divider.clone(), shares));
            if *self.img_edit.hits.preview.borrow() != preview {
                self.img_edit.hits.preview.replace(preview);
                let block = divider.block();
                self.note_height_row(block, false);
                cx.notify();
            }
        } else if let Some(d) = self.img_edit.drag.as_mut() {
            let w = d.image.bounds.size.width + (pos.x - d.x0) * d.dir * d.factor;
            let next = Some(imglayout::share_of(f32::from(w), f32::from(d.image.room)));
            if d.share != next {
                d.share = next;
                cx.notify();
            }
        } else if let Some(drag) = self.img_edit.moving.as_ref() {
            let delta = pos - drag.start;
            if drag.active || delta.x.abs().max(delta.y.abs()) >= px(space::S1) {
                let marker = self.image_drop_marker(&drag.source, pos);
                if let Some(drag) = self.img_edit.moving.as_mut() {
                    drag.active = true;
                    drag.at = pos;
                    drag.marker = marker;
                }
                cx.notify();
            }
        } else {
            let hover = self.divider_at(pos).map(|d| d.divider);
            if self.img_edit.hovered_divider != hover {
                self.img_edit.hovered_divider = hover;
                cx.notify();
            }
        }
    }

    fn image_mouse_up(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.image_gesture_stale() {
            self.cancel_image_gesture(cx);
            return;
        }
        self.set_img_drag_fast(false);
        let marker = self.img_edit.moving.as_ref().filter(|drag| drag.active)
            .and_then(|drag| self.image_drop_marker(&drag.source, pos));
        if let Some(drag) = self.img_edit.moving.take() {
            if drag.active {
                let edit = marker.and_then(|marker| self.image_drop_edit(drag.source, marker.target));
                self.apply_image_layout(edit, cx);
                cx.notify();
            }
            return;
        }
        if let Some(drag) = self.img_edit.divider_drag.take() {
            let block = drag.start.divider.block();
            self.note_height_row(block, false);
            self.img_edit.hovered_divider = None;
            if let Some((divider, shares)) = self.img_edit.hits.preview.take() {
                let edit = match divider.layout {
                    DividerLayout::Row(line) => imglayout::set_row_shares(&self.doc, line, divider.left, shares),
                    DividerLayout::Columns(block) => imglayout::set_column_shares(&self.doc, block, divider.left, shares),
                };
                self.apply_image_layout(edit, cx);
            }
            cx.notify();
            return;
        }
        let Some(d) = self.img_edit.drag.take() else { return };
        if let Some(share) = d.share {
            self.resize_image(d.image.place(), Some(imglayout::percent(share)), cx);
        }
        cx.notify();
    }

    pub(crate) fn cancel_image_gesture(&mut self, cx: &mut Context<Self>) -> bool {
        self.set_img_drag_fast(false);
        let move_cancelled = self.img_edit.moving.take().is_some();
        let resize_cancelled = self.img_edit.drag.take().is_some();
        let divider = self.img_edit.divider_drag.take();
        let preview_cancelled = self.img_edit.hits.preview.take().is_some();
        if let Some(drag) = &divider {
            self.img_edit.hovered_divider = None;
            let block = drag.start.divider.block();
            self.note_height_row(block, false);
        }
        let cancelled = move_cancelled || resize_cancelled || divider.is_some() || preview_cancelled;
        if cancelled {
            cx.notify();
        }
        cancelled
    }

    fn image_drop_edit(&self, source: ImagePlace, target: DropTarget) -> Option<LayoutEdit> {
        match target {
            DropTarget::Side(target, right) => imglayout::move_beside(&self.doc, source, target, right),
            DropTarget::Gap(gap) => {
                imglayout::move_to_gap(&self.doc, source, &gap, |text| Self::open_doc_for_file(&self.file, text))
            }
        }
    }

    /// The gap nearest to `pos` in the innermost open fold whose body it is over, and where the
    /// drop line stands there: its left end, its middle's height and its width.
    fn fold_gap_at(&self, pos: Point<Pixels>) -> Option<(Gap, Point<Pixels>, Pixels)> {
        let (fold, top) = self
            .img_edit
            .folds
            .iter()
            .filter(|fold| self.shows_body_of(&fold.path))
            .filter_map(|fold| {
                let (top, height) = self.list.item_span_snapped(fold.path.block, self.style.dpr)?;
                let (first, last) = (top + *fold.edges.first()?, top + *fold.edges.last()?);
                (height > px(0.0) && first <= pos.y && pos.y < last).then_some((fold, top))
            })
            .max_by_key(|(fold, _)| fold.path.steps.len())?;
        let (index, y) = fold.edges.iter().map(|y| top + *y).enumerate().min_by_key(|(_, y)| (pos.y - *y).abs())?;
        Some((Gap { fold: Some(fold.path.clone()), index }, point(fold.left, y), fold.width))
    }

    fn image_drop_marker(&self, source: &ImagePlace, pos: Point<Pixels>) -> Option<DropMarker> {
        let view = self.list.viewport_bounds();
        if !view.contains(&pos) {
            return None;
        }
        let side = |target, bounds: Bounds<Pixels>| {
            let right = near_image_side(pos, bounds)?;
            let target = DropTarget::Side(target, right);
            self.image_drop_edit(source.clone(), target.clone())?;
            let x = if right { bounds.right() } else { bounds.left() };
            Some(DropMarker {
                target,
                line: Bounds::new(point(x - px(DROP_LINE) / 2.0, bounds.top()), size(px(DROP_LINE), bounds.size.height)),
            })
        };
        let image = self
            .img_edit
            .shown
            .iter()
            .cloned()
            .map(|s| live_shown(s, &self.list, self.style.dpr))
            .find(|s| s.bounds.contains(&pos));
        if let Some(image) = image {
            if &image.place() == source {
                return None;
            }
            if let Some(marker) = side(SideTarget::Image(image.place()), image.bounds) {
                return Some(marker);
            }
        }
        for group in &self.img_edit.columns {
            for (column, raw) in group.boxes.iter().copied().enumerate() {
                let ry = group.rel_ys.get(column).copied().unwrap_or(px(0.0));
                let bounds = live_image_bounds(group.block, ry, raw, &self.list, self.style.dpr);
                if let Some(marker) = side(SideTarget::Column { block: group.block, column }, bounds) {
                    return Some(marker);
                }
            }
        }

        let gap_marker = |gap: Gap, at: Point<Pixels>, width: Pixels| {
            let drag = self.img_edit.moving.as_ref()
                .filter(|drag| &drag.source == source && drag.doc_rev == self.doc_rev());
            let known = drag.and_then(|drag| drag.tried.borrow().get(&gap).copied());
            let moves = known.unwrap_or_else(|| {
                let moves = self.image_drop_edit(source.clone(), DropTarget::Gap(gap.clone())).is_some();
                if let Some(drag) = drag {
                    drag.tried.borrow_mut().insert(gap.clone(), moves);
                }
                moves
            });
            moves.then(|| DropMarker {
                target: DropTarget::Gap(gap),
                line: Bounds::new(point(at.x, at.y - px(DROP_LINE) / 2.0), size(width, px(DROP_LINE))),
            })
        };
        // An image in a column goes only to gaps of the note.
        let in_column = source.can_move() && !source.line.steps.is_empty();
        if !in_column && let Some((gap, at, width)) = self.fold_gap_at(pos) {
            return gap_marker(gap, at, width);
        }

        let column_width = px(self.column_width_for_list(self.live_list_width(None)));
        let top = self.list.logical_scroll_top().item_ix;
        let mut nearest = None;
        for block in top..self.list.item_count() {
            let Some(mut bounds) = self.list.bounds_for_item(block) else { break };
            if bounds.top() > view.bottom() {
                break;
            }
            if bounds.size.height <= px(0.0) {
                continue;
            }
            let width = column_width.min(bounds.size.width);
            bounds.origin.x = bounds.center().x - width / 2.0;
            bounds.size.width = width;
            if pos.y <= bounds.bottom() {
                if let Some(marker) = side(SideTarget::Block(block), bounds) {
                    return Some(marker);
                }
                nearest = Some((block, bounds));
                break;
            }
            nearest = Some((block, bounds));
        }
        let (block, bounds) = nearest?;
        let after = pos.y > bounds.center().y;
        let y = if after { bounds.bottom() } else { bounds.top() };
        gap_marker(Gap::in_note(block + usize::from(after)), point(bounds.left(), y), bounds.size.width)
    }

    /// Image `index` of block `block` given `width` (`None`: its own size).
    fn resize_image(&mut self, at: ImagePlace, width: Option<String>, cx: &mut Context<Self>) -> bool {
        let edit = imglayout::document_line(&self.doc, &at.line).and_then(|mut line| {
            let image = line.images.get_mut(at.index)?;
            if image.width == width { return None; }
            image.width = width;
            imglayout::replace_document_line(&self.doc, at.line, line, Some(at.index))
        });
        self.apply_image_layout(edit, cx)
    }

    /// The image alone on block `block`'s line aligned (`None`: centred).
    fn align_image(&mut self, at: ImagePlace, align: &str, cx: &mut Context<Self>) -> bool {
        let edit = imglayout::document_line(&self.doc, &at.line).and_then(|mut line| {
            let [image] = line.images.as_mut_slice() else { return None };
            let align = (align != "center").then(|| align.to_owned());
            if image.align == align { return None; }
            image.align = align;
            imglayout::replace_document_line(&self.doc, at.line, line, Some(at.index))
        });
        self.apply_image_layout(edit, cx)
    }

    /// Takes image `at` out as one undo step. The caret stays where the image was: in what is left
    /// of its line, else in the text next to it.
    fn apply_image_removal(&mut self, edit: LayoutEdit, at: &ImagePlace, cx: &mut Context<Self>) -> bool {
        let images = |line: &TextPath| imglayout::document_line(&self.doc, line).map_or(0, |line| line.images.len());
        let mut before = at.index;
        if matches!(at.line.steps.first(), Some(Step::Column(..))) {
            let leaves = self.doc.leaf_paths();
            before += leaves.iter().filter(|p| p.block == at.line.block && **p < at.line).map(images).sum::<usize>();
        }
        let removed = RemovedImage { at, row_stays: images(&at.line) > 1, before, blocks: edit.entries.len() };
        self.apply_image_layout_landing(Some(edit), Some(removed), cx)
    }

    /// The caret for a line of images that lost one. If the line stays, before the image now in its
    /// place, else at the line's end: a column's line is written anew, so offsets from before the
    /// removal say nothing. If it went, before the block that stands there now, else in the text
    /// next to it. `None`: at the start of the block the image was in.
    fn landing_after_image(&self, removed: RemovedImage) -> Option<Caret> {
        let RemovedImage { at, row_stays, before, blocks } = removed;
        let line = &at.line;
        let len = |path: &TextPath| self.flat_cached(path).map(|flat| flat.text.len());
        if let Some(&Step::Column(col, _)) = line.steps.first()
            && !matches!(self.doc.blocks.get(line.block).map(|e| &e.block), Some(Block::Columns(_)))
        {
            // No columns any more: one line of their images, or what the only one left held.
            let row = TextPath::top(line.block);
            if blocks == 1 && imglayout::document_line(&self.doc, &row).is_some() {
                let next = self.image_atom_offset(&ImagePlace { line: row.clone(), index: before });
                return Some(Caret { at: next.or_else(|| len(&row))?, path: row });
            }
            if col == 0 {
                return None;
            }
            let path = (line.block..line.block + blocks).rev().find_map(|block| {
                self.doc
                    .text_paths_in(block)
                    .into_iter()
                    .rev()
                    .find(|p| !self.is_folded_away_cached(p))
            })?;
            return Some(Caret { at: len(&path)?, path });
        }
        if !self.is_folded_away_cached(line) && let Some(flat) = self.flat_cached(line) {
            let at = if row_stays { image_atom_offset_in(&flat, at.index).unwrap_or(flat.text.len()) } else { 0 };
            return Some(Caret { path: line.clone(), at });
        }
        let (_, holder) = line.steps.split_last()?;
        let texts: Vec<_> = self
            .doc
            .text_paths_in(line.block)
            .into_iter()
            .filter(|p| !self.is_folded_away_cached(p))
            .collect();
        let next = texts.iter().find(|path| *path > line);
        let prev = texts.iter().rev().find(|path| *path < line);
        if let Some(path) = next.filter(|path| prev.is_none() || path.steps.starts_with(holder)) {
            return Some(Caret { path: path.clone(), at: 0 });
        }
        prev.map(|path| Caret { path: path.clone(), at: len(path).unwrap_or(0) })
    }

    /// One undo step: the block written again as `make` gives it.
    pub(crate) fn apply_image_layout(&mut self, edit: Option<LayoutEdit>, cx: &mut Context<Self>) -> bool {
        self.apply_image_layout_landing(edit, None, cx)
    }

    fn apply_image_layout_landing(
        &mut self,
        edit: Option<LayoutEdit>,
        removed: Option<RemovedImage>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.image_editing() {
            return false;
        }
        let Some(edit) = edit else { return false };
        let range = edit.range.clone();
        let selected = edit.selected.clone();
        let snap = self.snapshot();
        edit.apply(&mut self.doc);
        let (lo, old_hi, new_hi) = self.span_after_edit(range.start, range.end);
        self.push_undo(snap);
        self.bump_rev();
        if let Some(at) = selected {
            self.select_image(at, cx);
        } else {
            self.img_edit.selected = None;
            self.img_edit.selected_id = None;
            self.anchor = None;
            self.active = None;
            let block = range.start.min(self.doc.blocks.len().saturating_sub(1));
            self.caret = removed
                .and_then(|removed| self.landing_after_image(removed))
                .or_else(|| {
                    let leaves: Vec<_> = self
                        .doc
                        .leaf_paths()
                        .into_iter()
                        .filter(|p| !self.is_folded_away_cached(p))
                        .collect();
                    let path = leaves.iter().find(|p| p.block >= block).or(leaves.first())?.clone();
                    Some(Caret { path, at: 0 })
                })
                .unwrap_or_else(|| Caret { path: TextPath::top(0), at: 0 });
        }
        self.finish_edited_range(lo, old_hi, new_hi, cx);
        true
    }

    fn divider_at(&self, pos: Point<Pixels>) -> Option<ShownDivider> {
        if !self.list.viewport_bounds().contains(&pos) {
            return None;
        }
        self.img_edit
            .dividers
            .iter()
            .cloned()
            .map(|d| live_divider(d, &self.list, self.style.dpr))
            .find(|d| d.bounds.contains(&pos))
    }

    /// The frame, handles and bar of the selected image, and the pointer
    /// handling for them (none outside Edit).
    pub(crate) fn render_image_overlay(&self, this: &gpui::Entity<Editor>) -> Option<AnyElement> {
        if !self.image_editing() {
            return None;
        }
        let ed = this.clone();
        let origin = self.img_edit.origin.clone();
        let last_paint_scroll = self.img_edit.last_paint_scroll.clone();
        let scroll_list = self.list.clone();
        let listen = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                origin.set(Some(bounds.origin));
                let (_, top, sgen) = scroll_list.scroll_delta_from_untracked(ListOffset::default(), 0);
                last_paint_scroll.set(Some((top, sgen)));
                let e = ed.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                        return;
                    }
                    let may_hit = {
                        let ed = e.read(cx);
                        (!ed.img_edit.shown.is_empty() || ed.img_edit.selected.is_some())
                            && !ed.preview_paint_is_stale()
                            && ed.takes_press_at(ev.position, window)
                    };
                    if may_hit {
                        if let Some(focus) = e.update(cx, |e, cx| e.image_mouse_down(ev.position, cx)) {
                            // The press ends here, so the pane does not hear of it.
                            e.update(cx, |e, _| e.modes.set_last_pane(crate::editsplit::ActivePane::Preview));
                            window.focus(&focus, cx);
                            cx.stop_propagation();
                        }
                    }
                });
                let e = ed.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let edit = &e.read(cx).img_edit;
                    let dragging = edit.drag.is_some() || edit.divider_drag.is_some() || edit.moving.is_some();
                    if dragging && ev.pressed_button != Some(MouseButton::Left) {
                        e.update(cx, |e, cx| {
                            e.cancel_image_gesture(cx);
                        });
                        cx.stop_propagation();
                        return;
                    }
                    if dragging {
                        e.update(cx, |e, cx| e.image_mouse_move(ev.position, cx));
                        cx.stop_propagation();
                    } else if ev.pressed_button.is_none() {
                        let changed = {
                            let ed = e.read(cx);
                            ed.img_edit.hovered_divider != ed.divider_at(ev.position).map(|d| d.divider)
                        };
                        if changed {
                            e.update(cx, |e, cx| e.image_mouse_move(ev.position, cx));
                        }
                    }
                });
                let e = ed.clone();
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    let edit = &e.read(cx).img_edit;
                    if phase == DispatchPhase::Capture && ev.button == MouseButton::Left
                        && (edit.drag.is_some() || edit.divider_drag.is_some() || edit.moving.is_some()) {
                        e.update(cx, |e, cx| e.image_mouse_up(ev.position, cx));
                        cx.stop_propagation();
                    }
                });
                let e = ed.clone();
                window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && e.read(cx).img_edit.hovered_divider.is_some() {
                        e.update(cx, |e, cx| {
                            if e.img_edit.hovered_divider.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let moving = self.img_edit.moving.as_ref().filter(|drag| drag.active);
        let moving_marker = moving.and_then(|drag| drag.marker.as_ref()).map(|m| m.line);
        let div_drag = self.img_edit.divider_drag.as_ref();
        let divider_key = div_drag.map(|d| &d.start.divider).or(self.img_edit.hovered_divider.as_ref());
        let active_divider = self
            .img_edit
            .dividers
            .iter()
            .find(|d| Some(&d.divider) == divider_key)
            .cloned()
            .map(|d| (d, div_drag.is_some()));
        let selected = self
            .img_edit
            .selected
            .as_ref()
            .and_then(|at| self.img_edit.shown.iter().find(|s| &s.place() == at).cloned());
        let box_inputs = self
            .img_edit
            .box_inputs
            .as_ref()
            .map(|bx| (bx.src.clone(), bx.alt.clone(), bx.title.clone()));
        let focus_rev = self.img_edit.box_inputs.as_ref().map_or(0, |bx| bx.focus_rev);
        let drag_preview = self
            .img_edit
            .drag
            .as_ref()
            .filter(|d| d.share.is_some())
            .map(|d| (d.image.room, d.share.unwrap_or(100.0), d.factor, d.dir));
        let show_bar = self.img_edit.drag.is_none() && div_drag.is_none() && moving.is_none();
        let props = ImageOverlayProps {
            ed: this.clone(),
            list: self.list.clone(),
            origin: self.img_edit.origin.clone(),
            bar_cell: self.img_edit.bar.clone(),
            layout_bar_cell: self.img_edit.layout_bar.clone(),
            remove_btn_cell: self.img_edit.remove_btn.clone(),
            bar_slot: self.img_edit.bar_slot.clone(),
            box_inputs,
            focus_rev,
            doc_rev: self.doc_rev(),
            selected,
            drag_preview,
            active_divider,
            moving_marker,
            show_bar,
        };
        let out = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(listen)
            .child(ImageOverlayElement { props });
        Some(out.into_any_element())
    }
}

#[derive(Clone)]
struct ImageOverlayProps {
    ed: Entity<Editor>,
    list: ListState,
    origin: Rc<Cell<Option<Point<Pixels>>>>,
    bar_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    layout_bar_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Shared for the editor's life, so it never changes the props.
    bar_slot: FloatSlot,
    remove_btn_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    box_inputs: Option<(Entity<FindInput>, Entity<FindInput>, Entity<FindInput>)>,
    focus_rev: u64,
    doc_rev: u64,
    selected: Option<ShownImage>,
    drag_preview: Option<(Pixels, f32, f32, f32)>,
    active_divider: Option<(ShownDivider, bool)>,
    moving_marker: Option<Bounds<Pixels>>,
    show_bar: bool,
}

impl PartialEq for ImageOverlayProps {
    fn eq(&self, other: &Self) -> bool {
        self.ed == other.ed
            && Rc::ptr_eq(&self.origin, &other.origin)
            && Rc::ptr_eq(&self.bar_cell, &other.bar_cell)
            && Rc::ptr_eq(&self.layout_bar_cell, &other.layout_bar_cell)
            && Rc::ptr_eq(&self.remove_btn_cell, &other.remove_btn_cell)
            && self.box_inputs == other.box_inputs
            && self.focus_rev == other.focus_rev
            && self.doc_rev == other.doc_rev
            && self.selected == other.selected
            && self.drag_preview == other.drag_preview
            && self.active_divider == other.active_divider
            && self.moving_marker == other.moving_marker
            && self.show_bar == other.show_bar
    }
}

struct ImageOverlayView {
    props: Rc<RefCell<ImageOverlayProps>>,
    /// The image the bar was last placed for.
    bar_for: Option<ImagePlace>,
    bound_inputs: Option<(EntityId, EntityId, EntityId)>,
    _focus_subs: Vec<Subscription>,
}

impl ImageOverlayView {
    fn new(props: Rc<RefCell<ImageOverlayProps>>) -> Self {
        Self { props, bar_for: None, bound_inputs: None, _focus_subs: Vec::new() }
    }
}

struct ImageOverlayElement {
    props: ImageOverlayProps,
}

impl Element for ImageOverlayElement {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let key = self.props.ed.entity_id();
        let mut el = crate::motion::keyed_view(
            ("image-overlay-view", key).into(),
            window,
            cx,
            ImageOverlayView::new,
            self.props.clone(),
        )
        .into_any_element();
        let layout_id = el.request_layout(window, cx);
        (layout_id, el)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        el: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        el.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        el: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        el.paint(window, cx);
    }
}

impl gpui::Render for ImageOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.props.borrow().clone();
        p.bar_cell.set(None);
        if p.selected.is_none() {
            self.bar_for = None;
            p.bar_slot.reset();
        }
        p.layout_bar_cell.set(None);
        p.remove_btn_cell.set(None);
        if let Some((src, alt, title)) = &p.box_inputs {
            let ids = (src.entity_id(), alt.entity_id(), title.entity_id());
            if self.bound_inputs != Some(ids) {
                self.bound_inputs = Some(ids);
                let src_fh = src.read(cx).focus_handle(cx);
                let alt_fh = alt.read(cx).focus_handle(cx);
                let title_fh = title.read(cx).focus_handle(cx);
                let mut subs = Vec::new();
                for (fh, input) in [(&src_fh, src), (&alt_fh, alt), (&title_fh, title)] {
                    let input = input.clone();
                    subs.push(cx.on_focus_in(fh, window, |_, _, cx| cx.notify()));
                    let s_fh = src_fh.clone();
                    let a_fh = alt_fh.clone();
                    let t_fh = title_fh.clone();
                    subs.push(cx.on_blur(fh, window, move |this, window, cx| {
                        // The field loses its caret even when the next field is in this box.
                        input.update(cx, |input, cx| input.end_composition(cx));
                        let ed = this.props.borrow().ed.clone();
                        let s_fh = s_fh.clone();
                        let a_fh = a_fh.clone();
                        let t_fh = t_fh.clone();
                        window.defer(cx, move |window, cx| {
                            if !s_fh.is_focused(window)
                                && !a_fh.is_focused(window)
                                && !t_fh.is_focused(window)
                            {
                                ed.update(cx, |e, cx| e.on_image_box_blur(cx));
                            }
                        });
                        cx.notify();
                    }));
                }
                self._focus_subs = subs;
            }
        }
        if p.selected.is_none() && p.active_divider.is_none() && p.moving_marker.is_none() {
            return div().into_any_element();
        }
        let mut out = div().absolute().top_0().left_0().size_full();
        let Some(origin) = p.origin.get() else {
            return out.into_any_element();
        };
        let sf = window.scale_factor();
        let view = p.list.viewport_bounds();
        if let Some(marker) = p.moving_marker.filter(|line| line.intersects(&view)) {
            let line = marker.intersect(&view);
            out = out.child(
                div()
                    .absolute()
                    .left(line.left() - origin.x)
                    .top(line.top() - origin.y)
                    .w(line.size.width)
                    .h(line.size.height)
                    .rounded(px(radius::SM))
                    .bg(crate::theme::palette().accent),
            );
        }
        if let Some((raw_d, is_drag)) = p.active_divider {
            let d = live_divider(raw_d, &p.list, sf);
            if d.bounds.intersects(&view) {
                let visible = d.bounds.intersect(&view);
                let pal = crate::theme::palette();
                out = out.child(
                    div()
                        .id("image-divider")
                        .absolute()
                        .left(visible.left() - origin.x)
                        .top(visible.top() - origin.y)
                        .w(visible.size.width)
                        .h(visible.size.height)
                        .cursor(CursorStyle::ResizeLeftRight)
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w(px(DIVIDER_LINE))
                                .h_full()
                                .rounded(px(radius::SM))
                                .bg(if is_drag { pal.accent } else { pal.accent.opacity(0.45) }),
                        ),
                );
            }
        }
        let Some(raw_sel) = p.selected else {
            return out.into_any_element();
        };
        let sel = live_shown(raw_sel, &p.list, sf);
        if !view.intersects(&sel.bounds) {
            return out.into_any_element();
        }
        // While dragging, the frame shows the width the image will take.
        let mut b = sel.bounds;
        if let Some((room, share, factor, dir)) = p.drag_preview {
            let w = room * (share / 100.0);
            let h = if b.size.width > px(0.0) { b.size.height * (w / b.size.width) } else { b.size.height };
            let left = if factor > 1.0 {
                b.left() + (b.size.width - w) / 2.0
            } else if dir < 0.0 {
                b.right() - w
            } else {
                b.left()
            };
            b = Bounds::new(point(left, b.top()), size(w, h));
        }
        let pal = crate::theme::palette();
        let ring = pal.accent.opacity(0.55);
        let edge = pal.accent.opacity(0.7);
        let out_by = px(space::INSET_HAIR) + px(FRAME_LINE);
        let frame = div()
            .w(b.size.width + out_by * 2.0)
            .h(b.size.height + out_by * 2.0)
            .rounded(px(radius::SM))
            .border(px(FRAME_LINE))
            .border_color(ring);
        // Frame and handles are cut off at the edges of the note's view.
        let at = |pt: Point<Pixels>| (pt.x - view.left(), pt.y - view.top());
        let (fx, fy) = at(point(b.left() - out_by, b.top() - out_by));
        let mut clip = div()
            .absolute()
            .left(view.left() - origin.x)
            .top(view.top() - origin.y)
            .w(view.size.width)
            .h(view.size.height)
            .overflow_hidden()
            .child(frame.absolute().left(fx).top(fy));
        for h in handles(b) {
            let handle = div()
                .id("image-handle")
                .w(h.size.width)
                .h(h.size.height)
                .rounded(px(radius::SM))
                .bg(pal.paper)
                .border(px(FRAME_LINE))
                .border_color(edge)
                .cursor(CursorStyle::ResizeLeftRight);
            let (hx, hy) = at(h.origin);
            clip = clip.child(handle.absolute().left(hx).top(hy));
        }
        out = out.child(clip);
        if p.show_bar {
            let ed = &p.ed;
            let bar = {
                let doc = &ed.read(cx).doc;
                image_bar_element(
                    ed,
                    doc,
                    &sel,
                    p.box_inputs.as_ref(),
                    p.bar_cell.clone(),
                    p.layout_bar_cell.clone(),
                    p.remove_btn_cell.clone(),
                    window,
                    cx,
                )
            };
            if let Some((bar, row_count)) = bar {
                if self.bar_for != Some(sel.place()) {
                    self.bar_for = Some(sel.place());
                    p.bar_slot.reset();
                }
                let rows_h = crate::shell_style::ui_scale().row_h * (row_count as f32) + space::S1 * (row_count.saturating_sub(1) as f32) + 2.0 * space::S2;
                let est_w = if p.box_inputs.is_some() { layout::IMAGE_BAR_W } else { f32::from(b.size.width) };
                let anchor_bottom = sel.caption_bounds.map_or(b.bottom(), |cb| cb.bottom().max(b.bottom()));
                let anchor = Bounds::from_corners(b.origin, point(b.right(), anchor_bottom));
                let avoid = p.ed.read(cx).popup_avoid(Popup::ImageBar);
                let est = size(px(est_w), px(rows_h));
                let spec = FloatSpec::new(anchor, est, view, Side::Below).avoid(&avoid);
                let overlay = AnchoredOverlay::new(Popup::ImageBar, &p.bar_slot, spec).measure_outside();
                out = out.child(overlay.render(bar, cx));
            }
        }
        out.into_any_element()
    }
}

/// A click on a button of the image bar drawn for `at`: nothing once that image is no longer
/// the selected one or no longer stands there.
fn image_bar_click(
    ed: Entity<Editor>,
    at: ImagePlace,
    action: impl Fn(&mut Editor, ImagePlace, &mut Window, &mut Context<Editor>) -> bool + 'static,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        ed.update(cx, |e, cx| {
            if !e.use_image_bar(&at, cx) {
                return;
            }
            // A button has no caret of its own. Source must not keep handling shortcuts.
            if e.modes.source_focus.as_ref().is_some_and(|focus| focus.is_focused(window)) {
                window.focus(&e.focus, cx);
            }
            // A layout change selects the image again. Its fields still hold the user's text.
            if let Some(bx) = &mut e.img_edit.box_inputs {
                bx.keep_typed = true;
            }
            let changed = action(e, at.clone(), window, cx);
            if let Some(bx) = &mut e.img_edit.box_inputs {
                bx.keep_typed = false;
            }
            if changed {
                e.sync_rich_to_source(cx);
            }
        });
    }
}

fn image_bar_element(
    ed: &Entity<Editor>,
    doc: &marklore_core::Document,
    sel: &ShownImage,
    box_inputs: Option<&(Entity<FindInput>, Entity<FindInput>, Entity<FindInput>)>,
    cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    layout_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    remove_cell: Rc<Cell<Option<Bounds<Pixels>>>>,
    window: &Window,
    cx: &App,
) -> Option<(Stateful<Div>, usize)> {
    let at = sel.place();
    let line = imglayout::document_line(doc, &at.line)?;
    let image = line.images.get(sel.index)?;
    let alone = line.images.len() == 1;
    let reset = alone && image.width.is_some();
    let beside = alone && imglayout::beside_before(doc, at.clone()).is_some();
    let take_out = at.can_move() && (!alone || !at.line.steps.is_empty());
    let has_layout_row = alone || reset || beside || take_out;
    let p = crate::theme::palette();
    let bp = crate::theme::bubble_palette();
    let md = crate::shell_style::ui_scale().md;

    let mut box_col = div().flex().flex_col().gap(px(space::S1));
    let xs = crate::shell_style::ui_scale().xs;
    if let Some((src, alt, title)) = box_inputs {
        // One labelled, full-width input per row; the label column is fixed.
        let field = |input: &Entity<FindInput>, id: &'static str, label: &'static str, tip: &'static str| {
            let focused = input.read(cx).is_focused(window);
            let border = if focused { p.accent } else { p.line };
            let hover_border = p.muted;
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S2))
                .child(
                    div()
                        .flex_none()
                        .w(px(crate::shell_style::ui_scale().image_bar_label_w))
                        .text_size(px(xs.size))
                        .line_height(px(xs.line_height))
                        .text_color(p.muted)
                        .child(label),
                )
                .child(
                    div()
                        .id(id)
                        .flex_1()
                        .min_w_0()
                        .h(px(crate::shell_style::ui_scale().row_h))
                        .px(px(space::S2))
                        .rounded(px(radius::SM))
                        .bg(p.bg)
                        .border_1()
                        .border_color(border)
                        .when(!focused, |d| d.hover(move |s| s.border_color(hover_border)))
                        .flex()
                        .items_center()
                        .tooltip(Tooltip::text(tip))
                        .child(input.clone()),
                )
        };
        box_col = box_col
            .child(field(
                src,
                "image-box-src-field",
                marklore_core::i18n::t("地址"),
                marklore_core::i18n::t("图片地址：本地路径或网址"),
            ))
            .child(field(
                alt,
                "image-box-alt-field",
                marklore_core::i18n::t("替代文字"),
                marklore_core::i18n::t("替代文字：图片无法显示时显示，供读屏软件朗读；阅读时不显示在图片下方"),
            ))
            .child(field(
                title,
                "image-box-title-field",
                marklore_core::i18n::t("图注"),
                marklore_core::i18n::t("图注：显示在图片下方的说明文字；留空则不显示"),
            ));
    }
    let remove_btn = box_inputs.is_some().then(|| {
        let danger_soft = p.danger_soft;
        div()
            .id("image-box-remove")
            .relative()
            .flex_none()
            .ml_auto()
            .h(px(crate::shell_style::ui_scale().row_h))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(md.size))
            .line_height(px(md.line_height))
            .text_color(p.danger)
            .hover(move |s| s.bg(danger_soft))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(image_bar_click(ed.clone(), at.clone(), Editor::remove_image))
            .child(marklore_core::i18n::t("移除图片"))
            .child(record_bounds(remove_cell, None))
    });

    if has_layout_row || remove_btn.is_some() {
        // The action row: layout buttons, then "remove" at the right end.
        let box_h = crate::shell_style::ui_scale().row_h;
        let mut row = div().relative().flex().flex_row().flex_wrap().items_center().gap(px(space::S1));
        if alone {
            let current = image.align.clone().unwrap_or_else(|| "center".to_string());
            for (name, label, glyph) in [
                ("left", marklore_core::i18n::t("靠左"), Icon::AlignLeft),
                ("center", marklore_core::i18n::t("居中"), Icon::AlignCenter),
                ("right", marklore_core::i18n::t("靠右"), Icon::AlignRight),
            ] {
                let on = current == name;
                let color = if on { p.accent } else { p.muted };
                row = row.child(
                    div()
                        .id(name)
                        .flex_none()
                        .size(px(box_h))
                        .rounded(px(radius::SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .when(on, |d| d.bg(p.accent_soft))
                        .hover(move |s| s.bg(bp.hover))
                        .tooltip(Tooltip::text(label))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(image_bar_click(ed.clone(), at.clone(), move |e, at, _, cx| {
                            e.align_image(at, name, cx)
                        }))
                        .child(icons::icon(glyph, icons::STANDARD_GLYPH, color)),
                );
            }
        }
        if reset {
            row = row.child(
                div()
                    .id("image-own-size")
                    .flex_none()
                    .h(px(box_h))
                    .px(px(space::S2))
                    .rounded(px(radius::SM))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(md.size))
                    .text_color(p.ink)
                    .hover(move |s| s.bg(bp.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(image_bar_click(ed.clone(), at.clone(), |e, at, _, cx| {
                        e.resize_image(at, None, cx)
                    }))
                    .child(marklore_core::i18n::t("原始大小")),
            );
        }
        for (show, id, label, make) in [
            (beside, "image-beside", marklore_core::i18n::t("并排到前一块"), imglayout::beside_before as fn(&marklore_core::Document, ImagePlace) -> Option<LayoutEdit>),
            (take_out, "image-out", marklore_core::i18n::t("移出并排"), imglayout::take_out),
        ] {
            if show {
                row = row.child(
                    div()
                        .id(id)
                        .flex_none()
                        .h(px(box_h))
                        .px(px(space::S2))
                        .rounded(px(radius::SM))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(md.size))
                        .text_color(p.ink)
                        .hover(move |s| s.bg(bp.hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(image_bar_click(ed.clone(), at.clone(), move |e, at, _, cx| {
                            let edit = make(&e.doc, at);
                            e.apply_image_layout(edit, cx)
                        }))
                        .child(label),
                );
            }
        }
        if let Some(btn) = remove_btn {
            row = row.child(btn);
        }
        row = row.child(record_bounds(layout_cell, None));
        box_col = box_col.child(row);
    }

    let ed_tab = ed.clone();
    let ed_stab = ed.clone();
    let ed_press = ed.clone();
    let ed_focus = ed.clone();
    let bar = div()
        .id("image-layout-bar")
        .capture_any_mouse_down(move |ev, _, cx| {
            if ev.button == MouseButton::Left && !ed_press.update(cx, |e, cx| e.use_image_bar(&at, cx)) {
                cx.stop_propagation();
            }
        })
        // A press beside the fields and buttons leaves Source too: the bar belongs to the page.
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            ed_focus.update(cx, |e, cx| {
                if e.modes.source_focus.as_ref().is_some_and(|focus| focus.is_focused(window)) {
                    window.focus(&e.focus, cx);
                }
            });
        })
        .key_context("ImageBox")
        .on_action(move |_: &ImageBoxTab, window, cx| {
            ed_tab.update(cx, |e, cx| e.step_image_box_focus(false, window, cx));
        })
        .on_action(move |_: &ImageBoxShiftTab, window, cx| {
            ed_stab.update(cx, |e, cx| e.step_image_box_focus(true, window, cx));
        })
        .when(box_inputs.is_some(), |d| d.w(px(layout::IMAGE_BAR_W)))
        .p(px(space::S2))
        .rounded(px(radius::MD))
        .bg(p.paper)
        .text_color(p.ink)
        .font(ui_font(cx))
        .child(box_col)
        .child(record_bounds(cell, Some("image-bar")));
    let row_count = usize::from(box_inputs.is_some()) * 3 + usize::from(has_layout_row || box_inputs.is_some());
    Some((bar, row_count))
}

impl Editor {
    /// The open image bar, as last drawn (other popups keep clear of it).
    pub(crate) fn image_bar_bounds(&self) -> Option<Bounds<Pixels>> {
        self.img_edit.selected.as_ref().and(self.img_edit.bar.get())
    }

    /// For the step runner: the image layout state.
    #[cfg(feature = "shot")]
    pub(crate) fn image_layout_state(&self) -> String {
        let sel = self.selected_image();
        let bar = self.img_edit.bar.get();
        let shown = self.shown_images();
        format!(
            "selected={:?} frame={} bar={} drag={} images=[{}]",
            self.img_edit.selected,
            sel.map_or("none".to_string(), |s| fmt_bounds(s.bounds)),
            bar.map_or("none".to_string(), fmt_bounds),
            self.img_edit.drag.as_ref().and_then(|d| d.share).map_or("none".to_string(), |s| format!("{s:.1}")),
            shown.iter().map(|s| format!("{}.{}@{}", s.block, s.index, fmt_bounds(s.bounds))).collect::<Vec<_>>().join(" ")
        )
    }

    /// For the step runner: the bar of the selected image, as last drawn.
    #[cfg(feature = "shot")]
    pub(crate) fn img_edit_bar(&self) -> Option<Bounds<Pixels>> {
        match (self.img_edit.bar.get(), self.img_edit.layout_bar.get()) {
            (Some(outer), Some(lr)) => Some(Bounds::new(
                point(outer.left(), lr.top()),
                size(outer.size.width, lr.size.height),
            )),
            (bar, _) => bar,
        }
    }

    #[cfg(feature = "shot")]
    pub(crate) fn image_box_script_state(&self, window: &Window, cx: &App) -> String {
        if self.img_edit.selected.is_none() {
            return "closed".to_string();
        }
        let Some(bx) = &self.img_edit.box_inputs else {
            return "closed".to_string();
        };
        let src = bx.src.read(cx);
        let alt = bx.alt.read(cx);
        let title = bx.title.read(cx);
        let focus = if src.is_focused(window) {
            "src"
        } else if alt.is_focused(window) {
            "alt"
        } else if title.is_focused(window) {
            "title"
        } else {
            "none"
        };
        let cap = self
            .selected_image()
            .and_then(|s| s.caption_bounds)
            .map_or("none".to_string(), fmt_bounds);
        let remove = self
            .img_edit
            .remove_btn
            .get()
            .map_or("none".to_string(), fmt_bounds);
        format!(
            "open src={:?} alt={:?} title={:?} focus={focus} caption={cap} remove={remove}",
            src.text, alt.text, title.text
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn image_box_script_field(
        &mut self,
        which: &str,
        cx: &mut Context<Self>,
    ) -> Result<(Entity<FindInput>, gpui::FocusHandle), String> {
        let (src, alt, title) = self.ensure_image_box_inputs(cx);
        let field = match which {
            "src" => src,
            "alt" => alt,
            "title" => title,
            _ => return Err(format!("expected src|alt|title, got {which:?}")),
        };
        let focus = field.read(cx).focus_handle(cx);
        Ok((field, focus))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn image_caption_center(&self, index: usize) -> Option<Point<Pixels>> {
        self.shown_images().get(index)?.caption_bounds.map(|b| b.center())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn image_box_remove_center(&self) -> Option<Point<Pixels>> {
        self.img_edit.remove_btn.get().map(|b| b.center())
    }

    /// For the step runner: where a handle of the selected image is.
    #[cfg(feature = "shot")]
    pub(crate) fn image_handle_center(&self, right: bool) -> Option<Point<Pixels>> {
        let sel = self.selected_image()?;
        Some(handles(sel.bounds)[usize::from(right)].center())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn image_layout_geometry(&self) -> String {
        let dividers = self.img_edit.dividers.iter().map(|d| {
            let ld = live_divider(d.clone(), &self.list, self.style.dpr);
            format!("{:?}.{}@{}", ld.divider.layout, ld.divider.left, fmt_bounds(ld.bounds))
        }).collect::<Vec<_>>().join(" ");
        let columns = self.img_edit.columns.iter().flat_map(|c| {
            c.boxes.iter().enumerate().map(|(i, raw)| {
                let ry = c.rel_ys.get(i).copied().unwrap_or(px(0.0));
                let bounds = live_image_bounds(c.block, ry, *raw, &self.list, self.style.dpr);
                format!("{}.{}@{}", c.block, i, fmt_bounds(bounds))
            })
        }).collect::<Vec<_>>().join(" ");
        let marker = self.img_edit.moving.as_ref().and_then(|d| d.marker.as_ref())
            .map_or_else(|| "none".into(), |m| fmt_bounds(m.line));
        format!("dividers=[{dividers}] columns=[{columns}] marker={marker}")
    }
}

fn live_image_bounds_inner(
    block: usize,
    rel_y: Pixels,
    orig: Bounds<Pixels>,
    list: &ListState,
    sf: f32,
    track: bool,
) -> Bounds<Pixels> {
    let span = if track {
        list.item_span_snapped(block, sf)
    } else {
        list.item_span_snapped_untracked(block, sf)
    };
    if let Some((block_y, _)) = span {
        Bounds::new(point(orig.left(), block_y + rel_y), orig.size)
    } else {
        orig
    }
}

fn live_image_bounds(
    block: usize,
    rel_y: Pixels,
    orig: Bounds<Pixels>,
    list: &ListState,
    sf: f32,
) -> Bounds<Pixels> {
    live_image_bounds_inner(block, rel_y, orig, list, sf, true)
}

fn live_image_bounds_untracked(
    block: usize,
    rel_y: Pixels,
    orig: Bounds<Pixels>,
    list: &ListState,
    sf: f32,
) -> Bounds<Pixels> {
    live_image_bounds_inner(block, rel_y, orig, list, sf, false)
}

fn live_shown(mut s: ShownImage, list: &ListState, sf: f32) -> ShownImage {
    s.bounds = live_image_bounds(s.block, s.rel_y, s.bounds, list, sf);
    s.caption_bounds = s
        .caption_bounds
        .map(|cb| live_image_bounds(s.block, s.caption_rel_y, cb, list, sf));
    s
}

fn live_shown_untracked(mut s: ShownImage, list: &ListState, sf: f32) -> ShownImage {
    s.bounds = live_image_bounds_untracked(s.block, s.rel_y, s.bounds, list, sf);
    s.caption_bounds = s
        .caption_bounds
        .map(|cb| live_image_bounds_untracked(s.block, s.caption_rel_y, cb, list, sf));
    s
}

fn live_divider(mut d: ShownDivider, list: &ListState, sf: f32) -> ShownDivider {
    d.bounds = live_image_bounds(d.divider.block(), d.rel_y, d.bounds, list, sf);
    d
}

fn merge_preserved_shown(
    prev: Vec<ShownImage>,
    fresh: Vec<ShownImage>,
    replaced_lines: &HashSet<ImageLine>,
    doc: &marklore_core::Document,
) -> Vec<ShownImage> {
    let mut out = fresh;
    out.extend(prev.into_iter().filter(|s| !replaced_lines.contains(&s.place().line)));
    out.retain(|s| imglayout::document_line(doc, &s.place().line).is_some_and(|l| s.index < l.images.len()));
    out
}

fn near_image_side(pos: Point<Pixels>, bounds: Bounds<Pixels>) -> Option<bool> {
    if !bounds.contains(&pos) {
        return None;
    }
    let threshold = (f32::from(bounds.size.width) * 0.2).clamp(24.0, 64.0);
    if pos.x - bounds.left() < px(threshold) {
        Some(false)
    } else if bounds.right() - pos.x < px(threshold) {
        Some(true)
    } else {
        None
    }
}
#[cfg(feature = "shot")]
fn fmt_bounds(b: Bounds<Pixels>) -> String {
    format!("{:.0},{:.0},{:.0}x{:.0}", f32::from(b.left()), f32::from(b.top()), f32::from(b.size.width), f32::from(b.size.height))
}

/// How a block's text selection covers its images (`TextBlock` paint).
pub(crate) struct ImageSel<'a> {
    pub whole_note: bool,
    pub selected: Option<&'a std::ops::Range<usize>>,
    pub same_block_sel: bool,
    pub has_img_frame: bool,
}

/// Selection feedback on the images of one block, as Electron: an image
/// selected alone is picked (outline + tint, or tint under the resize frame),
/// one inside a wider range is covered with the selection colour.
pub(crate) fn paint_image_selection(
    boxes: &[(std::ops::Range<usize>, Bounds<Pixels>)],
    sel: ImageSel,
    selection: gpui::Hsla,
    window: &mut Window,
) {
    let accent = crate::theme::palette().accent;
    let tint = gpui::Hsla { a: 0.12, ..accent };
    for (range, b) in boxes {
        let covered = sel.whole_note || sel.selected.is_some_and(|r| r.start < range.end && r.end > range.start);
        if !covered {
            continue;
        }
        let sole = !sel.whole_note && sel.same_block_sel && sel.selected == Some(range);
        if sole && !sel.has_img_frame {
            crate::quoteedit::paint_atom_sel_quad(*b, crate::quoteedit::AtomSelVisual::Picked, accent, tint, window);
        } else {
            window.paint_quad(gpui::fill(*b, if sole { tint } else { selection }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "shot")]
    #[test]
    fn raw_identity_across_image_and_column_resizes() {
        let rows = include!("../../marklore-core/tests/fixtures/rules/raw-identity.rs");
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|w, cx| {
            for &(op, left, cut, right, _, from, to) in rows {
                if !matches!(op, "image" | "columns") {
                    continue;
                }
                let note = format!("{left}{cut}{right}");
                let editor = crate::editor::state_tests::test_editor("layout.md".into(), &note, cx);
                editor.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    let p = TextPath::top(0);
                    if op == "columns" {
                        // While editing HTML locally it can still be a raw block.
                        let raw = Block::raw(note.as_str(), marklore_core::RawKind::Html);
                        e.replace_doc(marklore_core::Document::from_blocks(vec![raw]));
                    }
                    e.toggle_html_details(&p, from, false, cx);
                    let code = |e: &Editor| {
                        let texts = e.doc.raw_texts(&p).unwrap();
                        let slot = texts.in_order()
                            .find(|(_, t)| t.kind == marklore_core::rawview::HtmlSlotKind::Code).unwrap().0;
                        marklore_core::Document::raw_html_path(&p, slot)
                    };
                    let card = code(e);
                    assert!(e.set_code_wrapped(&card, false));
                    if op == "columns" {
                        let edit = imglayout::set_column_shares(&e.doc, 0, 0, [65.0, 35.0]);
                        assert!(e.apply_image_layout(edit, cx));
                    } else {
                        let at = ImagePlace { line: TextPath::top(1), index: 0 };
                        assert!(e.resize_image(at, Some("50%".into()), cx));
                    }
                    assert!(e.doc.html_details_is_open(&p, to.unwrap(), false));
                    assert!(!e.is_code_wrapped(&code(e)));
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_painted_fold_image_is_selectable_until_its_fold_closes() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n</details>\n";
            let editor = crate::editor::state_tests::test_editor("fold.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let path = TextPath { block: 0, steps: vec![marklore_core::edit::Step::Details(1)], cell: None };
                let flat = ed.doc.flat(&path).unwrap();
                let lay = crate::textblock::layout(&flat, &ed.style, px(600.0), &ed.formulas, None, None, None, window);
                let bounds = Bounds::new(point(px(0.0), px(0.0)), size(lay.width, lay.height));
                ed.painted.insert(path.clone(), (bounds, Rc::new(lay)));
                ed.snapshot_images();
                let image = ed.shown_images().first().expect("fold image").place();
                assert_eq!(image.line, path);
                ed.select_image(image, cx);
                assert_eq!(ed.caret.path, path);
                assert!(ed.image_owns_selection());
                assert!(ed.img_edit.box_inputs.is_some());
                ed.toggle_fold(&TextPath::top(0), cx);
                assert!(ed.img_edit.selected.is_none());
                ed.snapshot_images();
                assert!(ed.shown_images().is_empty());
                crate::motion::fold_finish_all(cx.entity_id(), false);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_undo_that_puts_another_image_at_the_place_drops_the_selection() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "- ![A](a.png) ![B](b.png)\n";
            let editor = crate::editor::state_tests::test_editor("undo.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::List(0, 0)], cell: None };
                let first = ImagePlace { line, index: 0 };
                let edit = imglayout::remove_image(&ed.doc, first.clone(), marklore_core::Document::open);
                assert!(ed.apply_image_layout(edit, cx));
                ed.select_image(first.clone(), cx);
                ed.snapshot_images();
                assert_eq!(ed.img_edit.selected, Some(first), "B is still where it was picked");
                ed.undo(&crate::editor::Undo, window, cx);
                ed.snapshot_images();
                assert_eq!(ed.note_text(), src);
                assert!(ed.img_edit.selected.is_none(), "A stands there now");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn picking_a_reference_image_selects_that_image() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "> ![A][r] ![B](b.png)\n\n[r]: a.png\n";
            let editor = crate::editor::state_tests::test_editor("ref.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::Quote(0)], cell: None };
                ed.select_image(ImagePlace { line, index: 0 }, cx);
                assert_eq!(ed.anchor.as_ref().map(|a| a.at), Some(0));
                assert_eq!(ed.caret.at, marklore_core::edit::ATOM.len_utf8());
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn undo_and_redo_cancel_image_gestures_and_drop_selection_before_next_frame() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            // Resize drag + undo with same src and different alt text.
            let src = "- ![A](same.png) ![B](same.png)\n";
            let editor = crate::editor::state_tests::test_editor("resize-undo.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::List(0, 0)], cell: None };
                let first = ImagePlace { line: line.clone(), index: 0 };
                let edit = imglayout::remove_image(&ed.doc, first.clone(), marklore_core::Document::open);
                assert!(ed.apply_image_layout(edit, cx));
                ed.select_image(first, cx);
                ed.img_edit.drag = Some(Drag {
                    image: ShownImage {
                        block: 0,
                        steps: line.steps.clone(),
                        index: 0,
                        bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(80.0))),
                        caption_bounds: None,
                        rel_y: px(0.0),
                        caption_rel_y: px(0.0),
                        room: px(600.0),
                        row: false,
                    },
                    x0: px(100.0),
                    dir: 1.0,
                    factor: 1.0,
                    share: Some(50.0),
                    doc_rev: ed.doc_rev(),
                });
                ed.undo(&crate::editor::Undo, window, cx);
                assert!(ed.img_edit.drag.is_none());
                assert!(ed.img_edit.selected.is_none());
                assert!(ed.img_edit.selected_id.is_none());
                ed.image_mouse_up(point(px(100.0), px(0.0)), cx);
                assert_eq!(ed.note_text(), src);
                ed.snapshot_images();
                assert!(ed.img_edit.selected.is_none());
            });

            // Move drag + redo without waiting for snapshot_images.
            let src = "![A](same.png)\n\n![B](same.png)\n";
            let editor = crate::editor::state_tests::test_editor("move-redo.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let first = ImagePlace { line: TextPath::top(0), index: 0 };
                let edit = imglayout::remove_image(&ed.doc, first.clone(), marklore_core::Document::open);
                assert!(ed.apply_image_layout(edit, cx));
                ed.undo(&crate::editor::Undo, window, cx);
                ed.select_image(first.clone(), cx);
                let drag = MoveImage::new(first, point(px(10.0), px(10.0)), ed.doc_rev());
                ed.img_edit.moving = Some(MoveImage { active: true, ..drag });
                ed.redo(&crate::editor::Redo, window, cx);
                assert!(ed.img_edit.moving.is_none());
                assert!(ed.img_edit.selected.is_none());
                ed.image_mouse_up(point(px(10.0), px(10.0)), cx);
                assert_eq!(ed.note_text(), "![B](same.png)\n");
            });

            // Divider drag + undo without waiting for snapshot_images.
            let src = "<img src=\"a.png\" alt=\"A\" width=\"49%\"> <img src=\"b.png\" alt=\"B\" width=\"49%\">\n";
            let editor = crate::editor::state_tests::test_editor("divider-undo.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = ImageLine::top(0);
                let edit = imglayout::set_row_shares(&ed.doc, line.clone(), 0, [30.0, 68.0]);
                assert!(ed.apply_image_layout(edit, cx));
                let divider = Divider { layout: DividerLayout::Row(line), left: 0 };
                let start = ShownDivider {
                    divider: divider.clone(),
                    bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(8.0), px(80.0))),
                    rel_y: px(0.0),
                    room: px(600.0),
                    shares: [30.0, 68.0],
                };
                ed.img_edit.divider_drag = Some(DividerDrag { start, x: px(0.0), doc_rev: ed.doc_rev() });
                ed.img_edit.hits.preview.replace(Some((divider, [70.0, 28.0])));
                ed.undo(&crate::editor::Undo, window, cx);
                assert!(ed.img_edit.divider_drag.is_none());
                assert!(ed.img_edit.hits.preview.borrow().is_none());
                ed.image_mouse_up(point(px(0.0), px(0.0)), cx);
                assert_eq!(ed.note_text(), src);
            });

            // Non-undo document revision change cancels drag and moving in snapshot_images,
            // and identity check drops same-src image with different alt text.
            let src = "- ![A](same.png) ![B](same.png)\n";
            let editor = crate::editor::state_tests::test_editor("rev-and-id.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.snapshot_images();
                let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::List(0, 0)], cell: None };
                let first = ImagePlace { line: line.clone(), index: 0 };
                ed.img_edit.drag = Some(Drag {
                    image: ShownImage {
                        block: 0,
                        steps: line.steps.clone(),
                        index: 0,
                        bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(80.0))),
                        caption_bounds: None,
                        rel_y: px(0.0),
                        caption_rel_y: px(0.0),
                        room: px(600.0),
                        row: false,
                    },
                    x0: px(100.0),
                    dir: 1.0,
                    factor: 1.0,
                    share: Some(50.0),
                    doc_rev: ed.doc_rev(),
                });
                let drag = MoveImage::new(first.clone(), point(px(10.0), px(10.0)), ed.doc_rev());
                ed.img_edit.moving = Some(MoveImage { active: true, ..drag });
                ed.bump_rev();
                ed.snapshot_images();
                assert!(ed.img_edit.drag.is_none());
                assert!(ed.img_edit.moving.is_none());

                let edit = imglayout::remove_image(&ed.doc, first.clone(), marklore_core::Document::open);
                assert!(ed.apply_image_layout(edit, cx));
                ed.select_image(first, cx);
                ed.doc = marklore_core::Document::open(src);
                ed.snapshot_images();
                assert!(ed.img_edit.selected.is_none(), "same src with different alt must drop selection");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn ordinary_edit_cancels_image_gestures_and_preview_on_release_before_next_frame() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            // Select A, start a resize, delete A by an ordinary edit, release without a frame:
            // B shifts to index 0 and its source must remain unchanged.
            let src = "![A](a.png) ![B](b.png)\n";
            let editor = crate::editor::state_tests::test_editor("edit-resize.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let first = ImagePlace { line: TextPath::top(0), index: 0 };
                ed.select_image(first.clone(), cx);
                assert_eq!(ed.img_edit.selected, Some(first));
                assert!(ed.img_edit.selected_id.is_some());
                assert!(ed.selection_range().is_some());
                ed.img_edit.drag = Some(Drag {
                    image: ShownImage {
                        block: 0,
                        steps: Vec::new(),
                        index: 0,
                        bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(80.0))),
                        caption_bounds: None,
                        rel_y: px(0.0),
                        caption_rel_y: px(0.0),
                        room: px(600.0),
                        row: false,
                    },
                    x0: px(100.0),
                    dir: 1.0,
                    factor: 1.0,
                    share: None,
                    doc_rev: ed.doc_rev(),
                });
                ed.image_mouse_move(point(px(300.0), px(40.0)), cx);
                assert_eq!(ed.img_edit.drag.as_ref().and_then(|d| d.share), Some(50.0));

                let rev_before = ed.doc_rev();
                assert!(ed.delete_selection_and_land(cx));
                assert_ne!(ed.doc_rev(), rev_before);
                let after_delete = ed.note_text();
                assert!(after_delete.contains("![B](b.png)"));
                assert!(!after_delete.contains("a.png"));

                ed.image_mouse_up(point(px(300.0), px(40.0)), cx);
                assert!(ed.img_edit.drag.is_none());
                assert_eq!(ed.note_text(), after_delete);
            });

            // Divider drag + preview + ordinary edit, then release without a frame:
            // cancels the divider drag and preview so B and C keep their widths.
            let src = "<img src=\"a.png\" alt=\"A\" width=\"32%\"> <img src=\"b.png\" alt=\"B\" width=\"32%\"> <img src=\"c.png\" alt=\"C\" width=\"32%\">\n";
            let editor = crate::editor::state_tests::test_editor("edit-divider.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = ImageLine::top(0);
                ed.select_image(ImagePlace { line: line.clone(), index: 0 }, cx);
                let divider = Divider { layout: DividerLayout::Row(line), left: 0 };
                let start = ShownDivider {
                    divider,
                    bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(8.0), px(80.0))),
                    rel_y: px(0.0),
                    room: px(600.0),
                    shares: [32.0, 32.0],
                };
                ed.img_edit.divider_drag = Some(DividerDrag { start, x: px(0.0), doc_rev: ed.doc_rev() });
                ed.image_mouse_move(point(px(60.0), px(40.0)), cx);
                assert!(ed.img_edit.hits.preview.borrow().is_some());

                assert!(ed.delete_selection_and_land(cx));
                let after_delete = ed.note_text();
                assert!(after_delete.contains("alt=\"B\" width=\"32%\""));
                assert!(after_delete.contains("alt=\"C\" width=\"32%\""));
                assert!(!after_delete.contains("a.png"));

                ed.image_mouse_up(point(px(60.0), px(40.0)), cx);
                assert!(ed.img_edit.divider_drag.is_none());
                assert!(ed.img_edit.hits.preview.borrow().is_none());
                assert_eq!(ed.note_text(), after_delete);
            });
        });
    }

    /// A note in its own window, laid out in Edit.
    #[cfg(feature = "shot")]
    fn drawn_editor(src: &str, cx: &mut gpui::TestAppContext) -> (Entity<Editor>, gpui::AnyWindowHandle) {
        let editor = crate::editor::state_tests::test_editor_in_window("image.md".into(), src, cx, |_, _| {});
        let win = cx.windows()[0];
        cx.update_window(win, |_, window, cx| {
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();
        (editor, win)
    }

    #[cfg(feature = "shot")]
    fn type_alt(ed: &Editor, text: &str, cx: &mut Context<Editor>) {
        let alt = ed.img_edit.box_inputs.as_ref().unwrap().alt.clone();
        alt.update(cx, |input, cx| input.set_text(text, cx));
    }

    /// An image takes no press meant for a panel that lies over it.
    #[cfg(feature = "shot")]
    #[test]
    fn a_press_on_a_panel_over_an_image_leaves_the_image() {
        use gpui::Modifiers;

        struct Pane {
            editor: Entity<Editor>,
            covered: bool,
        }
        impl Render for Pane {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let panel = self.covered.then(|| div().absolute().top_0().left_0().size_full().occlude());
                div().relative().size_full().child(self.editor.clone()).children(panel)
            }
        }

        let mut cx = gpui::TestAppContext::single();
        let (pane, vcx) = cx.add_window_view(|_, cx| Pane {
            editor: cx.new(|cx| {
                let style = crate::editor::state_tests::test_style();
                Editor::from_text("image.md".into(), "![A](a.png)\n".into(), None, style, "test", 18, "".into(), cx)
            }),
            covered: true,
        });
        let editor = pane.read_with(vcx, |pane, _| pane.editor.clone());
        vcx.update(|window, cx| editor.update(cx, |ed, cx| ed.set_mode(crate::modes::Mode::Edit, window, cx)));
        vcx.run_until_parked();
        for covered in [true, false] {
            pane.update(vcx, |pane, cx| {
                pane.covered = covered;
                cx.notify();
            });
            vcx.run_until_parked();
            let at = editor.read_with(vcx, |ed, _| ed.shown_images()[0].bounds.center());
            vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            let taken = editor.read_with(vcx, |ed, _| ed.img_edit.moving.is_some());
            assert_eq!(taken, !covered, "with the panel: {covered}");
            vcx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
        }
    }

    /// A is dragged to the right of B; an edit deletes A before the next frame. The same drop
    /// would now move B behind C, whether the pointer moves again before the release or not.
    #[cfg(feature = "shot")]
    #[test]
    fn a_move_started_before_an_edit_moves_no_other_image() {
        for pointer_moves in [false, true] {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor("![A](a.png) ![B](b.png) ![C](c.png)\n", &mut cx);
            cx.update_window(win, |_, _, cx| {
                editor.update(cx, |ed, cx| {
                    let first = ImagePlace { line: TextPath::top(0), index: 0 };
                    let top = ed.list.item_span_snapped(0, ed.style.dpr).expect("the row is laid out").0;
                    let left = ed.list.viewport_bounds().left();
                    ed.img_edit.shown = (0..3)
                        .map(|index| ShownImage {
                            block: 0,
                            steps: Vec::new(),
                            index,
                            bounds: Bounds::new(point(left + px(100.0 * index as f32), top), size(px(100.0), px(80.0))),
                            caption_bounds: None,
                            rel_y: px(0.0),
                            caption_rel_y: px(0.0),
                            room: px(600.0),
                            row: false,
                        })
                        .collect();
                    let drop = point(left + px(190.0), top + px(40.0));
                    let would_move = |ed: &Editor| {
                        ed.image_drop_marker(&first, drop)
                            .and_then(|marker| ed.image_drop_edit(first.clone(), marker.target))
                            .is_some()
                    };
                    ed.select_image(first.clone(), cx);
                    let drag = MoveImage::new(first.clone(), point(left + px(50.0), top + px(40.0)), ed.doc_rev());
                    ed.img_edit.moving = Some(MoveImage { active: true, ..drag });
                    assert!(would_move(ed));

                    assert!(ed.delete_selection_and_land(cx));
                    let after_delete = ed.note_text();
                    assert!(!after_delete.contains("a.png"));
                    assert!(would_move(ed), "the old place and drop still make a move, of B");

                    if pointer_moves {
                        ed.image_mouse_move(drop, cx);
                        assert!(ed.img_edit.moving.is_none(), "the pointer's move ends the stale gesture");
                    }
                    ed.image_mouse_up(drop, cx);
                    assert!(ed.img_edit.moving.is_none());
                    assert_eq!(ed.note_text(), after_delete);
                });
            })
            .unwrap();
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_late_box_commit_or_bar_click_leaves_the_image_that_moved_up_alone() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            // The second pair is identical but for its place.
            for src in ["![A](a.png) ![B](b.png)\n", "![A](a.png) ![A](a.png)\n"] {
                let editor = crate::editor::state_tests::test_editor("late.md".into(), src, cx);
                let first = ImagePlace { line: TextPath::top(0), index: 0 };
                let after_delete = editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(first.clone(), cx);
                    type_alt(ed, "Typed", cx);
                    assert!(ed.delete_selection_and_land(cx));
                    let after_delete = ed.note_text();
                    assert_eq!(after_delete.matches(".png").count(), 1);
                    ed.on_image_box_blur(cx);
                    assert_eq!(ed.note_text(), after_delete, "the box was A's");
                    after_delete
                });
                let click = image_bar_click(editor.clone(), first.clone(), Editor::remove_image);
                click(&gpui::ClickEvent::default(), window, cx);
                assert_eq!(editor.read(cx).note_text(), after_delete, "the button was A's");

                // A box and a button made for the image that stands there now work.
                editor.update(cx, |ed, cx| {
                    ed.select_image(first.clone(), cx);
                    type_alt(ed, "Typed", cx);
                    ed.on_image_box_blur(cx);
                    assert!(ed.note_text().contains("![Typed]("));
                });
                let click = image_bar_click(editor.clone(), first, Editor::remove_image);
                click(&gpui::ClickEvent::default(), window, cx);
                assert!(!editor.read(cx).note_text().contains(".png"));
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_refused_removal_leaves_the_note_the_selection_and_undo_alone() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "Text\n- ![A](a.png)\n";
            let editor = crate::editor::state_tests::test_editor("refused.md".into(), src, cx);
            let line = TextPath { block: 1, steps: vec![marklore_core::edit::Step::List(0, 0)], cell: None };
            let at = ImagePlace { line, index: 0 };
            let (rev, steps, caret, anchor) = editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.select_image(at.clone(), cx);
                (ed.doc_rev(), (ed.undo.past.len(), ed.undo.future.len()), ed.caret.clone(), ed.anchor.clone())
            });
            let click = image_bar_click(editor.clone(), at.clone(), Editor::remove_image);
            click(&gpui::ClickEvent::default(), window, cx);
            editor.update(cx, |ed, _| {
                assert_eq!((ed.note_text().as_str(), ed.doc_rev(), ed.is_dirty()), (src, rev, false));
                assert_eq!((ed.undo.past.len(), ed.undo.future.len()), steps, "no undo step");
                assert_eq!(ed.img_edit.selected, Some(at));
                assert!(ed.caret == caret && ed.anchor == anchor, "the image stays selected");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn keyboard_delete_and_cut_match_the_image_remove_button() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            crate::editor::enable_test_clipboard();
            let first = [marklore_core::edit::Step::List(0, 0)];
            {
                let (block, src) = (1, "Text\n- ![A](a.png)\n");
                let editor = crate::editor::state_tests::test_editor("kbd-refused.md".into(), src, cx);
                let at = ImagePlace { line: TextPath { block, steps: first.to_vec(), cell: None }, index: 0 };
                let (rev, steps, caret, anchor) = editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(at.clone(), cx);
                    (ed.doc_rev(), (ed.undo.past.len(), ed.undo.future.len()), ed.caret.clone(), ed.anchor.clone())
                });
                for op in [0, 1, 2] {
                    crate::editor::write_test_clipboard_item(gpui::ClipboardItem::new_string("KEEP".into()));
                    editor.update(cx, |ed, cx| {
                        match op {
                            0 => ed.delete_back(cx),
                            1 => ed.delete_forward(cx),
                            _ => ed.cut(&crate::editor::Cut, window, cx),
                        }
                        assert_eq!((ed.note_text().as_str(), ed.doc_rev(), ed.is_dirty()), (src, rev, false), "op={op}");
                        assert_eq!((ed.undo.past.len(), ed.undo.future.len()), steps, "no undo step op={op}");
                        assert_eq!(ed.img_edit.selected, Some(at.clone()), "stays selected op={op}");
                        assert!(ed.img_insert.toast.take().is_some(), "says why op={op}");
                        assert!(ed.caret == caret && ed.anchor == anchor, "selection kept op={op}");
                    });
                    assert_eq!(
                        crate::editor::read_test_clipboard_text().as_deref(),
                        Some("KEEP"),
                        "clipboard untouched op={op}"
                    );
                }
            }

            let at = ImagePlace { line: TextPath { block: 0, steps: first.to_vec(), cell: None }, index: 0 };
            let accepted_cases = [
                ("- [x] ![A](a.png)\n\n  - Sub\n- Next _b_\n", "- [x] \n  - Sub\n- Next _b_\n"),
                ("- [x] ![A](a.png)\n- [ ] Next _b_\n", "- [x] \n- [ ] Next _b_\n"),
                ("- [x] ![A](a.png)\n\n  > Quote\n\n- [ ] Next _b_\n", "- [x] \n  > Quote\n\n- [ ] Next _b_\n"),
            ];
            for ((accepted, want), op) in accepted_cases.into_iter().flat_map(|case| [0, 1, 2].map(|op| (case, op))) {
                crate::editor::write_test_clipboard_item(gpui::ClipboardItem::new_string("KEEP".into()));
                let editor = crate::editor::state_tests::test_editor("kbd-accepted.md".into(), accepted, cx);
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(at.clone(), cx);
                    match op {
                        0 => ed.delete_back(cx),
                        1 => ed.delete_forward(cx),
                        _ => ed.cut(&crate::editor::Cut, window, cx),
                    }
                    assert_eq!(ed.note_text(), want, "op={op}");
                    assert!(ed.img_edit.selected.is_none(), "selection cleared op={op}");
                    ed.undo(&crate::editor::Undo, window, cx);
                    assert_eq!(ed.note_text(), accepted, "undo restores op={op}");
                });
                let clip = crate::editor::read_test_clipboard_text();
                if op == 2 {
                    assert!(clip.as_deref().is_some_and(|t| t.contains("a.png")), "cut copied image: {clip:?}");
                } else {
                    assert_eq!(clip.as_deref(), Some("KEEP"), "delete left clipboard alone op={op}");
                }
            }

            // A selection drawn out over the next image uses ordinary deletion.
            let row = "![A](a.png) ![B](b.png)\n";
            let editor = crate::editor::state_tests::test_editor("kbd-expanded.md".into(), row, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let at = ImagePlace { line: TextPath::top(0), index: 0 };
                ed.select_image(at.clone(), cx);
                assert_eq!(ed.selected_image_only(), Some(at));
                ed.caret.at = ed.doc.flat(&ed.caret.path).unwrap().text.len();
                assert!(ed.current_image().is_some());
                ed.delete_back(cx);
                assert!(!ed.note_text().contains(".png"));
                ed.undo(&crate::editor::Undo, window, cx);
                assert_eq!(ed.note_text(), row);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_copied_image_names_its_file_and_is_pasted_with_the_note_address() {
        let dir = marklore_core::paths::canonical_temp_dir().join(format!("marklore-copy-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a b.png"), "png").unwrap();
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            crate::editor::enable_test_clipboard();
            let editor = crate::editor::state_tests::test_editor(dir.join("note.md"), "![A](a%20b.png)\n", cx);
            for with_markdown in [true, false] {
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                    if with_markdown {
                        assert!(ed.copy_with_html(cx));
                    } else {
                        ed.copy_rendered(cx);
                    }
                });
                let html = crate::htmlclip::read_test_clipboard_html().unwrap();
                assert!(html.contains("<img src=\"file://") && html.contains("/a%20b.png\" "), "{html}");
                assert!(!crate::editor::read_test_clipboard_text().unwrap().contains("file:"));

                let other = crate::editor::state_tests::test_editor(dir.join("other.md"), "Text\n", cx);
                other.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.paste_clipboard(window, cx);
                    let text = ed.note_text();
                    let pasted = if with_markdown { "![A](a%20b.png)" } else { "<img src=\"a%20b.png\" alt=\"A\">" };
                    assert!(text.contains(pasted) && !text.contains("file:"), "{text}");
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_caret_stays_where_a_deleted_image_was() {
        use marklore_core::edit::Step;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let gap = marklore_core::edit::ATOM.len_utf8();
            for (src, step, index, want) in [
                ("- First\n- ![A](a.png)\n- Last\n", Step::List(1, 0), 0, (Step::List(1, 0), 0)),
                ("- First\n- ![A](a.png) ![B](b.png)\n- Last\n", Step::List(1, 0), 0, (Step::List(1, 0), 0)),
                ("- First\n- ![A](a.png) ![B](b.png)\n- Last\n", Step::List(1, 0), 1, (Step::List(1, 0), gap)),
                ("> First\n>\n> ![A](a.png)\n", Step::Quote(1), 0, (Step::Quote(0), 5)),
                ("> ![A](a.png)\n>\n> Next one\n", Step::Quote(0), 0, (Step::Quote(0), 0)),
                ("> ![A](a.png)\n>\n> Next ![B](b.png) one\n", Step::Quote(0), 0, (Step::Quote(0), 0)),
            ] {
                let editor = crate::editor::state_tests::test_editor("land.md".into(), src, cx);
                let at = ImagePlace { line: TextPath { block: 0, steps: vec![step], cell: None }, index };
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(at, cx);
                    ed.delete_forward(cx);
                    assert_ne!(ed.note_text(), src);
                    assert_eq!((ed.caret.path.steps.as_slice(), ed.caret.at), ([want.0].as_slice(), want.1), "{src:?} {index}");
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_caret_after_an_image_leaves_a_column_is_at_the_next_one() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            // Two spaces after A: the column's line is written again with one.
            let src = "<div class=\"columns\">\n<div class=\"column\" data-width=\"50%\">\n\n![A](a.png)  ![B](b.png) ![C](c.png)\n\n</div>\n<div class=\"column\" data-width=\"50%\">\n\nText\n\n</div>\n</div>\n";
            let editor = crate::editor::state_tests::test_editor("col.md".into(), src, cx);
            let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::Column(0, 0)], cell: None };
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.select_image(ImagePlace { line: line.clone(), index: 1 }, cx);
                ed.delete_forward(cx);
                let removed = ed.note_text();
                assert!(!removed.contains("b.png") && removed.contains("a.png") && removed.contains("c.png"), "{removed:?}");
                let next = ed.image_atom_offset(&ImagePlace { line: line.clone(), index: 1 });
                assert_eq!((&ed.caret.path, Some(ed.caret.at)), (&line, next), "before C");
                assert!(ed.doc.flat(&line).unwrap().text.is_char_boundary(ed.caret.at));
                ed.delete_back(cx);
                assert!(ed.note_text().contains("a.png") && ed.note_text().contains("c.png"), "only the gap goes");
                for _ in 0..2 {
                    ed.undo(&crate::editor::Undo, window, cx);
                }
                assert_eq!(ed.note_text(), src);
                ed.redo(&crate::editor::Redo, window, cx);
                assert_eq!(ed.note_text(), removed);
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_caret_stays_where_the_image_was_when_its_columns_collapse() {
        use marklore_core::edit::Step;
        let (a, b, c) = ("![A](a.png)", "![B](b.png)", "![C](c.png)");
        let (ab, bc) = (format!("{a} {b}"), format!("{b} {c}"));
        let list = "- a\n- b";
        let first: &[Step] = &[];
        // `Ok`: an offset in the text; `Err`: before that image of the line, or at its end.
        let cases: [(&[&str], usize, usize, &[Step], Result<usize, usize>); 10] = [
            (&[a, "**Text**"], 0, 0, first, Ok(0)),
            (&["**Text**", a], 1, 0, first, Ok(4)),
            (&[a, list], 0, 0, &[Step::List(0, 0)], Ok(0)),
            (&[list, a], 1, 0, &[Step::List(1, 0)], Ok(1)),
            (&["Text\n\n---", a], 1, 0, first, Ok(4)),
            (&[&ab, c], 0, 0, first, Err(0)),
            (&[&ab, c], 0, 1, first, Err(1)),
            (&[&bc, a], 1, 0, first, Err(2)),
            (&[a, b, c], 1, 0, first, Err(1)),
            (&[&format!("{ab} {c}")], 0, 1, first, Err(1)),
        ];
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            for (bodies, col, index, steps, want) in cases {
                let (src, line) = if let [row] = bodies {
                    (format!("{row}\n"), TextPath::top(0))
                } else {
                    let columns: String = bodies.iter()
                        .map(|body| format!("<div class=\"column\">\n\n{body}\n\n</div>\n"))
                        .collect();
                    let line = TextPath { block: 0, steps: vec![Step::Column(col, 0)], cell: None };
                    (format!("<div class=\"columns\">\n{columns}</div>\n\nAfter\n"), line)
                };
                let editor = crate::editor::state_tests::test_editor("collapse.md".into(), &src, cx);
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(ImagePlace { line, index }, cx);
                    ed.delete_forward(cx);
                    let removed = ed.note_text();
                    assert!(!removed.contains("class=\"columns\"") && removed != src, "{removed:?}");
                    let path = TextPath { block: 0, steps: steps.to_vec(), cell: None };
                    let at = want.unwrap_or_else(|index| {
                        let end = ed.doc.flat(&path).unwrap().text.len();
                        ed.image_atom_offset(&ImagePlace { line: path.clone(), index }).unwrap_or(end)
                    });
                    assert_eq!(ed.caret, Caret { path, at }, "{src:?} {index}");
                    ed.undo(&crate::editor::Undo, window, cx);
                    assert_eq!(ed.note_text(), src);
                    ed.redo(&crate::editor::Redo, window, cx);
                    assert_eq!(ed.note_text(), removed);
                });
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn removing_an_image_never_lands_the_caret_in_a_folded_body() {
        use marklore_core::edit::Step;
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            // Collapsed columns: left column holds a closed <details>, right holds the removed image.
            let col_src = "<div class=\"columns\">\n<div class=\"column\">\n\n<details>\n<summary>Sum</summary>\n\nHidden\n\n</details>\n\n</div>\n<div class=\"column\">\n\n![A](a.png)\n\n</div>\n</div>\n";
            let col_ed = crate::editor::state_tests::test_editor("fold-col.md".into(), col_src, cx);
            col_ed.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = TextPath { block: 0, steps: vec![Step::Column(1, 0)], cell: None };
                ed.select_image(ImagePlace { line, index: 0 }, cx);
                ed.delete_forward(cx);
                assert_ne!(ed.note_text(), col_src);
                assert!(!ed.doc.is_folded_away(&ed.caret.path), "caret folded: {:?}", ed.caret);
                assert_eq!(
                    ed.caret,
                    Caret { path: TextPath { block: 0, steps: vec![Step::Details(0)], cell: None }, at: 3 }
                );
            });

            // Quote holding a closed <details> followed by the removed image.
            let q_src = "> <details>\n> <summary>Sum</summary>\n>\n> Hidden\n>\n> </details>\n>\n> ![A](a.png)\n";
            let q_ed = crate::editor::state_tests::test_editor("fold-quote.md".into(), q_src, cx);
            q_ed.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let line = TextPath { block: 0, steps: vec![Step::Quote(1)], cell: None };
                ed.select_image(ImagePlace { line, index: 0 }, cx);
                ed.delete_forward(cx);
                assert_ne!(ed.note_text(), q_src);
                assert!(!ed.doc.is_folded_away(&ed.caret.path), "caret folded: {:?}", ed.caret);
                assert_eq!(
                    ed.caret,
                    Caret { path: TextPath { block: 0, steps: vec![Step::Quote(0), Step::Details(0)], cell: None }, at: 3 }
                );
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_folder_index_refuses_a_removal_that_would_make_an_entry_of_the_text() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "- ![A](a.png)\n\n  [Text](page.md)\n";
            for (file, saved) in [("SUMMARY.md", src), ("note.md", "- [Text](page.md)\n")] {
                let editor = crate::editor::state_tests::test_editor(file.into(), src, cx);
                let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::List(0, 0)], cell: None };
                let at = ImagePlace { line, index: 0 };
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(at.clone(), cx);
                    assert_eq!(ed.current_image(), Some(&at));
                });
                let click = image_bar_click(editor.clone(), at, Editor::remove_image);
                click(&gpui::ClickEvent::default(), window, cx);
                assert_eq!(editor.read(cx).note_text(), saved, "{file}");
            }
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn leaving_the_image_box_writes_only_the_fields_that_changed() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "<img src=\"a.png\" alt=\"A&#10;B\" title=\"x&#10;y\">\n";
            let editor = crate::editor::state_tests::test_editor("box.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                let rev = ed.doc_rev();
                ed.on_image_box_blur(cx);
                assert_eq!((ed.note_text().as_str(), ed.doc_rev()), (src, rev), "nothing was changed");
                type_alt(ed, "New", cx);
                ed.on_image_box_blur(cx);
                assert_eq!(ed.note_text(), src.replace("A&#10;B", "New"), "the title stays as written");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_reload_that_keeps_the_image_keeps_what_is_typed_in_its_box() {
        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor("![A](a.png)\n", &mut cx);
        cx.update_window(win, |_, _, cx| {
            editor.update(cx, |ed, cx| {
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                type_alt(ed, "Typed", cx);
                ed.apply_document_text("![A](a.png)\n\nFrom disk.\n".into(), false, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(win, |_, _, cx| {
            editor.update(cx, |ed, cx| {
                ed.on_image_box_blur(cx);
                assert_eq!(ed.note_text(), "![Typed](a.png)\n\nFrom disk.\n");
            });
        })
        .unwrap();
    }

    /// Saving with "update the modified date" on rewrites the front matter and raises the
    /// revision (`stamp_modified_before_save`); the box and the bar go on without a new frame.
    #[cfg(feature = "shot")]
    #[test]
    fn a_new_modified_date_leaves_the_image_box_and_bar_working() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "---\nmodified: 1\n---\n\n![A](a.png)\n\nText\n";
            let editor = crate::editor::state_tests::test_editor("stamp.md".into(), src, cx);
            let at = ImagePlace { line: TextPath::top(1), index: 0 };
            let stamp = |ed: &mut Editor, day: &str| {
                let text = src.replace("modified: 1", &format!("modified: {day}"));
                let front = marklore_core::properties::split_front(&text).unwrap();
                assert!(ed.doc.set_frontmatter_source(&TextPath::top(0), front.source.to_string()));
                ed.bump_rev();
            };
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.select_image(at.clone(), cx);
                type_alt(ed, "Typed", cx);
                stamp(ed, "2");
                ed.on_image_box_blur(cx);
                assert_eq!(ed.note_text(), src.replace("modified: 1", "modified: 2").replace("![A]", "![Typed]"));
            });
            let click = image_bar_click(editor.clone(), at, Editor::remove_image);
            editor.update(cx, |ed, _| stamp(ed, "3"));
            click(&gpui::ClickEvent::default(), window, cx);
            assert!(!editor.read(cx).note_text().contains(".png"));
        });
    }

    /// Picking the image takes the formula box's text into the note after the fields are loaded.
    #[cfg(feature = "shot")]
    #[test]
    fn picking_an_image_with_a_formula_box_open_keeps_what_is_typed_next() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let editor = crate::editor::state_tests::test_editor("formula.md".into(), "![A](a.png)\n\n$x$\n", cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                assert!(ed.open_math_inline(TextPath::top(1), 0, None, cx));
                let input = ed.math_pop.as_ref().unwrap().input.clone();
                input.update(cx, |input, _| input.buf.text = "y".into());
                let rev = ed.doc_rev();
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                assert_ne!(ed.doc_rev(), rev, "the formula was written");
                type_alt(ed, "Typed", cx);
                ed.on_image_box_blur(cx);
                assert_eq!(ed.note_text(), "![Typed](a.png)\n\n$y$\n");
            });
        });
    }

    /// The images of each pair differ in what the box does not show.
    #[cfg(feature = "shot")]
    #[test]
    fn a_reload_that_brings_a_similar_image_drops_what_was_typed() {
        for (first, second) in [
            ("<img src=\"a.png\" alt=\"A\" width=\"30%\">", "<img src=\"a.png\" alt=\"A\" width=\"80%\">"),
            ("<p align=\"left\"><img src=\"a.png\" alt=\"A\"></p>", "<p align=\"right\"><img src=\"a.png\" alt=\"A\"></p>"),
            ("![A](<a b.png>)", "![A](a%20b.png)"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor(&format!("{first}\n\n{second}\n"), &mut cx);
            let reloaded = format!("{second}\n");
            cx.update_window(win, |_, _, cx| {
                editor.update(cx, |ed, cx| {
                    ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                    type_alt(ed, "Typed", cx);
                    ed.apply_document_text(reloaded.clone(), false, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(win, |_, _, cx| {
                editor.update(cx, |ed, cx| {
                    assert!(ed.img_edit.selected.is_none(), "{second} is another image");
                    ed.on_image_box_blur(cx);
                    assert_eq!(ed.note_text(), reloaded);
                });
            })
            .unwrap();
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_image_stays_selected_through_its_own_resize_and_alignment() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let editor = crate::editor::state_tests::test_editor("own.md".into(), "![A](a.png)\n", cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                let at = ImagePlace { line: TextPath::top(0), index: 0 };
                ed.select_image(at.clone(), cx);
                assert!(ed.resize_image(at.clone(), Some("50%".into()), cx));
                ed.snapshot_images();
                assert_eq!(ed.img_edit.selected.as_ref(), Some(&at));
                assert!(ed.align_image(at.clone(), "right", cx));
                ed.snapshot_images();
                assert_eq!(ed.img_edit.selected.as_ref(), Some(&at));
                type_alt(ed, "Typed", cx);
                ed.on_image_box_blur(cx);
                ed.snapshot_images();
                assert_eq!(ed.img_edit.selected.as_ref(), Some(&at));
                assert!(ed.note_text().contains("alt=\"Typed\" width=\"50%\""));
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_composition_stays_in_its_field_and_blur_keeps_the_pane_clicked() {
        use crate::editsplit::ActivePane;
        use gpui::EntityInputHandler as _;

        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        // Focus listeners run only in an active simulated window.
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        let (alt, title, source) = vcx.update(|window, cx| {
            editor.update(cx, |ed, cx| {
                // Show Source without changing the split setting shared by all tests.
                ed.modes.rich_blocked = true;
                ed.apply_edit_split_settings(window, cx);
                ed.editable = true;
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                ed.source_pane_used();
                ed.modes.mark_source_pending();
                cx.notify();
                let bx = ed.img_edit.box_inputs.as_ref().unwrap();
                (bx.alt.clone(), bx.title.clone(), ed.modes.source.clone().unwrap())
            })
        });
        for _ in 0..2 {
            vcx.run_until_parked();
            vcx.update(|window, _| window.refresh());
        }
        vcx.run_until_parked();
        let pos = vcx.update(|_, cx| alt.read(cx).bounds_for_script().unwrap().center());
        vcx.simulate_click(pos, gpui::Modifiers::default());
        vcx.update(|window, cx| {
            let ed = editor.read(cx);
            assert_eq!(ed.modes.last_pane(), ActivePane::Preview);
            assert!(!ed.modes.source_pending());
            assert!(alt.read(cx).is_focused(window));
            alt.update(cx, |input, cx| input.replace_and_mark_text_in_range(Some(0..1), "ni", None, window, cx));
            window.focus(&title.read(cx).focus_handle(cx), cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(title.read(cx).is_focused(window));
            assert!(alt.read(cx).marked.is_none());
            assert_eq!(alt.read(cx).text, "ni");
            assert!(title.read(cx).text.is_empty());
            title.update(cx, |input, cx| input.replace_and_mark_text_in_range(None, "hao", None, window, cx));
            let focus = source.read(cx).focus.clone();
            window.focus(&focus, cx);
            editor.update(cx, |ed, _| ed.source_pane_used());
        });
        vcx.run_until_parked();
        let pos = vcx.update(|window, cx| {
            let ed = editor.read(cx);
            assert!(source.read(cx).focus.is_focused(window));
            assert_eq!(ed.modes.last_pane(), ActivePane::Source);
            assert!(title.read(cx).marked.is_none());
            let expected = "![ni](a.png \"hao\")\n\nText\n";
            assert_eq!(ed.doc.save(), expected);
            assert_eq!(source.read(cx).text(), expected);
            alt.read(cx).bounds_for_script().unwrap().center()
        });
        vcx.simulate_click(pos, gpui::Modifiers::default());
        let remove = vcx.update(|window, cx| {
            assert_eq!(editor.read(cx).modes.last_pane(), ActivePane::Preview);
            assert!(alt.read(cx).is_focused(window));
            alt.update(cx, |input, cx| input.replace_and_mark_text_in_range(None, "gone", None, window, cx));
            editor.read(cx).image_box_remove_center().unwrap()
        });
        vcx.simulate_click(remove, gpui::Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(alt.read(cx).marked.is_none());
            assert!(editor.read(cx).img_edit.selected.is_none());
            assert_eq!(source.read(cx).text().trim(), "Text");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_layout_button_takes_focus_from_source_and_keeps_text_in_the_box() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let editor = crate::editor::state_tests::test_editor("layout.md".into(), "![A](a.png)\n", cx);
            let at = ImagePlace { line: TextPath::top(0), index: 0 };
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.modes.rich_blocked = true;
                ed.apply_edit_split_settings(window, cx);
                ed.editable = true;
                ed.select_image(at.clone(), cx);
                window.focus(ed.modes.source_focus.as_ref().unwrap(), cx);
                ed.source_pane_used();
            });
            let align = |side: &'static str| image_bar_click(editor.clone(), at.clone(), move |e, at, _, cx| {
                e.align_image(at, side, cx)
            });
            align("right")(&gpui::ClickEvent::default(), window, cx);
            editor.update(cx, |ed, cx| {
                assert!(ed.focus.is_focused(window));
                assert_eq!(ed.modes.last_pane(), crate::editsplit::ActivePane::Preview);
                ed.sync_from_source(cx);
                assert!(ed.doc.save().contains("align=\"right\""));
                type_alt(ed, "Typed", cx);
            });
            align("center")(&gpui::ClickEvent::default(), window, cx);
            editor.update(cx, |ed, cx| {
                ed.on_image_box_blur(cx);
                ed.sync_from_source(cx);
                assert_eq!(ed.prepare_for_save(cx).unwrap().3, "![Typed](a.png)\n");
            });
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_bar_button_acts_on_the_pending_source_text_only_if_the_image_still_matches() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            for image in ["![A](a.png)", "![B](b.png)"] {
                let editor = crate::editor::state_tests::test_editor("bar.md".into(), "![A](a.png)\n\nText\n", cx);
                let at = ImagePlace { line: TextPath::top(0), index: 0 };
                let pending = format!("{image}\n\nTyped in Source\n");
                editor.update(cx, |ed, cx| {
                    ed.set_mode(crate::modes::Mode::Edit, window, cx);
                    ed.select_image(at.clone(), cx);
                    *ed.modes.source_text.borrow_mut() = pending.clone();
                    ed.modes.set_last_pane(crate::editsplit::ActivePane::Source);
                    ed.modes.mark_source_pending();
                });
                let click = image_bar_click(editor.clone(), at, Editor::remove_image);
                click(&gpui::ClickEvent::default(), window, cx);
                editor.update(cx, |ed, cx| {
                    assert!(!ed.modes.source_pending());
                    let saved = ed.prepare_for_save(cx).unwrap().3;
                    if image == "![A](a.png)" {
                        assert_eq!(ed.modes.last_pane(), crate::editsplit::ActivePane::Preview);
                        assert_eq!(saved.trim(), "Typed in Source");
                    } else {
                        assert_eq!(saved, pending);
                    }
                });
            }
        });
    }

    /// The box is on screen and has the focus, and the keys are the real ones.
    #[cfg(feature = "shot")]
    #[test]
    fn saving_from_the_image_box_writes_what_is_typed_first() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        let saves = Rc::new(RefCell::new(Vec::new()));
        vcx.update(|_, cx| {
            let saves = saves.clone();
            cx.subscribe(&editor, move |ed: Entity<Editor>, ev: &crate::editor::EditorEvent, cx| {
                if matches!(ev, crate::editor::EditorEvent::SaveRequest) {
                    // As the shell does it.
                    let text = ed.update(cx, |ed, cx| ed.prepare_for_save(cx).expect("can be saved").3);
                    saves.borrow_mut().push(text);
                }
            })
            .detach();
            editor.update(cx, |ed, cx| {
                // The shell saves on the request; without one the editor writes the file itself.
                ed.mark_shell_wired();
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                cx.notify();
            });
        });
        for _ in 0..2 {
            vcx.run_until_parked();
            vcx.update(|window, _| window.refresh());
        }
        vcx.run_until_parked();
        let alt = vcx.update(|window, cx| {
            let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
            assert!(alt.read(cx).bounds_for_script().is_some(), "the box is drawn");
            window.focus(&alt.read(cx).focus_handle(cx), cx);
            alt
        });
        vcx.run_until_parked();
        vcx.simulate_input("typed");
        vcx.update(|window, cx| {
            assert!(alt.read(cx).is_focused(window));
            assert_eq!(alt.read(cx).text, "Atyped");
        });
        vcx.simulate_keystrokes("ctrl-s");
        vcx.run_until_parked();
        let text = "![Atyped](a.png)\n\nText\n";
        assert_eq!(vcx.update(|_, cx| editor.read(cx).note_text()), text);
        assert_eq!(*saves.borrow(), [text]);
        assert!(vcx.update(|window, cx| alt.read(cx).is_focused(window)));
    }

    /// "Save my copy" in the bar about a changed file leaves the focus in the box.
    #[cfg(feature = "shot")]
    #[test]
    fn a_save_from_outside_the_image_box_writes_what_is_typed_there() {
        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        vcx.update(|_, cx| {
            editor.update(cx, |ed, cx| {
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
            alt.update(cx, |input, cx| input.set_text("Typed", cx));
            let saved = editor.update(cx, |ed, cx| {
                assert!(ed.image_box_typed(cx));
                ed.prepare_for_save(cx).expect("can be saved").3
            });
            assert_eq!(saved, "![Typed](a.png)\n\nText\n");

            // The save leaves the field as it is typed in, and a composition is not cut off.
            let save = |cx: &mut App| editor.update(cx, |ed, cx| ed.prepare_for_save(cx).expect("can be saved").3);
            alt.update(cx, |input, cx| {
                input.set_text("Type more", cx);
                input.select_range(2..4, cx);
            });
            assert_eq!(save(cx), "![Type more](a.png)\n\nText\n");
            assert_eq!(alt.read(cx).selected_text(), "pe");
            alt.update(cx, |input, _| {
                input.text = "Type ni".into();
                input.marked = Some(5..7);
            });
            assert_eq!(save(cx), "![Type more](a.png)\n\nText\n");
            assert_eq!((alt.read(cx).text.as_str(), alt.read(cx).marked.clone()), ("Type ni", Some(5..7)));
            alt.update(cx, |input, _| input.marked = None);
            assert_eq!(save(cx), "![Type ni](a.png)\n\nText\n");
        });
    }

    #[cfg(feature = "shot")]
    #[test]
    fn leaving_the_note_or_its_images_writes_what_is_typed_in_the_box() {
        use crate::modes::Mode;
        type Leave = fn(&mut Editor, &mut Window, &mut Context<Editor>);
        let ways: [(&str, Leave); 5] = [
            ("a save", |ed, _, cx| {
                ed.leave_image_box(cx);
                ed.commit_edits_quiet(cx);
            }),
            ("the source pane alone", |ed, window, cx| {
                ed.modes.rich_blocked = true;
                ed.apply_edit_split_settings(window, cx);
            }),
            ("reading", |ed, window, cx| ed.set_mode(Mode::Read, window, cx)),
            ("source", |ed, window, cx| ed.set_mode(Mode::Source, window, cx)),
            ("another tab", |ed, window, cx| ed.leave_tab(window, cx)),
        ];
        let typed = "![Typed ni](a.png)\n\nText\n";
        for ((way, leave), split) in ways.into_iter().flat_map(|way| [(way, false), (way, true)]) {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
            cx.update_window(win, |_, window, cx| {
                editor.update(cx, |ed, cx| {
                    if split {
                        // The split setting is one for all tests; a note that cannot be edited
                        // shows the source pane too, and here it can be all the same.
                        ed.modes.rich_blocked = true;
                        ed.apply_edit_split_settings(window, cx);
                        ed.editable = true;
                        ed.modes.set_last_pane(crate::editsplit::ActivePane::Source);
                        assert!(ed.is_split_shown());
                    }
                    ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                    let alt = ed.img_edit.box_inputs.as_ref().unwrap().alt.clone();
                    window.focus(&alt.read(cx).focus_handle(cx), cx);
                    // The end of the text is still being composed.
                    alt.update(cx, |input, _| {
                        input.text = "Typed ni".into();
                        input.marked = Some(6..8);
                    });
                    leave(ed, window, cx);
                    assert_eq!(ed.note_text(), typed, "{way}, split: {split}");
                    assert!(ed.has_changes(), "{way}, split: {split}");
                    assert!(alt.read(cx).marked.is_none(), "{way}, split: {split}");
                    if let Some(src) = &ed.modes.source {
                        assert!(src.read(cx).text() == typed, "{way}, split: {split}");
                    }
                });
            })
            .unwrap();
            cx.run_until_parked();
            let text = cx.update(|cx| editor.read(cx).note_text());
            assert_eq!(text, typed, "{way}, split: {split}, after the box heard of it");
        }
        let dir = std::env::temp_dir().join(format!("marklore-box-dialog-{}", std::process::id()));
        for split in [false, true] {
            let _ = std::fs::remove_dir_all(&dir);
            let mut cx = gpui::TestAppContext::single();
            let (win, editor, alt) = shell_with_typed_box(&dir, &mut cx);
            win.update(&mut cx, |shell, window, cx| {
                editor.update(cx, |ed, cx| {
                    if split {
                        ed.modes.rich_blocked = true;
                        ed.apply_edit_split_settings(window, cx);
                        ed.editable = true;
                        ed.modes.set_last_pane(crate::editsplit::ActivePane::Source);
                        assert!(ed.is_split_shown());
                    }
                    window.focus(&alt.read(cx).focus_handle(cx), cx);
                    alt.update(cx, |input, _| {
                        input.text = "Typed ni".into();
                        input.marked = Some(6..8);
                    });
                });
                shell.open_settings(None, window, cx);
                let ed = editor.read(cx);
                assert_eq!(ed.note_text(), typed, "a dialog of the window, split: {split}");
                assert!(ed.has_changes(), "a dialog of the window, split: {split}");
                assert!(alt.read(cx).marked.is_none(), "a dialog of the window, split: {split}");
                if let Some(src) = &ed.modes.source {
                    assert!(src.read(cx).text() == typed, "a dialog of the window, split: {split}");
                }
            })
            .unwrap();
            cx.run_until_parked();
            let text = cx.update(|cx| editor.read(cx).note_text());
            assert_eq!(text, typed, "a dialog of the window, split: {split}, after the box heard of it");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The composition may stand where the same text stood before.
    #[cfg(feature = "shot")]
    #[test]
    fn leaving_the_note_ends_a_composition_that_changes_nothing() {
        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
        cx.update_window(win, |_, window, cx| {
            editor.update(cx, |ed, cx| {
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                let alt = ed.img_edit.box_inputs.as_ref().unwrap().alt.clone();
                alt.update(cx, |input, _| input.marked = Some(0..1));
                ed.leave_tab(window, cx);
                let input = alt.read(cx);
                assert_eq!((input.text.as_str(), &input.marked), ("A", &None));
                assert!(!ed.has_changes());
            });
        })
        .unwrap();
    }

    /// A window with one note in Edit, its first image picked and "Typed" in the box, the caret there.
    #[cfg(feature = "shot")]
    fn shell_with_typed_box(
        dir: &std::path::Path,
        cx: &mut gpui::TestAppContext,
    ) -> (gpui::WindowHandle<crate::shell::Shell>, Entity<Editor>, Entity<FindInput>) {
        std::fs::create_dir_all(dir).unwrap();
        let note = dir.join("note.md");
        std::fs::write(&note, "![A](a.png)\n\nText\n").unwrap();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
            crate::shell::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current());
        let settings = dir.join("settings.cfg");
        let win = cx.add_window(move |window, cx| {
            window.set_scroll_layers(false);
            crate::shell::Shell::new(Some(note), Default::default(), style, "test", 18, settings, window, cx)
        });
        let editor = win.update(cx, |shell, window, cx| {
            let editor = shell.editor().cloned().expect("the note is open");
            editor.update(cx, |ed, cx| ed.set_mode(crate::modes::Mode::Edit, window, cx));
            editor
        }).unwrap();
        cx.run_until_parked();
        win.update(cx, |_, _, cx| {
            editor.update(cx, |ed, cx| {
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                cx.notify();
            });
        }).unwrap();
        for _ in 0..2 {
            cx.run_until_parked();
            win.update(cx, |_, window, _| window.refresh()).unwrap();
        }
        cx.run_until_parked();
        let alt = win.update(cx, |_, window, cx| {
            let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
            alt.update(cx, |input, cx| input.set_text("Typed", cx));
            window.focus(&alt.read(cx).focus_handle(cx), cx);
            alt
        }).unwrap();
        cx.run_until_parked();
        (win, editor, alt)
    }

    #[cfg(feature = "shot")]
    #[test]
    fn closing_the_tab_or_the_window_writes_what_is_typed_in_the_box() {
        use crate::shell::Shell;
        type Close = fn(&mut Shell, &mut Window, &mut Context<Shell>);
        let ways: [(&str, bool, Close); 6] = [
            ("the tab", true, |shell, window, cx| shell.close(0, window, cx)),
            ("several tabs", true, |shell, window, cx| {
                let id = shell.tabs[0].id;
                shell.tab_ext.pending_batch_close.push_back(id);
                shell.continue_batch_close(window, cx);
            }),
            ("the window", true, |shell, window, cx| assert!(!shell.request_window_close(window, cx))),
            ("to the tray", false, |shell, window, cx| assert!(shell.hide_to_tray_with_flush(window, cx))),
            ("the app", false, |shell, window, cx| shell.flush_for_app_quit(window, cx)),
            ("an update", false, |shell, window, cx| {
                // Nothing is ready to start: only what comes before that is looked at.
                shell.restart_for_update(window, cx);
            }),
        ];
        let dir = std::env::temp_dir().join(format!("marklore-box-close-{}", std::process::id()));
        for (way, asks, close) in ways {
            let _ = std::fs::remove_dir_all(&dir);
            let mut cx = gpui::TestAppContext::single();
            let (win, editor, _) = shell_with_typed_box(&dir, &mut cx);
            win.update(&mut cx, |shell, window, cx| {
                close(shell, window, cx);
                assert_eq!(editor.read(cx).note_text(), "![Typed](a.png)\n\nText\n", "{way}");
                assert!(shell.tabs[0].has_changes(cx), "{way}");
                assert_eq!(shell.has_pending_confirm(), asks, "{way}");
            })
            .unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Saving reads the box, so the field hands Ctrl+S on: a composition and the caret stay where they are.
    #[cfg(feature = "shot")]
    #[test]
    fn ctrl_s_in_the_box_leaves_a_composition_and_the_focus_there() {
        let dir = std::env::temp_dir().join(format!("marklore-box-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cx = gpui::TestAppContext::single();
        let (win, editor, alt) = shell_with_typed_box(&dir, &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win.into(), &cx);
        vcx.simulate_keystrokes("ctrl-s");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert_eq!(editor.read(cx).note_text(), "![Typed](a.png)\n\nText\n");
            assert!(alt.read(cx).is_focused(window));
            alt.update(cx, |input, _| {
                input.text = "Typed ni".into();
                input.marked = Some(6..8);
            });
        });
        vcx.simulate_keystrokes("ctrl-s");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let input = alt.read(cx);
            assert_eq!((input.text.as_str(), input.marked.clone()), ("Typed ni", Some(6..8)));
            assert!(input.is_focused(window));
        });
        let saved = std::fs::read_to_string(dir.join("note.md")).unwrap();
        assert_eq!(saved, "![Typed](a.png)\n\nText\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first of two equal images is removed by another program, or in the Source pane.
    #[cfg(feature = "shot")]
    #[test]
    fn a_twin_that_takes_a_removed_images_place_is_left_alone() {
        let after = "![A](a.png)\n\nText\n";
        for (from_source, drawn) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor(&format!("![A](a.png)\n\n{after}"), &mut cx);
            let first = ImagePlace { line: TextPath::top(0), index: 0 };
            cx.update_window(win, |_, _, cx| {
                editor.update(cx, |ed, cx| {
                    ed.select_image(first.clone(), cx);
                    type_alt(ed, "Typed", cx);
                    if from_source {
                        ed.replace_whole_document_text_from_source(after, cx);
                    } else {
                        ed.apply_document_text(after.into(), false, cx);
                    }
                });
            })
            .unwrap();
            if drawn {
                cx.run_until_parked();
            }
            cx.update_window(win, |_, window, cx| {
                editor.update(cx, |ed, cx| ed.on_image_box_blur(cx));
                assert_eq!(editor.read(cx).note_text(), after, "the box was the removed image's");
                let click = image_bar_click(editor.clone(), first.clone(), Editor::remove_image);
                click(&gpui::ClickEvent::default(), window, cx);
                assert_eq!(editor.read(cx).note_text(), after, "the button was the removed image's");
            })
            .unwrap();
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn picking_another_image_first_writes_what_was_typed_for_the_last_one() {
        for (src, block, index) in [("![A](a.png) ![B](b.png)\n", 0, 1), ("![A](a.png)\n\n![B](b.png)\n", 1, 0)] {
            for (on_caption, composing) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut cx = gpui::TestAppContext::single();
                let (editor, win) = drawn_editor(src, &mut cx);
                cx.update_window(win, |_, _, cx| {
                    editor.update(cx, |ed, cx| {
                        let top = ed.list.item_span_snapped(block, ed.style.dpr).expect("the image is laid out").0;
                        let left = ed.list.viewport_bounds().left();
                        let second = ShownImage {
                            block,
                            steps: Vec::new(),
                            index,
                            bounds: Bounds::new(point(left, top), size(px(100.0), px(80.0))),
                            caption_bounds: Some(Bounds::new(point(left, top + px(80.0)), size(px(100.0), px(20.0)))),
                            rel_y: px(0.0),
                            caption_rel_y: px(80.0),
                            room: px(600.0),
                            row: false,
                        };
                        let place = second.place();
                        ed.img_edit.shown = vec![second];
                        ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                        type_alt(ed, "Typed", cx);
                        let alt = ed.img_edit.box_inputs.as_ref().unwrap().alt.clone();
                        if composing {
                            alt.update(cx, |input, _| input.marked = Some(2..5));
                        }

                        let y = top + px(if on_caption { 90.0 } else { 40.0 });
                        assert!(ed.image_mouse_down(point(left + px(50.0), y), cx).is_some());
                        let typed = src.replace("![A]", "![Typed]");
                        assert_eq!(ed.note_text(), typed);
                        assert_eq!(ed.img_edit.selected.as_ref(), Some(&place));
                        assert_eq!(ed.img_edit.box_inputs.as_ref().unwrap().alt.read(cx).text, "B");
                        assert!(alt.read(cx).marked.is_none());
                        assert!(ed.img_edit.moving.as_ref().is_none_or(|m| m.doc_rev == ed.doc_rev()));

                        type_alt(ed, "Next", cx);
                        ed.on_image_box_blur(cx);
                        assert_eq!(ed.note_text(), typed.replace("![B]", "![Next]"));
                    });
                })
                .unwrap();
            }
        }
    }

    /// Another program adds a picture to the row while its first image's box is typed in.
    #[cfg(feature = "shot")]
    #[test]
    fn a_reload_waits_for_what_is_typed_in_the_image_box() {
        let mut cx = gpui::TestAppContext::single();
        cx.add_empty_window().update(|window, cx| {
            let src = "![A](a.png)\n";
            let disk = "![A](a.png) ![B](b.png)\n";
            let editor = crate::editor::state_tests::test_editor("held.md".into(), src, cx);
            editor.update(cx, |ed, cx| {
                ed.set_mode(crate::modes::Mode::Edit, window, cx);
                ed.select_image(ImagePlace { line: TextPath::top(0), index: 0 }, cx);
                assert!(!crate::extsync::editor_dirty_for_sync(ed, cx), "a picked image alone holds nothing up");
                type_alt(ed, "Typed", cx);
                assert!(crate::extsync::editor_dirty_for_sync(ed, cx) && ed.has_active_input(cx));
                assert!(!ed.reload_external_text(disk, cx));
                assert_eq!(ed.note_text(), src);
                assert_eq!(ed.img_edit.box_inputs.as_ref().unwrap().alt.read(cx).text, "Typed");

                // Escape gives the box its old text back.
                ed.reload_image_box_inputs(cx);
                assert!(ed.reload_external_text(disk, cx));
                assert_eq!(ed.note_text(), disk);
            });
        });
    }

    #[test]
    fn folding_discards_a_cached_image_hit_even_without_a_document_edit() {
        let mut doc = marklore_core::Document::open("<details open>\n<summary>S</summary>\n\n![A](a.png)\n\n</details>\n");
        let line = TextPath { block: 0, steps: vec![marklore_core::edit::Step::Details(1)], cell: None };
        let hits = ImageHits::default();
        let bounds = Bounds::new(point(px(5.0), px(20.0)), size(px(100.0), px(80.0)));
        hits.record(ImagePlace { line: line.clone(), index: 0 }, bounds, None, px(600.0), false);
        let shown = merge_preserved_shown(Vec::new(), hits.images.take(), &HashSet::new(), &doc);
        assert_eq!(shown[0].place().line, line);
        assert!(doc.set_folded(&TextPath::top(0), true));
        assert!(merge_preserved_shown(shown, Vec::new(), &HashSet::new(), &doc).is_empty());
    }

    #[test]
    fn merge_preserved_shown_keeps_unpainted_blocks_and_replaces_painted_lines() {
        let doc = marklore_core::Document::open("![a](a.png)\n\n![b](b.png)\n");
        let prev = vec![
            ShownImage {
                block: 0,
                steps: Vec::new(),
                index: 0,
                bounds: Bounds::new(point(px(10.0), px(20.0)), size(px(100.0), px(80.0))),
                caption_bounds: None,
                rel_y: px(4.0),
                caption_rel_y: px(0.0),
                room: px(600.0),
                row: false,
            },
            ShownImage {
                block: 1,
                steps: Vec::new(),
                index: 0,
                bounds: Bounds::new(point(px(10.0), px(120.0)), size(px(100.0), px(80.0))),
                caption_bounds: None,
                rel_y: px(6.0),
                caption_rel_y: px(0.0),
                room: px(600.0),
                row: false,
            },
        ];
        let mut replaced = HashSet::new();
        replaced.insert(ImageLine::top(0));
        let fresh = vec![ShownImage {
            block: 0,
            steps: Vec::new(),
            index: 0,
            bounds: Bounds::new(point(px(10.0), px(30.0)), size(px(100.0), px(80.0))),
            caption_bounds: None,
            rel_y: px(5.0),
            caption_rel_y: px(0.0),
            room: px(600.0),
            row: false,
        }];
        let mut merged = merge_preserved_shown(prev, fresh, &replaced, &doc);
        merged.sort_unstable_by_key(|s| s.block);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].rel_y, px(5.0));
        assert_eq!(merged[1].rel_y, px(6.0));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn dragging_an_image_right_after_typing_in_its_box_keeps_text_and_finishes_drag() {
        use gpui::Modifiers;

        let refresh_twice = |vcx: &mut gpui::VisualTestContext| {
            for _ in 0..2 {
                vcx.run_until_parked();
                vcx.update(|window, _| window.refresh());
            }
            vcx.run_until_parked();
        };

        // 1. Move drag of image A right after typing in A's alt box.
        {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor("![B](b.png)\n\n![A](a.png)\n", &mut cx);
            let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
            vcx.update(|window, _| window.activate_window());
            refresh_twice(&mut vcx);
            let (alt, a_center, b_right) = vcx.update(|window, cx| {
                let (a_center, b_right) = editor.update(cx, |ed, cx| {
                    let shown = ed.shown_images();
                    assert_eq!(shown.len(), 2);
                    ed.select_image(shown[1].place(), cx);
                    type_alt(ed, "Typed", cx);
                    cx.notify();
                    (
                        shown[1].bounds.center(),
                        point(shown[0].bounds.right() - px(8.0), shown[0].bounds.center().y),
                    )
                });
                let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
                window.focus(&alt.read(cx).focus_handle(cx), cx);
                (alt, a_center, b_right)
            });
            refresh_twice(&mut vcx);
            vcx.update(|window, cx| assert!(alt.read(cx).is_focused(window)));

            vcx.simulate_mouse_down(a_center, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| assert!(editor.read(cx).img_edit.moving.is_some()));
            vcx.simulate_mouse_move(b_right, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                assert!(
                    editor
                        .read(cx)
                        .img_edit
                        .moving
                        .as_ref()
                        .is_some_and(|m| m.active && m.marker.is_some())
                );
            });
            vcx.simulate_mouse_up(b_right, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                assert_eq!(
                    editor.read(cx).note_text(),
                    "<img src=\"b.png\" alt=\"B\" width=\"49%\"> <img src=\"a.png\" alt=\"Typed\" width=\"49%\">\n"
                );
            });
        }

        // 2. Resize handle drag of image A right after typing in A's alt box.
        {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor("![A](a.png)\n\nText\n", &mut cx);
            let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
            vcx.update(|window, _| window.activate_window());
            refresh_twice(&mut vcx);
            let (alt, handle) = vcx.update(|window, cx| {
                let handle = editor.update(cx, |ed, cx| {
                    let shown = ed.shown_images();
                    assert_eq!(shown.len(), 1);
                    ed.select_image(shown[0].place(), cx);
                    type_alt(ed, "Resized", cx);
                    cx.notify();
                    ed.image_handle_center(true).expect("right handle")
                });
                let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
                window.focus(&alt.read(cx).focus_handle(cx), cx);
                (alt, handle)
            });
            refresh_twice(&mut vcx);
            vcx.update(|window, cx| assert!(alt.read(cx).is_focused(window)));

            let moved = handle - point(px(80.0), px(0.0));
            vcx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| assert!(editor.read(cx).img_edit.drag.is_some()));
            vcx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                let text = editor.read(cx).note_text();
                assert!(text.contains("alt=\"Resized\""), "{text:?}");
                assert!(text.contains("width=\""), "{text:?}");
            });
        }

        // 3. Move drag of image B right after typing in A's alt box.
        {
            let mut cx = gpui::TestAppContext::single();
            let (editor, win) = drawn_editor("![B](b.png)\n\n![A](a.png)\n", &mut cx);
            let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
            vcx.update(|window, _| window.activate_window());
            refresh_twice(&mut vcx);
            let (alt, b_center, a_left) = vcx.update(|window, cx| {
                let (b_center, a_left) = editor.update(cx, |ed, cx| {
                    let shown = ed.shown_images();
                    assert_eq!(shown.len(), 2);
                    ed.select_image(shown[1].place(), cx);
                    type_alt(ed, "Kept", cx);
                    cx.notify();
                    (
                        shown[0].bounds.center(),
                        point(shown[1].bounds.left() + px(8.0), shown[1].bounds.center().y),
                    )
                });
                let alt = editor.read(cx).img_edit.box_inputs.as_ref().unwrap().alt.clone();
                window.focus(&alt.read(cx).focus_handle(cx), cx);
                (alt, b_center, a_left)
            });
            refresh_twice(&mut vcx);
            vcx.update(|window, cx| assert!(alt.read(cx).is_focused(window)));

            vcx.simulate_mouse_down(b_center, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| assert!(editor.read(cx).img_edit.moving.is_some()));
            vcx.simulate_mouse_move(a_left, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.simulate_mouse_up(a_left, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            vcx.update(|_, cx| {
                assert_eq!(
                    editor.read(cx).note_text(),
                    "<img src=\"b.png\" alt=\"B\" width=\"49%\"> <img src=\"a.png\" alt=\"Kept\" width=\"49%\">\n"
                );
            });
        }
    }

    /// Drags the only image of a note to the points `to` gives, one after the other, and lets it
    /// go at the last. What the drop line marked at each of them, and the note after the drop,
    /// which one undo takes back.
    #[cfg(feature = "shot")]
    fn drag_the_image(src: &str, to: impl FnOnce(&Editor) -> Vec<Point<Pixels>>) -> (Vec<Option<DropMarker>>, String) {
        use gpui::Modifiers;

        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor(src, &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        vcx.update(|window, _| window.activate_window());
        for _ in 0..2 {
            vcx.run_until_parked();
            vcx.update(|window, _| window.refresh());
        }
        vcx.run_until_parked();
        let (from, to) = vcx.update(|_, cx| {
            let ed = editor.read(cx);
            let shown = ed.shown_images();
            assert_eq!(shown.len(), 1);
            let to = to(ed);
            let view = ed.list.viewport_bounds();
            assert!(to.iter().all(|pos| view.contains(pos)), "{to:?} in {view:?}");
            (shown[0].bounds.center(), to)
        });
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        let mut marked = Vec::new();
        for &pos in &to {
            vcx.simulate_mouse_move(pos, MouseButton::Left, Modifiers::default());
            vcx.run_until_parked();
            marked.push(vcx.update(|_, cx| {
                let moving = editor.read(cx).img_edit.moving.as_ref().expect("a drag");
                assert!(moving.active);
                moving.marker.clone()
            }));
        }
        vcx.simulate_mouse_up(*to.last().expect("a drop"), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        let text = vcx.update(|_, cx| editor.read(cx).note_text());
        vcx.update(|window, cx| editor.update(cx, |ed, cx| ed.undo(&crate::editor::Undo, window, cx)));
        assert_eq!(vcx.update(|_, cx| editor.read(cx).note_text()), src);
        (marked, text)
    }

    /// Where the text at `children` in the folds of block 1 is drawn (0 is a fold's label).
    #[cfg(feature = "shot")]
    fn fold_text_bounds(ed: &Editor, children: &[usize]) -> Bounds<Pixels> {
        let steps = children.iter().map(|&child| Step::Details(child)).collect();
        ed.painted[&TextPath { block: 1, steps, cell: None }].0
    }

    /// In the middle of the note, away from the sides of its blocks.
    #[cfg(feature = "shot")]
    fn mid_x(ed: &Editor) -> Pixels {
        ed.list.viewport_bounds().center().x
    }

    #[cfg(feature = "shot")]
    fn marks(marker: &Option<DropMarker>, gap: Gap) -> bool {
        marker.as_ref().is_some_and(|marker| marker.target == DropTarget::Gap(gap))
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_image_dragged_from_the_note_drops_between_the_blocks_of_an_open_fold() {
        let fold = "<details open>\n<summary>S</summary>\n\nOne\n\n<details open>\n<summary>T</summary>\n\nTwo\n\n</details>\n\nThree\n\n</details>\n";
        let src = format!("Start\n\n{fold}\n![A](a.png)\n");
        let mut drawn = Vec::new();
        let (marked, text) = drag_the_image(&src, |ed| {
            drawn = [&[0][..], &[1], &[2, 0], &[2, 1], &[3]].map(|children| fold_text_bounds(ed, children)).to_vec();
            let x = mid_x(ed);
            vec![
                point(x, drawn[0].center().y),
                point(x, drawn[3].bottom() - px(1.0)),
                point(x, drawn[1].bottom() - px(1.0)),
            ]
        });
        let outer = TextPath::top(1);
        let inner = TextPath { block: 1, steps: vec![Step::Details(2)], cell: None };
        assert!(marks(&marked[0], Gap::in_note(1)), "over the label: above the fold");
        assert!(marks(&marked[1], Gap { fold: Some(inner), index: 1 }), "below the inner fold's text");
        assert!(marks(&marked[2], Gap { fold: Some(outer), index: 1 }), "below the outer fold's first text");
        let lines: Vec<_> = marked.iter().map(|marker| marker.as_ref().unwrap().line).collect();
        assert!(lines[0].left() < lines[2].left() && lines[2].left() < lines[1].left());
        assert_eq!(lines[2].left(), drawn[1].left());
        assert_eq!(lines[1].left(), drawn[3].left());
        assert!(lines[2].center().y >= drawn[1].bottom() - px(1.0) && lines[2].center().y < drawn[2].top());
        let moved = fold.replace("One\n\n", "One\n\n![A](a.png)\n\n");
        assert_eq!(text, format!("Start\n\n{moved}"));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_image_dragged_out_of_an_open_fold_drops_in_the_note() {
        let src = "Start\n\n<details open>\n<summary>S</summary>\n\nOne\n\n![A](a.png)\n\nTwo\n\n</details>\n\nEnd\n";
        let (marked, text) = drag_the_image(src, |ed| {
            let end = ed.list.bounds_for_item(2).expect("the last block is laid out");
            vec![
                point(mid_x(ed), fold_text_bounds(ed, &[1]).bottom() - px(1.0)),
                point(mid_x(ed), end.top() + px(2.0)),
            ]
        });
        assert!(marked[0].is_none(), "its own place");
        assert!(marks(&marked[1], Gap::in_note(2)));
        assert_eq!(text, "Start\n\n<details open>\n<summary>S</summary>\n\nOne\n\nTwo\n\n</details>\n\n![A](a.png)\n\nEnd\n");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn the_drop_line_follows_the_note_that_scrolls_below_the_pointer() {
        use gpui::Modifiers;

        let texts: String = (0..60).map(|k| format!("\nText {k}\n")).collect();
        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor(&format!("Start\n\n![A](a.png)\n{texts}"), &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        vcx.update(|window, _| window.activate_window());
        for _ in 0..2 {
            vcx.run_until_parked();
            vcx.update(|window, _| window.refresh());
        }
        vcx.run_until_parked();
        let (from, own, to) = vcx.update(|_, cx| {
            let ed = editor.read(cx);
            let bottom = |block| ed.list.bounds_for_item(block).expect("a block on the page").bottom() - px(1.0);
            (ed.shown_images()[0].bounds.center(), point(mid_x(ed), bottom(0)), point(mid_x(ed), bottom(4)))
        });
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(own, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let moving = editor.read(cx).img_edit.moving.as_ref().expect("a drag");
            assert!(moving.marker.is_none(), "its own place");
            assert_eq!(moving.tried.borrow().get(&Gap::in_note(1)), Some(&false), "refused once and for all");
        });
        vcx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        let marker = |vcx: &mut gpui::VisualTestContext| {
            vcx.update(|_, cx| editor.read(cx).img_edit.moving.as_ref().expect("a drag").marker.clone())
        };
        assert!(marks(&marker(&mut vcx), Gap::in_note(5)));
        vcx.update(|_, cx| editor.update(cx, |ed, cx| {
            let step = ed.list.bounds_for_item(6).unwrap().top() - ed.list.bounds_for_item(4).unwrap().top();
            ed.list.scroll_by(step);
            cx.notify();
        }));
        vcx.run_until_parked();
        let scrolled = marker(&mut vcx);
        assert!(marks(&scrolled, Gap::in_note(7)));
        vcx.update(|_, cx| {
            let below = editor.read(cx).list.bounds_for_item(6).expect("the block now below the pointer");
            assert!((scrolled.unwrap().line.center().y - below.bottom()).abs() < px(0.1));
        });
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        let text = vcx.update(|_, cx| editor.read(cx).note_text());
        assert!(text.contains("Text 4\n\n![A](a.png)\n\nText 5\n"), "{text}");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_fold_that_closes_forgets_where_its_body_was() {
        let src = "Start\n\n<details open>\n<summary>S</summary>\n\nOne\n\n</details>\n\n![A](a.png)\n";
        let mut cx = gpui::TestAppContext::single();
        let (editor, win) = drawn_editor(src, &mut cx);
        let mut vcx = gpui::VisualTestContext::from_window(win, &cx);
        vcx.run_until_parked();
        vcx.update(|_, cx| editor.update(cx, |ed, cx| {
            assert_eq!(ed.img_edit.folds.len(), 1);
            for _ in 0..2 {
                ed.toggle_fold(&TextPath::top(1), cx);
                assert!(ed.img_edit.folds.is_empty());
            }
        }));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_image_dragged_over_a_closed_fold_goes_above_or_below_it() {
        let src = "Start\n\n<details>\n<summary>S</summary>\n\nOne\n\n</details>\n\nEnd\n\n![A](a.png)\n";
        let (marked, text) = drag_the_image(src, |ed| {
            let fold = ed.list.bounds_for_item(1).expect("the fold is laid out");
            vec![
                point(mid_x(ed), fold.bottom() - px(2.0)),
                point(mid_x(ed), fold.top() + px(2.0)),
            ]
        });
        assert!(marks(&marked[0], Gap::in_note(2)));
        assert!(marks(&marked[1], Gap::in_note(1)));
        assert_eq!(text, "Start\n\n![A](a.png)\n\n<details>\n<summary>S</summary>\n\nOne\n\n</details>\n\nEnd\n");
    }
}
