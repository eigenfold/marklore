//! Read-only floating link preview card (`src/link-preview.js`,
//! `src/link-preview.css`), honoring `link_preview` setting (`hover` / `ctrl` /
//! `off`), selection quiet period, 240ms leave grace, 8-note parse cache,
//! independent zoom (50%–200%), `#anchor` / `#L<n>C<c>` alignment, and
//! gate-native block rendering.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, KeyBinding, ListAlignment, ListOffset,
    ListState, MouseMoveEvent, Pixels, Point, Size, Task, WeakEntity,
    Window, actions, div, point, px, size,
};
use marklore_core::backlinks::{is_markdown_path, note_stem, parse_line_col_anchor};
use marklore_core::edit::TextPath;
use marklore_core::footnotes::FootnoteIndex;
use marklore_core::{Block, Document};

use crate::dialog::{DialogFocus, ModalDialog};
use crate::editor::{Editor, OpenDisposition};
use crate::floating::{Align, FloatSpec, Side, place_floating};
use crate::links::{HoveredLink, ResolvedLink, resolve_link, split_link};
use crate::sections::{self, Place};
use crate::settings::LinkPreviewMode;
use crate::shell_style::{elevation, layout, motion, space};
use crate::textblock::{Formulas, TextStyle};
use crate::textblock::linkhover::{HoverKey, LinkHover};
use crate::tooltip::{CTRL_DELAY, DEFAULT_DELAY, REST_SLOP};

#[path = "preview_prep.rs"]
mod prep;
#[path = "preview_interact.rs"]
mod interact;
#[path = "preview_render.rs"]
mod render;
#[path = "linkpreview/card_render.rs"]
mod card_render;
#[path = "linkpreview/float_win.rs"]
pub(crate) mod float_win;
#[path = "linkpreview/float_ctl.rs"]
mod float_ctl;
#[path = "linkpreview/list_peek.rs"]
mod list_peek;
#[path = "linkpreview/arrival.rs"]
mod arrival;

use self::prep::{
    DiskPrepResult, PREVIEW_HINT_COL_W, PreparedPreview, PreviewBundle, initial_target_offset,
    prepare_disk_preview_fast, prepare_live_preview_payload, preview_height_hints, preview_name,
    read_file_stamp, try_cached_disk_preview,
};
pub(crate) use self::list_peek::{ContentsRow, ContentsSurface, ListPeek, contents_events, list_peek_hover_blocked, page_allows_peek, resting_pointer, wait_to_peek};
pub(crate) use self::prep::{LivePreviewDoc, PeekHitHighlight, footnotes_now, preview_path_label};
#[cfg(feature = "shot")]
pub(crate) use self::prep::PreviewTiming;
#[allow(unused_imports)]
pub(crate) use self::render::{
    PreviewRenderCtx, render_editor_footnotes_section, render_preview_block,
    render_preview_block_with, render_preview_footnotes_section,
    render_preview_footnotes_section_standalone,
};

const SELECTION_QUIET: Duration = Duration::from_millis(motion::LINK_PREVIEW_SELECTION_QUIET_MS);
const SELECTION_NEAR: f32 = 40.0;
const LEAVE_GRACE: Duration = Duration::from_millis(motion::LINK_PREVIEW_LEAVE_GRACE_MS);
const FOCUS_DELAY: Duration = Duration::from_millis(motion::LINK_PREVIEW_FOCUS_DELAY_MS);
const CACHE_CAP: usize = 3;
const ASYNC_LIVE_PREVIEW_BLOCKS: usize = 400;
const DISK_UPGRADE_BLOCKS_GUARD: usize = 0;

actions!(
    link_preview,
    [
        PreviewClose,
        PreviewScrollUp,
        PreviewScrollDown,
        PreviewPageUp,
        PreviewPageDown,
        PreviewScrollHome,
        PreviewScrollEnd,
        PreviewCopy,
        PreviewSelectAll,
        PreviewTogglePin,
        PreviewOpenNote,
        PreviewOpenNewTab,
        PreviewBack,
        PreviewForward,
        PreviewInsertLink,
        PreviewZoomIn,
        PreviewZoomOut,
        PreviewZoomReset,
        PreviewResetWindow,
        PreviewMoveLeft,
        PreviewMoveRight,
        PreviewMoveUp,
        PreviewMoveDown
    ]
);

#[derive(Clone, Copy)]
enum PreviewScrollDir {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

pub(crate) fn bind_keys(cx: &mut App) {
    let c = Some("LinkPreview");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("escape", PreviewClose, c),
        KeyBinding::new("up", PreviewScrollUp, c),
        KeyBinding::new("down", PreviewScrollDown, c),
        KeyBinding::new("pageup", PreviewPageUp, c),
        KeyBinding::new("shift-space", PreviewPageUp, c),
        KeyBinding::new("pagedown", PreviewPageDown, c),
        KeyBinding::new("space", PreviewPageDown, c),
        KeyBinding::new("home", PreviewScrollHome, c),
        KeyBinding::new("end", PreviewScrollEnd, c),
        KeyBinding::new("ctrl-c", PreviewCopy, c),
        KeyBinding::new("ctrl-insert", PreviewCopy, c),
        KeyBinding::new("ctrl-a", PreviewSelectAll, c),
        KeyBinding::new("alt-p", PreviewTogglePin, c),
        KeyBinding::new("enter", PreviewOpenNote, c),
        KeyBinding::new("ctrl-enter", PreviewOpenNewTab, c),
        KeyBinding::new("alt-left", PreviewBack, c),
        KeyBinding::new("alt-right", PreviewForward, c),
        KeyBinding::new("ctrl-shift-l", PreviewInsertLink, c),
        KeyBinding::new("ctrl-=", PreviewZoomIn, c),
        KeyBinding::new("ctrl-+", PreviewZoomIn, c),
        KeyBinding::new("ctrl--", PreviewZoomOut, c),
        KeyBinding::new("ctrl-0", PreviewZoomReset, c),
        KeyBinding::new("alt-0", PreviewResetWindow, c),
        KeyBinding::new("ctrl-alt-left", PreviewMoveLeft, c),
        KeyBinding::new("ctrl-alt-right", PreviewMoveRight, c),
        KeyBinding::new("ctrl-alt-up", PreviewMoveUp, c),
        KeyBinding::new("ctrl-alt-down", PreviewMoveDown, c),
    ]);
}

pub fn is_preview_eligible(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (target, _) = split_link(trimmed);
    if target.is_empty() && trimmed.starts_with('#') {
        return true;
    }
    let low = target.to_ascii_lowercase();
    if low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("mailto:")
        || low.starts_with("tel:")
        || low.starts_with("data:")
        || low.starts_with("javascript:")
        || low.starts_with("//")
    {
        return false;
    }
    is_markdown_path(&target)
}

pub struct PreviewLoaded {
    pub(crate) bundle_key: String,
    pub note_path: PathBuf,
    pub doc: Arc<Document>,
    pub places: Arc<Vec<Place>>,
    pub footnotes: Arc<FootnoteIndex>,
    pub sections: Arc<crate::sectionfold::Sections>,
    pub folded_sections: HashSet<String>,
    pub details_folds: HashMap<TextPath, bool>,
    pub prop_unfolded: bool,
    pub prop_more_open: bool,
    pub target_block: Option<usize>,
    pub(crate) target_path: Option<TextPath>,
    pub(crate) hit_highlight: Option<Arc<PeekHitHighlight>>,
    /// The hit the card is opened for, which decides where it stands.
    hit: Option<self::prep::PeekHit>,
    hits: self::prep::Hits,
    marked: RefCell<Option<arrival::Marked>>,
    pub(crate) target_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    align_pending: Rc<Cell<bool>>,
    last_visible: Option<usize>,
    pub list: ListState,
    pub user_scrolled: Cell<bool>,
    pub is_footnote_preview: bool,
    selection: Rc<RefCell<Option<interact::PreviewSelection>>>,
    /// Where the pointer was last seen in this drag.
    drag_pos: Cell<Point<Pixels>>,
    /// Frames `card_render::follow_drag` still runs for: set anew by each move,
    /// wheel turn and step of a glide, 0 once the button is up.
    drag_frames: Cell<u8>,
    /// Where the list was, and its generation, for `painted_flats` as it is.
    flats_top: Cell<(ListOffset, u64)>,
    pub(crate) painted_flats: Rc<RefCell<interact::PaintedFlats>>,
    pending_link_click: Rc<RefCell<Option<(String, Point<Pixels>)>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeekLocation {
    Top,
    Anchor(String),
    LineCol {
        line: usize,
        col: usize,
        terms: Vec<String>,
        link_text: Option<String>,
        fallback_heading: Option<String>,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PeekPlacement {
    InlineRect(Bounds<Pixels>),
    BesidePane {
        row_bounds: Bounds<Pixels>,
        pane_bounds: Bounds<Pixels>,
        prefer_right: bool,
    },
    BesidePopup {
        row_bounds: Bounds<Pixels>,
        popup_bounds: Bounds<Pixels>,
        avoid_bounds: Option<Bounds<Pixels>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekTrigger {
    ProseHover,
    ProseFocus,
    ListCtrlHover,
    Explicit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PeekSourceKind {
    ProseLink { href: String },
    TreeRow { path: PathBuf },
    SearchResult { row: usize },
    BacklinkEntry { block_ix: usize, entry_ix: usize },
    /// Row `key` of the contents list `list`: an index page or the start page.
    ContentsRow { list: gpui::EntityId, key: String },
}

/// A list row whose preview card is open: it keeps its hover background while
/// the pointer is on the card. A row of the tree is known by its path
/// ([`NotePeek::tree_row`]), one of a contents list by its key
/// ([`NotePeek::contents_row`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeekListRow {
    Search(usize),
    Backlink(usize, usize),
}

pub(crate) fn peek_list_row(visible: bool, source: Option<&PeekSourceKind>) -> Option<PeekListRow> {
    match source.filter(|_| visible)? {
        PeekSourceKind::ProseLink { .. } | PeekSourceKind::TreeRow { .. } | PeekSourceKind::ContentsRow { .. } => None,
        PeekSourceKind::SearchResult { row } => Some(PeekListRow::Search(*row)),
        PeekSourceKind::BacklinkEntry { block_ix, entry_ix } => Some(PeekListRow::Backlink(*block_ix, *entry_ix)),
    }
}

/// Whether a list row shows its hover background: under the pointer, or
/// the source of the open card.
pub(crate) fn row_lit(hovered: bool, open: Option<PeekListRow>, row: PeekListRow) -> bool {
    hovered || open == Some(row)
}

pub(crate) struct PeekStepControl {
    pub index: usize,
    pub total: usize,
    pub on_step: Rc<dyn Fn(isize, &mut Window, &mut App)>,
}

pub(crate) struct PeekRequest {
    pub path: PathBuf,
    pub library_root: Option<PathBuf>,
    pub location: PeekLocation,
    pub placement: PeekPlacement,
    pub trigger: PeekTrigger,
    pub source: PeekSourceKind,
    pub return_focus: Option<FocusHandle>,
    pub step: Option<PeekStepControl>,
    pub on_open: Option<Rc<dyn Fn(PathBuf, OpenDisposition, &mut Window, &mut App)>>,
    pub above_modal: bool,
    pub live_doc: Option<Option<LivePreviewDoc>>,
}

#[derive(Clone)]
pub(crate) struct NotePeekHost {
    pub on_open_tab_doc: Rc<dyn Fn(&Path, bool, &App) -> Option<LivePreviewDoc>>,
    pub on_open_note: Rc<dyn Fn(PathBuf, Option<String>, OpenDisposition, &mut Window, &mut App)>,
    pub on_open_link: Rc<dyn Fn(PathBuf, String, OpenDisposition, &mut Window, &mut App)>,
    pub on_open_diagram: Rc<dyn Fn(Rc<crate::diagram_view::Compiled>, &mut Window, &mut App)>,
    pub on_toast: Rc<dyn Fn(String, &mut App)>,
    pub active_note_info: Rc<dyn Fn(&App) -> (Option<PathBuf>, bool, bool)>,
    pub on_insert_link: Rc<dyn Fn(String, String, &mut Window, &mut App) -> bool>,
    pub snap_guides: Rc<dyn Fn(f32, &App) -> float_win::SnapGuides>,
    pub settings_path: PathBuf,
}

pub(super) fn place_peek_spec(mut spec: FloatSpec<'_>) -> (f32, f32, f32, f32) {
    spec.inset = layout::PEEK_WIN_MARGIN;
    let (w, h, vh) = (f32::from(spec.size.width), f32::from(spec.size.height), f32::from(spec.viewport.size.height));
    let origin = place_floating(spec).origin;
    let top = f32::from(origin.y).min((vh - h - spec.inset).max(spec.inset));
    (f32::from(origin.x), top, w, h)
}

fn place_beside_pane(
    row_bounds: Bounds<Pixels>,
    pane_bounds: Bounds<Pixels>,
    prefer_right: bool,
    viewport: Size<Pixels>,
) -> (f32, f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let margin = layout::PEEK_WIN_MARGIN;
    let avail_right = vw - (f32::from(pane_bounds.right()) + space::S2) - margin;
    let avail_left = (f32::from(pane_bounds.left()) - space::S2) - margin;
    if vw <= layout::SIDEBAR_BREAK_OVERLAY || (avail_right < 320.0 && avail_left < 320.0) {
        return place_peek_card(PeekPlacement::InlineRect(row_bounds), viewport);
    }
    let use_right = if prefer_right {
        avail_right >= 320.0 || avail_right >= avail_left
    } else {
        !(avail_left >= 320.0 || avail_left >= avail_right)
    };
    let avail_side = if use_right { avail_right } else { avail_left };
    let card_w = 560.0f32.min(avail_side.max(320.0)).min((vw - margin * 2.0).max(240.0));
    let card_h = 440.0f32.min((vh - margin * 2.0).max(140.0));
    let edge_x = if use_right { pane_bounds.right() + px(space::S2) } else { pane_bounds.left() - px(space::S2) };
    let anchor = Bounds::new(point(edge_x, row_bounds.top()), Size::default());
    place_peek_spec(FloatSpec {
        gap: 0.0,
        align: if use_right { Align::Start } else { Align::End },
        keep: Some(Side::Below),
        ..FloatSpec::in_window(anchor, size(px(card_w), px(card_h)), viewport, Side::Below)
    })
}

fn place_peek_card(placement: PeekPlacement, viewport: Size<Pixels>) -> (f32, f32, f32, f32) {
    match placement {
        PeekPlacement::InlineRect(r) => {
            let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
            let margin = layout::PEEK_WIN_MARGIN;
            let card_w = 560.0f32.min((vw - margin * 2.0).max(240.0));
            let max_h = 440.0f32.min((vh - margin * 2.0).max(140.0));
            let below = vh - f32::from(r.bottom()) - (margin + space::S2);
            let above = f32::from(r.top()) - (margin + space::S2);
            let side = if below >= 240.0f32.min(max_h) || below >= above { Side::Below } else { Side::Above };
            let card_h = max_h.min(140.0f32.max(if side == Side::Below { below } else { above }));
            place_peek_spec(FloatSpec { keep: Some(side), ..FloatSpec::in_window(r, size(px(card_w), px(card_h)), viewport, side) })
        }
        PeekPlacement::BesidePane { row_bounds, pane_bounds, prefer_right } => {
            place_beside_pane(row_bounds, pane_bounds, prefer_right, viewport)
        }
        PeekPlacement::BesidePopup { row_bounds, popup_bounds, avoid_bounds } => {
            list_peek::place_beside_popup(row_bounds, popup_bounds, avoid_bounds, viewport)
        }
    }
}

#[derive(Default)]
pub(crate) struct ProseLinkPeek {
    pub hovered: Option<HoveredLink>,
    dismissed_key: Option<(TextPath, std::ops::Range<usize>)>,
    rest_from: Option<Point<Pixels>>,
    pending: Option<Task<()>>,
    prefetch_task: Option<Task<()>>,
    selected_at: Option<Instant>,
    had_range_sel: bool,
    pub(crate) opened_by_focus: bool,
    focused_link: Option<interact::NoteLink>,
    hover_gen: u64,
    /// The hovered link's tint and underline, and the open card's source.
    pub(crate) mark: Rc<RefCell<LinkHover>>,
    peek_sub: Option<gpui::Subscription>,
    /// The backlinks entry whose card is open, for its row to stay lit.
    backlink_src: Option<(usize, usize)>,
    /// The same for a row of the index page.
    contents_src: Option<String>,
}

impl ProseLinkPeek {
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn has_focused_link(&self) -> bool {
        self.focused_link.is_some()
    }

    /// Whether backlinks entry `entry_ix` of block `block_ix` has its card open.
    pub(crate) fn is_backlink_source(&self, block_ix: usize, entry_ix: usize) -> bool {
        self.backlink_src == Some((block_ix, entry_ix))
    }

    /// Whether row `key` of the index page has its card open.
    pub(crate) fn is_contents_source(&self, key: &str) -> bool {
        self.contents_src.as_deref() == Some(key)
    }

    pub(crate) fn focused_link_range(&self, path: &TextPath) -> Option<std::ops::Range<usize>> {
        self.focused_link.as_ref().filter(|l| l.path == *path).map(|l| l.range.clone())
    }

    #[cfg(feature = "shot")]
    pub(crate) fn focused_link_dest(&self) -> Option<&str> {
        self.focused_link.as_ref().map(|l| l.dest.as_str())
    }
}

pub(super) struct NotePeekCardView {
    peek: WeakEntity<NotePeek>,
}

impl gpui::Render for NotePeekCardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(peek) = self.peek.upgrade() else {
            return div().into_any_element();
        };
        render_peek_card_body(&peek, window, cx).unwrap_or_else(|| div().into_any_element())
    }
}

pub struct NotePeek {
    card_view: Entity<NotePeekCardView>,
    arrival_view: Entity<arrival::ArrivalView>,
    visible: bool,
    loading: bool,
    pinned: bool,
    above_modal: bool,
    trigger: PeekTrigger,
    source: Option<PeekSourceKind>,
    /// The editor whose body link opened the card (`ProseLink` source).
    prose_owner: Option<gpui::EntityId>,
    return_focus: Option<FocusHandle>,
    step: Option<PeekStepControl>,
    on_open: Option<Rc<dyn Fn(PathBuf, OpenDisposition, &mut Window, &mut App)>>,
    host: NotePeekHost,
    generation: u64,
    /// Counts the times the card closed: each opening fades in afresh.
    pub(super) shown_seq: u64,
    /// How the mark of the place the card was opened for comes in.
    arrival: Rc<arrival::Arrival>,
    load_task: Option<Task<()>>,
    upgrade_task: Option<Task<()>>,
    leave_timer: Option<Task<()>>,
    retarget_timer: Option<Task<()>>,
    contents: list_peek::ContentsPeek,
    /// The link opening the card still has to follow, after the note it is read from.
    href: Option<(PathBuf, String)>,
    title: String,
    path_label: String,
    status: String,
    active_path: Option<PathBuf>,
    library_root: Option<PathBuf>,
    loaded: Option<PreviewLoaded>,
    preview_size: u16,
    placement: PeekPlacement,
    session_rect: Option<float_win::PinnedSessionRect>,
    last_custom_rect: Option<float_win::FloatRect>,
    unpinned_rect: Option<float_win::FloatRect>,
    drag: Option<float_win::DragSession>,
    last_resize_remeasure: Option<Instant>,
    history: float_win::PeekHistory,
    current_location: PeekLocation,
    pending_restore_scroll: Option<ListOffset>,
    source_deleted: bool,
    ctx_menu: Option<card_render::PeekCtxMenu>,
    live_refresh_task: Option<Task<()>>,
    style: TextStyle,
    card_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    outer_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    body_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    card_viewport_h: Cell<f32>,
    cache: Vec<PreviewBundle>,
    formulas: Formulas,
    images: Option<Entity<crate::images::ImageStore>>,
    grant_dialog_open: bool,
    modal_dialog: Option<ModalDialog>,
    dialog_focus: DialogFocus,
    card_focus: FocusHandle,
    card_focused_flag: Cell<bool>,
    #[cfg(feature = "shot")]
    pub(crate) timing: PreviewTiming,
    #[cfg(feature = "shot")]
    pub(crate) zoom_buttons: Rc<RefCell<Vec<(&'static str, String, &'static str, bool, Option<Bounds<Pixels>>)>>>,
    #[cfg(feature = "shot")]
    pub(crate) header_buttons: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    #[cfg(feature = "shot")]
    load_count: usize,
    #[cfg(feature = "shot")]
    request_started_at: Cell<Option<Instant>>,
    #[cfg(feature = "shot")]
    last_first_frame_ms: Cell<Option<f64>>,
}

impl PreviewLoaded {
    /// The last row drawn (not folded away, not an anchor, not a footnote
    /// definition); worked out when the card loads and when a fold changes,
    /// not on every render.
    fn refresh_last_visible(&mut self) {
        let fn_preview = self.is_footnote_preview;
        self.last_visible = (0..self.doc.blocks.len()).rev().find(|&j| {
            !self.sections.hidden(j, &self.folded_sections)
                && !self.places.get(j).is_some_and(|pl| pl.anchor)
                && !(!fn_preview && self.footnotes.is_def_block(j))
        });
    }

    /// The row of the list that shows the block the card was opened for: the
    /// last one for the definition of a footnote.
    fn target_row(&self) -> Option<usize> {
        let block = self.target_block?;
        if !self.is_footnote_preview && self.footnotes.entry_by_def_block(block).is_some() {
            self.last_visible
        } else {
            Some(block)
        }
    }

    fn target_offset(&self) -> Option<ListOffset> {
        let item_ix = self.target_row()?;
        if self.target_block == Some(item_ix) {
            initial_target_offset(&self.places, self.target_path.as_ref())
        } else {
            Some(ListOffset { item_ix, offset_in_item: px(0.0) })
        }
    }

    /// A card just loaded goes to the row of the footnote it was opened for.
    fn go_to_footnote(&self) {
        if !self.user_scrolled.get()
            && self.target_row() != self.target_block
            && let Some(offset) = self.target_offset()
        {
            self.list.scroll_to(offset);
        }
    }
}

/// The header names the note by its file name (`link-preview.js`: `doc.name`).
fn preview_grant_dialog_active(grant_dialog_open: bool, modal_open: bool) -> bool {
    grant_dialog_open && modal_open
}

impl NotePeek {
    pub(crate) fn new(style: TextStyle, host: NotePeekHost, cx: &mut Context<Self>) -> Self {
        let peek_entity = cx.entity();
        let card_view = cx.new(|card_cx| {
            card_cx.observe(&peek_entity, |_, _, cx| cx.notify()).detach();
            NotePeekCardView {
                peek: peek_entity.downgrade(),
            }
        });
        let arrival_view = cx.new(|cx| arrival::ArrivalView::new(peek_entity.downgrade(), &card_view, cx));
        Self {
            card_view,
            arrival_view,
            visible: false,
            loading: false,
            pinned: false,
            above_modal: false,
            trigger: PeekTrigger::ProseHover,
            source: None,
            prose_owner: None,
            return_focus: None,
            step: None,
            on_open: None,
            host,
            generation: 0,
            shown_seq: 0,
            arrival: arrival::Arrival::settled(),
            load_task: None,
            upgrade_task: None,
            leave_timer: None,
            retarget_timer: None,
            contents: Default::default(),
            href: None,
            title: String::new(),
            path_label: String::new(),
            status: String::new(),
            active_path: None,
            library_root: None,
            loaded: None,
            preview_size: crate::settings::current().preview_size,
            placement: PeekPlacement::InlineRect(Bounds::default()),
            session_rect: None,
            last_custom_rect: None,
            unpinned_rect: None,
            drag: None,
            last_resize_remeasure: None,
            history: float_win::PeekHistory::default(),
            current_location: PeekLocation::Top,
            pending_restore_scroll: None,
            source_deleted: false,
            ctx_menu: None,
            live_refresh_task: None,
            style,
            card_bounds: Rc::new(Cell::new(None)),
            outer_bounds: Rc::new(Cell::new(None)),
            body_bounds: Rc::new(Cell::new(None)),
            card_viewport_h: Cell::new(360.0),
            cache: Vec::new(),
            formulas: Formulas::default(),
            images: None,
            grant_dialog_open: false,
            modal_dialog: None,
            dialog_focus: DialogFocus::new(cx),
            card_focus: cx.focus_handle(),
            card_focused_flag: Cell::new(false),
            #[cfg(feature = "shot")]
            timing: PreviewTiming::default(),
            #[cfg(feature = "shot")]
            zoom_buttons: Rc::new(RefCell::new(Vec::new())),
            #[cfg(feature = "shot")]
            header_buttons: Rc::new(RefCell::new(HashMap::new())),
            #[cfg(feature = "shot")]
            load_count: 0,
            #[cfg(feature = "shot")]
            request_started_at: Cell::new(None),
            #[cfg(feature = "shot")]
            last_first_frame_ms: Cell::new(None),
        }
    }

    pub(super) fn card_view_id(&self) -> gpui::EntityId {
        self.card_view.entity_id()
    }

    pub(crate) fn needs_dismiss(&self) -> bool {
        self.visible
            || self.loading
            || self.load_task.is_some()
            || self.upgrade_task.is_some()
            || self.leave_timer.is_some()
            || self.retarget_timer.is_some()
            || self.grant_dialog_open
            || self.modal_dialog.is_some()
            || self.return_focus.is_some()
            || self.source.is_some()
    }

    pub(crate) fn has_leave_timer(&self) -> bool {
        self.leave_timer.is_some()
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(crate) fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub(crate) fn step_item(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(step) = self.step.as_ref() else {
            return false;
        };
        if (delta < 0 && step.index == 0) || (delta > 0 && step.index + 1 >= step.total) {
            return false;
        }
        let cb = step.on_step.clone();
        window.defer(cx, move |w, cx| cb(delta, w, cx));
        true
    }

    pub(crate) fn is_above_modal(&self) -> bool {
        self.visible && self.above_modal
    }

    pub(crate) fn is_prose_active(&self) -> bool {
        self.visible && matches!(self.source, Some(PeekSourceKind::ProseLink { .. }))
    }

    pub(crate) fn is_tree_active(&self) -> bool {
        self.tree_row().is_some()
    }

    /// The note of the tree row the card is open for.
    pub(crate) fn tree_row(&self) -> Option<&Path> {
        match &self.source {
            Some(PeekSourceKind::TreeRow { path }) if self.visible => Some(path),
            _ => None,
        }
    }

    /// Whether the card is open for a row of the sidebar: of the tree or of
    /// the search results.
    pub(crate) fn is_sidebar_active(&self) -> bool {
        self.is_tree_active() || self.is_search_active()
    }

    pub(crate) fn is_search_active(&self) -> bool {
        self.visible && matches!(self.source, Some(PeekSourceKind::SearchResult { .. }))
    }

    pub(crate) fn is_backlink_active(&self) -> bool {
        self.visible && matches!(self.source, Some(PeekSourceKind::BacklinkEntry { .. }))
    }

    /// The body link the open card shows, if it shows one: the editor whose
    /// link opened it, and the href.
    pub(crate) fn prose_card(&self) -> Option<(gpui::EntityId, String)> {
        match &self.source {
            Some(PeekSourceKind::ProseLink { href }) if self.visible => Some((self.prose_owner?, href.clone())),
            _ => None,
        }
    }

    /// The search result or backlinks entry the card is open for.
    pub(crate) fn list_row(&self) -> Option<PeekListRow> {
        peek_list_row(self.visible, self.source.as_ref())
    }

    pub(crate) fn is_explicit(&self) -> bool {
        self.visible && matches!(self.trigger, PeekTrigger::Explicit | PeekTrigger::ProseFocus)
    }

    pub(crate) fn card_bounds(&self) -> Option<Bounds<Pixels>> {
        self.visible.then(|| self.card_bounds.get()).flatten()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn body_bounds(&self) -> Option<Bounds<Pixels>> {
        self.visible.then(|| self.body_bounds.get()).flatten()
    }

    pub(crate) fn preview_size(&self) -> u16 {
        self.preview_size
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn path_label(&self) -> &str {
        &self.path_label
    }

    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    pub(crate) fn loaded(&self) -> Option<&PreviewLoaded> {
        self.loaded.as_ref()
    }

    pub(crate) fn images(&self) -> Option<&Entity<crate::images::ImageStore>> {
        self.images.as_ref()
    }

    pub(crate) fn has_modal(&self) -> bool {
        self.modal_dialog.is_some()
    }

    /// How high the card is drawn, and the mark on it.
    fn card_priority(&self) -> usize {
        if self.above_modal && !self.has_modal() {
            elevation::z::MODAL_SELECT
        } else {
            elevation::z::FLOAT_CARD
        }
    }

    pub(crate) fn render_modal(&self) -> Option<AnyElement> {
        self.modal_dialog.as_ref().map(|d| d.render(&self.dialog_focus))
    }

    pub(crate) fn holds_grant_dialog(&self) -> bool {
        preview_grant_dialog_active(self.grant_dialog_open, self.modal_dialog.is_some())
    }

    pub(crate) fn card_focus_handle(&self) -> &FocusHandle {
        &self.card_focus
    }

    pub(crate) fn is_card_focused(&self, window: &Window) -> bool {
        self.card_focus.is_focused(window)
    }

    pub(crate) fn active_path(&self) -> Option<&Path> {
        self.active_path.as_deref()
    }

    pub(crate) fn source(&self) -> Option<&PeekSourceKind> {
        self.source.as_ref()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn timing(&self) -> PreviewTiming {
        self.timing.clone()
    }

    #[allow(dead_code)]
    #[cfg(feature = "shot")]
    pub(crate) fn header_button_bounds(&self, id: &str) -> Option<Bounds<Pixels>> {
        self.header_buttons.borrow().get(id).copied()
    }

    #[allow(dead_code)]
    #[cfg(feature = "shot")]
    pub(crate) fn step_snapshot(&self) -> Option<(usize, usize)> {
        self.step.as_ref().map(|s| (s.index, s.total))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn zoom_buttons_snapshot(
        &self,
    ) -> Vec<(&'static str, String, &'static str, bool, Option<Bounds<Pixels>>)> {
        self.zoom_buttons.borrow().clone()
    }

    #[allow(dead_code)]
    #[cfg(feature = "shot")]
    pub(crate) fn load_count(&self) -> usize {
        self.load_count
    }

    #[cfg(feature = "shot")]
    pub(crate) fn reset_load_count(&mut self) {
        self.load_count = 0;
    }

    #[allow(dead_code)]
    #[cfg(feature = "shot")]
    pub(crate) fn last_first_frame_ms(&self) -> Option<f64> {
        self.last_first_frame_ms.get()
    }

    #[cfg(feature = "shot")]
    pub(crate) fn peek_debug_state(&self) -> String {
        let src = match &self.source {
            Some(PeekSourceKind::ProseLink { href }) => format!("prose({href})"),
            Some(PeekSourceKind::TreeRow { .. }) => "tree".to_string(),
            Some(PeekSourceKind::SearchResult { row }) => format!("search({})", row + 1),
            Some(PeekSourceKind::BacklinkEntry { block_ix, entry_ix }) => {
                format!("backlink({block_ix},{})", entry_ix + 1)
            }
            Some(PeekSourceKind::ContentsRow { .. }) => "contents".to_string(),
            None => "none".to_string(),
        };
        let step = self
            .step
            .as_ref()
            .map_or_else(|| "none".to_string(), |s| format!("{}/{}", s.index + 1, s.total));
        let card = self.card_bounds().map_or_else(
            || "none".to_string(),
            |b| {
                format!(
                    "{:.0},{:.0}@{:.0}x{:.0}",
                    f32::from(b.left()),
                    f32::from(b.top()),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                )
            },
        );
        let (target_block, scroll_top, target_in_view, highlight) = match &self.loaded {
            Some(loaded) => {
                let top = loaded.list.logical_scroll_top().item_ix;
                let in_view = loaded
                    .target_block
                    .is_some_and(|ix| loaded.list.bounds_for_item(ix).is_some())
                    || loaded.target_bounds.get().is_some();
                let flat = loaded.target_path.as_ref().and_then(|p| loaded.doc.flat(p));
                let hl = match (loaded.hit_highlight.as_deref(), flat.as_ref()) {
                    (Some(hl), Some(flat)) => {
                        let ranges: Vec<String> = self::prep::find_inline_hit_ranges(flat, hl)
                            .into_iter()
                            .map(|r| format!("{}..{}", r.start, r.end))
                            .collect();
                        let label = match hl {
                            PeekHitHighlight::Terms(terms) => format!("terms({})", terms.join(",")),
                            PeekHitHighlight::Backlink { link_text, .. } => {
                                format!("backlink({})", link_text.as_deref().unwrap_or(""))
                            }
                        };
                        format!("{label}:[{}]", ranges.join(","))
                    }
                    (Some(PeekHitHighlight::Terms(terms)), None) => format!("terms({}):[]", terms.join(",")),
                    (Some(PeekHitHighlight::Backlink { link_text, .. }), None) => {
                        format!("backlink({}):[]", link_text.as_deref().unwrap_or(""))
                    }
                    (None, Some(flat)) if loaded.target_path.is_some() => {
                        format!("anchor:[0..{}]", flat.text.len())
                    }
                    (None, None) if loaded.target_path.is_some() => "anchor:[]".to_string(),
                    (None, _) => "none".to_string(),
                };
                (
                    loaded.target_block.map_or_else(|| "none".to_string(), |b| b.to_string()),
                    top.to_string(),
                    in_view,
                    hl,
                )
            }
            None => ("none".to_string(), "0".to_string(), false, "none".to_string()),
        };
        let ff = self
            .last_first_frame_ms
            .get()
            .map_or_else(|| "none".to_string(), |ms| format!("{ms:.1}ms"));
        format!(
            "visible={} pinned={} loading={} source={src} step={step} load_count={} first_frame={ff} title={:?} path={:?} status={:?} target_block={target_block} scroll_top={scroll_top} target_in_view={target_in_view} highlight={highlight} card={card}",
            self.visible,
            self.pinned,
            self.loading,
            self.load_count,
            self.title,
            self.path_label,
            self.status,
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn preview_selection_text(&self) -> String {
        let Some(loaded) = &self.loaded else { return String::new() };
        let Some(sel) = loaded.selection.borrow().clone() else { return String::new() };
        interact::extract_selected_text(&loaded.doc, &sel)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn painted_flat_bounds(&self, block: usize) -> Option<Bounds<Pixels>> {
        let loaded = self.loaded.as_ref()?;
        loaded.sync_flats();
        loaded
            .painted_flats
            .borrow()
            .rows
            .iter()
            .find(|(p, ..)| p.block == block)
            .map(|(_, b, ..)| *b)
    }

    #[cfg(feature = "shot")]
    pub(crate) fn mem_stats(&self, cx: &App) -> (usize, bool, usize, Option<(usize, usize, usize)>) {
        let img = self.images.as_ref().map(|store| {
            let d = store.read(cx).mem_detail();
            (d.loaded, d.decoded_bytes, d.variant_bytes)
        });
        (self.cache.len(), self.loaded.is_some(), self.formulas.borrow().len(), img)
    }

    pub(crate) fn apply_settings(&mut self, style: TextStyle, preview_size: u16, cx: &mut Context<Self>) {
        let non_size_changed = self.style.font != style.font
            || self.style.mono != style.mono
            || (self.style.line_height - style.line_height).abs() > 1e-4
            || (self.style.dpr - style.dpr).abs() > 1e-3
            || self.style.cjk != style.cjk;
        let preview_changed = self.preview_size != preview_size;
        self.style = style;
        self.preview_size = preview_size;
        if (preview_changed || non_size_changed)
            && let Some(loaded) = &mut self.loaded
        {
            let blocks: Vec<&Block> = loaded.doc.blocks.iter().map(|e| &e.block).collect();
            loaded.places = Arc::new(sections::places(&blocks, preview_size as f32));
            if preview_changed {
                loaded.user_scrolled.set(true);
                loaded.align_pending.set(false);
            }
            loaded.list.remeasure();
        }
        cx.notify();
    }

    fn ensure_images(&mut self, cx: &mut Context<Self>) -> Entity<crate::images::ImageStore> {
        let weak = cx.weak_entity();
        self.images
            .get_or_insert_with(|| crate::images::ImageStore::new_for_peek(weak, cx))
            .clone()
    }

    fn sync_preview_images(&self, cx: &mut App) {
        let Some(store) = &self.images else {
            return;
        };
        let mut retained: HashSet<String> = self
            .cache
            .iter()
            .map(|entry| entry.key.clone())
            .collect();
        let active_key = self.loaded.as_ref().map(|loaded| {
            retained.insert(loaded.bundle_key.clone());
            loaded.bundle_key.as_str()
        });
        store.update(cx, |s, cx| s.sync_preview_owners(active_key, &retained, cx));
    }

    fn cached_for_note(&self, note_key: &str) -> Option<PreviewBundle> {
        self.cache.iter().rev().find(|e| e.note_key == note_key).cloned()
    }

    fn store_cache_bundle(&mut self, bundle: PreviewBundle) {
        insert_cache_bundle(&mut self.cache, bundle);
    }

    pub(crate) fn preview_image_context(&self, block_ix: usize) -> Option<crate::images::ImageContext> {
        let store = self.images.clone()?;
        let loaded = self.loaded.as_ref()?;
        Some(crate::images::ImageContext::for_note(
            store,
            loaded.note_path.clone(),
            self.library_root.clone(),
            block_ix,
            self.card_viewport_h.get(),
        ))
    }

    pub(crate) fn realign_if_needed(&mut self) {
        if let Some(loaded) = &self.loaded
            && !loaded.user_scrolled.get()
            && let Some(ix) = loaded.target_row()
        {
            loaded.align_pending.set(true);
            if loaded.list.logical_scroll_top().item_ix < ix
                || loaded.list.bounds_for_item(ix).is_none()
            {
                if let Some(offset) = loaded.target_offset() {
                    loaded.list.scroll_to(offset);
                }
            }
        }
    }

    pub(crate) fn remeasure_block(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            let count = loaded.list.item_count();
            if block_ix < count {
                loaded.list.remeasure_items(block_ix..block_ix + 1);
            }
            self.realign_if_needed();
        }
        cx.notify();
    }

    pub(crate) fn begin_paint_frame(&self, window: &Window, cx: &App) {
        let Some(pv_store) = &self.images else {
            return;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        self.visible.hash(&mut h);
        self.preview_size.hash(&mut h);
        window.scale_factor().to_bits().hash(&mut h);
        if let Some(loaded) = &self.loaded {
            loaded.bundle_key.hash(&mut h);
            loaded.note_path.hash(&mut h);
            let top = loaded.list.logical_scroll_top();
            top.item_ix.hash(&mut h);
            f32::from(top.offset_in_item).to_bits().hash(&mut h);
            loaded.folded_sections.len().hash(&mut h);
        }
        pv_store.read(cx).begin_paint_frame(h.finish());
    }

    pub(crate) fn finish_paint_frame_entity(pk: &Entity<Self>, cx: &mut App) {
        let peek_id = pk.entity_id();
        let (pv_store, pv_visible, pv_rev) = {
            let r = pk.read(cx);
            let pv_visible = r.visible_block_range();
            let pv_rev = r.loaded.as_ref().map_or(0, |l| {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                l.bundle_key.hash(&mut h);
                h.finish()
            });
            (r.images.clone(), pv_visible, pv_rev)
        };
        crate::diagram_view::finish_peek_paint_frame(peek_id, pv_visible.clone(), cx);
        let Some(pv_store) = pv_store else {
            return;
        };
        let dropped = pv_store.read(cx).finish_paint_frame(pv_rev, pv_visible);
        crate::images::defer_drop_images(dropped, cx);
    }

    pub(crate) fn visible_block_range(&self) -> Option<std::ops::Range<usize>> {
        self.visible
            .then(|| self.loaded.as_ref().map(|l| l.list.laid_out_item_range()))
            .flatten()
    }

    pub(crate) fn confirm_image_grant(
        &mut self,
        source: Arc<crate::images::LocalImage>,
        displayed_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_dialog.is_some() {
            return;
        }
        let grants = crate::images::imggrants::snapshot(cx);
        let Ok(info) = source.info(&grants) else {
            self.image_grant_error(marklore_core::i18n::t(crate::images::GRANT_PATH_CHANGED), true, cx);
            return;
        };
        let owns = self
            .preview_image_context(0)
            .is_some_and(|ctx| source.belongs_to(&ctx));
        if info.path != displayed_path || !owns {
            self.image_grant_error(marklore_core::i18n::t(crate::images::GRANT_PATH_CHANGED), true, cx);
            return;
        }
        if info.authorized {
            self.retry_failed_images(cx);
            return;
        }
        self.grant_dialog_open = true;
        self.load_task = None;
        self.upgrade_task = None;
        self.leave_timer = None;
        self.retarget_timer = None;
        let weak = cx.weak_entity();
        let dlg_path = displayed_path.clone();
        self.modal_dialog = Some(crate::images::build_image_grant_dialog(
            &dlg_path,
            move |choice, window, cx| {
                let _ = weak.update(cx, |pk, cx| {
                    pk.modal_dialog = None;
                    pk.dialog_focus.sync(false, &pk.card_focus, window, cx);
                    pk.apply_image_grant(&source, &displayed_path, choice, cx);
                    window.refresh();
                });
            },
        ));
        self.dialog_focus.sync(true, &self.card_focus, window, cx);
        cx.notify();
    }

    pub(crate) fn confirm_external_link(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_dialog.is_some() {
            return;
        }
        let (title, message, labels, default_ix, cancel_ix) =
            crate::links::external_link_dialog_spec(&url);
        let cancel_pk = cx.weak_entity();
        let open_pk = cx.weak_entity();
        self.modal_dialog = Some(ModalDialog {
            title: title.into(),
            message: message.into(),
            buttons: vec![
                crate::dialog::DialogButton {
                    id: "dialog-cancel".into(),
                    label: labels[0].into(),
                    tone: crate::dialog::ButtonTone::Secondary,
                    on_press: Rc::new(move |window, cx| {
                        let _ = cancel_pk.update(cx, |pk, cx| {
                            pk.modal_dialog = None;
                            pk.dialog_focus.sync(false, &pk.card_focus, window, cx);
                            cx.notify();
                        });
                    }),
                },
                crate::dialog::DialogButton {
                    id: "dialog-open".into(),
                    label: labels[1].into(),
                    tone: crate::dialog::ButtonTone::Primary,
                    on_press: Rc::new(move |window, cx| {
                        let _ = open_pk.update(cx, |pk, cx| {
                            pk.modal_dialog = None;
                            pk.dialog_focus.sync(false, &pk.card_focus, window, cx);
                            cx.notify();
                        });
                        crate::links::open_web_url(&url, cx);
                    }),
                },
            ],
            default_ix,
            cancel_ix,
        });
        self.dialog_focus.sync(true, &self.card_focus, window, cx);
        cx.notify();
    }

    fn apply_image_grant(
        &mut self,
        source: &crate::images::LocalImage,
        displayed_path: &Path,
        choice: crate::images::GrantChoice,
        cx: &mut Context<Self>,
    ) {
        self.grant_dialog_open = false;
        if matches!(choice, crate::images::GrantChoice::Cancel) {
            return;
        }
        let grants = crate::images::imggrants::snapshot(cx);
        let Ok(info) = source.info(&grants) else {
            self.image_grant_error(marklore_core::i18n::t(crate::images::GRANT_PATH_CHANGED), true, cx);
            return;
        };
        let owns = self
            .preview_image_context(0)
            .is_some_and(|ctx| source.belongs_to(&ctx));
        if info.path != displayed_path || !owns {
            self.image_grant_error(marklore_core::i18n::t(crate::images::GRANT_PATH_CHANGED), true, cx);
            return;
        }
        match choice {
            crate::images::GrantChoice::Once => crate::images::imggrants::allow_file(info.path, cx),
            crate::images::GrantChoice::Directory => {
                if let Err(error) = info
                    .path
                    .parent()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
                    .and_then(|dir| crate::images::imggrants::remember_directory(dir, cx))
                {
                    self.image_grant_error(&marklore_core::i18n::tf!("无法记住此图片目录：{error}", error => error), false, cx);
                    return;
                }
            }
            crate::images::GrantChoice::Cancel => unreachable!(),
        }
        self.retry_failed_images(cx);
    }

    fn image_grant_error(&mut self, message: &str, retry: bool, cx: &mut Context<Self>) {
        let cb = self.host.on_toast.clone();
        let message = message.to_string();
        cx.defer(move |cx| cb(message, cx));
        if retry {
            self.retry_failed_images(cx);
        }
    }

    pub(crate) fn retry_failed_images(&mut self, cx: &mut Context<Self>) -> usize {
        let (Some(store), Some(preview_ctx)) = (self.images.clone(), self.preview_image_context(0)) else {
            return 0;
        };
        let (count, rows) = store.update(cx, |s, cx| s.retry_failed(&preview_ctx, cx));
        if let Some(loaded) = &mut self.loaded {
            let item_count = loaded.list.item_count();
            for row in rows {
                if row < item_count {
                    loaded.list.remeasure_items(row..row + 1);
                }
            }
        }
        cx.notify();
        count
    }

    #[cfg(feature = "shot")]
    pub(crate) fn script_image_grant(
        &mut self,
        src: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let ctx = self.preview_image_context(0).ok_or("no active link preview")?;
        let store = self.images.as_ref().ok_or("no preview image store")?;
        let (source, path) = crate::images::failed_grant_target(&ctx, store, src, cx)?;
        self.confirm_image_grant(source, path, window, cx);
        Ok(())
    }

    pub(crate) fn request(&mut self, req: PeekRequest, cx: &mut Context<Self>) {
        let mode = crate::settings::current().link_preview;
        if mode == LinkPreviewMode::Off && req.trigger != PeekTrigger::Explicit {
            return;
        }
        if self.pinned && req.trigger != PeekTrigger::Explicit {
            return;
        }
        self.begin_request(req, cx);
    }

    pub(crate) fn toggle(&mut self, req: PeekRequest, window: &mut Window, cx: &mut Context<Self>) {
        if self.visible
            && self.source.as_ref() == Some(&req.source)
            && self.active_path.as_ref() == Some(&req.path)
        {
            self.dismiss(true, Some(window), cx);
            return;
        }
        self.request(req, cx);
    }

    pub(crate) fn retarget_if_open(
        &mut self,
        req: PeekRequest,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        self.retarget_timer = None;
        if delay.is_zero() {
            self.request(req, cx);
            return;
        }
        self.retarget_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |pk, cx| {
                pk.retarget_timer = None;
                if pk.visible {
                    pk.request(req, cx);
                }
            });
        }));
    }

    fn begin_request(
        &mut self,
        mut req: PeekRequest,
        cx: &mut Context<Self>,
    ) {
        let keep_pinned = self.pinned && self.visible;
        if keep_pinned {
            if self.active_path.as_ref() != Some(&req.path) || self.current_location != req.location {
                self.push_current_to_history();
            }
        } else {
            self.history.clear();
            self.unpinned_rect = None;
        }
        self.load_task = None;
        self.upgrade_task = None;
        self.leave_timer = None;
        self.retarget_timer = None;
        self.live_refresh_task = None;
        self.ctx_menu = None;
        self.source_deleted = false;
        self.pending_restore_scroll = None;
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.arrival = arrival::Arrival::at_place(self.visible);
        let rel = preview_path_label(&req.path, req.library_root.as_deref());
        let path_label = if matches!(req.source, PeekSourceKind::ProseLink { .. }) {
            let href_path = req.path.to_string_lossy();
            if rel.is_empty() || Path::new(&rel).is_absolute() {
                if href_path.is_empty() { marklore_core::i18n::t("当前笔记").to_string() } else { rel }
            } else {
                rel
            }
        } else if Path::new(&rel).is_absolute() {
            preview_name(&req.path)
        } else {
            rel
        };
        self.href = match &req.source {
            PeekSourceKind::ProseLink { href } => Some((req.path.clone(), href.clone())),
            _ => None,
        };
        self.title = if matches!(req.source, PeekSourceKind::ProseLink { .. }) {
            marklore_core::i18n::t("链接预览").to_string()
        } else {
            preview_name(&req.path)
        };
        self.path_label = path_label;
        self.status = marklore_core::i18n::t("正在读取…").to_string();
        self.loading = true;
        self.visible = true;
        self.above_modal = req.above_modal;
        self.trigger = req.trigger;
        self.source = Some(req.source);
        self.prose_owner = None;
        if !keep_pinned || req.return_focus.is_some() {
            self.return_focus = req.return_focus;
        }
        self.step = if keep_pinned { None } else { req.step };
        self.on_open = req.on_open;
        self.active_path = Some(req.path.clone());
        self.current_location = req.location.clone();
        self.library_root = req.library_root;
        if !keep_pinned {
            self.placement = req.placement;
        }
        self.loaded = None;
        self.preview_size = crate::settings::current().preview_size;
        #[cfg(feature = "shot")]
        {
            self.load_count += 1;
            self.request_started_at.set(Some(Instant::now()));
            self.last_first_frame_ms.set(None);
            self.timing = PreviewTiming::default();
        }
        let live_doc = req.live_doc.take();
        self.start_load(req.path, live_doc, req.location, gen_id, cx);
    }

    pub(crate) fn show_prose_link(
        &mut self,
        host_file: &Path,
        library_root: Option<PathBuf>,
        hit: &HoveredLink,
        placement: PeekPlacement,
        trigger: PeekTrigger,
        owner: gpui::EntityId,
        return_focus: Option<FocusHandle>,
        live_self: Option<LivePreviewDoc>,
        footnotes_self: Option<(&FootnoteIndex, &Arc<marklore_core::refdefs::RefDefs>)>,
        cx: &mut Context<Self>,
    ) {
        if self.pinned && trigger != PeekTrigger::Explicit {
            return;
        }
        let keep_pinned = self.pinned && self.visible;
        if keep_pinned {
            self.push_current_to_history();
        } else {
            self.history.clear();
            self.unpinned_rect = None;
        }
        let (target_str, anchor_opt) = split_link(&hit.dest);
        self.load_task = None;
        self.upgrade_task = None;
        self.leave_timer = None;
        self.retarget_timer = None;
        self.live_refresh_task = None;
        self.ctx_menu = None;
        self.source_deleted = false;
        self.pending_restore_scroll = None;
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.arrival = arrival::Arrival::at_place(self.visible);
        self.href = Some((host_file.to_path_buf(), hit.dest.clone()));
        if !keep_pinned {
            self.placement = placement;
        }
        self.trigger = trigger;
        self.source = Some(PeekSourceKind::ProseLink { href: hit.dest.clone() });
        self.prose_owner = Some(owner);
        if !keep_pinned || return_focus.is_some() {
            self.return_focus = return_focus;
        }
        self.step = None;
        self.on_open = None;
        self.above_modal = false;
        self.library_root = library_root.clone();
        self.preview_size = crate::settings::current().preview_size;
        #[cfg(feature = "shot")]
        {
            self.load_count += 1;
            self.request_started_at.set(Some(Instant::now()));
            self.last_first_frame_ms.set(None);
            self.timing = PreviewTiming::default();
        }

        let resolved = resolve_link(host_file, &hit.dest);
        let shows_note = matches!(resolved, ResolvedLink::Note { .. });
        let (resolved_path, is_self) = match resolved {
            ResolvedLink::Heading { .. } => (host_file.to_path_buf(), true),
            ResolvedLink::Note { path, .. } => {
                let same = !host_file.as_os_str().is_empty()
                    && marklore_core::backlinks::same_path(&path, host_file);
                (path, same)
            }
            ResolvedLink::MissingNote { path, .. } => {
                self.visible = true;
                self.loading = false;
                self.loaded = None;
                self.active_path = Some(path.clone());
                self.path_label = if target_str.is_empty() { marklore_core::i18n::t("当前笔记").to_string() } else { target_str };
                self.title = marklore_core::library::index_page_name(&path, None)
                    .or_else(|| path.file_name().map(|n| note_stem(&n.to_string_lossy())))
                    .unwrap_or_else(|| marklore_core::i18n::t("链接预览").to_string());
                self.status = marklore_core::i18n::t("无法预览：链接的笔记不存在").to_string();
                self.sync_preview_images(cx);
                cx.notify();
                return;
            }
            _ => {
                self.visible = true;
                self.loading = false;
                self.loaded = None;
                self.active_path = None;
                self.path_label = target_str;
                self.title = marklore_core::i18n::t("链接预览").to_string();
                self.status = marklore_core::i18n::t("无法预览：不支持的链接").to_string();
                self.sync_preview_images(cx);
                cx.notify();
                return;
            }
        };

        if is_self
            && let Some((fn_idx, ref_defs)) = footnotes_self
            && let Some(entry) = anchor_opt.as_deref().and_then(|a| fn_idx.entry_by_anchor(a)).cloned()
        {
            let preview_px = self.preview_size as f32;
            let doc = Arc::new(Document::from_blocks_with_refs(
                entry.blocks.clone(),
                Arc::clone(ref_defs),
            ));
            let blocks: Vec<&Block> = doc.blocks.iter().map(|e| &e.block).collect();
            let places = Arc::new(sections::places(&blocks, preview_px));
            let footnotes = Arc::new(fn_idx.clone());
            let sections = Arc::new(crate::sectionfold::Sections::default());
            let hints = preview_height_hints(
                &doc,
                &places,
                &footnotes,
                preview_px,
                self.style.line_height,
                PREVIEW_HINT_COL_W,
                true,
            );
            let list = crate::scrollbar::with_item_height_hints(
                ListState::new(doc.blocks.len(), ListAlignment::Top, px(80.0)),
                hints,
            );
            self.visible = true;
            self.loading = false;
            self.active_path = Some(host_file.to_path_buf());
            self.title = marklore_core::i18n::tf!("脚注 [{}]", entry.num);
            self.path_label = preview_path_label(host_file, library_root.as_deref());
            self.status = if entry.label.starts_with('^') {
                marklore_core::i18n::t("行内脚注").to_string()
            } else {
                format!("[^{}]", entry.label)
            };
            self.ensure_images(cx);
            let mut loaded = PreviewLoaded {
                bundle_key: format!(
                    "footnote|{}|{}|{gen_id}",
                    marklore_core::backlinks::path_key(host_file),
                    entry.num
                ),
                note_path: host_file.to_path_buf(),
                doc,
                places,
                footnotes,
                sections,
                folded_sections: HashSet::new(),
                details_folds: HashMap::new(),
                prop_unfolded: false,
                prop_more_open: false,
                target_block: None,
                target_path: None,
                hit_highlight: None,
                hit: None,
                hits: Default::default(),
                marked: RefCell::default(),
                target_bounds: Rc::new(Cell::new(None)),
                align_pending: Rc::new(Cell::new(false)),
                last_visible: None,
                list,
                user_scrolled: Cell::new(false),
                is_footnote_preview: true,
                selection: Rc::new(RefCell::new(None)),
                drag_pos: Cell::default(), drag_frames: Cell::default(), flats_top: Cell::default(),
                painted_flats: Rc::default(),
                pending_link_click: Rc::new(RefCell::new(None)),
            };
            loaded.refresh_last_visible();
            self.loaded = Some(loaded);
            self.sync_preview_images(cx);
            cx.notify();
            return;
        }

        if shows_note {
            // Opening goes to the note the card shows (`open_current`), not to the link resolved again from there.
            self.href = None;
        }
        self.visible = true;
        self.loading = true;
        self.loaded = None;
        self.active_path = Some(resolved_path.clone());
        self.title = marklore_core::i18n::t("链接预览").to_string();
        self.path_label = if target_str.is_empty() { marklore_core::i18n::t("当前笔记").to_string() } else { target_str };
        self.status = marklore_core::i18n::t("正在读取…").to_string();
        let loc = PeekLocation::Anchor(anchor_opt.unwrap_or_default());
        self.current_location = loc.clone();
        self.start_load(resolved_path, is_self.then_some(live_self), loc, gen_id, cx);
    }

    pub(crate) fn prefetch_disk(
        &mut self,
        path: PathBuf,
        library_root: Option<PathBuf>,
        anchor_opt: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<Task<()>> {
        let preview_px = self.preview_size as f32;
        let line_height = self.style.line_height;
        let cjk_on = marklore_core::read::cjk_emphasis();
        let reading_style = crate::settings::current().reading_style;
        let note_key = marklore_core::backlinks::path_key(&path);
        let cached = self.cached_for_note(&note_key);
        let stamp = read_file_stamp(&path);
        if cached
            .as_ref()
            .is_some_and(|c| c.matches_stamp(stamp, cjk_on, preview_px, reading_style))
        {
            return None;
        }
        let loc = PeekLocation::Anchor(anchor_opt.unwrap_or_default());
        let weak = cx.weak_entity();
        Some(cx.spawn(async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    prepare_disk_preview_fast(
                        path,
                        library_root.as_deref(),
                        &loc,
                        preview_px,
                        line_height,
                        PREVIEW_HINT_COL_W,
                        cjk_on,
                        reading_style,
                        cached,
                        true,
                        false,
                    )
                })
                .await;
            let _ = weak.update(cx, |pk, cx| {
                if let Ok(done) = res
                    && !done.prepared.bundle.is_partial
                {
                    pk.store_cache_bundle(done.prepared.bundle);
                    pk.sync_preview_images(cx);
                }
            });
        }))
    }

    fn start_load(
        &mut self,
        resolved_path: PathBuf,
        resolved_live: Option<Option<LivePreviewDoc>>,
        location: PeekLocation,
        gen_id: u64,
        cx: &mut Context<Self>,
    ) {
        let _ = DISK_UPGRADE_BLOCKS_GUARD;
        let preview_px = self.preview_size as f32;
        let line_height = self.style.line_height;
        let cjk_on = marklore_core::read::cjk_emphasis();
        let reading_style = crate::settings::current().reading_style;
        let note_key = marklore_core::backlinks::path_key(&resolved_path);
        let cached_for_note = self.cached_for_note(&note_key);
        let lib_root = self.library_root.clone();
        let is_line_col = matches!(location, PeekLocation::LineCol { .. })
            || matches!(&location, PeekLocation::Anchor(a) if parse_line_col_anchor(a).is_some());

        let live = match resolved_live {
            Some(live) => live,
            None => (self.host.on_open_tab_doc)(&resolved_path, is_line_col, cx),
        };
        if let Some(live) = live {
            let sync_cache_hit = cached_for_note.as_ref().is_some_and(|c| {
                !c.is_partial
                    && c.key
                        == self::prep::live_cache_key(
                            &note_key,
                            live.doc_rev,
                            cjk_on,
                            preview_px,
                            reading_style,
                        )
            });
            if live.doc.blocks.len() < ASYNC_LIVE_PREVIEW_BLOCKS || sync_cache_hit {
                let prepared = prepare_live_preview_payload(
                    resolved_path,
                    lib_root.as_deref(),
                    live,
                    &location,
                    preview_px,
                    line_height,
                    PREVIEW_HINT_COL_W,
                    cjk_on,
                    reading_style,
                    cached_for_note,
                    false,
                );
                self.apply_loaded(prepared, gen_id, None, cx);
                return;
            }
            cx.notify();
            self.load_task = Some(cx.spawn(async move |this, cx| {
                let prepared = cx
                    .background_executor()
                    .spawn(async move {
                        prepare_live_preview_payload(
                            resolved_path,
                            lib_root.as_deref(),
                            live,
                            &location,
                            preview_px,
                            line_height,
                            PREVIEW_HINT_COL_W,
                            cjk_on,
                            reading_style,
                            cached_for_note,
                            true,
                        )
                    })
                    .await;
                let _ = this.update(cx, |pk, cx| {
                    pk.apply_loaded(prepared, gen_id, None, cx);
                });
            }));
            return;
        }

        if let Some(hit) = try_cached_disk_preview(
            &resolved_path,
            lib_root.as_deref(),
            &location,
            preview_px,
            reading_style,
            cjk_on,
            cached_for_note.as_ref(),
        ) {
            self.apply_loaded(hit, gen_id, None, cx);
            return;
        }

        cx.notify();
        let loc_upgrade = location.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let res: std::io::Result<DiskPrepResult> = cx
                .background_executor()
                .spawn(async move {
                    prepare_disk_preview_fast(
                        resolved_path,
                        lib_root.as_deref(),
                        &location,
                        preview_px,
                        line_height,
                        PREVIEW_HINT_COL_W,
                        cjk_on,
                        reading_style,
                        cached_for_note,
                        true,
                        true,
                    )
                })
                .await;
            let _ = this.update(cx, |pk, cx| {
                if pk.generation != gen_id || !pk.visible {
                    return;
                }
                pk.load_task = None;
                match res {
                    Ok(done) => {
                        let upgrade = done
                            .pending_upgrade
                            .map(|(text, stamp)| (text, stamp, loc_upgrade));
                        pk.apply_loaded(done.prepared, gen_id, upgrade, cx);
                    }
                    Err(e) => {
                        pk.loading = false;
                        pk.status = marklore_core::i18n::tf!("无法预览：{e}", e => e);
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn apply_loaded(
        &mut self,
        prepared: PreparedPreview,
        gen_id: u64,
        pending_upgrade: Option<(String, Option<self::prep::FileStamp>, PeekLocation)>,
        cx: &mut Context<Self>,
    ) {
        if self.generation != gen_id || !self.visible {
            return;
        }
        #[cfg(feature = "shot")]
        let ui_t = Instant::now();
        self.load_task = None;
        if !prepared.bundle.is_partial {
            self.store_cache_bundle(prepared.bundle.clone());
        }
        let prepared = prepared.at_size(self.preview_size as f32, self.style.line_height);
        let path_for_upgrade = prepared.path.clone();
        let list = crate::scrollbar::with_item_height_hints(
            ListState::new(prepared.bundle.doc.blocks.len(), ListAlignment::Top, px(80.0)),
            prepared.hints,
        );
        let restore_scroll = self.pending_restore_scroll.take();
        let mut user_scrolled_initial = false;
        if let Some(restore) = restore_scroll {
            let max_ix = prepared.bundle.doc.blocks.len().saturating_sub(1);
            list.scroll_to(ListOffset {
                item_ix: restore.item_ix.min(max_ix),
                offset_in_item: restore.offset_in_item,
            });
            user_scrolled_initial = true;
        } else if let Some(offset) = prepared.initial_offset {
            list.scroll_to(offset);
        }
        self.loading = false;
        self.title = prepared.name;
        if matches!(self.source, Some(PeekSourceKind::ProseLink { .. })) {
            self.path_label = prepared.path_label;
        }
        self.status = prepared.status;
        self.ensure_images(cx);
        let mut loaded = PreviewLoaded {
            bundle_key: prepared.bundle.key,
            note_path: prepared.path,
            doc: prepared.bundle.doc,
            places: prepared.bundle.places,
            footnotes: prepared.bundle.footnotes,
            sections: prepared.bundle.sections,
            folded_sections: HashSet::new(),
            details_folds: prepared.details_folds,
            prop_unfolded: false,
            prop_more_open: false,
            target_block: prepared.target_block,
            target_path: prepared.target_path,
            hit_highlight: prepared.hit_highlight,
            hit: prepared.hit,
            hits: prepared.hits,
            marked: RefCell::default(),
            target_bounds: Rc::new(Cell::new(None)),
            align_pending: Rc::new(Cell::new(false)),
            last_visible: None,
            list,
            user_scrolled: Cell::new(user_scrolled_initial),
            is_footnote_preview: false,
            selection: Rc::new(RefCell::new(None)),
            drag_pos: Cell::default(), drag_frames: Cell::default(), flats_top: Cell::default(),
            painted_flats: Rc::default(),
            pending_link_click: Rc::new(RefCell::new(None)),
        };
        if let Some(ix) = loaded.target_block {
            for s in loaded.sections.chain(ix) {
                if let Some(sec) = loaded.sections.list.get(s) {
                    loaded.folded_sections.remove(&sec.key);
                }
            }
        }
        loaded.align_pending.set(!user_scrolled_initial && loaded.target_path.is_some());
        loaded.refresh_last_visible();
        loaded.go_to_footnote();
        self.loaded = Some(loaded);
        self.sync_preview_images(cx);
        #[cfg(feature = "shot")]
        {
            let mut timing = prepared.timing;
            timing.ui_apply_ms = ui_t.elapsed().as_secs_f64() * 1000.0;
            self.timing = timing;
        }
        if let Some((text, stamp, location)) = pending_upgrade {
            self.start_full_upgrade(path_for_upgrade, text, stamp, location, gen_id, cx);
        }
        cx.notify();
    }

    fn start_full_upgrade(
        &mut self,
        path: PathBuf,
        text: String,
        stamp: Option<self::prep::FileStamp>,
        location: PeekLocation,
        gen_id: u64,
        cx: &mut Context<Self>,
    ) {
        let preview_px = self.preview_size as f32;
        let line_height = self.style.line_height;
        let cjk_on = marklore_core::read::cjk_emphasis();
        let reading_style = crate::settings::current().reading_style;
        let lib_root = self.library_root.clone();
        self.upgrade_task = Some(cx.spawn(async move |this, cx| {
            let full = cx
                .background_executor()
                .spawn(async move {
                    self::prep::prepare_preview_payload(
                        path,
                        lib_root.as_deref(),
                        text,
                        false,
                        &location,
                        preview_px,
                        line_height,
                        PREVIEW_HINT_COL_W,
                        cjk_on,
                        reading_style,
                        None,
                        0.0,
                        true,
                        stamp,
                    )
                })
                .await;
            let _ = this.update(cx, |pk, cx| {
                pk.apply_upgrade(full, gen_id, cx);
            });
        }));
    }

    fn apply_upgrade(
        &mut self,
        full: PreparedPreview,
        gen_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.generation == gen_id {
            self.upgrade_task = None;
        }
        self.store_cache_bundle(full.bundle.clone());
        if self.generation != gen_id || !self.visible {
            return;
        }
        let Some(old) = self.loaded.take() else {
            return;
        };
        let full = full.at_size(self.preview_size as f32, self.style.line_height);
        let list = crate::scrollbar::with_item_height_hints(
            ListState::new(full.bundle.doc.blocks.len(), ListAlignment::Top, px(80.0)),
            full.hints,
        );
        let mut details_folds = full.details_folds;
        for (p, v) in old.details_folds {
            if p.block == old.target_block.unwrap_or(usize::MAX) {
                continue;
            }
            details_folds.insert(p, v);
        }
        let mut folded_sections = old.folded_sections;
        if let Some(ix) = full.target_block {
            for s in full.bundle.sections.chain(ix) {
                if let Some(sec) = full.bundle.sections.list.get(s) {
                    folded_sections.remove(&sec.key);
                }
            }
        }
        if old.user_scrolled.get() {
            let old_top = old.list.logical_scroll_top();
            let shift = match (full.target_block, old.target_block) {
                (Some(new_ix), Some(old_ix)) => new_ix as isize - old_ix as isize,
                _ => 0,
            };
            let new_ix = (old_top.item_ix as isize + shift)
                .max(0)
                .min(full.bundle.doc.blocks.len().saturating_sub(1) as isize)
                as usize;
            list.scroll_to(ListOffset {
                item_ix: new_ix,
                offset_in_item: old_top.offset_in_item,
            });
        } else if let Some(offset) = full.initial_offset {
            list.scroll_to(offset);
        }
        self.status = full.status;
        let prev_user_scrolled = old.user_scrolled.get();
        let mut loaded = PreviewLoaded {
            bundle_key: full.bundle.key,
            note_path: full.path,
            doc: full.bundle.doc,
            places: full.bundle.places,
            footnotes: full.bundle.footnotes,
            sections: full.bundle.sections,
            folded_sections,
            details_folds,
            prop_unfolded: old.prop_unfolded,
            prop_more_open: old.prop_more_open,
            target_block: full.target_block,
            target_path: full.target_path,
            hit_highlight: full.hit_highlight,
            hit: full.hit,
            hits: full.hits,
            marked: RefCell::default(),
            target_bounds: Rc::new(Cell::new(None)),
            align_pending: Rc::new(Cell::new(!prev_user_scrolled && old.target_path.is_some())),
            last_visible: None,
            list,
            user_scrolled: Cell::new(prev_user_scrolled),
            is_footnote_preview: old.is_footnote_preview,
            selection: old.selection,
            drag_pos: Cell::default(), drag_frames: Cell::default(), flats_top: Cell::default(),
            painted_flats: Rc::default(),
            pending_link_click: Rc::new(RefCell::new(None)),
        };
        if loaded.target_path.is_some() && !prev_user_scrolled {
            loaded.align_pending.set(true);
        }
        loaded.refresh_last_visible();
        loaded.go_to_footnote();
        self.loaded = Some(loaded);
        self.sync_preview_images(cx);
        cx.notify();
    }

    pub(crate) fn cancel_leave(&mut self) {
        self.leave_timer = None;
    }

    pub(crate) fn schedule_leave(&mut self, cx: &mut Context<Self>) {
        if self.pinned
            || self.holds_grant_dialog()
            || matches!(self.trigger, PeekTrigger::ProseFocus | PeekTrigger::Explicit)
            || self.card_focused_flag.get()
        {
            self.leave_timer = None;
            return;
        }
        if !self.visible {
            return;
        }
        if self.leave_timer.is_some() {
            return;
        }
        self.leave_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LEAVE_GRACE).await;
            let _ = this.update(cx, |pk, cx| {
                pk.leave_timer = None;
                if pk.holds_grant_dialog() || pk.pinned {
                    return;
                }
                pk.dismiss(false, None, cx);
            });
        }));
    }

    pub(crate) fn dismiss(
        &mut self,
        force_unpin: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !force_unpin && self.pinned {
            return false;
        }
        self.load_task = None;
        self.upgrade_task = None;
        self.leave_timer = None;
        self.retarget_timer = None;
        self.live_refresh_task = None;
        self.drag = None;
        self.ctx_menu = None;
        self.unpinned_rect = None;
        self.pending_restore_scroll = None;
        self.source_deleted = false;
        self.history.clear();
        self.grant_dialog_open = false;
        self.modal_dialog = None;
        self.generation = self.generation.wrapping_add(1);
        let was_visible = self.visible;
        self.shown_seq = self.shown_seq.wrapping_add(u64::from(was_visible));
        let ret = self.return_focus.take();
        let was_card_focused = self.card_focused_flag.get()
            || window.as_ref().is_some_and(|w| self.card_focus.is_focused(w));
        self.pinned = false;
        self.above_modal = false;
        self.source = None;
        self.prose_owner = None;
        self.step = None;
        self.on_open = None;
        self.active_path = None;
        self.card_focused_flag.set(false);
        if was_visible {
            self.visible = false;
            self.loading = false;
            self.loaded = None;
            self.card_bounds.set(None);
            self.outer_bounds.set(None);
            self.body_bounds.set(None);
            #[cfg(feature = "shot")]
            self.header_buttons.borrow_mut().clear();
            crate::motion::clear_preview_hover_overlay(cx.entity_id());
            crate::diagram_view::finish_peek_paint_frame(cx.entity_id(), None, cx);
            self.sync_preview_images(cx);
            cx.notify();
        }
        if let Some(w) = window
            && let Some(fh) = ret
            && (was_card_focused || force_unpin)
            && fh.is_rendered(w)
        {
            w.focus(&fh, cx);
        }
        was_visible
    }

    pub(crate) fn focus_card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.visible {
            return false;
        }
        self.leave_timer = None;
        if !self.card_focus.is_focused(window)
            && self.return_focus.as_ref().is_none_or(|fh| !fh.is_rendered(window))
        {
            self.return_focus = window.focused(cx);
        }
        self.card_focused_flag.set(true);
        window.focus(&self.card_focus, cx);
        cx.notify();
        true
    }

    pub(crate) fn toggle_card_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.visible {
            return false;
        }
        if self.card_focus.is_focused(window) {
            self.card_focused_flag.set(false);
            if let Some(fh) = &self.return_focus
                && fh.is_rendered(window)
            {
                window.focus(fh, cx);
            }
            cx.notify();
            return true;
        }
        self.focus_card(window, cx)
    }

    pub(crate) fn step_preview_size(&mut self, delta: i16, cx: &mut Context<Self>) {
        let cur = self.preview_size;
        let next = if delta == 0 {
            crate::settings::PREVIEW_SIZE_DEFAULT
        } else {
            (cur as i16 + delta)
                .clamp(crate::settings::PREVIEW_SIZE_MIN as i16, crate::settings::PREVIEW_SIZE_MAX as i16) as u16
        };
        if next == cur {
            return;
        }
        if let Err(e) = crate::settings::save_preview_size(&self.host.settings_path, next) {
            (self.host.on_toast)(marklore_core::i18n::tf!("保存设置失败：{e}", e => e), cx);
        }
        self.apply_settings(self.style.clone(), next, cx);
    }

    pub(crate) fn copy_selection(peek: &Entity<Self>, cx: &mut App) -> Option<String> {
        let text = {
            let pk = peek.read(cx);
            let loaded = pk.loaded.as_ref()?;
            if loaded.drag_frames.get() > 0 {
                loaded.drag_selection_to(loaded.drag_pos.get());
            }
            let sel = loaded.selection.borrow().clone()?;
            interact::extract_selected_text(&loaded.doc, &sel)
        };
        if text.is_empty() {
            return None;
        }
        crate::editor::copy_text_or_test(&text, cx);
        Some(text)
    }

    fn scroll_card(peek: &Entity<Self>, dir: PreviewScrollDir, cx: &mut App) {
        let notify_id = {
            let pk = peek.read(cx);
            let view_h = pk
                .loaded
                .as_ref()
                .map(|l| f32::from(l.list.viewport_bounds().size.height))
                .unwrap_or(0.0)
                .max(pk.card_viewport_h.get());
            let Some(loaded) = &pk.loaded else {
                return;
            };
            let step = (view_h * 0.85).max(space::S6);
            match dir {
                PreviewScrollDir::Up => loaded.list.scroll_by(px(-48.0)),
                PreviewScrollDir::Down => loaded.list.scroll_by(px(48.0)),
                PreviewScrollDir::PageUp => loaded.list.scroll_by(px(-step)),
                PreviewScrollDir::PageDown => loaded.list.scroll_by(px(step)),
                PreviewScrollDir::Home => {
                    loaded.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.0) });
                }
                PreviewScrollDir::End => {
                    let last = loaded.doc.blocks.len().saturating_sub(1);
                    loaded.list.scroll_to_reveal_item(last);
                    loaded.list.scroll_by(px(view_h * 2.0));
                }
            }
            loaded.user_scrolled.set(true);
            loaded.align_pending.set(false);
            pk.card_view_id()
        };
        cx.notify(notify_id);
    }

    pub(crate) fn select_all(peek: &Entity<Self>, cx: &mut App) {
        let notify_id = {
            let pk = peek.read(cx);
            let Some(loaded) = &pk.loaded else {
                return;
            };
            let Some(all) = interact::full_doc_selection(&loaded.doc) else {
                return;
            };
            *loaded.selection.borrow_mut() = Some(all);
            pk.card_view_id()
        };
        cx.notify(notify_id);
    }

    pub(crate) fn open_link_dest(
        &mut self,
        note_path: PathBuf,
        dest: &str,
        disposition: OpenDisposition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pinned {
            self.dismiss(false, None, cx);
        }
        let in_card = self.pinned && disposition == OpenDisposition::Default;
        match resolve_link(&note_path, dest) {
            ResolvedLink::Heading { anchor } if in_card => {
                self.navigate_pinned_in_place(note_path, PeekLocation::Anchor(anchor), cx);
            }
            ResolvedLink::Note { path, anchor, .. } if in_card => {
                self.navigate_pinned_in_place(path, PeekLocation::Anchor(anchor.unwrap_or_default()), cx);
            }
            ResolvedLink::Heading { anchor } => {
                let cb = self.host.on_open_note.clone();
                window.defer(cx, move |w, cx| cb(note_path, Some(anchor), disposition, w, cx));
            }
            ResolvedLink::Note { path, anchor, .. } => {
                let cb = self.host.on_open_note.clone();
                window.defer(cx, move |w, cx| cb(path, anchor, disposition, w, cx));
            }
            _ => {
                let cb = self.host.on_open_link.clone();
                let dest = dest.to_string();
                window.defer(cx, move |w, cx| cb(note_path, dest, disposition, w, cx));
            }
        }
    }

    pub(crate) fn open_diagram_viewer(
        &mut self,
        compiled: Rc<crate::diagram_view::Compiled>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pinned {
            self.dismiss(false, None, cx);
        }
        let cb = self.host.on_open_diagram.clone();
        window.defer(cx, move |w, cx| cb(compiled, w, cx));
    }

    #[cfg(feature = "shot")]
    pub(crate) fn scroll_by_dy(&self, dy: f32, _window: &mut Window, cx: &mut App) {
        if let Some(loaded) = &self.loaded {
            loaded.user_scrolled.set(true);
            loaded.align_pending.set(false);
            loaded.list.scroll_by(px(dy));
            cx.notify(self.card_view_id());
        }
    }

    pub(crate) fn open_current(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_deleted {
            return;
        }
        let on_open = self.on_open.clone();
        let active_path = self.active_path.clone();
        let href = self.href.clone();
        let anchor = self.current_anchor_str().map(str::to_owned);
        self.dismiss(true, None, cx);
        if let (Some(cb), Some(path)) = (on_open, active_path.clone()) {
            window.defer(cx, move |w, cx| cb(path, disposition, w, cx));
            return;
        }
        if let Some((base, href)) = href.filter(|(_, href)| !href.is_empty()) {
            let cb = self.host.on_open_link.clone();
            window.defer(cx, move |w, cx| cb(base, href, disposition, w, cx));
            return;
        }
        if let Some(path) = active_path {
            let cb = self.host.on_open_note.clone();
            window.defer(cx, move |w, cx| cb(path, anchor, disposition, w, cx));
        }
    }

    pub(crate) fn toggle_section(&mut self, s: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded
            && let Some(sec) = loaded.sections.list.get(s)
        {
            let key = sec.key.clone();
            if !loaded.folded_sections.remove(&key) {
                loaded.folded_sections.insert(key);
            }
            loaded.refresh_last_visible();
            loaded.user_scrolled.set(true);
            loaded.align_pending.set(false);
            // Rows folded away paint nothing that would replace their texts.
            loaded.painted_flats.borrow_mut().keep(|_| false);
            loaded.target_bounds.set(None);
            loaded.list.remeasure();
            cx.notify();
        }
    }

    pub(crate) fn toggle_details(&mut self, path: &TextPath, default_folded: bool, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            let next = !loaded.details_folds.get(path).copied().unwrap_or(default_folded);
            loaded.details_folds.insert(path.clone(), next);
            loaded.painted_flats.borrow_mut().keep(|block| block != path.block);
            if loaded.target_row() == Some(path.block) {
                loaded.target_bounds.set(None);
            }
            if path.block < loaded.list.item_count() {
                loaded.list.remeasure_items(path.block..path.block + 1);
            }
            cx.notify();
        }
    }

    pub(crate) fn toggle_prop_unfolded(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            loaded.prop_unfolded = !loaded.prop_unfolded;
            if block_ix < loaded.list.item_count() {
                loaded.list.remeasure_items(block_ix..block_ix + 1);
            }
            cx.notify();
        }
    }

    pub(crate) fn toggle_prop_more(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            loaded.prop_more_open = !loaded.prop_more_open;
            if block_ix < loaded.list.item_count() {
                loaded.list.remeasure_items(block_ix..block_ix + 1);
            }
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn trim_for_background(&mut self, cx: &mut App) {
        self.cache.clear();
        self.formulas.borrow_mut().clear();
        self.sync_preview_images(cx);
        if let Some(store) = &self.images {
            store.update(cx, |s, cx| s.release_bitmaps(cx));
        }
    }
}

fn insert_cache_bundle(cache: &mut Vec<PreviewBundle>, bundle: PreviewBundle) {
    cache.retain(|e| e.key != bundle.key && e.note_key != bundle.note_key);
    cache.push(bundle);
    while cache.len() > CACHE_CAP {
        cache.remove(0);
    }
}

impl Editor {
    pub(crate) fn preview_holds_grant_dialog(&self, cx: &App) -> bool {
        self.note_peek().is_some_and(|pk| pk.read(cx).holds_grant_dialog())
    }

    pub(crate) fn preview_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.note_peek().and_then(|pk| pk.read(cx).card_bounds())
    }

    pub(crate) fn preview_contains(&self, pos: Point<Pixels>, cx: &App) -> bool {
        self.note_peek().is_some_and(|pk| pk.read(cx).contains_pointer(pos))
    }

    pub(crate) fn is_preview_visible(&self, cx: &App) -> bool {
        self.note_peek().is_some_and(|pk| pk.read(cx).is_visible())
    }

    #[allow(dead_code)]
    pub(crate) fn is_preview_pinned(&self, cx: &App) -> bool {
        self.note_peek().is_some_and(|pk| pk.read(cx).is_pinned())
    }

    pub(crate) fn on_preview_selection_changed(&mut self) {
        let ranged = self.sel().is_some();
        if ranged || self.prose_peek.had_range_sel {
            self.prose_peek.selected_at = Some(Instant::now());
        }
        self.prose_peek.had_range_sel = ranged;
    }

    fn selection_near_pointer(&self, pos: Point<Pixels>) -> bool {
        let Some((s, e)) = self.sel() else {
            return false;
        };
        for (path, (bounds, lay)) in &self.painted {
            if *path < s.path || *path > e.path {
                continue;
            }
            if let Some(r) = self.selected_in(path) {
                for b in lay.rects(r.start..r.end.min(lay.len())) {
                    let wb = Bounds {
                        origin: bounds.origin + b.origin,
                        size: b.size,
                    };
                    if f32::from(pos.x) >= f32::from(wb.left()) - SELECTION_NEAR
                        && f32::from(pos.x) <= f32::from(wb.right()) + SELECTION_NEAR
                        && f32::from(pos.y) >= f32::from(wb.top()) - SELECTION_NEAR
                        && f32::from(pos.y) <= f32::from(wb.bottom()) + SELECTION_NEAR
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn preview_wait_ms(&self, pos: Point<Pixels>, ctrl: bool) -> Option<Duration> {
        let mode = crate::settings::current().link_preview;
        if mode == LinkPreviewMode::Off || (mode == LinkPreviewMode::Ctrl && !ctrl) {
            return None;
        }
        if self.dragging || self.selection_near_pointer(pos) {
            return None;
        }
        if let Some(t) = self.prose_peek.selected_at {
            let elapsed = t.elapsed();
            if elapsed < SELECTION_QUIET {
                return Some(SELECTION_QUIET - elapsed);
            }
        }
        Some(Duration::ZERO)
    }

    fn arm_link_preview(
        &mut self,
        hit: HoveredLink,
        pos: Point<Pixels>,
        delay: Duration,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let same_as_hovered = self
            .prose_peek
            .hovered
            .as_ref()
            .is_some_and(|h| h.path == hit.path && h.range == hit.range);
        if same_as_hovered
            && let Some(pk) = self.note_peek().cloned()
            && pk.read(cx).has_leave_timer()
        {
            pk.update(cx, |p, _| p.cancel_leave());
        }
        self.prose_peek.prefetch_task = None;
        if !same_as_hovered && self.note_peek().is_some_and(|pk| pk.read(cx).is_prose_active()) {
            // Keep an already-open prose preview alive while the pointer merely
            // brushes past another link on its way to the card (ProseFocus stays
            // open; ProseHover uses its leave grace). Switching happens only if
            // the pointer rests on the new link for `delay`.
            self.schedule_preview_leave(cx);
        }
        self.prose_peek.hovered = Some(hit.clone());
        self.prose_peek.rest_from = Some(pos);
        self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
        let key = hover_key(&hit);
        self.mark_hover(
            |h, now| {
                h.enter(key.clone(), &hit.dest, now);
                h.dwell(&key, now, delay);
                true
            },
            cx,
        );
        let gen_id = self.prose_peek.hover_gen;
        if delay > CTRL_DELAY {
            let prefetch_hit = hit.clone();
            self.prose_peek.prefetch_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CTRL_DELAY).await;
                let _ = this.update(cx, |ed, cx| {
                    ed.prefetch_link_preview(prefetch_hit, gen_id, cx);
                });
            }));
        }
        self.prose_peek.pending = Some(list_peek::after_rest(delay, Some(ContentsSurface::Page), window, cx, move |this, pointer, window, cx| {
            let _ = this.update(cx, |ed, cx| {
                if ed.prose_peek.hover_gen != gen_id {
                    return;
                }
                let Some(cur) = pointer.and_then(|at| ed.preview_link_at(at, cx))
                    .filter(|h| h.path == hit.path && h.range == hit.range && h.dest == hit.dest)
                else {
                    ed.end_link_wait(cx);
                    return;
                };
                if let Some(extra) = ed.prose_peek.selected_at.and_then(|t| SELECTION_QUIET.checked_sub(t.elapsed())) {
                    if !extra.is_zero() {
                        ed.arm_link_preview(hit, pos, extra, window, cx);
                        return;
                    }
                }
                ed.prose_peek.pending = None;
                ed.prose_peek.prefetch_task = None;
                ed.prose_peek.opened_by_focus = false;
                ed.show_link_preview(cur, PeekTrigger::ProseHover, cx);
            });
        }));
    }

    fn prefetch_link_preview(&mut self, hit: HoveredLink, gen_id: u64, cx: &mut Context<Self>) {
        self.prose_peek.prefetch_task = None;
        if self.prose_peek.hover_gen != gen_id || self.is_preview_visible(cx) {
            return;
        }
        let ResolvedLink::Note { path, .. } = resolve_link(&self.file, &hit.dest) else {
            return;
        };
        let is_self = !self.file.as_os_str().is_empty()
            && marklore_core::backlinks::same_path(&path, &self.file);
        if is_self {
            return;
        }
        let Some(pk) = self.note_peek().cloned() else {
            return;
        };
        let already_open = pk.read(cx).host.on_open_tab_doc.as_ref()(&path, false, cx).is_some();
        if already_open {
            return;
        }
        let (_, anchor_opt) = split_link(&hit.dest);
        let lib_root = self.library_root.clone();
        self.prose_peek.prefetch_task = pk.update(cx, |p, cx| {
            p.prefetch_disk(path, lib_root, anchor_opt, cx)
        });
    }

    #[cfg(feature = "shot")]
    pub(crate) fn trigger_link_preview_at(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let hit = self
            .link_at_point(pos)
            .ok_or_else(|| "no link at target position".to_string())?;
        if !is_preview_eligible(&hit.dest) {
            return Err(format!("link not eligible: {}", hit.dest));
        }
        self.dismiss_link_preview(false, cx);
        self.prose_peek.hovered = Some(hit.clone());
        self.prose_peek.rest_from = Some(pos);
        self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
        self.show_link_preview(hit, PeekTrigger::ProseHover, cx);
        Ok(())
    }

    fn show_link_preview(&mut self, hit: HoveredLink, trigger: PeekTrigger, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        let Some(pk) = self.note_peek().cloned() else {
            return;
        };
        let (_, anchor_opt) = split_link(&hit.dest);
        let need_source = anchor_opt
            .as_deref()
            .is_some_and(|a| parse_line_col_anchor(a).is_some());
        let live_self = Some(LivePreviewDoc::of(self, need_source));
        let host_file = self.file.clone();
        let lib_root = self.library_root.clone();
        let return_focus = Some(self.focus.clone());
        let footnotes = Arc::clone(&self.footnotes);
        let ref_defs = Arc::clone(self.doc.ref_defs_arc());
        let me = cx.entity_id();
        pk.update(cx, |p, cx| {
            p.show_prose_link(
                &host_file,
                lib_root,
                &hit,
                PeekPlacement::InlineRect(hit.anchor_bounds),
                trigger,
                me,
                return_focus,
                live_self,
                Some((&footnotes, &ref_defs)),
                cx,
            );
        });
        if pk.read(cx).prose_card().is_some_and(|(owner, href)| owner == me && href == hit.dest) {
            self.watch_peek(cx);
            self.mark_hover(|h, now| h.opened(me, hover_key(&hit), &hit.dest, now), cx);
        }
    }

    /// Updates the link hover marks and repaints them when `f` changed them.
    pub(crate) fn mark_hover(&mut self, f: impl FnOnce(&mut LinkHover, Instant) -> bool, cx: &mut Context<Self>) {
        let changed = f(&mut self.prose_peek.mark.borrow_mut(), Instant::now());
        if changed && !self.prose_peek.mark.borrow().wake(cx) {
            cx.notify();
        }
    }

    /// Follows the preview card: a closed or retargeted card takes its
    /// source link's mark away, and a backlinks entry or a row of the index
    /// page stays lit while its card is open.
    pub(crate) fn watch_peek(&mut self, cx: &mut Context<Self>) {
        if self.prose_peek.peek_sub.is_some() {
            return;
        }
        let Some(pk) = self.note_peek().cloned() else { return };
        self.prose_peek.peek_sub = Some(cx.observe(&pk, |ed, pk, cx| {
            let (href, row, contents) = {
                let p = pk.read(cx);
                (p.prose_card(), p.list_row(), p.contents_row(cx.entity_id()).map(str::to_owned))
            };
            ed.mark_hover(|h, now| h.sync_card(href.as_ref().map(|(o, s)| (*o, s.as_str())), now), cx);
            let bl = match row {
                Some(PeekListRow::Backlink(b, e)) => Some((b, e)),
                _ => None,
            };
            if ed.prose_peek.backlink_src != bl || ed.prose_peek.contents_src != contents {
                let was_bc = ed.prose_peek.contents_src.as_deref().is_some_and(|k| k.starts_with("breadcrumb:"));
                ed.prose_peek.backlink_src = bl;
                ed.prose_peek.contents_src = contents;
                if was_bc && ed.prose_peek.contents_src.is_none() {
                    ed.on_breadcrumb_peek_closed(cx);
                }
                cx.notify();
            }
        }));
    }

    pub(crate) fn on_preview_pointer_move(
        &mut self,
        ev: &MouseMoveEvent,
        over_editor: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.preview_holds_grant_dialog(cx) {
            self.prose_peek.pending = None;
            if let Some(pk) = self.note_peek().cloned()
                && pk.read(cx).has_leave_timer()
            {
                pk.update(cx, |p, _| p.cancel_leave());
            }
            return false;
        }
        if self.preview_bounds(cx).is_some_and(|b| b.contains(&ev.position)) {
            self.prose_peek.pending = None;
            self.prose_peek.prefetch_task = None;
            self.mark_hover(|h, now| h.left(now), cx);
            if let Some(pk) = self.note_peek().cloned()
                && pk.read(cx).has_leave_timer()
            {
                pk.update(cx, |p, _| p.cancel_leave());
            }
            return true;
        }

        let mode = crate::settings::current().link_preview;
        let Some(hit) = (over_editor && mode != LinkPreviewMode::Off && ev.pressed_button.is_none())
            .then(|| self.preview_link_at(ev.position, cx)).flatten()
        else {
            self.prose_peek.dismissed_key = None;
            self.schedule_preview_leave(cx);
            return false;
        };

        if !is_preview_eligible(&hit.dest) {
            self.prose_peek.dismissed_key = None;
            self.schedule_preview_leave(cx);
            return false;
        }

        let key = (hit.path.clone(), hit.range.clone());
        if self.prose_peek.dismissed_key.as_ref() == Some(&key) {
            return true;
        }

        let same_link = self
            .prose_peek
            .hovered
            .as_ref()
            .is_some_and(|h| h.path == hit.path && h.range == hit.range);
        let prose_visible = self.note_peek().is_some_and(|pk| pk.read(cx).is_prose_active());
        if same_link && prose_visible {
            if let Some(pk) = self.note_peek().cloned() {
                pk.update(cx, |p, _| p.cancel_leave());
            }
            return true;
        }

        let ctrl = crate::keys::primary_or_ctrl(&ev.modifiers);
        if mode == LinkPreviewMode::Ctrl && !ctrl {
            self.schedule_preview_leave(cx);
            if !prose_visible {
                self.prose_peek.hovered = Some(hit);
                self.prose_peek.rest_from = Some(ev.position);
            }
            return true;
        }

        if same_link
            && self.prose_peek.pending.is_some()
            && self.prose_peek.rest_from.is_some_and(|from| {
                let dx = f32::from(ev.position.x - from.x);
                let dy = f32::from(ev.position.y - from.y);
                dx.hypot(dy) <= REST_SLOP
            })
        {
            return true;
        }

        if self.preview_wait_ms(ev.position, ctrl).is_none() {
            return true;
        }
        let delay = if mode == LinkPreviewMode::Ctrl || ctrl {
            CTRL_DELAY
        } else {
            DEFAULT_DELAY
        };
        if !prose_visible {
            self.prose_peek.opened_by_focus = false;
        }
        self.arm_link_preview(hit, ev.position, delay, window, cx);
        true
    }

    fn schedule_preview_leave(&mut self, cx: &mut Context<Self>) {
        self.mark_hover(|h, now| h.left(now), cx);
        self.prose_peek.pending = None;
        self.prose_peek.prefetch_task = None;
        let prose_active = self.note_peek().is_some_and(|pk| pk.read(cx).is_prose_active());
        if !prose_active {
            self.prose_peek.hovered = None;
            return;
        }
        if self.prose_peek.opened_by_focus {
            return;
        }
        if let Some(pk) = self.note_peek().cloned() {
            pk.update(cx, |p, cx| p.schedule_leave(cx));
        }
    }

    /// Ctrl went down or up with the pointer resting at `pointer` (`None`:
    /// outside the window).
    pub(crate) fn on_preview_modifiers_changed(
        &mut self,
        ctrl: bool,
        pointer: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mode = crate::settings::current().link_preview;
        if ctrl && pointer.is_none() {
            self.stop_hover_link_wait(cx);
            return;
        }
        if mode == LinkPreviewMode::Hover && ctrl && self.prose_peek.pending.is_some() && !self.is_preview_visible(cx) {
            // Ctrl down during the dwell: the card opens after at most
            // `CTRL_DELAY`, the underline filling on from where it is.
            let now = Instant::now();
            let dwell = self.prose_peek.mark.borrow().dwell_left(now);
            if let (Some(hit), Some(pos), Some((filled, left))) =
                (self.prose_peek.hovered.clone(), self.prose_peek.rest_from, dwell)
                && left > CTRL_DELAY
            {
                self.arm_link_preview(hit, pos, CTRL_DELAY, window, cx);
                self.prose_peek.mark.borrow_mut().resume(filled, now);
            }
        }
        if mode != LinkPreviewMode::Ctrl {
            return;
        }
        if !ctrl {
            self.stop_hover_link_wait(cx);
            return;
        }
        if self.is_preview_visible(cx) || self.prose_peek.pending.is_some() {
            return;
        }
        // The link the pointer came to rest on, if the text under it is still that link.
        if let (Some(pos), Some(rested)) = (pointer, self.prose_peek.hovered.as_ref())
            && let Some(hit) = self.preview_link_at(pos, cx)
            && hit.path == rested.path
            && hit.range == rested.range
            && is_preview_eligible(&hit.dest)
        {
            self.prose_peek.dismissed_key = None;
            self.arm_link_preview(hit, pos, CTRL_DELAY, window, cx);
        }
    }

    /// Stop a pointer wait in either mode, preserving keyboard focus and the hovered link.
    pub(crate) fn stop_hover_link_wait(&mut self, cx: &mut Context<Self>) {
        if self.prose_peek.pending.is_none() || self.prose_peek.focused_link.is_some() {
            return;
        }
        self.end_link_wait(cx);
    }

    /// A link is being opened: its preview must not follow, not even when the
    /// pointer stays on it.
    pub(crate) fn stop_link_preview_wait(&mut self, cx: &mut Context<Self>) {
        if let Some(hit) = &self.prose_peek.hovered {
            self.prose_peek.dismissed_key = Some((hit.path.clone(), hit.range.clone()));
        }
        if self.prose_peek.pending.is_some() {
            self.end_link_wait(cx);
        }
    }

    fn end_link_wait(&mut self, cx: &mut Context<Self>) {
        self.prose_peek.pending = None;
        self.prose_peek.prefetch_task = None;
        self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
        self.mark_hover(|h, now| h.left(now), cx);
    }

    pub(crate) fn dismiss_link_preview(&mut self, remember_dismissed: bool, cx: &mut Context<Self>) {
        if remember_dismissed {
            if let Some(hit) = &self.prose_peek.hovered {
                self.prose_peek.dismissed_key = Some((hit.path.clone(), hit.range.clone()));
            }
        } else {
            self.prose_peek.hovered = None;
            self.prose_peek.rest_from = None;
        }
        self.prose_peek.pending = None;
        self.prose_peek.prefetch_task = None;
        self.prose_peek.opened_by_focus = false;
        self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
        self.mark_hover(|h, now| h.clear(now), cx);
        if let Some(pk) = self.note_peek().cloned()
            && pk.read(cx).needs_dismiss()
        {
            pk.update(cx, |p, cx| {
                p.dismiss(false, None, cx);
            });
        }
    }

    pub(crate) fn step_focused_link(&mut self, backward: bool, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let links = interact::collect_note_links(
            &self.doc,
            |ix| self.folded_away(ix) || (self.modes.is_read() && self.footnotes.is_def_block(ix)),
            |_, def| def,
        );
        let cur = self
            .prose_peek
            .focused_link
            .as_ref()
            .and_then(|fl| links.iter().position(|l| l == fl));
        let Some(next_ix) = interact::step_link_index(cur, links.len(), backward) else {
            return false;
        };
        let link = links[next_ix].clone();
        self.prose_peek.focused_link = Some(link.clone());
        self.list.scroll_to_reveal_item(link.path.block);
        let same_open = self.note_peek().is_some_and(|pk| pk.read(cx).is_prose_active())
            && self
                .prose_peek
                .hovered
                .as_ref()
                .is_some_and(|h| h.path == link.path && h.range == link.range);
        if !same_open {
            if self.is_preview_visible(cx) {
                self.dismiss_link_preview(false, cx);
            }
            if crate::settings::current().link_preview != LinkPreviewMode::Off
                && is_preview_eligible(&link.dest)
            {
                let key = (link.path.clone(), link.range.clone());
                self.mark_hover(|h, now| h.enter(key, &link.dest, now), cx);
                let hit_link = link.clone();
                self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
                let gen_id = self.prose_peek.hover_gen;
                self.prose_peek.pending = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(FOCUS_DELAY).await;
                    let _ = this.update(cx, |ed, cx| {
                        if ed.prose_peek.hover_gen != gen_id
                            || ed.prose_peek.focused_link.as_ref() != Some(&hit_link)
                        {
                            return;
                        }
                        let anchor_bounds = ed
                            .painted
                            .get(&hit_link.path)
                            .and_then(|(b, lay)| {
                                lay.rects(hit_link.range.clone()).into_iter().next().map(|r| Bounds {
                                    origin: b.origin + r.origin,
                                    size: r.size,
                                })
                            })
                            .or_else(|| ed.list.bounds_for_item(hit_link.path.block))
                            .unwrap_or_else(|| {
                                let vb = ed.list.viewport_bounds();
                                Bounds { origin: vb.origin, size: size(px(space::S6), px(space::S5)) }
                            });
                        let hit = HoveredLink {
                            path: hit_link.path,
                            range: hit_link.range,
                            dest: hit_link.dest,
                            title: String::new(),
                            anchor_bounds,
                        };
                        ed.prose_peek.pending = None;
                        ed.prose_peek.hovered = Some(hit.clone());
                        ed.prose_peek.opened_by_focus = true;
                        ed.show_link_preview(hit, PeekTrigger::ProseFocus, cx);
                    });
                }));
            }
        }
        cx.notify();
        true
    }

    pub(crate) fn open_focused_link(&mut self, disposition: OpenDisposition, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(link) = self.prose_peek.focused_link.clone() else {
            return false;
        };
        self.dismiss_link_preview(true, cx);
        self.open_link(&link.dest, disposition, window, cx);
        true
    }

    pub(crate) fn clear_focused_link(&mut self, cx: &mut Context<Self>) {
        if self.prose_peek.focused_link.take().is_some() || self.prose_peek.opened_by_focus {
            self.prose_peek.opened_by_focus = false;
            self.mark_hover(|h, now| h.left(now), cx);
            cx.notify();
        }
    }

    pub(crate) fn dismiss_link_preview_and_refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hit) = &self.prose_peek.hovered {
            self.prose_peek.dismissed_key = Some((hit.path.clone(), hit.range.clone()));
        }
        self.prose_peek.pending = None;
        self.prose_peek.prefetch_task = None;
        self.prose_peek.opened_by_focus = false;
        self.prose_peek.hover_gen = self.prose_peek.hover_gen.wrapping_add(1);
        if let Some(pk) = self.note_peek().cloned() {
            pk.update(cx, |p, cx| {
                p.dismiss(true, Some(window), cx);
            });
        }
    }
}

fn hover_key(hit: &HoveredLink) -> HoverKey {
    (hit.path.clone(), hit.range.clone())
}

pub(super) const ZOOM_OUT_TIP: &str = "减小预览字号（-1 px）"; // i18n-key
pub(super) const ZOOM_RESET_TIP: &str = "重置预览字号"; // i18n-key
pub(super) const ZOOM_IN_TIP: &str = "增大预览字号（+1 px）"; // i18n-key

fn render_peek_card_body(
    peek: &Entity<NotePeek>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let body = peek.read(cx).render_card_body_part(peek, window, cx)?;
    let (left, top, card_w, card_h, preview_size, hover_list, raw_body) = body;
    let body_el = if let Some(preview_list) = hover_list {
        crate::motion::preview_hover_host(peek, preview_list, raw_body, window, cx)
    } else {
        raw_body
    };
    Some(peek.read(cx).render_card_panel(peek, left, top, card_w, card_h, preview_size, body_el, window, cx))
}

pub(crate) fn render_peek_card(
    peek: &Entity<NotePeek>,
    _window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let pk = peek.read(cx);
    pk.visible.then(|| {
        // Beside the card's view, not in it: a view drawn again has those it is in
        // drawn again too.
        let place = || gpui::StyleRefinement::default().absolute().size_0();
        div()
            .absolute()
            .size_0()
            .child(pk.card_view.clone().cached(place()))
            .child(pk.arrival_view.clone().cached(place()))
            .into_any_element()
    })
}

#[cfg(test)]
mod tests;
