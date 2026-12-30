//! A note shown where nothing is edited (the card of a link, the preview of a
//! tab, the review page, the footnotes) as a view of `blockdraw`: its texts,
//! and what a click in them does.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, CursorStyle, MouseButton, Pixels, TextAlign, WeakEntity, Window, canvas, div, fill, point,
    px, size,
};
use marklore_core::codeblock::CodeBlock;
use marklore_core::edit::{Flat, TextPath};
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::images::ImageAlign;
use marklore_core::details::Fold;
use marklore_core::{Block, Document, RawKind};

use crate::blockdraw::{BlockHost, DetailsFrame, DrawCtx, FoldOwner, FoldToggle, RawParts};
use crate::diagram_view::PreviewTarget;
use crate::editor::{Editor, EditorEvent, OpenDisposition, OpenTarget};
use crate::images::ImageContext;
use crate::links::{ResolvedLink, resolve_link};
use crate::rawdraw::codetoolbar::CodeLook;
use crate::shell_style::space;
use crate::textblock::{BlockLayout, Formulas, TextStyle, laid_text, measure_text, prepaint_text_links_and_images, text_element_style};

use super::{NotePeek, interact};

/// Whether the text at `flat_path` is in the block `target` a card was opened for.
pub(super) fn path_matches_hit(flat_path: &TextPath, target: &TextPath) -> bool {
    flat_path.block == target.block
        && (target.steps.is_empty() || flat_path.steps.starts_with(&target.steps))
}

/// The block a card was opened for: the card brings it, or the hit it was opened
/// for far down in it, to its top while `align_pending`, and `target_bounds` is where
/// it was painted.
pub(crate) fn wrap_preview_target(
    el: AnyElement,
    align_pending: Option<&Rc<Cell<bool>>>,
    target_bounds: Option<&Rc<Cell<Option<Bounds<Pixels>>>>>,
    peek: Option<WeakEntity<NotePeek>>,
) -> AnyElement {
    let align_flag = align_pending.cloned();
    let tb = target_bounds.cloned();
    div()
        .w_full()
        .relative()
        .child(el)
        .child(
            canvas(
                move |bounds, window, cx| {
                    if let Some(flag) = &align_flag
                        && flag.get()
                    {
                        let vb = window.content_mask().bounds;
                        if vb.size.height > px(0.0) {
                            flag.set(false);
                            let peek = peek.as_ref().and_then(WeakEntity::upgrade);
                            let place_top = peek
                                .as_ref()
                                .and_then(|pk| pk.read(cx).loaded())
                                .map_or(bounds.top(), |loaded| loaded.place_top(bounds, vb));
                            let desired_top = place_top - px(space::S4);
                            if f32::from(desired_top - vb.origin.y).abs() > 1.0 {
                                window.request_autoscroll(Bounds {
                                    origin: point(bounds.origin.x, desired_top),
                                    size: size(bounds.size.width, vb.size.height),
                                });
                            }
                        }
                    }
                },
                move |bounds, _, _, _| {
                    if let Some(cell) = &tb {
                        cell.set(Some(bounds));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

/// The card of a link: its texts can be selected, and its folds opened.
#[derive(Clone, Copy)]
pub(crate) struct PreviewCard<'a> {
    pub(crate) selection: &'a Rc<RefCell<Option<interact::PreviewSelection>>>,
    pub(crate) painted_flats: &'a Rc<RefCell<interact::PaintedFlats>>,
    pub(crate) peek: &'a WeakEntity<NotePeek>,
}

/// Drawn geometry of footnote body texts in Read mode (keyed by footnote number and inner path).
pub(crate) type FootnoteDrawn =
    std::rc::Rc<std::cell::RefCell<std::collections::HashMap<(usize, TextPath), crate::rawdraw::DrawnText>>>;

/// A note, or a part of one, where nothing is edited.
#[derive(Clone, Copy)]
pub(crate) struct PreviewHost<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) formulas: &'a Formulas,
    pub(crate) note_path: &'a Path,
    /// The editor that opens the links; none in a card, which opens its own.
    pub(crate) ed_weak: &'a WeakEntity<Editor>,
    pub(crate) images: Option<&'a ImageContext>,
    pub(crate) footnotes: Option<&'a Arc<FootnoteIndex>>,
    /// `Some(num)` when drawing the body of footnote `num` (`1`-based).
    pub(crate) in_footnote: Option<usize>,
    /// Drawn geometry of footnote body texts in Read mode (for long-footnote find).
    pub(crate) footnote_drawn: Option<&'a FootnoteDrawn>,
    /// The folds the reader opened or closed here; any other is as the note has it.
    pub(crate) details_folds: Option<&'a HashMap<TextPath, bool>>,
    /// Code blocks unfolded by the reader inside this preview card.
    pub(crate) code_open: Option<&'a HashSet<TextPath>>,
    /// Code blocks with line wrapping turned off inside this preview card.
    pub(crate) code_unwrapped: Option<&'a HashSet<TextPath>>,
    pub(crate) prop_unfolded: bool,
    pub(crate) prop_more_open: bool,
    /// The view whose folds move here; `None` where they only show how they are.
    pub(crate) folds: Option<FoldOwner>,
    /// The height a diagram fits into; 0 where it takes its own and opens nowhere.
    pub(crate) viewport_h: f32,
    pub(crate) target_path: Option<&'a TextPath>,
    pub(crate) target_bounds: Option<&'a Rc<Cell<Option<Bounds<Pixels>>>>>,
    pub(crate) align_pending: Option<&'a Rc<Cell<bool>>>,
    pub(crate) card: Option<PreviewCard<'a>>,
}

impl<'a> PreviewHost<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        formulas: &'a Formulas,
        note_path: &'a Path,
        ed_weak: &'a WeakEntity<Editor>,
        images: Option<&'a ImageContext>,
        footnotes: Option<&'a Arc<FootnoteIndex>>,
    ) -> Self {
        Self {
            doc,
            formulas,
            note_path,
            ed_weak,
            images,
            footnotes,
            in_footnote: None,
            footnote_drawn: None,
            details_folds: None,
            code_open: None,
            code_unwrapped: None,
            prop_unfolded: false,
            prop_more_open: false,
            folds: None,
            viewport_h: 0.0,
            target_path: None,
            target_bounds: None,
            align_pending: None,
            card: None,
        }
    }

    /// The same view for the text of a footnote, `doc`.
    pub(crate) fn in_footnote<'b>(&self, doc: &'b Document, owner: usize) -> PreviewHost<'b>
    where
        'a: 'b,
    {
        PreviewHost {
            viewport_h: self.viewport_h,
            in_footnote: Some(owner),
            footnote_drawn: self.footnote_drawn,
            ..PreviewHost::new(doc, self.formulas, self.note_path, self.ed_weak, self.images, self.footnotes)
        }
    }

    fn peek(&self) -> Option<WeakEntity<NotePeek>> {
        self.card.map(|card| card.peek.clone())
    }
}

impl BlockHost for PreviewHost<'_> {
    fn doc(&self) -> &Document {
        self.doc
    }

    fn formulas(&self) -> &Formulas {
        self.formulas
    }

    fn footnotes(&self) -> Option<&Arc<FootnoteIndex>> {
        self.footnotes
    }

    fn is_read(&self) -> bool {
        true
    }

    fn hide_footnote_defs(&self) -> bool {
        self.in_footnote.is_none()
    }

    fn footnote_owner(&self) -> Option<usize> {
        self.in_footnote
    }

    fn text(&self, path: &TextPath, style: TextStyle, align: TextAlign, image_align: Option<ImageAlign>) -> AnyElement {
        let flat = self.doc.flat(path).unwrap_or_default();
        PreviewFlatElement { align, image_align, ..PreviewFlatElement::new(flat, path.clone(), style, self) }
            .into_any_element()
    }

    fn code_look(
        &self,
        path: &TextPath,
        block: &CodeBlock,
        _id: Option<marklore_core::BlockId>,
        style: &TextStyle,
    ) -> CodeLook {
        CodeLook::for_preview(
            block,
            self.code_open.is_some_and(|s| s.contains(path)),
            !self.code_unwrapped.is_some_and(|s| s.contains(path)),
            f32::from(style.size),
            self.viewport_h,
            style.page_scale,
        )
    }

    fn details_folded(&self, path: &TextPath, default_folded: bool) -> bool {
        self.details_folds
            .and_then(|folds| folds.get(path))
            .copied()
            .unwrap_or(default_folded)
    }

    fn preview_peek(&self) -> Option<WeakEntity<NotePeek>> {
        self.peek()
    }

    fn details<'a>(&self, path: &TextPath, fold: &Fold, style: &'a TextStyle) -> DetailsFrame<'a> {
        let default_folded = fold.folded;
        DetailsFrame {
            key: format!("preview-details:{}:{path:?}", self.note_path.display()),
            style,
            folded: self.details_folds.and_then(|folds| folds.get(path)).copied().unwrap_or(default_folded),
            active: false,
            on_toggle: self.peek().map(|peek| {
                let path = path.clone();
                Rc::new(move |_: &mut Window, cx: &mut App| {
                    peek.update(cx, |p, cx| p.toggle_details(&path, default_folded, cx)).ok();
                }) as FoldToggle
            }),
            marker_hits: None,
            motion: self.folds.map(|owner| (owner, path.clone())),
            on_rows: None,
        }
    }

    fn math_id(&self, path: &TextPath) -> String {
        format!("preview-math:{}:{path:?}", self.note_path.display())
    }

    fn frontmatter(&self, path: &TextPath, source: &str, style: &TextStyle, window: &Window) -> AnyElement {
        let block_ix = path.block;
        let act = |act: fn(&mut NotePeek, usize, &mut gpui::Context<NotePeek>)| {
            self.peek().map(|peek| {
                Rc::new(move |_: &mut Window, cx: &mut App| {
                    peek.update(cx, |p, cx| act(p, block_ix, cx)).ok();
                }) as crate::propcard::PropAction
            })
        };
        let text = |path: TextPath, flat: Flat, style: TextStyle, no_wrap: bool| {
            PreviewFlatElement { no_wrap, ..PreviewFlatElement::new(flat, path, style, self) }.into_any_element()
        };
        crate::propcard::render_frontmatter(source, style, &crate::propcard::PropCardView {
            block_ix,
            has_h1: self.doc.frontmatter_has_leading_h1(block_ix),
            unfolded: self.prop_unfolded,
            more_open: self.prop_more_open,
            on_toggle: act(NotePeek::toggle_prop_unfolded),
            on_more: act(NotePeek::toggle_prop_more),
            text: Some(&text),
            font: crate::shell_style::ui_font_in(window.text_system()),
            hits: crate::propcard::preview_hits(),
            editor: None,
        })
    }

    fn diagram(
        &self,
        path: &TextPath,
        kind: RawKind,
        source: &str,
        ctx: DrawCtx<'_>,
        _window: &mut Window,
    ) -> Result<AnyElement, Option<String>> {
        let target = (self.viewport_h > 0.0)
            .then(|| self.peek().map_or_else(|| PreviewTarget::Editor(self.ed_weak.clone()), PreviewTarget::Peek));
        crate::diagram_view::render_static(kind, source, ctx.style, ctx.max_width, self.viewport_h, path, target)
    }

    fn raw_parts(&self, path: &TextPath, kind: RawKind, style: &TextStyle) -> RawParts<'_> {
        let mut parts = RawParts { images: self.images.map(Cow::Borrowed), ..RawParts::default() };
        if kind == RawKind::Table
            && let Some((rows, cols)) = self.doc.table_cells(path)
        {
            let flats: Vec<Vec<Option<Flat>>> = (0..rows)
                .map(|r| (0..cols).map(|c| self.doc.flat(&TextPath { cell: Some((r, c)), ..path.clone() })).collect())
                .collect();
            let text = PreviewFlatElement::new(Flat::default(), path.clone(), style.clone(), self);
            parts.cells = Some(Box::new(move |row, col, style, align, _| {
                let flat = flats.get(row).and_then(|r| r.get(col)).and_then(|o| o.clone()).unwrap_or_default();
                let path = TextPath { cell: Some((row, col)), ..text.path.clone() };
                PreviewFlatElement { flat, path, style: style.clone(), align, cell: Rc::default(), ..text.clone() }
                    .into_any_element()
            }));
        }
        if kind == RawKind::Code
            && let Some(cb) = self.doc.code_at(path)
        {
            let highlights = crate::codeedit::highlight_code(cb.lang(), &cb.text);
            let (params, flat) = (cb.params, Rc::new(Flat::from_code(&cb.text)));
            let text = PreviewFlatElement {
                code_highlights: Some(Rc::clone(&highlights)),
                ..PreviewFlatElement::new(Flat::clone(&flat), path.clone(), style.clone(), self)
            };
            let peek = self.peek();
            parts.code = Some(Box::new(move |style: &TextStyle| {
                let shown = PreviewFlatElement {
                    style: crate::codeedit::readonly_code_style(style),
                    cell: Rc::default(),
                    ..text.clone()
                };
                crate::rawdraw::codetoolbar::CodeCard {
                    editor: None,
                    peek: peek.clone(),
                    path: text.path.clone(),
                    editable: false,
                    paint_rev: 0,
                    params: params.clone(),
                    flat: Rc::clone(&flat),
                    highlights: Rc::clone(&highlights),
                    style: style.clone(),
                    read_text: Some(Box::new(move |wrap| {
                        PreviewFlatElement { no_wrap: !wrap, ..shown }.into_any_element()
                    })),
                }
                .into_any_element()
            }));
        }
        parts
    }

    fn wrap_node(&self, _block: &Block, path: &TextPath, _style: &TextStyle, el: AnyElement) -> AnyElement {
        if !path.steps.is_empty() && self.target_path == Some(path) {
            return wrap_preview_target(el, self.align_pending, self.target_bounds, self.peek());
        }
        el
    }
}

/// One text of a note drawn to read. In a link's card it takes part in the card's selection.
#[derive(Clone)]
struct PreviewFlatElement {
    flat: Flat,
    path: TextPath,
    style: TextStyle,
    formulas: Formulas,
    note_path: PathBuf,
    ed_weak: WeakEntity<Editor>,
    images: Option<ImageContext>,
    code_highlights: Option<Rc<Vec<crate::textblock::CodeSpan>>>,
    footnotes: Option<Arc<FootnoteIndex>>,
    in_footnote: Option<usize>,
    footnote_drawn: Option<FootnoteDrawn>,
    ref_defs: Arc<marklore_core::refdefs::RefDefs>,
    align: TextAlign,
    /// Explicit image alignment (`<p align="...">`), if any.
    image_align: Option<ImageAlign>,
    no_wrap: bool,
    selection: Option<Rc<RefCell<Option<interact::PreviewSelection>>>>,
    painted_flats: Option<Rc<RefCell<interact::PaintedFlats>>>,
    cell: Rc<RefCell<Option<Rc<BlockLayout>>>>,
}

impl PreviewFlatElement {
    fn new(flat: Flat, path: TextPath, style: TextStyle, host: &PreviewHost<'_>) -> Self {
        Self {
            flat,
            path,
            style,
            formulas: host.formulas.clone(),
            note_path: host.note_path.to_path_buf(),
            ed_weak: host.ed_weak.clone(),
            images: host.images.cloned(),
            code_highlights: None,
            footnotes: host.footnotes.cloned(),
            in_footnote: host.in_footnote,
            footnote_drawn: host.footnote_drawn.cloned(),
            ref_defs: Arc::clone(host.doc.ref_defs_arc()),
            align: TextAlign::Left,
            image_align: None,
            no_wrap: false,
            selection: host.card.map(|card| Rc::clone(card.selection)),
            painted_flats: host.card.map(|card| Rc::clone(card.painted_flats)),
            cell: Rc::default(),
        }
    }

    fn lay_out(&self, width: Pixels, window: &mut Window, cx: &App) -> Rc<BlockLayout> {
        marklore_core::read::with_ref_defs_arc(&self.ref_defs, || {
            crate::textblock::layout_read_only_in(
                &self.flat,
                Some(&self.path),
                self.in_footnote,
                &self.style,
                width,
                &self.formulas,
                self.images.as_ref(),
                self.code_highlights.as_ref(),
                self.footnotes.as_deref().map(|f| (f, true)),
                &[],
                self.align,
                self.image_align,
                window,
                cx,
            )
        })
    }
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
        let el = self.clone();
        let id = window.request_measured_layout(text_element_style(self.no_wrap), move |known, available, window, cx| {
            measure_text(el.no_wrap, known, available, &el.cell, |width| el.lay_out(width, window, cx))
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
        let lay = laid_text(self.no_wrap, bounds.size.width, &self.cell, |width| self.lay_out(width, window, cx));
        if let Some(pf) = &self.painted_flats {
            pf.borrow_mut().laid.push((self.path.clone(), bounds, lay.clone(), window.content_mask().bounds));
        }
        let mut cursors = Vec::new();
        if self.selection.is_some() {
            let hb = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
            cursors.push((CursorStyle::IBeam, hb));
        }
        let store = self.images.as_ref().map(|ctx| &ctx.store);
        let (links, cards) = prepaint_text_links_and_images(&lay, &self.path, bounds, store, window, cx);
        cursors.extend(links.into_iter().map(|hb| (CursorStyle::PointingHand, hb)));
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
            pf.borrow_mut().record((self.path.clone(), bounds, lay.clone(), window.content_mask().bounds));
        }
        if let (Some(num), Some(sink)) = (self.in_footnote, &self.footnote_drawn) {
            sink.borrow_mut().insert(
                (num, self.path.clone()),
                crate::rawdraw::DrawnText::laid(bounds, lay.clone(), self.align),
            );
        }
        #[cfg(all(test, feature = "shot"))]
        crate::blockdraw::painted::record(&self.path, bounds, &self.style, &lay, window);
        lay.paint_backgrounds(bounds.origin, lay.width, TextAlign::Left, window, cx);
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
