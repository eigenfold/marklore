use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    Anchor, AnchoredPositionMode, Bounds, Context, Entity, FocusHandle, MouseButton, Pixels, Point,
    SharedString, Size, Task, WeakEntity, Window, anchored, canvas, deferred, div,
    linear_color_stop, linear_gradient, px, size,
};
#[cfg(test)]
use gpui::point;

use marklore_core::i18n::t;

use super::{
    TabMenuClose, TabMenuConfirm, TabMenuDown, TabMenuEnd, TabMenuEntry, TabMenuHome,
    TabMenuLeft, TabMenuRight, TabMenuState, TabMenuUp, step_color_index, tab_display_name,
    tab_menu_size,
};
use crate::ctxmenu::{EDGE, MenuLead, MenuRow, PAD, ROW_H, menu_separator, place_menu};
use crate::floating::{FloatSpec, Side, mount_fading_in_window, place_floating};
use crate::linkpreview::{
    PreviewRenderCtx, preview_path_label, render_preview_block_with,
    render_preview_footnotes_section,
};
use crate::sections;
use crate::shell::Shell;
use crate::shell_style::{
    elevation, radius, space, tab_preview as css, tabs as tab_css, typography, ui_font,
};
use crate::tabgroups::GroupColor;
use crate::tabs::TabId;
use crate::textblock::Formulas;

fn place_tab_preview(tab_bounds: Bounds<Pixels>, viewport: Size<Pixels>) -> Point<Pixels> {
    place_floating(FloatSpec {
        gap: css::OFFSET_Y,
        keep: Some(Side::Below),
        ..FloatSpec::in_window(tab_bounds, size(px(css::WIDTH), px(0.0)), viewport, Side::Below)
    })
    .origin
}

struct LazyPreviewDoc {
    tab_id: TabId,
    doc: Arc<marklore_core::Document>,
    footnotes: Arc<marklore_core::footnotes::FootnoteIndex>,
    start_block: usize,
}

/// Isolated hover-preview card view so the 120 ms enter fade runs without notifying `Shell`.
pub struct TabPreviewView {
    shell: WeakEntity<Shell>,
    hover: Option<TabId>,
    shown: Rc<Cell<Option<TabId>>>,
    quiet: Option<TabId>,
    hidden_at: Option<Instant>,
    timer: Option<Task<()>>,
    serial: u64,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    has_page: Rc<Cell<bool>>,
    formulas: Formulas,
    images: Option<Entity<crate::images::ImageStore>>,
    active_image_key: Option<String>,
    lazy_doc: Option<LazyPreviewDoc>,
    lazy_loading: Option<TabId>,
    lazy_task: Option<Task<()>>,
}

impl TabPreviewView {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
        has_page: Rc<Cell<bool>>,
        shown: Rc<Cell<Option<TabId>>>,
        cx: &mut gpui::App,
    ) -> Entity<Self> {
        cx.new(|_| Self {
            shell,
            hover: None,
            shown,
            quiet: None,
            hidden_at: None,
            timer: None,
            serial: 0,
            bounds,
            has_page,
            formulas: Formulas::default(),
            images: None,
            active_image_key: None,
            lazy_doc: None,
            lazy_loading: None,
            lazy_task: None,
        })
    }

    pub(crate) fn is_active(&self) -> bool {
        self.hover.is_some() || self.shown.get().is_some()
    }

    fn clear_painted(&self) {
        self.bounds.set(None);
        self.has_page.set(false);
    }

    fn sync_preview_images(&mut self, active_key: Option<String>, cx: &mut Context<Self>) {
        if self.active_image_key == active_key {
            return;
        }
        self.active_image_key = active_key.clone();
        let Some(store) = &self.images else {
            return;
        };
        let mut retained = HashSet::new();
        if let Some(key) = &active_key {
            retained.insert(key.clone());
        }
        store.update(cx, |s, cx| {
            s.sync_preview_owners(active_key.as_deref(), &retained, cx);
        });
    }

    pub(crate) fn hide(&mut self, quiet_on: Option<TabId>, cx: &mut Context<Self>) {
        self.serial = self.serial.wrapping_add(1);
        self.timer = None;
        self.hover = None;
        self.lazy_task = None;
        self.lazy_loading = None;
        self.lazy_doc = None;
        self.sync_preview_images(None, cx);
        if quiet_on.is_some() {
            self.quiet = quiet_on;
        }
        self.clear_painted();
        let was_shown = self.shown.take().is_some();
        if was_shown {
            self.hidden_at = Some(Instant::now());
            cx.notify();
        }
    }

    fn start_lazy_preview(
        &mut self,
        id: TabId,
        path: PathBuf,
        generated: bool,
        draft_text: Option<String>,
        start_block: usize,
        cx: &mut Context<Self>,
    ) {
        if self.lazy_loading == Some(id) || self.lazy_doc.as_ref().is_some_and(|d| d.tab_id == id) {
            return;
        }
        self.lazy_loading = Some(id);
        let serial = self.serial;
        self.lazy_task = Some(cx.spawn(async move |this, cx| {
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    let text = if generated {
                        let title = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_default();
                        format!("# {title}\n")
                    } else if let Some(t) = draft_text {
                        t
                    } else {
                        marklore_core::library::read_text_capped(&path).ok()?
                    };
                    let doc = marklore_core::Document::open(&text);
                    let footnotes = marklore_core::footnotes::FootnoteIndex::build(&doc);
                    Some(LazyPreviewDoc {
                        tab_id: id,
                        doc: Arc::new(doc),
                        footnotes: Arc::new(footnotes),
                        start_block,
                    })
                })
                .await;
            let _ = this.update(cx, |pv, cx| {
                if pv.serial != serial || pv.shown.get() != Some(id) {
                    return;
                }
                pv.lazy_loading = None;
                pv.lazy_doc = parsed;
                cx.notify();
            });
        }));
    }

    pub(crate) fn hover_tab(&mut self, id: TabId, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.hover == Some(id) || self.shown.get() == Some(id) {
                self.hide(None, cx);
            }
            return;
        }
        let blocked = {
            let Some(shell) = self.shell.upgrade() else {
                return;
            };
            let s = shell.read(cx);
            s.index_of_tab(id).is_some_and(|ix| s.tabs[ix].is_start())
                || s.tab_ext.menu.is_some()
                || s.tab_ext.drag.borrow().is_some()
                || s.has_l3_modal(cx)
        };
        if blocked {
            self.hide(None, cx);
            return;
        }
        if self.quiet == Some(id) {
            return;
        }
        self.quiet = None;
        if self.hover == Some(id) && (self.timer.is_some() || self.shown.get() == Some(id)) {
            return;
        }
        self.hide(None, cx);
        self.hover = Some(id);
        let serial = self.serial;
        let following = self
            .hidden_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(css::FOLLOW_WINDOW_MS));
        let delay = Duration::from_millis(if following { css::FOLLOW_MS } else { css::OPEN_MS });
        let shell_weak = self.shell.clone();
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |pv, cx| {
                if pv.serial != serial || pv.hover != Some(id) {
                    return;
                }
                let Some(shell_ent) = shell_weak.upgrade() else {
                    return;
                };
                let lazy_req = {
                    let s = shell_ent.read(cx);
                    let valid = s.tab_ext.menu.is_none()
                        && !s.tab_ext.drag.borrow().as_ref().is_some_and(|d| d.dragged)
                        && !s.has_l3_modal(cx);
                    if !valid {
                        None
                    } else if let Some(ix) = s.index_of_tab(id).filter(|&ix| !s.tabs[ix].is_start()) {
                        let lazy = s.tabs[ix].lazy_state().map(|st| {
                            let draft_text = st
                                .draft
                                .as_ref()
                                .map(|d| d.text.clone())
                                .or_else(|| st.file_draft.as_ref().map(|fd| fd.text.clone()));
                            (s.tabs[ix].path.clone(), st.generated, draft_text, st.block)
                        });
                        Some(lazy)
                    } else {
                        None
                    }
                };
                if let Some(lazy) = lazy_req {
                    pv.shown.set(Some(id));
                    pv.timer = None;
                    if let Some((path, generated, draft_text, start_block)) = lazy {
                        pv.start_lazy_preview(id, path, generated, draft_text, start_block, cx);
                    }
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn leave_strip(&mut self, cx: &mut Context<Self>) {
        self.quiet = None;
        self.hide(None, cx);
    }
}

impl Render for TabPreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown_id) = self.shown.get() else {
            self.sync_preview_images(None, cx);
            self.clear_painted();
            return div().size_0().into_any_element();
        };
        let Some(shell_ent) = self.shell.upgrade() else {
            self.sync_preview_images(None, cx);
            self.clear_painted();
            return div().size_0().into_any_element();
        };
        let lazy_req = {
            let shell = shell_ent.read(cx);
            if shell.tab_ext.menu.is_some()
                || shell.tab_ext.drag.borrow().as_ref().is_some_and(|d| d.dragged)
                || shell.has_l3_modal(cx)
            {
                self.clear_painted();
                return div().size_0().into_any_element();
            }
            let Some(ix) = shell.index_of_tab(shown_id) else {
                self.shown.set(None);
                if self.hover == Some(shown_id) {
                    self.hover = None;
                    self.timer = None;
                }
                self.clear_painted();
                return div().size_0().into_any_element();
            };
            let tab = &shell.tabs[ix];
            if tab.is_start() {
                self.shown.set(None);
                if self.hover == Some(shown_id) {
                    self.hover = None;
                    self.timer = None;
                }
                self.clear_painted();
                return div().size_0().into_any_element();
            }
            (shell.active != Some(ix))
                .then(|| tab.lazy_state())
                .flatten()
                .filter(|_| {
                    self.lazy_loading != Some(shown_id)
                        && self.lazy_doc.as_ref().is_none_or(|d| d.tab_id != shown_id)
                })
                .map(|st| {
                    let draft_text = st
                        .draft
                        .as_ref()
                        .map(|d| d.text.clone())
                        .or_else(|| st.file_draft.as_ref().map(|fd| fd.text.clone()));
                    (tab.path.clone(), st.generated, draft_text, st.block)
                })
        };
        if let Some((path, generated, draft_text, start_block)) = lazy_req {
            self.start_lazy_preview(shown_id, path, generated, draft_text, start_block, cx);
        }
        let doc_has_content = |doc: &marklore_core::Document| {
            doc.blocks.iter().any(|e| match &e.block {
                marklore_core::Block::Paragraph(v)
                | marklore_core::Block::Heading { content: v, .. } => !v.is_empty(),
                _ => true,
            })
        };
        let image_key = {
            let shell = shell_ent.read(cx);
            shell.index_of_tab(shown_id).and_then(|ix| {
                if shell.active == Some(ix) {
                    return None;
                }
                let tab = &shell.tabs[ix];
                if let Some(ed_ent) = tab.editor() {
                    let ed = ed_ent.read(cx);
                    doc_has_content(&ed.doc)
                        .then(|| format!("tab-preview|{}|{}", shown_id.as_u64(), ed.doc_rev()))
                } else if let Some(lazy) = self.lazy_doc.as_ref().filter(|d| d.tab_id == shown_id) {
                    doc_has_content(&lazy.doc)
                        .then(|| format!("tab-preview-lazy|{}|{}", shown_id.as_u64(), self.serial))
                } else {
                    None
                }
            })
        };
        if image_key.is_some() && self.images.is_none() {
            let view_id = cx.entity_id();
            self.images = Some(crate::images::ImageStore::new_for_preview_view(view_id, cx));
        }
        self.sync_preview_images(image_key.clone(), cx);
        let paint_rev = image_key.as_deref().map_or(0, |key| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut h);
            h.finish()
        });
        if let (Some(store), Some(key)) = (&self.images, &image_key) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut h);
            window.scale_factor().to_bits().hash(&mut h);
            store.read(cx).begin_paint_frame(h.finish());
        }
        let shell = shell_ent.read(cx);
        let Some(ix) = shell.index_of_tab(shown_id) else {
            self.clear_painted();
            return div().size_0().into_any_element();
        };
        let tab = &shell.tabs[ix];
        let Some(tab_bounds) = shell.tab_bounds_of(shown_id) else {
            self.clear_painted();
            return div().size_0().into_any_element();
        };
        let is_active = shell.active == Some(ix);

        let p = crate::theme::palette();
        let theme = crate::theme::current();
        let sm = typography::CHROME_SM;
        let xs = typography::CHROME_XS;

        let name = tab_display_name(tab);
        let lib_root = shell.library_root_for(&tab.path);
        let path_label = if tab.untitled {
            t("未保存的笔记").to_string()
        } else {
            preview_path_label(&tab.path, lib_root)
        };

        enum PreviewDoc<'a> {
            Loaded {
                ed: &'a crate::editor::Editor,
                ed_weak: WeakEntity<crate::editor::Editor>,
            },
            Lazy(&'a LazyPreviewDoc),
        }
        let preview_doc = if is_active {
            None
        } else if let Some(ed_ent) = tab.editor() {
            let ed = ed_ent.read(cx);
            doc_has_content(&ed.doc).then(|| PreviewDoc::Loaded {
                ed,
                ed_weak: ed_ent.downgrade(),
            })
        } else if let Some(lazy) = self.lazy_doc.as_ref().filter(|d| d.tab_id == shown_id) {
            doc_has_content(&lazy.doc).then_some(PreviewDoc::Lazy(lazy))
        } else {
            None
        };
        let show_page = preview_doc.is_some();
        self.has_page.set(show_page);

        let mut header = div()
            .w_full()
            .px(px(css::PAD_X))
            .py(px(css::PAD_Y))
            .flex()
            .flex_col()
            .gap(px(css::GAP))
            .when(show_page, |d| d.border_b_1().border_color(p.line))
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(sm.size))
                    .line_height(px(sm.line_height))
                    .font_weight(sm.weight_strong)
                    .text_color(p.ink)
                    .child(name),
            )
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(p.muted)
                    .child(path_label),
            );
        if tab.dirty {
            let over_cap = tab
                .editor_id()
                .is_some_and(|eid| shell.disk.draft_over_cap.contains(&eid));
            let (color, label) = if over_cap {
                (p.danger, t("⚠ 未保存 · 恢复数据过大"))
            } else {
                (p.accent, t("● 未保存"))
            };
            header = header.child(
                div()
                    .text_size(px(xs.size))
                    .line_height(px(xs.line_height))
                    .text_color(color)
                    .child(label),
            );
        }

        let mut card = elevation::apply_depth(
            div()
                .id("tab-preview")
                .w(px(css::WIDTH))
                .rounded(px(radius::MD))
                .bg(p.paper)
                .text_color(p.ink)
                .font(ui_font(cx))
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(header),
            elevation::Elevation::L2,
            theme,
        );

        let mut visible_rows: Option<std::ops::Range<usize>> = None;
        if let Some(pdoc) = preview_doc {
            let (doc, footnotes, start_block, mut p_style, ed_weak): (
                &marklore_core::Document,
                Arc<marklore_core::footnotes::FootnoteIndex>,
                usize,
                crate::textblock::TextStyle,
                WeakEntity<crate::editor::Editor>,
            ) = match pdoc {
                PreviewDoc::Loaded { ed, ed_weak } => (
                    &ed.doc,
                    Arc::clone(&ed.footnotes),
                    ed.list.logical_scroll_top().item_ix,
                    ed.style.clone(),
                    ed_weak,
                ),
                PreviewDoc::Lazy(lazy) => (
                    &lazy.doc,
                    Arc::clone(&lazy.footnotes),
                    lazy.start_block,
                    shell.style.clone(),
                    WeakEntity::new_invalid(),
                ),
            };
            let start_ix = start_block.min(doc.blocks.len().saturating_sub(1));
            let end_ix = (start_ix + css::MAX_BLOCKS).min(doc.blocks.len());
            let blocks_ref: Vec<&marklore_core::Block> =
                doc.blocks.iter().map(|e| &e.block).collect();
            let places = sections::places(&blocks_ref, css::NOTE_PX);
            p_style.size = px(css::NOTE_PX);
            p_style.line_height = 1.6;
            let page_w = px(css::WIDTH - 2.0 * css::PAGE_PAD_X);

            let show_footnotes = !footnotes.is_empty();
            let draw_footnotes = show_footnotes && end_ix == doc.blocks.len();
            visible_rows = Some(start_ix..(end_ix + usize::from(draw_footnotes)));
            let empty_folds = HashMap::new();
            let lib_root_buf = lib_root.map(std::path::Path::to_path_buf);
            let mut page_col = div()
                .w_full()
                .px(px(css::PAGE_PAD_X))
                .py(px(css::PAGE_PAD_Y))
                .flex()
                .flex_col();

            let mut first_visible = true;
            for b_ix in start_ix..end_ix {
                if footnotes.is_def_block(b_ix) {
                    continue;
                }
                let place = places.get(b_ix).copied().unwrap_or_default();
                let inner_w = (page_w - px(place.indent)).max(px(css::NOTE_PX * 8.0));
                let img_ctx = self.images.as_ref().map(|store| {
                    crate::images::ImageContext::for_note(
                        store.clone(),
                        tab.path.clone(),
                        lib_root_buf.clone(),
                        b_ix,
                        css::PAGE_H,
                    )
                });
                let render_ctx = PreviewRenderCtx {
                    doc,
                    formulas: &self.formulas,
                    note_path: &tab.path,
                    ed_weak: &ed_weak,
                    images: img_ctx.as_ref(),
                    footnotes: Some(&footnotes),
                    details_folds: &empty_folds,
                    prop_unfolded: false,
                    prop_more_open: false,
                    interactive: false,
                    viewport_h: 0.0,
                    target_path: None,
                    target_bounds: None,
                    align_pending: None,
                };
                let block_el = render_preview_block_with(
                    &doc.blocks[b_ix].block,
                    &marklore_core::edit::TextPath::top(b_ix),
                    inner_w,
                    &p_style,
                    &render_ctx,
                    window,
                );
                let top_pad = if first_visible { 0.0 } else { place.space_above };
                first_visible = false;
                page_col = page_col.child(
                    div()
                        .w_full()
                        .pt(px(top_pad))
                        .pl(px(place.indent))
                        .child(block_el),
                );
            }
            if draw_footnotes {
                let fn_img_ctx = self.images.as_ref().map(|store| {
                    crate::images::ImageContext::for_note(
                        store.clone(),
                        tab.path.clone(),
                        lib_root_buf.clone(),
                        doc.blocks.len(),
                        css::PAGE_H,
                    )
                });
                let fn_render_ctx = PreviewRenderCtx {
                    doc,
                    formulas: &self.formulas,
                    note_path: &tab.path,
                    ed_weak: &ed_weak,
                    images: fn_img_ctx.as_ref(),
                    footnotes: Some(&footnotes),
                    details_folds: &empty_folds,
                    prop_unfolded: false,
                    prop_more_open: false,
                    interactive: false,
                    viewport_h: 0.0,
                    target_path: None,
                    target_bounds: None,
                    align_pending: None,
                };
                page_col = page_col.child(render_preview_footnotes_section(
                    page_w,
                    &p_style,
                    &fn_render_ctx,
                    window,
                ));
            }

            let fade_bottom = linear_gradient(
                180.0,
                linear_color_stop(p.reading_paper.opacity(0.0), 0.0),
                linear_color_stop(p.reading_paper, 1.0),
            );

            card = card.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(css::PAGE_H))
                    .bg(p.reading_paper)
                    .overflow_hidden()
                    .child(page_col)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(css::FADE_H))
                            .bg(fade_bottom),
                    ),
            );
        }

        let bounds_cell = self.bounds.clone();
        let finish_store = self.images.clone();
        card = card.child(
            canvas(
                |_, _, _| (),
                move |b, _, window, cx| {
                    bounds_cell.set(Some(b));
                    if let Some(store) = &finish_store {
                        let dropped = store
                            .read(cx)
                            .finish_paint_frame(paint_rev, visible_rows.clone());
                        crate::images::defer_drop_images(dropped, cx);
                    }
                    #[cfg(feature = "shot")]
                    crate::chromefont::record(
                        "tab-preview",
                        window.text_style().font_family.as_ref(),
                        false,
                    );
                    #[cfg(not(feature = "shot"))]
                    let _ = window;
                },
            )
            .absolute()
            .inset_0(),
        );

        let origin = place_tab_preview(tab_bounds, window.viewport_size());
        let fade_id = ("tab-preview-enter", shown_id.as_u64());
        mount_fading_in_window(origin, EDGE, elevation::z::FLOAT_CARD, fade_id, crate::motion::TAB_PREVIEW, card, cx)
    }
}

/// Isolated tab/group context menu view so row hover and keyboard navigation
/// notify only the menu without rebuilding `Shell`.
pub struct TabMenuView {
    shell: WeakEntity<Shell>,
    pos: Point<Pixels>,
    items: Rc<Vec<TabMenuEntry>>,
    selected: Option<usize>,
    color_index: usize,
    focus: FocusHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl TabMenuView {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        pos: Point<Pixels>,
        items: Rc<Vec<TabMenuEntry>>,
        select_first: bool,
        focus: FocusHandle,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
        cx: &mut gpui::App,
    ) -> Entity<Self> {
        cx.new(|_| {
            let mut v = Self {
                shell,
                pos,
                items,
                selected: None,
                color_index: 0,
                focus,
                bounds,
            };
            if select_first {
                v.select_edge(false);
            }
            v
        })
    }

    pub(crate) fn state(&self) -> (Option<usize>, usize) {
        (self.selected, self.color_index)
    }

    fn sync_color_index(&mut self) {
        if let Some(TabMenuEntry::ColorRow { current, .. }) =
            self.selected.and_then(|i| self.items.get(i))
        {
            self.color_index = GroupColor::ALL
                .iter()
                .position(|c| c == current)
                .unwrap_or(0);
        }
    }

    fn move_sel(&mut self, dir: i32) {
        self.selected = crate::ctxmenu::step_menu_index(
            &self.items,
            self.selected,
            dir >= 0,
            TabMenuState::is_enabled_entry,
        );
        self.sync_color_index();
    }

    fn select_edge(&mut self, end: bool) {
        self.selected =
            crate::ctxmenu::edge_menu_index(&self.items, end, TabMenuState::is_enabled_entry);
        self.sync_color_index();
    }

    fn step_color(&mut self, delta: isize) {
        if matches!(
            self.selected.and_then(|i| self.items.get(i)),
            Some(TabMenuEntry::ColorRow { .. })
        ) {
            self.color_index = step_color_index(self.color_index, delta);
        }
    }
}

impl Render for TabMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::palette();
        let theme = crate::theme::current();
        let menu_size = tab_menu_size(&self.items);
        let pos = place_menu(self.pos, menu_size, window.viewport_size());
        let bounds_cell = self.bounds.clone();
        let sh_confirm = self.shell.clone();
        let sh_close = self.shell.clone();

        let mut panel = elevation::apply_depth(
            div()
                .id("tab-ctx-menu")
                .occlude()
                .track_focus(&self.focus)
                .key_context("TabContextMenu")
                .on_action(cx.listener(|v, _: &TabMenuUp, _, cx| {
                    v.move_sel(-1);
                    cx.notify();
                }))
                .on_action(cx.listener(|v, _: &TabMenuDown, _, cx| {
                    v.move_sel(1);
                    cx.notify();
                }))
                .on_action(cx.listener(|v, _: &TabMenuLeft, _, cx| {
                    v.step_color(-1);
                    cx.notify();
                }))
                .on_action(cx.listener(|v, _: &TabMenuRight, _, cx| {
                    v.step_color(1);
                    cx.notify();
                }))
                .on_action(cx.listener(|v, _: &TabMenuHome, _, cx| {
                    v.select_edge(false);
                    cx.notify();
                }))
                .on_action(cx.listener(|v, _: &TabMenuEnd, _, cx| {
                    v.select_edge(true);
                    cx.notify();
                }))
                .on_action(cx.listener(move |v, _: &TabMenuConfirm, w, cx| {
                    let Some(sel) = v.selected else {
                        return;
                    };
                    let color_pick = match v.items.get(sel) {
                        Some(TabMenuEntry::ColorRow { group_id, .. }) => Some((
                            group_id.clone(),
                            GroupColor::ALL[v.color_index.min(GroupColor::ALL.len() - 1)],
                        )),
                        _ => None,
                    };
                    if let Some(shell) = sh_confirm.upgrade() {
                        shell.update(cx, |s, cx| {
                            if let Some((group_id, color)) = color_pick {
                                s.set_group_color(&group_id, color, w, cx);
                                s.close_tab_menu(true, w, cx);
                            } else {
                                s.activate_tab_menu_entry(sel, w, cx);
                            }
                        });
                    }
                }))
                .on_action(move |_: &TabMenuClose, w, cx| {
                    if let Some(shell) = sh_close.upgrade() {
                        shell.update(cx, |s, cx| s.close_tab_menu(true, w, cx));
                    }
                })
                .on_key_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .min_w(menu_size.width)
                .py(px(PAD))
                .rounded(px(radius::MD))
                .bg(p.paper)
                .font(ui_font(cx))
                .text_color(p.ink)
                .flex()
                .flex_col(),
            elevation::Elevation::L2,
            theme,
        );

        for (ix, entry) in self.items.iter().enumerate() {
            match entry {
                TabMenuEntry::Separator => {
                    panel = panel.child(menu_separator().mx(px(PAD)));
                }
                TabMenuEntry::ColorRow { group_id, current } => {
                    let row_kb = self.selected == Some(ix) && window.last_input_was_keyboard();
                    let mut row = div()
                        .id("tab-ctx-color-row")
                        .mx(px(PAD))
                        .h(px(ROW_H))
                        .px(px(space::S2))
                        .rounded(px(radius::SM))
                        .when(row_kb, |d| d.bg(p.hover))
                        .flex()
                        .items_center()
                        .gap(px(space::S1));
                    for (c_ix, color) in GroupColor::ALL.into_iter().enumerate() {
                        let gp = p.group(color);
                        let is_cur = *current == color;
                        let is_kb_swatch = row_kb && self.color_index == c_ix;
                        let gid = group_id.clone();
                        let sh_color = self.shell.clone();
                        row = row.child(
                            div()
                                .id(SharedString::from(format!(
                                    "tab-ctx-color-{}",
                                    color.as_str()
                                )))
                                .relative()
                                .size(px(tab_css::GROUP_MENU_SWATCH_SIZE))
                                .rounded(px(radius::SM))
                                .bg(gp.line)
                                .map(|d| {
                                    crate::shell_style::frame_2(
                                        d,
                                        if is_cur { p.accent } else { p.ink.opacity(0.0) },
                                    )
                                })
                                .when(is_kb_swatch, |d| {
                                    d.child(crate::shell_style::focus::ring(
                                        radius::SM,
                                        crate::shell_style::focus::Kind::Button,
                                    ))
                                })
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, w, cx| {
                                    if let Some(shell) = sh_color.upgrade() {
                                        shell.update(cx, |s, cx| {
                                            s.set_group_color(&gid, color, w, cx);
                                            s.close_tab_menu(false, w, cx);
                                        });
                                    }
                                }),
                        );
                    }
                    panel = panel.child(row);
                }
                TabMenuEntry::Item {
                    id,
                    label,
                    dot_color,
                    disabled,
                    ..
                } => {
                    let is_sel = !disabled && self.selected == Some(ix);
                    let show_kb_ring = is_sel && window.last_input_was_keyboard();
                    let view_hover = cx.weak_entity();
                    let sh_click = self.shell.clone();
                    let mut row = MenuRow::new(id.clone(), label.clone())
                        .selected(is_sel, show_kb_ring)
                        .disabled(*disabled)
                        .on_hover(move |_, cx| {
                            let _ = view_hover.update(cx, |v, cx| {
                                if v.selected != Some(ix) {
                                    v.selected = Some(ix);
                                    cx.notify();
                                }
                            });
                        });
                    if let Some(c) = dot_color {
                        row = row.leading(MenuLead::Swatch(p.group(*c).line));
                    }
                    panel = panel.child(
                        row.render()
                            .when(*disabled, |d| d.text_color(p.muted))
                            .when(!*disabled, |d| {
                                d.on_click(move |_, w, cx| {
                                    if let Some(shell) = sh_click.upgrade() {
                                        shell.update(cx, |s, cx| s.activate_tab_menu_entry(ix, w, cx));
                                    }
                                })
                            }),
                    );
                }
            }
        }

        panel = panel.child(
            canvas(
                |_, _, _| (),
                move |b, _, window, _| {
                    bounds_cell.set(Some(b));
                    #[cfg(feature = "shot")]
                    crate::chromefont::record(
                        "tab-menu",
                        window.text_style().font_family.as_ref(),
                        false,
                    );
                    #[cfg(not(feature = "shot"))]
                    let _ = window;
                },
            )
            .absolute()
            .inset_0(),
        );

        deferred(
            anchored()
                .position_mode(AnchoredPositionMode::Window)
                .position(pos)
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(px(EDGE))
                .child(panel),
        )
        .with_priority(elevation::z::FLOAT_MENU)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "shot")]
    use crate::ctxmenu::SEP_H;

    #[test]
    fn characterize_tab_preview_placement_and_timings() {
        use gpui::size;

        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(700.0));

        assert_eq!(css::OPEN_MS, 450);
        assert_eq!(css::FOLLOW_MS, 40);
        assert_eq!(css::FOLLOW_WINDOW_MS, 400);
        assert_eq!(crate::motion::TAB_PREVIEW, Duration::from_millis(120));

        // Room below: aligned with tab left edge, 4 px below tab bottom (36 + 4 = 40).
        assert_eq!(place_tab_preview(b(120.0, 4.0, 160.0, 32.0), vp), point(px(120.0), px(40.0)));

        // No room below (short 1000x160 window): keeps below-tab origin and relies on window snap.
        assert_eq!(
            place_tab_preview(b(120.0, 4.0, 160.0, 32.0), size(px(1000.0), px(160.0))),
            point(px(120.0), px(40.0))
        );

        // Near left edge (< 8 px) and near right edge (820 > 1000 - 340 - 8 = 652).
        assert_eq!(place_tab_preview(b(2.0, 4.0, 160.0, 32.0), vp), point(px(8.0), px(40.0)));
        assert_eq!(place_tab_preview(b(820.0, 4.0, 160.0, 32.0), vp), point(px(652.0), px(40.0)));

        // Narrow window (< WIDTH + 16): clamps left edge at 8 px.
        assert_eq!(
            place_tab_preview(b(120.0, 4.0, 160.0, 32.0), size(px(300.0), px(500.0))),
            point(px(8.0), px(40.0))
        );
    }

    #[cfg(feature = "shot")]
    struct Host(Entity<TabMenuView>);

    #[cfg(feature = "shot")]
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tab_menu_paints_steps_and_hovers_rows() {
        use crate::tabbar_ext::TabMenuAction;

        let mut cx = gpui::TestAppContext::single();
        cx.update(crate::tabbar_ext::bind_keys);
        let bounds = Rc::new(Cell::new(None));
        let items = Rc::new(vec![
            TabMenuEntry::Item {
                id: "tab-ctx-a".into(),
                label: "Copy".into(),
                dot_color: Some(GroupColor::Green),
                action: TabMenuAction::CopyPath,
                disabled: false,
            },
            TabMenuEntry::Separator,
            TabMenuEntry::ColorRow {
                group_id: "g1".into(),
                current: GroupColor::Blue,
            },
            TabMenuEntry::Item {
                id: "tab-ctx-off".into(),
                label: "Disabled".into(),
                dot_color: None,
                action: TabMenuAction::CloseOthers,
                disabled: true,
            },
            TabMenuEntry::Item {
                id: "tab-ctx-b".into(),
                label: "Close".into(),
                dot_color: None,
                action: TabMenuAction::CloseTab,
                disabled: false,
            },
        ]);
        let expected_sz = tab_menu_size(&items);
        let bounds_for_view = bounds.clone();
        let (host, vcx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let view = TabMenuView::new(
                WeakEntity::new_invalid(),
                point(px(80.0), px(90.0)),
                items,
                true,
                focus,
                bounds_for_view,
                cx,
            );
            Host(view)
        });
        vcx.run_until_parked();

        let painted = bounds.get().expect("tab menu painted");
        assert_eq!(painted.origin, point(px(80.0), px(90.0)));
        assert_eq!(painted.size.width, expected_sz.width);

        let view = vcx.update(|_, cx| host.read(cx).0.clone());
        assert_eq!(vcx.update(|_, cx| view.read(cx).state()), (Some(0), 0));

        vcx.simulate_keystrokes("down");
        // Skips separator (1), lands on ColorRow (2) with Blue = index 1.
        assert_eq!(vcx.update(|_, cx| view.read(cx).state()), (Some(2), 1));
        vcx.simulate_keystrokes("right");
        assert_eq!(vcx.update(|_, cx| view.read(cx).state()), (Some(2), 2));
        vcx.simulate_keystrokes("down");
        // Skips disabled (3), lands on Close (4).
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(4));
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(0));
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(4));

        // Hover row 0 selects it; hovering disabled row 3 does not select row 3.
        let row0 = point(painted.center().x, painted.top() + px(PAD + ROW_H * 0.5));
        vcx.simulate_mouse_move(row0, None, gpui::Modifiers::default());
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(0));
        let row3 = point(
            painted.center().x,
            painted.top() + px(PAD + ROW_H + SEP_H + ROW_H + ROW_H * 0.5),
        );
        vcx.simulate_mouse_move(row3, None, gpui::Modifiers::default());
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(0));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tab_menu_expands_past_min_width_for_long_group_items() {
        use crate::tabbar_ext::build_tab_menu_entries_for;
        use crate::tabgroups::TabGroup;

        let mut cx = gpui::TestAppContext::single();
        cx.update(crate::tabbar_ext::bind_keys);
        let groups = vec![
            TabGroup {
                id: "g1".into(),
                name: "2026 Autumn Semester - Lecture Notes".into(),
                color: GroupColor::Green,
                collapsed: false,
            },
            TabGroup {
                id: "g2".into(),
                name: "2026 Autumn Semester - Problem Sets".into(),
                color: GroupColor::Blue,
                collapsed: false,
            },
        ];
        let items = Rc::new(build_tab_menu_entries_for(
            false,
            false,
            true,
            std::path::Path::new(""),
            None,
            0,
            2,
            &groups,
        ));
        let expected_sz = tab_menu_size(&items);
        let bounds = Rc::new(Cell::new(None));
        let bounds_for_view = bounds.clone();
        let (host, vcx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let view = TabMenuView::new(
                WeakEntity::new_invalid(),
                point(px(80.0), px(90.0)),
                items,
                true,
                focus,
                bounds_for_view,
                cx,
            );
            Host(view)
        });
        vcx.run_until_parked();

        let painted = bounds.get().expect("tab menu painted");
        assert_eq!(painted.origin, point(px(80.0), px(90.0)));
        assert!(
            painted.size.width > expected_sz.width,
            "expected expanded tab menu width > {:?}, got {:?}",
            expected_sz.width,
            painted.size.width
        );

        // Short sibling rows (4 = NewGroup, 8 = CloseTab) stretch across the wider panel.
        let view = vcx.update(|_, cx| host.read(cx).0.clone());
        let right_x = painted.right() - px(PAD + space::S2);
        assert!(right_x > painted.left() + expected_sz.width);
        let close_row = point(
            right_x,
            painted.top() + px(PAD + 6.0 * ROW_H + 2.0 * SEP_H + ROW_H * 0.5),
        );
        vcx.simulate_mouse_move(close_row, None, gpui::Modifiers::default());
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(8));

        let new_group_row = point(
            right_x,
            painted.top() + px(PAD + 3.0 * ROW_H + SEP_H + ROW_H * 0.5),
        );
        vcx.simulate_mouse_move(new_group_row, None, gpui::Modifiers::default());
        assert_eq!(vcx.update(|_, cx| view.read(cx).state().0), Some(4));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn tab_menu_item_activates_on_release_and_cancels_on_drag_off() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(crate::tabbar_ext::bind_keys);
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-tab-menu-release-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                100,
                settings_path,
                window,
                cx,
            )
        });
        let tab_id = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                let id = s.tabs[0].id;
                s.open_tab_menu(id, point(px(100.0), px(80.0)), w, cx);
                id
            })
        });
        vcx.run_until_parked();

        let painted = vcx.update(|_, cx| {
            shell
                .read(cx)
                .tab_ext
                .menu
                .as_ref()
                .expect("tab menu open")
                .bounds
                .get()
                .expect("tab menu painted")
        });
        let close_row = point(
            painted.center().x,
            painted.top() + px(PAD + 4.0 * ROW_H + 2.0 * SEP_H + ROW_H * 0.5),
        );
        let disabled_row = point(
            painted.center().x,
            painted.top() + px(PAD + 5.0 * ROW_H + 2.0 * SEP_H + ROW_H * 0.5),
        );

        // Pressing on enabled CloseTab row (6) and releasing off the row cancels activation.
        vcx.simulate_mouse_down(close_row, MouseButton::Left, gpui::Modifiers::default());
        assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.menu.is_some()));
        vcx.simulate_mouse_move(disabled_row, MouseButton::Left, gpui::Modifiers::default());
        vcx.simulate_mouse_up(disabled_row, MouseButton::Left, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.menu.is_some()));
        assert!(vcx.update(|_, cx| shell.read(cx).index_of_tab(tab_id).is_some()));

        // Clicking (press + release on CloseTab row) activates CloseTab and closes the menu.
        vcx.simulate_click(close_row, gpui::Modifiers::default());
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.menu.is_none()));
        assert!(vcx.update(|_, cx| shell.read(cx).index_of_tab(tab_id).is_none()));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_tab_preview_window_snap_focus_and_delays() {
        use gpui::size;

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let font = gpui::font("sans");
        let style = crate::textblock::TextStyle {
            font: font.clone(),
            mono: font,
            size: px(16.0),
            color: gpui::Hsla::default(),
            muted: gpui::Hsla::default(),
            link: gpui::Hsla::default(),
            code_bg: gpui::Hsla::default(),
            caret: gpui::Hsla::default(),
            selection: gpui::Hsla::default(),
            line_height: 1.7,
            cjk: "".into(),
            dpr: 1.0,
        };
        let settings_path = std::env::temp_dir().join(format!(
            "marklore-tab-preview-test-{}.cfg",
            std::process::id()
        ));
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            crate::shell::Shell::new(
                None,
                Default::default(),
                style,
                "test",
                100,
                settings_path,
                window,
                cx,
            )
        });
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        let (tab0_id, tab1_id, active_focus) = vcx.update(|w, cx| {
            shell.update(cx, |s, cx| {
                s.new_note(w, cx);
                if let Some(ed0) = s.tabs[0].editor().cloned() {
                    ed0.update(cx, |e, cx| {
                        e.apply_document_text("# First\n\nPreview body line.\n".into(), true, cx);
                    });
                }
                s.new_note(w, cx);
                s.new_note(w, cx);
                let fh = s.tabs[2].editor().unwrap().read(cx).focus.clone();
                w.focus(&fh, cx);
                (s.tabs[0].id, s.tabs[1].id, fh)
            })
        });
        vcx.run_until_parked();

        // Hover inactive tab 0: stays closed at 400 ms (< 450 ms OPEN_MS), opens at 460 ms, leaves focus in place.
        vcx.update(|_, cx| {
            let pv = shell.read(cx).tab_ext.preview_view.clone();
            pv.update(cx, |v, cx| v.hover_tab(tab0_id, true, cx));
        });
        vcx.executor().advance_clock(Duration::from_millis(400));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| shell.read(cx).tab_ext.preview_shown.get()), None);

        vcx.executor().advance_clock(Duration::from_millis(60));
        vcx.run_until_parked();
        let (tab0_b, painted) = vcx.update(|w, cx| {
            assert!(active_focus.is_focused(w));
            let s = shell.read(cx);
            assert_eq!(s.tab_ext.preview_shown.get(), Some(tab0_id));
            assert!(s.tab_ext.preview_has_page.get());
            (
                s.tab_bounds_of(tab0_id).expect("tab0 bounds"),
                s.tab_ext.preview_bounds.get().expect("preview painted"),
            )
        });
        let expected_origin = place_tab_preview(tab0_b, size(px(1000.0), px(700.0)));
        let round_px = |v: Pixels| px(f32::from(v).round());
        assert_eq!(
            painted.origin,
            point(round_px(expected_origin.x), round_px(expected_origin.y))
        );
        assert_eq!(painted.size.width, px(css::WIDTH));

        // Short window where the preview card overflows bottom: GPUI window snap pulls it inside EDGE.
        let tight_h = f32::from(painted.size.height) + EDGE * 2.0 + 4.0;
        vcx.simulate_resize(size(px(1000.0), px(tight_h)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let snapped = vcx.update(|_, cx| {
            shell.read(cx).tab_ext.preview_bounds.get().expect("snapped preview painted")
        });
        assert!(snapped.origin.y < painted.origin.y);
        assert!(f32::from(snapped.bottom()) <= tight_h - EDGE + 0.5);

        // Leaving tab 0 and hovering tab 1 immediately uses FOLLOW_MS (40 ms) instead of OPEN_MS (450 ms).
        vcx.simulate_resize(size(px(1000.0), px(700.0)));
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let pv = shell.read(cx).tab_ext.preview_view.clone();
            pv.update(cx, |v, cx| {
                v.hover_tab(tab0_id, false, cx);
                v.hover_tab(tab1_id, true, cx);
            });
        });
        vcx.executor().advance_clock(Duration::from_millis(50));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|w, cx| {
            assert!(active_focus.is_focused(w));
            shell.read(cx).tab_ext.preview_shown.get()
        }), Some(tab1_id));
    }
}
