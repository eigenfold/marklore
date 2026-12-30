//! The editor: a note as a virtualised list of blocks (ARCHITECTURE.md L15), one
//! caret in one text block, every edit going through the tree (L1), Windows
//! input methods through GPUI's input handler on the caret's block, and
//! saving through `Document::save` (L2).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase, Entity, EntityInputHandler, FocusHandle, KeyBinding,
    ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ScrollEvent, UTF16Selection, Window, actions, canvas, div, list, px,
};
use marklore_core::edit::{ATOM, Caret, Flat, Landing, Step, TextPath};
use marklore_core::select::ordered;
use marklore_core::formula::{has_source, map_offset, picked};
use marklore_core::{Block, Document, Inline, RawKind};

use crate::textblock::{BlockLayout, Formulas, TextBlock, TextStyle};

#[path = "editor_clipboard.rs"]
mod clipboard;
pub(crate) use clipboard::*;

mod keys;

#[path = "editor_outline_step.rs"]
mod outline_step;
pub(crate) use outline_step::*;

mod render;
pub(crate) use render::{EditorHost, ViewportChange};

#[path = "editor_savebase.rs"]
mod savebase;
use savebase::SaveBaseline;
#[cfg(test)]
#[path = "editor_state_tests.rs"]
pub(crate) mod state_tests;
#[cfg(all(test, feature = "shot"))]
#[path = "editor_raw_inner_tests.rs"]
mod raw_inner_tests;

#[path = "editor_events.rs"]
mod events;
pub(crate) use events::*;

#[path = "hitmap.rs"]
pub(crate) mod hitmap;

#[path = "toolbar.rs"]
pub(crate) mod toolbar;

actions!(
    gate,
    [
        Backspace, Delete, Left, Right, Up, Down, Home, End, PageUp, PageDown, Enter, ShiftEnter, ModEnter, Tab, ShiftTab, Save, SelectLeft, SelectRight, SelectUp,
        SelectDown, SelectHome, SelectEnd, DocStart, DocEnd, SelectAll, Copy, Cut, Paste, WordLeft, WordRight,
        SelectWordLeft, SelectWordRight, DeleteWordLeft, DeleteWordRight, Undo, Redo, ZoomIn, ZoomOut, ZoomReset,
        OpenFind, FindNext, FindPrev, CloseFind, EditLink, ToggleBold, ToggleItalic, SelectDocStart, SelectDocEnd, ParaUp, ParaDown,
        SelectParaUp, SelectParaDown
    ]
);

pub fn bind_keys(cx: &mut App) {
    crate::images::init_grants(cx);
    crate::dialog::bind_keys(cx);
    let c = Some("Editor");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("up", Up, c),
        KeyBinding::new("down", Down, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("ctrl-home", DocStart, c),
        KeyBinding::new("ctrl-end", DocEnd, c),
        KeyBinding::new("ctrl-shift-home", SelectDocStart, c),
        KeyBinding::new("ctrl-shift-end", SelectDocEnd, c),
        KeyBinding::new("ctrl-up", ParaUp, c),
        KeyBinding::new("ctrl-down", ParaDown, c),
        KeyBinding::new("ctrl-shift-up", SelectParaUp, c),
        KeyBinding::new("ctrl-shift-down", SelectParaDown, c),
        KeyBinding::new("ctrl-left", WordLeft, c),
        KeyBinding::new("ctrl-right", WordRight, c),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
        KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
        KeyBinding::new("ctrl-delete", DeleteWordRight, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-c", Copy, c),
        KeyBinding::new("ctrl-insert", Copy, c),
        KeyBinding::new("ctrl-x", Cut, c),
        KeyBinding::new("shift-delete", Cut, c),
        KeyBinding::new("ctrl-v", Paste, c),
        KeyBinding::new("shift-insert", Paste, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("shift-enter", ShiftEnter, c),
        KeyBinding::new("ctrl-enter", ModEnter, c),
        KeyBinding::new("tab", Tab, c),
        KeyBinding::new("shift-tab", ShiftTab, c),
        KeyBinding::new("ctrl-s", Save, c),
        KeyBinding::new("ctrl-z", Undo, c),
        KeyBinding::new("ctrl-y", Redo, c),
        KeyBinding::new("ctrl-shift-z", Redo, c),
        KeyBinding::new("ctrl-=", ZoomIn, c),
        KeyBinding::new("ctrl-shift-=", ZoomIn, c),
        KeyBinding::new("ctrl-+", ZoomIn, c),
        KeyBinding::new("ctrl--", ZoomOut, c),
        KeyBinding::new("ctrl-0", ZoomReset, c),
        KeyBinding::new("ctrl-f", OpenFind, c),
        KeyBinding::new("f3", FindNext, c),
        KeyBinding::new("shift-f3", FindPrev, c),
        KeyBinding::new("escape", CloseFind, c),
        KeyBinding::new("ctrl-k", EditLink, c),
        KeyBinding::new("ctrl-b", ToggleBold, c),
        KeyBinding::new("ctrl-i", ToggleItalic, c),
    ]);
    crate::mathpop::bind_keys(cx);
    crate::source::bind_keys(cx);
    crate::bubble::bind_keys(cx);
    toolbar::bind_keys(cx);
}

pub(crate) use crate::undo::Snapshot;
use crate::undo::Kind;

struct Composition {
    before: Snapshot,
    joins_display_edit: bool,
}

pub struct Editor {
    pub doc: Document,
    pub(crate) file: PathBuf,
    pub(crate) diff_offsets: Option<crate::diffview::Offsets>,
    pub(crate) ai_marks: crate::aimarks::EditorMarks,
    pub focus: FocusHandle,
    pub list: ListState,
    pub scrollbar: Rc<crate::scrollbar::Scrollbar>,
    pub smooth_scroll: Rc<crate::smooth_scroll::SmoothScroller>,
    /// Bring the caret into view at the next paint (2: set this frame; 1:
    /// the caret's block was not painted, reveal the block instead).
    pub reveal: u8,
    /// The caret sits at the end of a wrapped line rather than at the start
    /// of the next (after End): the same offset, shown upstream.
    pub upstream: bool,
    /// Section indent and spacing of each top-level block (`sections.rs`).
    pub(crate) places: Vec<crate::sections::Place>,
    pub caret: Caret,
    /// Where the selection started (`None`: no selection); it may be in
    /// another block than the caret.
    pub anchor: Option<Caret>,
    /// A double-click picked an inline formula as a selection unit.
    picked_inline: bool,
    /// The left button went down in the text and is still down.
    pub(crate) dragging: bool,
    /// Where the pointer is while a drag is above or below the note's view
    /// (the view scrolls that way, the selection following).
    pub(crate) autoscroll: Option<Point<Pixels>>,
    autoscroll_frame: bool,
    /// The IME composition in the caret's block.
    pub marked: Option<Range<usize>>,
    composition_before: Option<Composition>,
    /// Every text block painted in the last frame, where and as laid out
    /// (scripts find text on screen with it).
    pub painted: std::collections::HashMap<TextPath, (Bounds<Pixels>, Rc<BlockLayout>)>,
    /// `doc_rev` that `painted` and the preview hit maps belong to (`u64::MAX` while painting).
    /// Other modules ask `paint_shows_doc`, `paint_is_stale` or `hit_is_stale`.
    painted_doc_rev: u64,
    /// Layout and bounds of the caret's block as last painted.
    pub active: Option<(Bounds<Pixels>, Rc<BlockLayout>)>,
    pub formulas: Formulas,
    pub(crate) images: Entity<crate::images::ImageStore>,
    pub(crate) viewport_h: f32,
    pub(crate) list_layout_h: Rc<std::cell::Cell<f32>>,
    pub(crate) last_list_w: f32,
    pub style: TextStyle,
    pub editable: bool,
    /// Unsaved edits. Written only here, through the save-baseline methods (`set_dirty`,
    /// `refresh_dirty`, ...), as is `doc_rev`.
    dirty: bool,
    baseline: SaveBaseline,
    pub(crate) library_root: Option<PathBuf>,
    /// The top-level block holding a formula open for in-place editing (L6).
    pub(crate) open_block: Option<usize>,
    /// The formula a click last opened in place, and its source (a double click).
    pub(crate) opened: Option<(TextPath, Range<usize>)>,
    /// The formula being edited in its popover (`mathpop.rs`).
    pub(crate) math_pop: Option<crate::mathpop::MathPop>,
    /// A formula pressed with the button still down: its ends, and whether
    /// the mouse has dragged from it.
    pub(crate) pressed: Option<crate::quoteedit::PressedRange>,
    /// Undo and redo (Ctrl+Z, Ctrl+Y).
    pub(crate) undo: crate::undo::UndoLog,
    pub(crate) status: String,
    backend: &'static str,
    pub body_size: u16,
    settings_path: PathBuf,
    pub zoom_pin: Option<Pixels>,
    zoom_pin_tries: u8,
    doc_rev: u64,
    pub(crate) places_rev: u64,
    places_cache: crate::sections::PlacesCache,
    pub find: Option<crate::find::FindState>,
    pub find_input: Entity<crate::find::FindInput>,
    pub(crate) link_box: Option<crate::linkbox::LinkBoxState>,
    pub(crate) link_input: Entity<crate::find::FindInput>,
    pub(crate) prop_card: crate::propcard::PropCardState,
    pub(crate) prop_key_input: Entity<crate::find::FindInput>,
    pub(crate) prop_value_input: Entity<crate::find::FindInput>,
    pub(crate) modal_dialog: Option<crate::dialog::ModalDialog>,
    shell_modal_open: bool,
    pub(crate) chrome_insets: Rc<std::cell::Cell<crate::shell_style::ChromeInsets>>,
    pub(crate) note_top_inset: Pixels,
    pub(crate) dialog_focus: crate::dialog::DialogFocus,
    pub ctx_menu: Option<crate::ctxmenu::ContextMenuState>,
    /// Every table drawn in the last frame: its rows and columns, for the
    /// context menu's table entries.
    pub(crate) table_hits: crate::rawdraw::TableHits,
    /// Resizing and aligning images (`imgedit.rs`).
    pub(crate) img_edit: crate::imgedit::ImgEdit,
    /// The tables shown sorted (`tablesort.rs`).
    pub(crate) table_sorts: crate::tablesort::TableSorts,
    pub(crate) link_hover: crate::links::LinkHoverState,
    /// Legacy shim for `indexview/actions.rs` (another branch); delegates via `cx.defer` to `EditorEvent::HeadingJump`.
    pub(crate) on_heading_jump: Option<Rc<dyn Fn(crate::history::NavAnchor, crate::history::NavAnchor, &mut Window, &mut App)>>,
    pub(crate) on_read_open_note: Option<Rc<dyn Fn(&std::path::Path, &App) -> Option<(String, bool)>>>,
    pub(crate) on_cached_folder: Option<Rc<dyn Fn(&std::path::Path, &App) -> Option<Vec<crate::indexview::FolderChild>>>>,
    /// Legacy shim for `indexview/*` callers (another branch); delegates via `cx.defer` to `EditorEvent::LibraryCreated`.
    pub(crate) on_library_created: Option<Rc<dyn Fn(PathBuf, &mut App)>>,
    shell_wired: bool,
    pub(crate) library_index: Option<Entity<crate::backlinks::LibraryIndex>>,
    pub(crate) backlinks: crate::backlinks::BacklinksState,
    pub(crate) link_picker: crate::linkpicker::LinkPickerState,
    pub(crate) prose_peek: crate::linkpreview::ProseLinkPeek,
    note_peek: Option<Entity<crate::linkpreview::NotePeek>>,
    _lib_sub: Option<gpui::Subscription>,
    focus_origin_subs: Option<(Vec<FocusHandle>, Vec<gpui::Subscription>)>,
    pub(crate) stored_marks: Option<marklore_core::Marks>,
    /// The column Up and Down keep (`vertical_x`), with the place of the text
    /// column, the caret and the note revision it is good for.
    goal_x: Option<(Pixels, (Pixels, Pixels), Caret, u64)>,
    pub(crate) bubble: crate::bubble::BubbleState,
    pub(crate) toolbar: toolbar::ToolbarState,
    pub(crate) color_picker: crate::colorpicker::ColorPickerState,
    pub(crate) color_input: Entity<crate::find::FindInput>,
    /// `leaveBlock` gap cursor before (`false`) or after (`true`) a top-level blockquote.
    pub(crate) quote_gap: Option<(usize, bool)>,
    /// Gap cursor before (`false`) or after (`true`) any non-text block (such as `MathDisplay`).
    pub(crate) block_gap: Option<(TextPath, bool)>,
    /// A block selected whole (code, a table, a fold, HTML: `Landing::Node`),
    /// with the caret and note revision it holds for (`node_selection`);
    /// `None` for the block: the whole note (Ctrl+A).
    node_sel: Option<(Option<TextPath>, Caret, u64)>,
    pub(crate) img_insert: crate::imginsert::ImageInsertState,
    pub(crate) math_edit: crate::mathedit::MathEditState,
    pub(crate) task_hits: Rc<RefCell<Vec<(TextPath, usize, Bounds<Pixels>)>>>,
    pub(crate) fold_hits: Rc<RefCell<Vec<(TextPath, Bounds<Pixels>)>>>,
    /// A selection of table cells, and the cell a press went down in (`tablecell.rs`).
    pub(crate) cells: crate::tablecell::CellState,
    pub(crate) outline_items: Rc<Vec<marklore_core::outline::OutlineItem>>,
    outline_rev: u64,
    pub(crate) outline_dirty: bool,
    outline_anchors_mode: crate::settings::OutlineAnchorsMode,
    /// Per top-level block, its outline contribution signature (`outline.rs`).
    outline_flags: Vec<marklore_core::outline::BlockOutlineSig>,
    /// The blocks the one edit since the outline was built touched, and at
    /// which `doc_rev`: an edit elsewhere leaves the outline as it was.
    outline_touch: Option<crate::sections::EditTouch>,
    last_spy_sent: Option<(u64, Option<usize>)>,
    pub(crate) breadcrumb: crate::breadcrumb::BreadcrumbState,
    pub(crate) outline_target: Option<OutlineJump>,
    last_show_breadcrumb: bool,
    last_cjk_emphasis: bool,
    /// The full-window diagram viewer, when open (`diagram_view.rs`).
    pub(crate) diagram_viewer: Option<crate::diagram_view::Viewer>,
    /// Read, Edit or Source, and the folds of Read mode (`modes.rs`).
    pub(crate) modes: crate::modes::ModeState,
    source_list: Option<(gpui::EntityId, ListState)>,
    pending_index_scroll: Option<crate::history::NavAnchor>,
    pub(crate) footnotes: std::sync::Arc<marklore_core::footnotes::FootnoteIndex>,
    pub(crate) footnotes_rev: u64,
    sel_edge: crate::quoteedit::SelEdge,
    pub(crate) footnote_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub(crate) index_view: Option<crate::indexview::IndexViewState>,
    index_title: Option<crate::indexview::TitleEditState>,
    pub(crate) locate: Option<crate::editsplit::LocationHighlight>,
    drag: crate::quoteedit::DragState,
    last_post_img_state: (bool, u64),
}

#[derive(Clone, Copy)]
pub(crate) enum NodeEdit {
    Delete,
    ReplaceBlock,
    ReplaceInline,
}

fn debug_bar_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MARKLORE_DEBUG").is_some_and(|v| v == "1"))
}

impl Editor {
    pub(crate) fn from_text(
        file: PathBuf, src: String, library_root: Option<PathBuf>, style: TextStyle, backend: &'static str,
        body_size: u16, settings_path: PathBuf, cx: &mut Context<Self>,
    ) -> Editor {
        let (doc, diff_offsets, round_trip_ok) = Self::open_checked_doc(&file, &src);
        let modes = crate::diffview::opening_checked(round_trip_ok, &src, diff_offsets.is_some());
        let editable = diff_offsets.is_none() && doc.editable();
        let first_text = doc.first_text_path();
        // A note of properties and no text opens with the caret below them.
        let initial_gap = (editable && first_text.is_none() && doc.has_frontmatter())
            .then(|| (TextPath::top(0), true));
        let initial_path = first_text
            .or_else(|| initial_gap.as_ref().map(|(p, _)| p.clone()))
            .or_else(|| (0..doc.blocks.len()).find_map(|b| doc.places_in(b).into_iter().next()))
            .unwrap_or(TextPath::top(0));
        let caret = Caret { path: initial_path, at: 0 };
        let font_px = f32::from(style.size);
        let places_settings_rev = crate::settings::revision();
        let (places_cache, places) = crate::sections::PlacesCache::init(&doc.blocks, font_px, places_settings_rev);
        let footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&doc));
        let initial_index_view = (diff_offsets.is_none() && crate::indexview::is_index_file(&file))
            .then(crate::indexview::IndexViewState::new);
        let list = ListState::new(doc.blocks.len(), ListAlignment::Top, px(crate::scrollbar::OVERDRAW))
            // Every block measured soon after opening, as Electron lays out
            // the whole note: the scrollbar then stays where the page is.
            .measure_in_idle_frames();
        let scrollbar = Rc::new(crate::scrollbar::Scrollbar::default());
        let smooth_scroll = Rc::new(crate::smooth_scroll::SmoothScroller::new(list.clone(), cx.weak_entity()));
        let status = if diff_offsets.is_some() {
            "read-only diff".to_string()
        } else if editable {
            format!("{} blocks; open+save is byte-identical: {}", doc.blocks.len(), modes.rich_ok)
        } else {
            "read-only: a block of this note does not read as one block".to_string()
        };
        let weak_ed = cx.weak_entity();
        let find_input = cx.new(|cx| crate::find::FindInput::new(style.clone(), weak_ed.clone(), cx));
        let link_ed = weak_ed.clone();
        let link_input = cx.new(|cx| {
            crate::find::FindInput::new_single_line(
                "link-input-box",
                "LinkInput",
                marklore_core::i18n::t("链接地址"),
                true,
                style.clone(),
                weak_ed.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(ed) = link_ed.upgrade() {
                        ed.update(cx, |e, cx| e.on_link_input_event(ev, window, cx));
                    }
                }),
                cx,
            )
        });
        let prop_key_ed = weak_ed.clone();
        let prop_key_input = cx.new(|cx| {
            crate::find::FindInput::new_single_line(
                "prop-key-input",
                "PropInput",
                marklore_core::i18n::t("属性名"),
                false,
                style.clone(),
                weak_ed.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(ed) = prop_key_ed.upgrade() {
                        ed.update(cx, |e, cx| e.on_prop_key_input_event(ev, window, cx));
                    }
                }),
                cx,
            )
        });
        let prop_val_ed = weak_ed.clone();
        let prop_value_input = cx.new(|cx| {
            crate::find::FindInput::new_single_line(
                "prop-val-input",
                "PropInput",
                marklore_core::i18n::t("属性值"),
                false,
                style.clone(),
                weak_ed.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(ed) = prop_val_ed.upgrade() {
                        ed.update(cx, |e, cx| e.on_prop_value_input_event(ev, window, cx));
                    }
                }),
                cx,
            )
        });
        let color_ed = weak_ed.clone();
        let color_input = cx.new(|cx| {
            crate::find::FindInput::new_single_line(
                "color-input-box",
                "ColorInput",
                "#RRGGBB",
                false,
                style.clone(),
                weak_ed.clone(),
                Rc::new(move |ev, window, cx| {
                    if let Some(ed) = color_ed.upgrade() {
                        ed.update(cx, |e, cx| e.on_color_input_event(ev, window, cx));
                    }
                }),
                cx,
            )
        });
        let dialog_focus = crate::dialog::DialogFocus::new(cx);
        let images = crate::images::ImageStore::new(weak_ed, cx);
        let outline_anchors_mode = crate::settings::current().outline_anchors;
        let outline_items = Rc::new(marklore_core::outline::extract_outline_with_anchors(
            &doc,
            outline_anchors_mode.to_core(),
            &std::collections::HashMap::new(),
        ));
        let outline_flags = crate::outline::outline_flags(&doc);
        let bc_title = marklore_core::breadcrumb::leading_h1_title(&doc);
        let bc_data = library_root.as_deref().and_then(|root| {
            marklore_core::breadcrumb::plain_breadcrumb_for_note(
                std::slice::from_ref(&root.to_path_buf()),
                &file,
                bc_title.as_deref(),
            )
        });
        let undo = crate::undo::UndoLog::with_doc(&doc, 1);
        let mut ed = Editor {
            doc,
            file,
            focus: cx.focus_handle(),
            list,
            scrollbar,
            smooth_scroll,
            caret,
            anchor: None,
            picked_inline: false,
            dragging: false,
            autoscroll: None,
            autoscroll_frame: false,
            reveal: 0,
            upstream: false,
            places,
            marked: None,
            composition_before: None,
            active: None,
            painted: Default::default(),
            painted_doc_rev: u64::MAX,
            formulas: Formulas::default(),
            images,
            viewport_h: 0.0,
            list_layout_h: Rc::new(std::cell::Cell::new(0.0)),
            last_list_w: 0.0,
            style,
            editable,
            dirty: false,
            baseline: SaveBaseline::new(src),
            library_root,
            open_block: None,
            opened: None,
            math_pop: None,
            pressed: None,
            undo,
            status,
            backend,
            body_size,
            settings_path,
            zoom_pin: None,
            zoom_pin_tries: 0,
            doc_rev: 1,
            places_rev: 1,
            places_cache,
            find: None,
            find_input,
            link_box: None,
            link_input,
            prop_card: crate::propcard::PropCardState::default(),
            prop_key_input,
            prop_value_input,
            modal_dialog: None,
            shell_modal_open: false,
            chrome_insets: Rc::new(std::cell::Cell::new(Default::default())),
            note_top_inset: px(0.0),
            dialog_focus,
            ctx_menu: None,
            table_hits: Default::default(),
            img_edit: Default::default(),
            table_sorts: Default::default(),
            link_hover: crate::links::LinkHoverState::new(cx),
            on_heading_jump: None,
            on_read_open_note: None,
            on_cached_folder: None,
            on_library_created: None,
            shell_wired: false,
            library_index: None,
            backlinks: crate::backlinks::BacklinksState::new(cx),
            link_picker: Default::default(),
            prose_peek: Default::default(),
            note_peek: None,
            _lib_sub: None,
            focus_origin_subs: None,
            stored_marks: None,
            goal_x: None,
            bubble: crate::bubble::BubbleState::new(cx),
            toolbar: toolbar::ToolbarState::default(),
            color_picker: crate::colorpicker::ColorPickerState::default(),
            color_input,
            quote_gap: None,
            block_gap: initial_gap,
            node_sel: None,
            img_insert: Default::default(),
            math_edit: Default::default(),
            task_hits: Default::default(),
            fold_hits: Default::default(),
            cells: Default::default(),
            outline_items,
            outline_rev: 1,
            outline_dirty: false,
            outline_anchors_mode,
            outline_flags,
            outline_touch: None,
            last_spy_sent: None,
            breadcrumb: crate::breadcrumb::BreadcrumbState {
                data: bc_data,
                last_title_cache: bc_title,
                ..Default::default()
            },
            outline_target: None,
            last_show_breadcrumb: crate::settings::current().show_breadcrumb,
            last_cjk_emphasis: crate::settings::current().cjk_emphasis,
            diagram_viewer: None,
            modes,
            source_list: None,
            pending_index_scroll: None,
            diff_offsets,
            ai_marks: Default::default(),
            footnotes,
            footnotes_rev: 1,
            sel_edge: Default::default(),
            footnote_bounds: Default::default(),
            index_view: initial_index_view,
            index_title: None,
            locate: None,
            drag: Default::default(),
            last_post_img_state: (false, 0),
        };
        ed.modes.folds.set_owner_id(cx.entity_id());
        ed.modes_opened(cx);
        if ed.is_index_view() {
            crate::scrollbar::set_item_height_hints(&ed.list, ed.estimate_note_heights(0..ed.doc.blocks.len()));
        } else {
            ed.reestimate_rows(None, false);
        }
        #[cfg(feature = "shot")]
        {
            let editor_id = cx.entity_id();
            cx.on_release(move |_, _| crate::diagram_view::clear_editor_paint_state(editor_id))
                .detach();
        }
        #[cfg(feature = "shot")]
        {
            let editor_id = cx.entity_id();
            cx.on_release(move |_, _| crate::rawdraw::codetoolbar::clear_editor_shot_toolbars(editor_id))
                .detach();
        }
        ed
    }

    pub(crate) fn attach_library_index(
        &mut self,
        lib: Entity<crate::backlinks::LibraryIndex>,
        cx: &mut Context<Self>,
    ) {
        self._lib_sub = Some(cx.observe(&lib, |_, _, cx| cx.notify()));
        self.library_index = Some(lib);
        self.sync_backlinks_if_needed(cx);
    }

    pub(crate) fn apply_draft_patch(
        &mut self,
        patch: &marklore_core::treeops::DraftPatch,
        cx: &mut Context<Self>,
    ) -> marklore_core::treeops::AppliedDraftPatch {
        let keep_unlisted = self.has_unfinished_index_title();
        if self.is_diff() || self.blocks_tree_patch(cx) {
            return marklore_core::treeops::AppliedDraftPatch {
                text: if self.is_diff() { self.saved_text().clone() } else { self.page_text() },
                applied_edits: Vec::new(),
                skipped_conflicts: if self.is_diff() { 0 } else { patch.edits.len() },
            };
        }
        if !self.modes.is_source() && !self.modes.sync_echo_guard.get() {
            self.commit_pending_source(cx);
        }
        let live_text = self.page_text();
        let applied = marklore_core::treeops::apply_draft_patch_preserving_edits(&live_text, patch);
        if applied.applied_edits.is_empty() {
            return applied;
        }
        if self.modes.is_source()
            && let Some(src) = self.modes.source.clone()
        {
            src.update(cx, |s, cx| s.apply_text_edits(&applied.applied_edits, cx));
            let mut old_doc = self.replace_doc(Self::open_doc_for_file(&self.file, &applied.text));
            self.undo.materialize_raw_text(&mut old_doc);
            self.bump_rev();
            self.caret = self.sanitize_caret_cached(self.caret.clone());
            self.anchor = None;
            self.editable = self.rich_active();
            self.undo.init_shadow(&self.doc, self.doc_rev);
            self.refresh_dirty(&applied.text);
            self.modes.source_synced(self.doc_rev);
            self.reconcile_title_edit_after_replace(keep_unlisted, cx);
            self.on_find_doc_edited(cx);
            cx.notify();
            return applied;
        }
        if let Some(ix) = &mut self.index_view {
            ix.on_document_replaced();
        }
        self.replace_whole_document_text_inner(&applied.text, false, cx);
        self.refresh_dirty(&applied.text);
        applied
    }

    pub(crate) fn replace_whole_document_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace_whole_document_text_inner(text, false, cx);
    }

    /// Applies a source-pane refresh without clearing the tab's undo history
    /// (preserving Edit/Source history across mode switches and split edits).
    pub(crate) fn replace_whole_document_text_from_source(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.replace_whole_document_text_inner(text, true, cx);
    }

    fn replace_whole_document_text_inner(
        &mut self,
        text: &str,
        from_source: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.modes.sync_echo_guard.get() {
            self.commit_pending_source(cx);
        }
        let keep_unlisted = self.has_unfinished_index_title();
        self.drop_math_pop();
        if !from_source {
            self.checkpoint_isolated();
        }
        let (new_doc, next_diff) = self.open_reader_doc(text);
        self.diff_offsets = next_diff;
        let old_open = self.raw_block_open();
        let mut old = self.replace_doc(new_doc);
        let prev_rev = self.bump_rev();
        let new = &self.doc.blocks;
        let lo = old
            .blocks
            .iter()
            .zip(new.iter())
            .take_while(|(a, b)| a.block == b.block)
            .count();
        let room = old.blocks.len().min(new.len()) - lo;
        let tail = old
            .blocks
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a.block == b.block)
            .count()
            .min(room);
        let old_hi = old.blocks.len() - tail;
        let new_hi = new.len() - tail;
        if !self.editable {
            self.doc.set_open_raw_block(None);
        } else if old_open.as_ref() == Some(&self.caret.path)
            && let Some(new_open) = self.raw_block_open()
        {
            self.caret.path = new_open;
        }
        self.caret = self.sanitize_caret_cached(self.caret.clone());
        self.stop_drag();
        self.anchor = None;
        self.marked = None;
        self.composition_before = None;
        self.stored_marks = None;
        self.undo.materialize_raw_text(&mut old);
        if from_source {
            self.undo.follow_rev(prev_rev, self.doc_rev);
        }
        self.undo.init_shadow(&self.doc, self.doc_rev);
        if self.is_diff() || self.modes.verbatim.is_some() {
            self.refresh_dirty(text);
        } else {
            self.refresh_dirty(&self.doc.save());
        }
        self.active = None;
        self.upstream = false;
        self.sync_list_after_replace(lo, old_hi, new_hi);
        self.settle();
        self.reconcile_title_edit_after_replace(keep_unlisted, cx);
        self.modes_text_applied(text, cx);
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn set_note_peek(&mut self, peek: Entity<crate::linkpreview::NotePeek>) { self.note_peek = Some(peek); }
    pub(crate) fn note_peek(&self) -> Option<&Entity<crate::linkpreview::NotePeek>> { self.note_peek.as_ref() }
    pub(crate) fn leave_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_image_box(cx);
        self.leave_math_pop(window, cx);
        self.end_source_composition(cx);
        self.close_editing_tools(window, cx);
        self.close_ctx_menu(false, window, cx);
        self.close_breadcrumb_menu(cx);
        self.close_link_box(false, window, cx);
        self.close_backlinks_card(cx);
        self.close_repair_dialog(window, cx);
        self.dismiss_link_preview(false, cx);
        if let Some(pk) = self.note_peek().cloned() {
            let page = cx.entity_id();
            pk.update(cx, |p, cx| p.close_contents(Some(page), cx));
        }
        self.close_color_picker(false, window, cx);
        self.commit_prop_edit(false, window, cx);
        if self.close_frontmatter_source_quiet() {
            cx.notify();
        }
        if self.prop_card.source_emptied {
            self.take_away_emptied_frontmatter(cx);
        }
        self.close_open_block_editors();
        self.close_all_open_inlines();
        self.close_dialog(window, cx);
        self.dismiss_link_tooltip(false, cx);
        self.clear_image_drop_state(cx);
        self.stored_marks = None;
        self.quote_gap = None;
        self.drop_stray_gap();
        if self.bubble.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        self.bubble.clear_shown();
        self.stop_drag();
        self.outline_target = None;
        self.outline_dirty = true;
        if self.stop_scrolling() {
            cx.notify();
        }
        self.stop_source_scrolling(cx);
    }

    /// Clears `block_gap` unless the caret is still at its block and the note
    /// still has a place there. Without its gap that block counts as selected
    /// whole, and typing replaces it.
    pub(crate) fn drop_stray_gap(&mut self) {
        if self.block_gap.as_ref().is_some_and(|(p, after)| *p != self.caret.path || !self.block_gap_fits(p, *after)) {
            self.block_gap = None;
        }
    }

    /// The place beside the block the caret is at. One whose block the caret
    /// has left, or that is gone, is cleared: typing goes where the caret is.
    pub(crate) fn gap_at_caret(&mut self) -> Option<(TextPath, bool)> {
        if self.block_gap.as_ref().is_some_and(|(p, _)| *p != self.caret.path || self.doc.node(p).is_none()) {
            self.block_gap = None;
        }
        self.block_gap.clone()
    }

    /// Ends the page's glide and lets go of its scrollbar thumb: either would
    /// pull the page back from where it is put next. Whether a thumb was held
    /// ([`crate::scrollbar::Scrollbar::cancel`]).
    pub(crate) fn stop_scrolling(&self) -> bool {
        self.smooth_scroll.cancel();
        self.scrollbar.cancel(&self.list)
    }

    /// Ends the glide, the thumb drag and a held selection of the source pane.
    /// Before the pane is dropped too: its glide would go on asking for frames.
    pub(crate) fn stop_source_scrolling(&self, cx: &mut Context<Self>) {
        if let Some(src) = &self.modes.source {
            src.update(cx, |s, cx| {
                s.end_drag();
                if s.stop_scrolling() {
                    cx.notify();
                }
            });
        }
    }

    pub(crate) fn mark_shell_wired(&mut self) {
        self.shell_wired = true;
    }

    pub(crate) fn has_shell_host(&self) -> bool {
        self.shell_wired
    }

    pub(crate) fn emit_event(&self, event: EditorEvent, cx: &mut Context<Self>) {
        let _lease = enter_editor_lease();
        cx.emit(event);
    }

    pub(crate) fn shell_modal_open(&self) -> bool { self.shell_modal_open }

    pub(crate) fn sync_shell_modal(&mut self, open: bool, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if open && !self.shell_modal_open && let Some(window) = window {
            self.leave_tab(window, cx);
        }
        if self.shell_modal_open != open {
            self.shell_modal_open = open;
            cx.notify();
        }
    }

    pub(crate) fn has_own_l3_modal(&self) -> bool {
        self.modal_dialog.is_some() || self.backlinks.repair_dialog.is_some() || self.diagram_viewer.is_some()
    }

    pub(crate) fn has_l3_modal(&self) -> bool { self.shell_modal_open || self.has_own_l3_modal() }

    pub(crate) fn open_dialog(&mut self, dlg: crate::dialog::ModalDialog, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_image_box(cx);
        self.modal_dialog = Some(dlg);
        self.dialog_focus.sync(true, &self.focus, window, cx);
        cx.notify();
    }

    pub(crate) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_dialog.take().is_some() {
            self.dialog_focus.sync(false, &self.focus, window, cx);
            cx.notify();
        }
    }

    pub fn set_body_size(&mut self, next: u16, cx: &mut Context<Self>) {
        let clamped = next.clamp(crate::settings::BODY_SIZE_MIN, crate::settings::BODY_SIZE_MAX);
        if clamped == self.body_size {
            return;
        }
        let view = self.list.viewport_bounds();
        let pin = self.active.as_ref().and_then(|(b, lay)| {
            let y = b.origin.y + lay.caret_rect(self.caret.at, self.upstream).origin.y;
            let rel = y - view.origin.y;
            (view.size.height > px(0.0) && rel >= px(0.0) && rel <= view.size.height).then_some(rel)
        });
        self.take_body_size(clamped, cx);
        if let Err(e) = crate::save_body_size(&self.settings_path, clamped) {
            self.show_toast(marklore_core::i18n::tf!("保存设置失败：{e}", e => e), cx);
        }
        self.zoom_pin = pin;
        self.zoom_pin_tries = 0;
        self.emit_event(EditorEvent::Zoomed, cx);
    }

    /// Shows the note at a body size that is already saved or about to be: the
    /// text and the source view follow, the settings file is not written.
    pub(crate) fn take_body_size(&mut self, body_size: u16, cx: &mut Context<Self>) {
        if body_size == self.body_size {
            return;
        }
        self.body_size = body_size;
        self.style.size = px(body_size as f32);
        self.active = None;
        self.outline_target = None;
        self.outline_dirty = true;
        self.stop_scrolling();
        if self.is_index_view() {
            self.places.clear();
            self.places_cache.invalidate();
            self.places_rev = 0;
            self.list.remeasure();
        } else {
            self.reestimate_note_heights();
        }
        // The source view is cached: it takes the new size only when it draws.
        if let Some(src) = &self.modes.source {
            src.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub(crate) fn reading_format_active(&self) -> bool {
        self.modes.is_read() && self.modes.rich_ok && crate::settings::current().reading_format
    }

    pub(crate) fn can_format(&self) -> bool {
        self.editable || self.reading_format_active()
    }

    pub(crate) fn apply_settings(
        &mut self,
        s: &crate::settings::Settings,
        layout_changed: bool,
        dpr: f32,
        cx: &mut Context<Self>,
    ) {
        self.body_size = s.body_size;
        let p = crate::theme::palette();
        crate::theme::apply_to_text_style(&mut self.style, p);
        crate::settings::apply_to_text_style(&mut self.style, s, dpr, cx);
        self.active = None;
        if !self.can_format() {
            self.color_picker.open = None;
            self.link_box = None;
            self.bubble.clear_shown();
        }
        if self.last_show_breadcrumb != s.show_breadcrumb {
            self.last_show_breadcrumb = s.show_breadcrumb;
            self.list.remeasure_items(0..1);
        }
        if self.last_cjk_emphasis != s.cjk_emphasis {
            self.last_cjk_emphasis = s.cjk_emphasis;
            self.reparse_for_cjk_emphasis(cx);
        }
        if layout_changed {
            self.outline_target = None;
            self.outline_dirty = true;
            self.stop_scrolling();
            if self.is_index_view() {
                self.places.clear();
                self.places_cache.invalidate();
                self.places_rev = 0;
                self.list.remeasure();
            } else {
                self.reestimate_note_heights();
            }
        }
        cx.notify();
    }

    pub(crate) fn step_body_size(&mut self, delta: i16, cx: &mut Context<Self>) {
        let next = if delta == 0 {
            crate::settings::BODY_SIZE_DEFAULT
        } else {
            (self.body_size as i16 + delta)
                .clamp(crate::settings::BODY_SIZE_MIN as i16, crate::settings::BODY_SIZE_MAX as i16) as u16
        };
        self.set_body_size(next, cx);
    }

    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.step_body_size(1, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.step_body_size(-1, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        self.step_body_size(0, cx);
    }

    fn flat(&self) -> Flat {
        self.flat_cached(&self.caret.path).unwrap_or_else(|| Flat::from_inlines(&[]))
    }

    /// After an edit: remeasure the blocks that changed and splice in the
    /// ones added or removed, so the list keeps its scroll position (a
    /// `reset` would put it back at the top of the note), and keep the caret
    /// in view. `from_block` is where the edit started, before it.
    pub(crate) fn edited(&mut self, from_block: usize, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        self.outline_target = None;
        self.bump_rev();
        if self.composition_before.is_none() {
            self.mark_dirty();
        }
        self.undo.ended(&self.caret);
        self.active = None;
        self.upstream = false;
        let (old, new) = (
            if self.is_index_view() { self.undo.shadow_len() } else { self.list.item_count() },
            self.doc.blocks.len(),
        );
        let lo = from_block.min(self.caret.path.block).min(old.saturating_sub(1)).min(new.saturating_sub(1));
        let hi = from_block.max(self.caret.path.block) + 1;
        let delta = new as isize - old as isize;
        let (span_old, span_new) = if delta >= 0 {
            let d = delta as usize;
            let snew = (hi - lo).max(1 + d).min(new - lo);
            let sold = snew.saturating_sub(d).max(1).min(old - lo);
            (sold, (sold + d).min(new - lo))
        } else {
            let rem = (-delta) as usize;
            let sold = (hi - lo).max(1 + rem).min(old - lo);
            (sold, sold.saturating_sub(rem))
        };
        let (lo, old_hi, new_hi) = (lo, (lo + span_old).min(old), (lo + span_new).min(new));
        self.finish_edited_doc(lo, old_hi, new_hi, cx);
        if let Some(pk) = self.note_peek().cloned() {
            let path = self.file.clone();
            pk.update(cx, |p, cx| p.schedule_live_refresh(&path, cx));
        }
    }

    /// Keeps the caret in view: the painted caret block scrolls just enough
    /// (`Editor::step_pending_reveal`); a block out of view is brought in first, by a
    /// short glide when it lies just past the edge (the frame after the list
    /// paints starts it, [`Editor::near_reveal_shift`]), else at once.
    pub(crate) fn request_reveal(&mut self) {
        if self.dragging {
            return;
        }
        self.outline_target = None;
        // A held arrow key repeats faster than the follow glide settles:
        // stopping it at each repeat held the view still for that frame.
        if !self.smooth_scroll.following_caret() {
            self.smooth_scroll.cancel();
        }
        self.reveal = 2;
        let ix = self.block_to_list_item(self.caret.path.block).unwrap_or(self.caret.path.block);
        let off_screen = self.list.item_is_above_viewport(ix) == Some(true) || self.list.item_is_below_viewport(ix) == Some(true);
        if off_screen && self.near_reveal_shift().is_none() {
            self.list.scroll_to_reveal_item(ix);
        }
    }

    /// How far to scroll to show the caret's block when it lies wholly past
    /// the edge of the view but within a view's height of it: its first line
    /// below the view (the caret came down into it), its last line above
    /// (the caret came up), with the margin a reveal keeps. `None`
    /// when the block shows, lies farther, or its place is not known yet.
    pub(crate) fn near_reveal_shift(&self) -> Option<Pixels> {
        let item_ix = self.block_to_list_item(self.caret.path.block)?;
        let (top, h) = self.list.item_span(item_ix)?;
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            return None;
        }
        let line = (self.style.size * self.style.line_height).min(h);
        let margin = self.style.size * 0.75;
        let uncovered_top = (view.top() + self.toolbar_cover()).min(view.bottom());
        let shift = if top >= view.bottom() {
            top + line + margin - view.bottom()
        } else if top + h <= uncovered_top {
            top + h - line - margin - uncovered_top
        } else {
            return None;
        };
        (shift.abs() <= view.size.height).then_some(shift)
    }

    /// Electron lands a block 32 px down in Read, or at least 16 px clear
    /// of the format toolbar when it is showing.
    pub(crate) fn block_jump_inset(&self) -> Pixels {
        px(OUTLINE_TOP_OFFSET).max(self.toolbar_cover() + px(crate::shell_style::space::S4))
    }

    /// After an edit confined to the top-level blocks `lo..old_hi` (of the
    /// note before it): those are measured again, the rest keep theirs.
    pub(crate) fn invalidate_places_cache(&mut self) {
        self.places_cache.invalidate();
    }

    pub(crate) fn edited_span(&mut self, lo: usize, old_hi: usize, cx: &mut Context<Self>) {
        let (lo, old_hi, new_hi) = self.span_after_edit(lo, old_hi);
        self.edited_range(lo, old_hi, new_hi, cx);
    }

    pub(crate) fn edited_range(&mut self, lo: usize, old_hi: usize, new_hi: usize, cx: &mut Context<Self>) {
        self.bump_rev();
        self.finish_edited_range(lo, old_hi, new_hi, cx);
    }

    pub(crate) fn finish_edited_range(&mut self, lo: usize, old_hi: usize, new_hi: usize, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        if self.composition_before.is_none() {
            self.mark_dirty();
        }
        self.undo.ended(&self.caret);
        self.active = None;
        self.upstream = false;
        self.finish_edited_doc(lo, old_hi, new_hi, cx);
    }

    /// What an edit of blocks `lo..old_hi` replaced: `lo..old_hi` as they were
    /// became `lo..new_hi` (either range may be empty).
    pub(crate) fn span_after_edit(&self, lo: usize, old_hi: usize) -> (usize, usize, usize) {
        let (old, new) = (
            if self.is_index_view() { self.undo.shadow_len() } else { self.list.item_count() },
            self.doc.blocks.len(),
        );
        let lo = lo.min(old).min(new);
        let old_hi = old_hi.max(lo + old.saturating_sub(new)).clamp(lo, old);
        let new_hi = (old_hi + new - old).clamp(lo, new);
        (lo, old_hi, new_hi)
    }

    /// Before an edit: the note as it is goes into the history, unless this
    /// edit continues the last one (see `Kind`).
    pub(crate) fn checkpoint(&mut self, kind: Kind) {
        if self.undo.join(kind, &self.caret, self.marked.is_some()) {
            return;
        }
        let mut before = self.snapshot();
        if kind == Kind::Other {
            before.inline_source = None;
        }
        self.undo.push(before);
    }

    pub(crate) fn checkpoint_isolated(&mut self) {
        if self.composition_before.is_none() {
            self.undo.isolated(self.snapshot());
        }
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let inline_source = if self.open_block == Some(self.caret.path.block) {
            let selection = self.sel_in_block().unwrap_or(self.caret.at..self.caret.at);
            self.flat().sources().into_iter()
                .find(|r| r.start < selection.start && selection.start < r.end && selection.end <= r.end)
                .map(|r| Caret { path: self.caret.path.clone(), at: r.start })
        } else {
            None
        };
        let node_sel = self.node_selection().map(|p| p.cloned());
        Snapshot {
            blocks: self.undo.snapshot_blocks(&self.doc, self.doc_rev),
            caret: self.caret.clone(),
            anchor: self.anchor.clone(),
            node_sel,
            inline_source,
            block_gap: self.block_gap.clone(),
            quote_gap: self.quote_gap,
            sel_edge: self.sel_edge.clone(),
            cells: self.cells.sel.clone(),
            ref_defs: Some(std::sync::Arc::clone(self.doc.ref_defs_arc())),
            raw_text: None,
            source_sel: None,
            index_line: None,
            index_page_op: None,
        }
    }

    /// An edit made already, from the note as `snap` holds it, as one undo step.
    pub(crate) fn push_undo(&mut self, snap: Snapshot) {
        self.undo.isolated(snap);
    }

    pub(crate) fn edit_blocks_isolated(
        &mut self,
        lo: usize,
        hi: usize,
        edit: impl FnOnce(&mut Document) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let snap = self.snapshot();
        if !edit(&mut self.doc) {
            return false;
        }
        self.undo.isolated(snap);
        self.edited_span(lo, hi, cx);
        true
    }

    /// Puts the note back as it was; only the blocks that differ are
    /// measured again, so the view stays where it is.
    pub(crate) fn restore(&mut self, snap: Snapshot, cx: &mut Context<Self>) {
        let prev_refs = self.doc.ref_defs().hash();
        let (lo, old_hi, new_hi) = self.undo.apply_restore(&mut self.doc, snap.blocks, snap.ref_defs, self.doc_rev);
        self.dismiss_link_tooltip(false, cx);
        self.bump_rev();
        if self.composition_before.is_none() {
            self.mark_dirty();
        }
        // Keep `raw_block_open` aligned before sanitizing the caret or settling.
        self.blocks_edited(lo, old_hi, new_hi);
        if self.doc.ref_defs().hash() != prev_refs && !self.is_index_view() && self.list.item_count() > 0 {
            self.list.remeasure_items(0..self.list.item_count());
        }
        self.picked_inline = false;
        self.marked = None;
        self.composition_before = None;
        self.stored_marks = None;
        self.quote_gap = snap.quote_gap;
        self.block_gap = snap.block_gap;
        self.sel_edge = snap.sel_edge;
        self.node_sel = None;
        self.prop_card.editing = None;
        self.prop_card.edit_bounds.set(None);
        self.prop_card.edit_saw_focus = false;
        if self.prop_card.source_open.is_some_and(|b| !self.doc.is_frontmatter(&TextPath::top(b)) || snap.caret.path != TextPath::top(b)) {
            self.close_frontmatter_source_quiet();
        }
        if !self.is_raw_block_open(&snap.caret.path) {
            if self.raw_block_open().is_some() {
                self.clear_raw_block_open();
            } else if self.editable
                && self.block_gap.is_none()
                && self.quote_gap.is_none()
                && snap.node_sel.is_none()
                && self.is_local_raw_block_cached(&snap.caret.path)
            {
                self.set_raw_block_open(Some(snap.caret.path.clone()));
            }
        }
        self.caret = self.sanitize_caret_cached(snap.caret);
        self.anchor = snap.anchor.map(|a| self.sanitize_caret_cached(a));
        self.math_edit.closed_sole = snap
            .node_sel
            .as_ref()
            .and_then(|p| p.as_ref())
            .is_some_and(|p| *p == self.caret.path && self.doc.is_math_display(p));
        self.close_math_as_it_is();
        self.sync_diagram_open_after_restore(snap.node_sel.is_some());
        self.math_pop = None;
        self.math_edit.pressed = None;
        self.undo.ended(&self.caret);
        self.active = None;
        self.upstream = false;
        self.settle();
        self.on_find_doc_edited(cx);
        self.request_reveal();
        // After `settle`, which moves the caret into the head cell.
        self.cells.sel = snap.cells;
        self.node_sel = snap
            .node_sel
            .filter(|p| {
                !p.as_ref()
                    .is_some_and(|p| *p == self.caret.path && (self.rule_at(p) || self.doc.is_math_display(p)))
            })
            .map(|p| (p, self.caret.clone(), self.doc_rev));
        self.undo.close();
        self.refresh_dirty(&self.doc.save());
        cx.notify();
    }

    fn allows_undo_step(&self, raw_top: bool) -> bool {
        can_undo_or_redo(
            self.can_format(), self.modes.is_read(), self.modes.rich_ok, self.modes.rich_blocked,
            self.is_diff(), self.is_index_view(), self.is_generated_index(), raw_top, self.marked.is_some(),
        )
    }

    pub(crate) fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        let raw_top = self.undo.past.last().is_some_and(|s| s.raw_text.is_some());
        if !self.allows_undo_step(raw_top) { return; }
        if self.try_index_rename_history(false, Some(window), cx) { return; }
        self.travel(false, cx);
    }

    pub(crate) fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        let raw_top = self.undo.future.last().is_some_and(|s| s.raw_text.is_some());
        if !self.allows_undo_step(raw_top) { return; }
        if self.try_index_rename_history(true, None, cx) { return; }
        self.travel(true, cx);
    }

    /// One step back (undo) or forward (redo) through the history, the note
    /// as it is going on the other side.
    fn travel(&mut self, redo: bool, cx: &mut Context<Self>) {
        self.undo.redo_steps(self.doc_rev);
        loop {
            let Some(s) = (if redo { self.undo.future.pop() } else { self.undo.past.pop() }) else { return };
            let mut here = self.snapshot();
            if let Some(raw) = s.raw_text.clone() {
                let cur = self.written_text();
                if raw == cur {
                    continue;
                }
                here.raw_text = Some(cur);
                self.apply_raw_undo_snapshot(s, raw, &mut here, cx);
            } else if self.undo.same_blocks(&s.blocks, &self.doc, self.doc_rev) {
                continue;
            } else {
                self.finish_travel_restore(s, &mut here, cx);
            }
            if redo { self.undo.push(here) } else { self.undo.future.push(here) }
            return self.undo.moved_to(self.doc_rev);
        }
    }

    /// Closes a formula opened for in-place editing once the caret has left its
    /// source (L6, Electron's `closer`); never while the input method
    /// composes. Only the blocks near the caret and the one last opened are
    /// looked at.
    pub(crate) fn settle(&mut self) {
        let t = crate::trace::begin();
        if self.marked.is_some() {
            crate::trace::end(t, "settle", "");
            return;
        }
        let here = self.caret.path.block;
        let mut blocks: Vec<usize> = self.open_block.into_iter().chain([here.saturating_sub(1), here, here + 1]).collect();
        blocks.sort_unstable();
        blocks.dedup();
        let keep = match &self.anchor {
            Some(a) if a.path == self.caret.path => Some(a.at.min(self.caret.at)..a.at.max(self.caret.at)),
            Some(_) => None,
            None => Some(self.caret.at..self.caret.at),
        };
        let mut still = None;
        for k in blocks {
            // Formulas open in table cells close as in text blocks.
            let cells = self.doc.open_cells(k);
            if !self.doc.blocks.get(k).is_some_and(|e| has_source(&e.block)) && cells.is_empty() {
                continue;
            }
            for p in self.doc.text_paths_in(k).into_iter().chain(cells) {
                let ch = self.doc.close_formulas(&p, if p == self.caret.path { keep.clone() } else { None });
                if ch.is_empty() {
                    continue;
                }
                self.discard_replaced_source_history(&p, &ch);
                if self.caret.path == p {
                    self.caret.at = map_offset(self.caret.at, &ch);
                }
                if let Some(a) = self.anchor.as_mut().filter(|a| a.path == p) {
                    a.at = map_offset(a.at, &ch);
                }
                if let Some(u) = self.pressed.as_mut().filter(|u| u.start.path == p) {
                    u.start.at = map_offset(u.start.at, &ch);
                    u.end.at = map_offset(u.end.at, &ch);
                }
                self.remeasure_block_keeping_reading_line(k);
                self.active = None;
                self.undo.sync_block(&self.doc, k, self.doc_rev);
            }
            if self.doc.blocks.get(k).is_some_and(|e| has_source(&e.block)) || !self.doc.open_cells(k).is_empty() {
                still = Some(k);
            }
        }
        if self.anchor.as_ref() == Some(&self.caret) && self.sel_edge.collapsed() {
            self.anchor = None;
        }
        if self.prop_card.source_open.is_some_and(|b| self.caret.path != TextPath::top(b)) {
            self.close_frontmatter_source_quiet();
        }
        if self.doc.has_open_raw_block_id() && !self.is_raw_block_open(&self.caret.path) {
            self.close_raw_block_quiet();
        }
        self.sync_open_math();
        self.sync_open_diagram();
        self.open_block = still;
        crate::trace::end(t, "settle", "");
    }

    /// Redrawing an inline atom replaces its entire source outside history.
    /// Source-local edits remain undoable for as long as the source is open.
    fn discard_replaced_source_history(&mut self, path: &TextPath, changes: &[(Range<usize>, usize)]) {
        let Some(flat) = self.flat_cached(path) else { return };
        for (range, len) in changes {
            let Some(atom) = flat.atom_at(map_offset(range.start, changes)).filter(|atom| picked(atom)) else {
                continue;
            };
            if *len != ATOM.len_utf8() {
                continue;
            }
            let start = Caret { path: path.clone(), at: range.start };
            self.carry_redrawn_formula_to_history(&start, atom);
            self.undo.past.retain(|snap| snap.inline_source.as_ref() != Some(&start));
            self.undo.future.retain(|snap| snap.inline_source.as_ref() != Some(&start));
            self.undo.close();
        }
    }

    /// Earlier edits may still be undone through the redrawn atom.
    fn carry_redrawn_formula_to_history(&mut self, start: &Caret, atom: &Inline) {
        let Some(before) = self.undo.past.iter().position(|s| s.inline_source.as_ref() == Some(start)) else {
            return;
        };
        if before == 0 {
            return;
        }
        let mut historical = self.doc.clone();
        historical.blocks = self.undo.past[before]
            .blocks
            .iter()
            .map(|sb| sb.to_entry(&self.doc))
            .collect();
        let path = &start.path;
        historical.close_formulas(path, None);
        let Some(closed) = historical.flat(path) else { return };
        let Some(atom_index) = closed.atom_index(start.at) else { return };
        if closed.atoms[atom_index] == *atom {
            return;
        }
        let original = historical.blocks[path.block].clone();
        for snap in &mut self.undo.past[..before] {
            let block = original.origin
                .and_then(|origin| snap.blocks.iter().position(|e| e.origin_of() == Some(origin)))
                .unwrap_or(path.block);
            let Some(sb) = snap.blocks.get_mut(block) else { continue };
            if sb.origin_of() != original.origin
                || ((!path.steps.is_empty() || path.cell.is_some() || original.origin.is_none())
                    && !sb.eq_entry(&original, &self.doc))
            {
                continue;
            }
            let entry = sb.make_owned_mut(&self.doc);
            let mut single = vec![entry.clone()];
            std::mem::swap(&mut historical.blocks, &mut single);
            let target = TextPath { block: 0, ..path.clone() };
            if let Some(mut flat) = historical.flat(&target).filter(|f| f.atoms == closed.atoms) {
                flat.atoms[atom_index] = atom.clone();
                historical.set_flat(&target, &flat);
                *entry = historical.blocks[0].clone();
            }
            std::mem::swap(&mut historical.blocks, &mut single);
        }
    }

    fn close_all_open_inlines(&mut self) {
        let Some(k) = self.open_block.take() else {
            self.opened = None;
            return;
        };
        self.opened = None;
        let cells = self.doc.open_cells(k);
        if !self.doc.blocks.get(k).is_some_and(|e| has_source(&e.block)) && cells.is_empty() {
            return;
        }
        let mut any_closed = false;
        for p in self.doc.text_paths_in(k).into_iter().chain(cells) {
            let ch = self.doc.close_formulas(&p, None);
            if ch.is_empty() {
                continue;
            }
            self.discard_replaced_source_history(&p, &ch);
            any_closed = true;
            if self.caret.path == p {
                self.caret.at = map_offset(self.caret.at, &ch);
            }
            if let Some(a) = self.anchor.as_mut().filter(|a| a.path == p) {
                a.at = map_offset(a.at, &ch);
            }
            if let Some(u) = self.pressed.as_mut().filter(|u| u.start.path == p) {
                u.start.at = map_offset(u.start.at, &ch);
                u.end.at = map_offset(u.end.at, &ch);
            }
            self.list.remeasure_items(k..k + 1);
            self.active = None;
        }
        if any_closed {
            self.footnotes = std::sync::Arc::new(marklore_core::footnotes::FootnoteIndex::build(&self.doc));
            self.bump_rev();
            self.footnotes_rev = self.doc_rev;
            self.undo.sync_block(&self.doc, k, self.doc_rev);
        }
    }

    fn open_raw_inline(&mut self, path: TextPath, at: usize, cx: &mut Context<Self>) -> bool {
        if self.marked.is_some() {
            return false;
        }
        self.stored_marks = None;
        self.anchor = None;
        self.caret = Caret { path, at };
        self.settle();
        let Some(r) = self.doc.open_raw_inline(&self.caret.path, self.caret.at) else { return false };
        let block = self.caret.path.block;
        self.open_block = Some(block);
        self.caret.at = (r.end - 1).max(r.start + 1).min(r.end);
        self.opened = Some((self.caret.path.clone(), r));
        self.active = None;
        self.upstream = false;
        self.list.remeasure_items(block..block + 1);
        self.request_reveal();
        cx.notify();
        true
    }

    /// Opens the inline formula at `at` (its source in its place), the caret
    /// after its opening `$` or (`end`) before its closing one. Not an edit:
    /// no undo step, as in Electron.
    fn open_formula(&mut self, path: TextPath, at: usize, end: bool, cx: &mut Context<Self>) -> bool {
        if self.marked.is_some() {
            return false;
        }
        self.stored_marks = None;
        // Any other formula open is closed first (offsets may move).
        self.anchor = None;
        self.caret = Caret { path, at };
        self.settle();
        let Some(r) = self.doc.open_formula(&self.caret.path, self.caret.at) else { return false };
        let block = self.caret.path.block;
        self.undo.close();
        self.open_block = Some(block);
        self.caret.at = if end { r.end - 1 } else { r.start + 1 };
        self.opened = Some((self.caret.path.clone(), r));
        self.active = None;
        self.upstream = false;
        self.list.remeasure_items(block..block + 1);
        self.request_reveal();
        cx.notify();
        true
    }

    /// The inline formula selected whole, if that is the selection.
    pub(crate) fn formula_selected(&self) -> Option<Caret> {
        let r = self.sel_in_block()?;
        is_one_formula(&self.flat(), &r).then(|| Caret { path: self.caret.path.clone(), at: r.start })
    }

    fn raw_inline_selected(&self) -> Option<Caret> {
        let r = self.sel_in_block()?;
        let f = self.flat();
        (r.end == f.next(r.start) && matches!(f.atom_at(r.start), Some(Inline::Raw { source }) if marklore_core::footnotes::is_any_footnote_ref(source)))
            .then(|| Caret { path: self.caret.path.clone(), at: r.start })
    }
}

/// Whether `range` of a block's text `flat` is one inline formula.
pub(crate) fn is_one_formula(flat: &Flat, range: &Range<usize>) -> bool {
    range.end == flat.next(range.start) && matches!(flat.atom_at(range.start), Some(Inline::Math { .. }))
}

pub(crate) fn sanitize_caret(doc: &Document, caret: Caret) -> Caret {
    sanitize_caret_with(doc, caret, |p| doc.flat(p))
}

/// `caret` on a place the note has, its texts read by `flat`.
pub(crate) fn sanitize_caret_with(doc: &Document, mut caret: Caret, flat: impl FnOnce(&TextPath) -> Option<Flat>) -> Caret {
    if let Some(flat) = flat(&caret.path) {
        caret.at = flat.text.floor_char_boundary(caret.at);
        return caret;
    }
    if doc.node(&caret.path).is_some() {
        caret.at = 0;
        return caret;
    }
    let path = doc.text_paths().into_iter().next().unwrap_or(TextPath::top(0));
    Caret { path, at: 0 }
}

fn resolve_reloaded_caret(doc: &Document, prev: &Caret) -> Caret {
    if let Some(f) = doc.flat(&prev.path) {
        Caret { path: prev.path.clone(), at: f.text.floor_char_boundary(prev.at) }
    } else {
        Caret { path: doc.first_text_path().unwrap_or(TextPath::top(0)), at: 0 }
    }
}

fn resolve_nav_caret(doc: &Document, anchor: &crate::history::NavAnchor) -> Option<Caret> {
    let p = anchor.caret_path.as_ref()?;
    let f = doc.flat(p)?;
    Some(Caret { path: p.clone(), at: f.text.floor_char_boundary(anchor.caret_at) })
}

fn clamp_scroll_offset(block: usize, offset_y: f32, item_count: usize) -> Option<gpui::ListOffset> {
    (item_count > 0).then(|| gpui::ListOffset {
        item_ix: block.min(item_count - 1),
        offset_in_item: px(offset_y),
    })
}

fn can_undo_or_redo(can_format: bool, is_read: bool, rich_ok: bool, rich_blocked: bool, is_diff: bool, is_index_view: bool, is_generated_index: bool, raw_top: bool, marked: bool) -> bool {
    if marked || (is_diff && is_read) || is_generated_index { return false; }
    if is_read && (!rich_ok || rich_blocked) && !is_index_view && !raw_top { return false; }
    can_format || is_index_view || raw_top || (is_read && rich_ok && !rich_blocked)
}

fn path_in_root(path: &Path, root: &Path) -> bool {
    path.starts_with(root) || cfg!(windows) && marklore_core::backlinks::is_within(root, path)
}

pub(crate) fn resolve_library_root_for_path(
    path: &Path,
    roots: Option<&[PathBuf]>,
    current: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(roots) = roots {
        return roots
            .iter()
            .filter(|root| path_in_root(path, root))
            .max_by_key(|p| p.as_os_str().len())
            .cloned();
    }
    current.filter(|root| path_in_root(path, root)).map(Path::to_owned)
}

#[cfg(test)]
pub(crate) fn caret_path_kept(doc: &Document, change: Option<&Range<usize>>, path: &TextPath, text: &str) -> bool {
    crate::editsplit::caret_path_kept_with(change, path, text, |p| doc.flat(p))
}

impl Editor {
    pub(crate) fn active_layout(&self) -> Option<(Bounds<Pixels>, &crate::textblock::BlockLayout)> {
        self.active
            .as_ref()
            .or_else(|| (!self.preview_paint_is_stale()).then(|| self.painted.get(&self.caret.path)).flatten())
            .map(|(b, l)| (*b, &**l))
    }

    pub(crate) fn clear_picked_inline(&mut self) {
        self.picked_inline = false;
    }

    pub(crate) fn drag_state(&self) -> &crate::quoteedit::DragState {
        &self.drag
    }

    pub(crate) fn drag_state_mut(&mut self) -> &mut crate::quoteedit::DragState {
        &mut self.drag
    }

    pub(crate) fn move_to(&mut self, caret: Caret, select: bool, cx: &mut Context<Self>) {
        self.move_to_opts(caret, false, select, true, cx);
    }

    pub(crate) fn move_to_opts(
        &mut self,
        caret: Caret,
        upstream: bool,
        select: bool,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        self.goal_x = None;
        if select {
            let Some((anchor, ab, aa, ta, _)) = self.compute_prospective_anchor(&caret.path, Some(caret.at)) else {
                return;
            };
            self.apply_selection_state(caret, anchor, ab, aa, ta, false, false, 0, upstream, reveal, cx);
        } else {
            self.apply_selection_state(caret, None, false, false, 0, false, false, 0, upstream, reveal, cx);
        }
    }

    /// Puts the caret somewhere (scripts; `select`: the selection extended).
    pub fn place(&mut self, caret: Caret, select: bool, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.move_to(caret, select, cx);
    }

    /// The left button down in a text block: a caret (Shift: the selection
    /// extended), a word (double), the block (triple).
    /// On a formula (`formula`: its offset), as Electron's `pressFormula`:
    /// a click selects it whole and opens its popover once the button is
    /// up; a drag started on it selects it whole and on; a double click
    /// selects it (in Read mode: Edit, the popover open).
    pub fn click(&mut self, caret: Caret, shift: bool, count: usize, formula: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.click_at(caret, false, shift, window.modifiers().alt, count, formula, None, window, cx);
    }

    pub(crate) fn click_at(
        &mut self,
        caret: Caret,
        upstream: bool,
        shift: bool,
        alt: bool,
        raw_count: usize,
        formula: Option<usize>,
        press_pos: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.modes.preview_click_count(MouseButton::Left, raw_count);
        let caret = self.sanitize_caret_cached(caret);
        let formula = formula.filter(|&at| {
            self.flat_cached(&caret.path).is_some_and(|f| {
                at < f.text.len() && f.text.is_char_boundary(at) && f.atom_at(at).is_some()
            })
        });
        self.clear_index_focus();
        self.clear_pointer_competing_scroll();
        self.goal_x = None;
        self.drag.gap_origin = None;
        self.drag.last_pos = press_pos;
        self.drag.follows_page = false;
        self.drag.before_draw = None;
        self.dismiss_link_tooltip(true, cx);
        // The formula being edited: a single press leaves the popover as it is;
        // a double click cancels it so the formula is selected whole.
        if formula.is_some_and(|f| !shift && self.on_math_pop_formula(&caret.path, f)) {
            if count >= 2 {
                let rev = self.doc_rev;
                self.finish_math_pop(false, cx);
                window.focus(&self.focus, cx);
                if rev != self.doc_rev {
                    self.modes.note_dropped_preview_press(MouseButton::Left, raw_count);
                    return;
                }
            } else {
                return;
            }
        }
        window.focus(&self.focus, cx);
        // Read mode: a double click edits there, the word selected (Electron).
        // When the Read-mode format bar is enabled, only Alt+double-click jumps into Edit.
        let from_read = count == 2
            && !shift
            && self.modes.is_read()
            && self.doc.frontmatter_card_slot(&caret.path).is_none()
            && self.raw_html_slot_cached(&caret.path).is_none()
            && (!crate::settings::current().reading_format || alt);
        if from_read {
            self.set_mode(crate::modes::Mode::Edit, window, cx);
        }
        self.finish_composition(cx);
        self.pressed = None;
        *self.ai_marks.pressed_raw.borrow_mut() = None;
        if from_read && self.locate_read_dblclick_in_source(&caret, formula, window, cx) {
            return;
        }
        if self.press_cells(&caret, shift, count, formula, cx) {
            return;
        }
        let opened = self.opened.take();
        if shift && let Some(at) = formula {
            let start = Caret { path: caret.path.clone(), at };
            let end = Caret { path: caret.path, at: at + ATOM.len_utf8() };
            let origin = self.anchor.as_ref().unwrap_or(&self.caret);
            let (lo, hi) = self.sel().filter(|_| self.picked_inline)
                .unwrap_or_else(|| (origin.clone(), origin.clone()));
            let (anchor, head) = if (&end.path, end.at) <= (&lo.path, lo.at) {
                (hi, start)
            } else {
                (ordered(&lo, &start).0.clone(), ordered(&hi, &end).1.clone())
            };
            self.anchor = Some(anchor);
            self.move_to(head, true, cx);
            return;
        }
        if let (Some(f), false, 1 | 2) = (formula, shift, count) {
            let start = Caret { path: caret.path.clone(), at: f };
            let end = Caret { path: caret.path.clone(), at: f + ATOM.len_utf8() };
            self.move_to_opts(start.clone(), false, false, false, cx);
            // Offsets may have moved, a formula open before it closing.
            let start = Caret { path: start.path, at: self.caret.at };
            let end = Caret { path: end.path, at: start.at + (end.at - f) };
            self.move_to_opts(end.clone(), false, true, false, cx);
            self.dragging = count == 1;
            if count == 1 {
                self.pressed = Some(crate::quoteedit::PressedRange::inline_at(start, end, press_pos));
            } else if from_read {
                let is_math = self
                    .flat_cached(&start.path)
                    .is_some_and(|fl| matches!(fl.atom_at(start.at), Some(Inline::Math { .. })));
                if is_math {
                    if crate::settings::current().formula_edit.inline_uses_popover() {
                        self.open_math_inline(start.path, start.at, None, cx);
                    } else {
                        self.open_formula(start.path, start.at, true, cx);
                    }
                }
            } else {
                self.picked_inline = self.formula_selected().is_some();
            }
            return;
        }
        // The second click of a double click on a formula the first opened:
        // its whole source selected, which closes it, selected whole.
        if let Some((path, r)) = opened.filter(|(p, r)| count == 2 && !shift && *p == caret.path && r.start <= caret.at && caret.at <= r.end) {
            self.anchor = Some(Caret { path: path.clone(), at: r.start });
            self.caret = Caret { path, at: r.end };
            self.active = None;
            self.settle();
            self.picked_inline = self.formula_selected().is_some();
            self.dragging = false;
            return cx.notify();
        }
        match count {
            0 | 1 => {
                let fold_or_html_press = (!shift
                    && !window.modifiers().control
                    && !window.modifiers().platform
                    && !self.is_settling_at_heading()
                    && (self.raw_html_slot_cached(&caret.path).is_some()
                        || (!self.editable && crate::detailsedit::details_fold_of_summary(&self.doc, &caret.path).is_some())))
                    .then(|| crate::quoteedit::PressedRange::inline_at(caret.clone(), caret.clone(), press_pos));
                self.move_to_opts(caret, upstream, shift, false, cx);
                self.pressed = fold_or_html_press;
                self.dragging = true;
            }
            n => {
                self.select_unit_opts(caret, n == 2, press_pos, cx);
                self.dragging = true;
            }
        }
    }

    /// The word at a caret (a double-click), or its whole block (triple).
    #[cfg(feature = "shot")]
    pub fn select_unit(&mut self, caret: Caret, word: bool, cx: &mut Context<Self>) {
        let caret = self.sanitize_caret_cached(caret);
        let text = self.flat_cached(&caret.path).map(|f| f.text).unwrap_or_default();
        let r = if word { crate::words::word_at(&text, caret.at) } else { 0..text.len() };
        self.move_to(Caret { path: caret.path.clone(), at: r.start }, false, cx);
        self.move_to(Caret { path: caret.path, at: r.end }, true, cx);
    }

    fn select_unit_opts(
        &mut self,
        caret: Caret,
        word: bool,
        press_pos: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let caret = self.sanitize_caret_cached(caret);
        let text = self.flat_cached(&caret.path).map(|f| f.text).unwrap_or_default();
        let r = if word { crate::words::word_at(&text, caret.at) } else { 0..text.len() };
        let start = Caret { path: caret.path.clone(), at: r.start };
        let end = Caret { path: caret.path, at: r.end };
        self.move_to_opts(start.clone(), false, false, false, cx);
        self.move_to_opts(end.clone(), false, true, false, cx);
        self.pressed = Some(crate::quoteedit::PressedRange::unit(start, end, press_pos));
    }

    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_dragging = self.dragging;
        let pressed = self.pressed.take();
        let math_pressed = self.math_edit.pressed.take();
        self.stop_drag();
        self.math_edit.pressed = math_pressed;
        if self.release_atom_press(window, cx) {
            return;
        }
        // A formula or footnote ref clicked, not dragged from: popover or in-place source.
        if let Some(crate::quoteedit::PressedRange { start: s, moved: false, open_on_release: true, .. }) = pressed {
            if self.formula_selected().is_some_and(|c| c == s) {
                if crate::settings::current().formula_edit.inline_uses_popover() {
                    self.open_math_inline(s.path, s.at, None, cx);
                } else {
                    self.open_formula(s.path, s.at, true, cx);
                }
                return;
            }
            if self.raw_inline_selected().is_some_and(|c| c == s) {
                self.open_raw_inline(s.path, s.at, cx);
                return;
            }
            if self.sel().is_none() && !self.editable
                && let Some(fold_path) = crate::detailsedit::details_fold_of_summary(&self.doc, &s.path)
            {
                self.toggle_fold(&fold_path, cx);
                return;
            }
            if self.sel().is_none()
                && let Some((raw_path, _, info)) = self.raw_html_slot_info_cached(&s.path)
            {
                if !self.editable {
                    if let Some((detail_ix, default_open)) = info.details_summary {
                        self.toggle_html_details(&raw_path, detail_ix, default_open, cx);
                        return;
                    }
                } else if self.is_raw_html_block_cached(&raw_path) {
                    self.open_raw_block(raw_path, window, cx);
                    return;
                }
            }
        }
        // Restore note hover even after returning to the press or selecting cells.
        if was_dragging {
            cx.notify();
        }
    }

    /// The pointer moved with a drag going on: at or past the top or bottom
    /// edge, scroll that way frame by frame until it comes back, the button is
    /// let go, or the note ends.
    pub(crate) fn drag_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.pressed_button != Some(MouseButton::Left) {
            if self.stop_drag() {
                cx.notify();
            }
            return;
        }
        self.note_drag_position(ev, cx);
        let view = self.effective_drag_viewport();
        if crate::find::input_drag::edge_overshoot(ev.position.y, view.top(), view.bottom()).is_none() {
            self.autoscroll = None;
            self.drag.edge_track.reset();
            self.drag.pending_drag_sample = None;
            self.drag_pointer_in_viewport(ev.position, window, cx);
            return;
        }
        if !self.dragging {
            return;
        }
        self.flush_drag_move(cx);
        self.autoscroll = Some(ev.position);
        if self.drag.pending_drag_sample.is_some() {
            self.drag.pending_drag_sample = Some(ev.position);
        }
        if self.smooth_scroll.is_animating() {
            self.smooth_scroll.cancel();
        }
        self.step_edge_scroll(0.0, window, cx);
    }

    /// One frame of edge drag scroll using the real elapsed time since the last
    /// frame; post-paint selection extension runs against the newly drawn frame.
    pub(crate) fn step_edge_scroll(&mut self, seconds: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.autoscroll.filter(|_| self.dragging) else { return };
        let view = self.effective_drag_viewport();
        let mut track = self.drag.edge_track;
        let res = crate::find::input_drag::step_list_edge(&self.list, view, pos.y, seconds, &mut track, || {
            if self.smooth_scroll.is_animating() {
                self.smooth_scroll.cancel();
            }
        });
        self.drag.edge_track = track;
        match res {
            crate::find::input_drag::EdgeStep::Inside => {
                self.autoscroll = None;
                return;
            }
            crate::find::input_drag::EdgeStep::AtEnd => {
                self.drag.edge_track.park_at_end(&self.list, pos);
                self.drag.pending_drag_sample = Some(pos);
                self.autoscroll = None;
                cx.notify();
                return;
            }
            crate::find::input_drag::EdgeStep::Wait => {}
            crate::find::input_drag::EdgeStep::Scrolled { more } => {
                self.outline_target = None;
                self.outline_dirty = true;
                self.drag.pending_drag_sample = Some(pos);
                cx.notify();
                if !more {
                    self.drag.edge_track.park_at_end(&self.list, pos);
                    self.autoscroll = None;
                    return;
                }
            }
        }
        if self.autoscroll.is_none() || self.autoscroll_frame {
            return;
        }
        self.autoscroll_frame = true;
        let (this, since) = (cx.weak_entity(), cx.background_executor().now());
        window.on_next_frame(move |window, cx| {
            let _ = this.update(cx, |e, cx| {
                e.autoscroll_frame = false;
                let dt = (cx.background_executor().now() - since).as_secs_f32();
                e.step_edge_scroll(dt, window, cx);
            });
        });
    }

    /// Deletes the selection, if any; gives the top-level blocks it was in.
    pub(crate) fn take_selection(&mut self) -> Option<(usize, usize)> {
        self.take_selection_mode(false).map(|(lo, hi, _)| (lo, hi))
    }

    pub(crate) fn neighbour(&self, forward: bool) -> Option<TextPath> {
        let t = crate::trace::begin();
        let here = &self.caret.path;
        let in_block = self.shown_text_paths_in(here.block);
        let res = if let Some(pos) = in_block.iter().position(|p| p == here) {
            if forward {
                in_block.get(pos + 1).cloned().or_else(|| {
                    (here.block + 1..self.doc.blocks.len())
                        .find_map(|b| self.shown_text_paths_in(b).into_iter().next())
                })
            } else {
                pos.checked_sub(1).and_then(|i| in_block.get(i).cloned()).or_else(|| {
                    (0..here.block)
                        .rev()
                        .find_map(|b| self.shown_text_paths_in(b).into_iter().last())
                })
            }
        } else {
            let paths = self.doc.text_paths();
            let pos = paths.iter().position(|p| p == here);
            pos.and_then(|ix| if forward { paths.get(ix + 1).cloned() } else { paths.get(ix.checked_sub(1)?).cloned() })
        };
        crate::trace::end(t, "neighbour", "");
        res
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        // In a source opened in place (its own editor in Electron): its text.
        let block = self.caret.path.block;
        if self.prop_card.source_open == Some(block) || self.is_raw_block_open(&self.caret.path) || self.is_math_open(&self.caret.path) || self.is_diagram_open(&self.caret.path) {
            let len = self.flat().text.len();
            self.move_to(Caret { path: self.caret.path.clone(), at: 0 }, false, cx);
            self.move_to(Caret { path: self.caret.path.clone(), at: len }, true, cx);
            return;
        }
        // Else the whole note, every block (`selectAll`, an `AllSelection`).
        self.move_to(self.caret.clone(), false, cx);
        self.node_sel = Some((None, self.caret.clone(), self.doc_rev));
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_with_html(cx);
    }

    pub(crate) fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() || (self.selection_range().is_none() && self.cells.sel.is_none() && self.node_selection().is_none()) {
            return;
        }
        self.stored_marks = None;
        if self.node_selection().is_some() {
            self.copy(&Copy, window, cx);
            self.delete_selected_node(cx);
            return;
        }
        if self.cells.sel.is_some() {
            self.copy(&Copy, window, cx);
            self.cut_cells(cx);
            return;
        }
        self.delete_selection_with_undo(Kind::Other, true, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard(window, cx);
    }

    pub(crate) fn write_clipboard_text(text: String, cx: &mut Context<Self>) {
        #[cfg(feature = "shot")]
        if write_test_clipboard(&text) {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(crate) fn read_clipboard_item(cx: &mut Context<Self>) -> Option<ClipboardItem> {
        #[cfg(feature = "shot")]
        if let Some(item) = read_test_clipboard_item() {
            return item;
        }
        cx.read_from_clipboard()
    }

    pub(crate) fn source_selection(&self) -> Option<Range<usize>> {
        let r = self.sel_in_block()?;
        let path = &self.caret.path;
        (self.node_selection().is_none() && self.cells.sel.is_none()
            && (self.doc.is_code(path) || self.is_raw_block_open(path))).then_some(r)
    }

    /// Pastes text, read as Markdown (scripts call this too).
    pub fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.paste_text_with_mode(text, crate::settings::current().type_markdown, cx);
    }

    pub(crate) fn paste_text_with_mode(&mut self, text: &str, markdown: bool, cx: &mut Context<Self>) {
        self.commit_pending_source(cx);
        if !self.editable || self.marked.is_some() || self.touches_raw_html_slot() {
            return;
        }
        if self.paste_source_selection(Some(text), cx) {
            return;
        }
        let mut prepared = if markdown {
            match self.preflight_table_paste(text, cx) {
                crate::tablemenu::TablePastePreflight::Refused => return,
                crate::tablemenu::TablePastePreflight::Prepared(ready) => Some(ready),
                crate::tablemenu::TablePastePreflight::NotHandled => None,
            }
        } else {
            None
        };
        self.stored_marks = None;
        if self.node_selection().is_some() {
            self.checkpoint_isolated();
            let Some((lo, hi)) = self.take_node_selection(NodeEdit::ReplaceBlock) else { return };
            if !self.commit_prepared_table_paste(&mut prepared) {
                self.caret = if markdown {
                    self.doc.paste(&self.caret, text)
                } else {
                    self.doc.paste_plain(&self.caret, text)
                };
            }
            self.edited_span(lo, hi, cx);
            return;
        }
        if let Some((s, e)) = self.sel() {
            if s.path == e.path
                && !self.doc.is_code(&s.path)
                && !self.doc.is_frontmatter(&s.path)
                && !self.is_local_raw_block_cached(&s.path)
                && !self.doc.is_math_display(&s.path)
                && marklore_core::clipboard::is_paste_link_url(text)
            {
                self.checkpoint(Kind::Other);
                if self.doc.set_link(&s.path, s.at, e.at, text.trim(), "") {
                    self.edited(s.path.block, cx);
                    return;
                }
            }
        }
        if self.paste_cells_with_prepared(text, markdown, None, &mut prepared, cx) {
            return;
        }
        let gap_block = self.materialize_quote_gap().or_else(|| self.materialize_block_gap());
        if gap_block.is_none() {
            if self.caret_in_closed_block() && self.selection_range().is_none() {
                return;
            }
            self.checkpoint(Kind::Other);
        }
        let block = self.caret.path.block;
        let (mut lo, mut hi) = self.take_selection().unwrap_or((block, block + 1));
        if let Some(gb) = gap_block {
            lo = lo.min(gb);
            hi = hi.max(gb + 1);
        }
        if !self.commit_prepared_table_paste(&mut prepared) {
            self.caret = if markdown {
                self.doc.paste(&self.caret, text)
            } else {
                self.doc.paste_plain(&self.caret, text)
            };
        }
        self.edited_span(lo, hi, cx);
    }

    /// The selection as Markdown.
    pub fn copied(&self) -> Option<String> {
        self.copied_selection()
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_generated_index() { return self.show_toast(marklore_core::i18n::t("自动生成的目录为只读视图"), cx); }
        self.request_save(window, cx);
    }

    pub(crate) fn has_changes(&self) -> bool {
        self.has_unfinished_index_title()
            || (self.dirty || self.composition_before.is_some() || self.has_uncommitted_inline_edit())
                && self.baseline.differs(&self.note_text())
    }

    pub(crate) fn title_edit(&self) -> Option<&crate::indexview::TitleEditState> { self.index_title.as_ref() }
    pub(crate) fn open_title_field(&mut self, field: crate::indexview::TitleEditState) {
        self.index_title.get_or_insert(field);
    }

    pub(crate) fn give_up_title(&mut self, cx: &mut Context<Self>) -> bool {
        self.close_title_if(|field| !field.renaming(), cx)
    }

    /// The only way the open field goes away.
    fn close_title_if(
        &mut self,
        gone: impl FnOnce(&mut crate::indexview::TitleEditState) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self.index_title.take_if(gone) else { return false };
        field.close(cx);
        true
    }

    pub(crate) fn submit_title_rename(&mut self, cx: &mut Context<Self>) -> Option<crate::indexview::RenameRequest> {
        self.index_title.as_mut()?.submit(cx)
    }

    pub(crate) fn finish_title_rename(
        &mut self,
        request: &crate::indexview::RenameRequest,
        done: bool,
        follow: Option<crate::indexview::RenameFollow<'_>>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.index_title.as_ref().is_some_and(|f| f.waiting_for(request)) {
            return false;
        }
        if done {
            return self.close_title_if(|_| true, cx);
        }
        if let Some(field) = self.index_title.as_mut() {
            field.retry(cx);
        }
        if let Some(f) = follow && self.is_index_view() {
            let scan = crate::indexview::current_scan(self);
            if let Some(field) = self.index_title.as_mut() {
                field.follow_rename(&scan, &f);
            }
        }
        true
    }

    pub(crate) fn relocate_title(
        &mut self,
        scan: Option<&std::sync::Arc<marklore_core::index_list::IndexScan>>,
        edit: Option<(&str, Option<&marklore_core::index_list::TextChange>)>,
        keep_unlisted: bool,
        cx: &mut Context<Self>,
    ) {
        self.close_title_if(|field| !field.relocate(scan, edit, keep_unlisted), cx);
    }

    /// A tree operation may take only changes to the page itself. A pending
    /// title rename is a request on another file, even when it guards closing.
    pub(crate) fn open_page_draft(&self) -> Option<String> {
        if !self.dirty && self.composition_before.is_none() && !self.has_uncommitted_inline_edit() {
            return None;
        }
        let text = self.page_text();
        self.baseline.differs(&text).then_some(text)
    }

    // --- Save baseline, `dirty` and `doc_rev`: their only writers (editor_savebase.rs) ---
    pub(crate) fn saved_text(&self) -> &String { self.baseline.text() }
    /// Goes up whenever `saved_text` is set anew.
    pub(crate) fn saved_rev(&self) -> u64 { self.baseline.rev() }
    pub(crate) fn last_saved_id(&self) -> Option<&marklore_core::treeops::FileIdentity> { self.baseline.saved_id() }
    pub(crate) fn is_dirty(&self) -> bool { self.dirty }
    pub(crate) fn doc_rev(&self) -> u64 { self.doc_rev }
    /// The last paint is done and shows the document as it stands.
    pub(crate) fn paint_shows_doc(&self) -> bool { self.painted_doc_rev == self.doc_rev }
    /// `PaintRev::is_stale` of the last paint at `rev`, a pending source edit included.
    pub(crate) fn paint_is_stale(&self, rev: u64) -> bool {
        hitmap::PaintRev::at(self.painted_doc_rev).is_stale(self.modes.source_pending(), rev)
    }
    /// `PaintRev::hit_is_stale` of the last paint, for a handler the paint of `paint_rev` made.
    pub(crate) fn hit_is_stale(&self, rev: u64, paint_rev: u64) -> bool {
        hitmap::PaintRev::at(self.painted_doc_rev).hit_is_stale(self.modes.source_pending(), rev, paint_rev)
    }
    /// What was painted no longer counts, until `finish_paint`.
    pub(crate) fn forget_paint(&mut self) { self.painted_doc_rev = u64::MAX; }
    /// The paint is done: it shows the document's current revision.
    pub(crate) fn finish_paint(&mut self) { self.painted_doc_rev = self.doc_rev; }
    pub(crate) fn set_dirty(&mut self, dirty: bool) { self.dirty = dirty; }
    pub(crate) fn mark_dirty(&mut self) { self.dirty = true; }
    /// `dirty` from whether `live` (the note as it stands) differs from the baseline.
    pub(crate) fn refresh_dirty(&mut self, live: &str) { self.dirty = self.baseline.differs(live); }
    /// Next `doc_rev`, returning the previous one; undo and redo do not follow (see `bump_rev_keep_redo`).
    pub(crate) fn bump_rev(&mut self) -> u64 {
        #[cfg(test)]
        assert_eq!(self.doc.duplicate_block_id(), None, "duplicate BlockId in document");
        self.table_sorts.follow(&self.doc);
        let prev = self.doc_rev; self.doc_rev = prev.wrapping_add(1); prev
    }
    /// `bump_rev` with the undo shadow following the new revision.
    pub(crate) fn bump_rev_follow_shadow(&mut self) { let prev = self.bump_rev(); self.undo.follow_shadow_rev(prev, self.doc_rev); }
    /// Session draft restore: the draft's `base` becomes the baseline (file id kept), then `dirty` against the written text.
    pub(crate) fn restore_draft_base(&mut self, base: String) { self.baseline.rebase_keep_id(base); self.refresh_dirty(&self.written_text()); }
    /// Backlink repair (tree-op queue) rewrote the file under unsaved edits: new baseline, file id cleared.
    pub(crate) fn mark_saved_external(&mut self, text: String) { self.baseline.mark_saved_external(text); self.refresh_dirty(&self.written_text()); }
    /// A confirmed tree rewrite (move, rename, recycle or restore of this note or a folder above it) changed
    /// the file this note saved against: forget its identity so a later save never compares against a stale one.
    pub(crate) fn forget_saved_identity(&mut self) { self.baseline.forget_saved_id(); }
    /// Backlink repair rewrote a file with no unsaved edits: take its text whole, then clear the file id.
    pub(crate) fn reload_external_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.may_replace_from_outside(cx) {
            return false;
        }
        self.baseline.rebase_keep_id(text.to_string());
        self.replace_whole_document_text(text, cx);
        self.forget_saved_identity();
        true
    }
    /// Replaces the document and its baseline together (generated folder index title); file id kept.
    /// Only a generated folder index: in any other editor it would drop the draft, so it does nothing.
    pub(crate) fn swap_generated_index_document(&mut self, doc: Document, saved: String) {
        if !self.is_generated_index() { return; }
        self.doc = doc; self.baseline.rebase_keep_id(saved); self.bump_rev();
    }

    pub(crate) fn apply_proposal_text(&mut self, text: String, cx: &mut Context<Self>) {
        let mut snap = self.snapshot();
        snap.raw_text = Some(self.note_text());
        self.push_undo(snap);
        self.apply_document_text(text, true, cx);
        cx.notify();
    }

    pub(crate) fn set_library_root(&mut self, library_root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.library_root == library_root {
            return;
        }
        self.library_root = library_root;
        self.refresh_breadcrumb(cx);
        cx.notify();
    }

    pub(crate) fn refresh_breadcrumb(&mut self, cx: &mut Context<Self>) {
        self.refresh_breadcrumb_with_roots(None, cx);
    }

    pub(crate) fn set_file_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = resolve_library_root_for_path(
            &path,
            self.library_index.as_ref().map(|idx| idx.read(cx).roots.as_slice()),
            self.library_root.as_deref(),
        );
        self.set_file_path_with_root(path, root, cx);
    }

    pub(crate) fn set_file_path_with_root(
        &mut self,
        path: PathBuf,
        library_root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.is_generated_index() {
            self.file = path.clone();
            self.library_root = library_root;
            self.enable_generated_index(path, cx);
            return;
        }
        let now_diff = crate::diffview::is_diff(&path);
        let switching = self.is_diff() != now_diff;
        if switching {
            self.commit_edits_quiet(cx);
        }
        let old_file = std::mem::replace(&mut self.file, path);
        self.library_root = library_root;
        let inv = [old_file, self.file.clone()];
        crate::breadcrumb::invalidate_breadcrumb_cache(Some(&inv));
        let want = !now_diff && crate::indexview::is_index_file(&self.file);
        if want && self.index_view.is_none() {
            self.index_view = Some(crate::indexview::IndexViewState::new());
        } else if !want {
            let had_subs = self.index_view.as_ref().is_some_and(|ix| !ix.subfolders.is_empty());
            let keep_unlisted = self.has_unfinished_index_title();
            self.index_view = None;
            self.reconcile_title_edit_after_replace(keep_unlisted, cx);
            if had_subs {
                self.notify_shell_follow_disk(cx);
            }
        } else if let Some(ix) = &mut self.index_view {
            ix.invalidate_folder();
        }
        if switching {
            if now_diff { (self.library_index, self._lib_sub) = (None, None); }
            self.reconcile_diff_for_path(&self.note_text(), self.dirty, cx);
        }
        self.refresh_breadcrumb(cx);
        cx.notify();
    }

    pub(crate) fn apply_document_text(&mut self, text: String, dirty: bool, cx: &mut Context<Self>) {
        let keep_unlisted = self.has_unfinished_index_title();
        self.drop_overlays_on_doc_replace(cx);
        self.drop_prop_edit();
        let (next_doc, next_diff) = self.open_reader_doc(&text);
        let old_open = self.raw_block_open();
        let mut old_doc = self.replace_doc(next_doc);
        // The place beside a block holds as long as that very block is there.
        let gap = self.gap_at_caret().filter(|(p, _)| old_doc.node(p) == self.doc.node(p));
        self.diff_offsets = next_diff;
        self.undo.materialize_raw_text(&mut old_doc);
        self.editable = self.doc.editable();
        self.modes_text_applied(&text, cx);
        if !dirty {
            self.baseline.rebase_keep_id(text);
        }
        self.set_dirty(dirty);
        self.bump_rev();
        self.undo.init_shadow(&self.doc, self.doc_rev);
        self.active = None;
        if let Some(ix) = &mut self.index_view {
            ix.on_document_replaced();
        }
        self.reconcile_title_edit_after_replace(keep_unlisted, cx);
        self.places.clear();
        self.places_cache.invalidate();
        self.places_rev = 0;
        self.marked = None;
        self.composition_before = None;
        self.anchor = None;
        self.quote_gap = None;
        self.reset_pointer_and_hit_state();
        if !self.editable {
            self.clear_raw_block_open();
        }
        self.outline_target = None;
        self.outline_dirty = true;
        self.stop_scrolling();
        if gap.is_none() {
            if old_open.as_ref() == Some(&self.caret.path)
                && let Some(new_open) = self.raw_block_open()
            {
                self.caret.path = new_open;
            }
            self.caret = resolve_reloaded_caret(&self.doc, &self.caret);
        }
        self.block_gap = gap;
        self.list.reset(self.doc.blocks.len());
        let font_px = f32::from(self.style.size);
        let (places_cache, places) = crate::sections::PlacesCache::init(
            &self.doc.blocks,
            font_px,
            crate::settings::revision(),
        );
        self.places_cache = places_cache;
        self.places = places;
        self.places_rev = self.doc_rev;
        if self.is_index_view() {
            let hints = self.estimate_note_heights(0..self.doc.blocks.len());
            crate::scrollbar::set_item_height_hints(&self.list, hints);
        } else {
            self.reestimate_rows(None, false);
        }
        self.settle();
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn reload_from_disk(&mut self, cx: &mut Context<Self>) {
        if let Ok(text) = marklore_core::library::read_text_capped(&self.file) {
            self.undo.clear();
            self.apply_document_text(text, false, cx);
        }
    }

    pub(crate) fn replace_text_in_memory(&mut self, next: String, cx: &mut Context<Self>) {
        self.apply_document_text(next, true, cx);
    }

    fn reparse_for_cjk_emphasis(&mut self, cx: &mut Context<Self>) {
        self.commit_index_title_edit_quiet(cx);
        let mut scroll_top = self.list.logical_scroll_top();
        let text = self.note_text();
        let dirty = self.dirty;
        self.apply_document_text(text, dirty, cx);
        self.outline_dirty = true;
        let max_ix = self.doc.blocks.len().saturating_sub(1);
        scroll_top.item_ix = scroll_top.item_ix.min(max_ix);
        self.list.scroll_to(scroll_top);
    }

    pub(crate) fn nav_anchor(&self, target_id: Option<String>) -> crate::history::NavAnchor {
        if self.modes.is_source()
            && let Some(src) = &self.modes.source
            && let Some(list) = self.source_list.as_ref().filter(|(id, _)| *id == src.entity_id()).map(|(_, l)| l).or(self.modes.source_list.as_ref())
        {
            let top = list.logical_scroll_top();
            return crate::history::NavAnchor {
                block: top.item_ix,
                in_source: true,
                offset_y: f32::from(top.offset_in_item),
                caret_path: None,
                caret_at: 0,
                target_id,
            };
        }
        if self.is_index_view()
            && let Some(anchor) = &self.pending_index_scroll
        {
            return crate::history::NavAnchor { target_id, ..anchor.clone() };
        }
        let top = self.list.logical_scroll_top();
        let in_index = self.is_index_view();
        crate::history::NavAnchor {
            block: top.item_ix,
            in_source: false,
            offset_y: f32::from(top.offset_in_item),
            caret_path: (!in_index).then(|| self.caret.path.clone()),
            caret_at: if in_index { 0 } else { self.caret.at },
            target_id,
        }
    }

    pub(crate) fn restore_nav_anchor(
        &mut self,
        anchor: &crate::history::NavAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_nav_anchor_opts(anchor, true, window, cx);
    }

    pub(crate) fn restore_nav_anchor_preserving_folds(
        &mut self,
        anchor: &crate::history::NavAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_nav_anchor_opts(anchor, false, window, cx);
    }

    fn restore_nav_anchor_opts(
        &mut self,
        anchor: &crate::history::NavAnchor,
        expand: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_index_view() && anchor.target_id.is_none()
            && !self.index_view.as_ref().is_some_and(crate::indexview::index_slots_ready)
        {
            self.pending_index_scroll = Some(anchor.clone());
            cx.notify();
            return;
        }
        self.pending_index_scroll = None;
        let Some(converted) = self.anchor_for_mode(anchor, cx) else { return };
        let anchor = converted.as_ref();
        self.outline_target = None;
        self.outline_dirty = true;
        self.stop_scrolling();
        if self.modes.is_source()
            && let Some(src) = self.modes.source.clone()
        {
            let id = src.entity_id();
            if self.source_list.as_ref().is_none_or(|(prev, _)| *prev != id) {
                self.source_list = Some((id, src.read(cx).list.clone()));
            }
            if let Some(target) = &anchor.target_id {
                self.scroll_to_heading_internal(target, false, window, cx);
            } else {
                let scrolled = src.update(cx, |s, cx| {
                    let Some(off) = clamp_scroll_offset(anchor.block, anchor.offset_y, s.list.item_count()) else {
                        return false;
                    };
                    s.jump_to(off);
                    cx.notify();
                    true
                });
                if scrolled {
                    window.refresh();
                    cx.notify();
                }
            }
            return;
        }
        if self.is_index_view() {
            if let Some(id) = &anchor.target_id {
                self.scroll_to_heading_internal(id, false, window, cx);
            } else if let Some(off) = clamp_scroll_offset(anchor.block, anchor.offset_y, self.list.item_count()) {
                self.list.scroll_to(off);
                window.refresh();
                cx.notify();
            }
            return;
        }
        if let Some(caret) = resolve_nav_caret(&self.doc, anchor) {
            self.caret = caret;
            self.drop_stray_gap();
            self.anchor = None;
        }
        if let Some(id) = &anchor.target_id {
            self.scroll_to_heading_internal(id, false, window, cx);
        } else if let Some(off) = clamp_scroll_offset(anchor.block, anchor.offset_y, self.doc.blocks.len()) {
            if expand {
                let target_path = self.nav_anchor_reveal_path(anchor, off.item_ix);
                self.reveal_path_for_navigation(&target_path);
                if !target_path.steps.is_empty() && anchor.offset_y <= 0.5 {
                    self.settle_at_heading(target_path, 4);
                }
            }
            self.list.scroll_to(off);
            window.refresh();
            cx.notify();
        }
    }

    pub(crate) fn bump_rev_keep_redo(&mut self) {
        let prev = self.bump_rev();
        self.undo.follow_rev(prev, self.doc_rev);
        self.undo.follow_shadow_rev(prev, self.doc_rev);
        if let Some((_, _, rev)) = &mut self.node_sel && *rev == prev {
            *rev = self.doc_rev;
        }
    }

    pub(crate) fn stamp_modified_before_save(&mut self, cx: &mut Context<Self>) {
        if self.is_diff() || !crate::settings::current().stamp_modified || !self.can_save() {
            return;
        }
        // A title still being typed is not on the page yet.
        let cur = self.page_text();
        if cur == *self.saved_text() {
            return;
        }
        let stamped = marklore_core::properties::restamp_note(
            &cur,
            self.saved_text(),
            crate::ctxprops::current_now(),
        );
        if stamped == cur {
            return;
        }
        if self.modes.is_source() {
            if let Some(src) = self.modes.source.clone() {
                src.update(cx, |s, cx| s.apply_from_rich(&stamped, cx));
            }
            if let Some(front) = marklore_core::properties::split_front(&stamped) {
                if self.doc.has_frontmatter() {
                    self.doc
                        .set_frontmatter_source(&TextPath::top(0), front.source.to_string());
                }
            }
            if self.modes.verbatim.is_some() {
                self.modes.verbatim = Some(stamped);
            }
            self.bump_rev_keep_redo();
            cx.notify();
            return;
        }
        if let Some(front) = marklore_core::properties::split_front(&stamped) {
            let new_fm = front.source.to_string();
            let old_fm = self
                .doc
                .frontmatter_source(&TextPath::top(0))
                .map(str::to_string);
            self.doc.set_frontmatter_source(&TextPath::top(0), new_fm.clone());
            self.undo.sync_block(&self.doc, 0, self.doc_rev);
            if let Some(old) = old_fm.as_deref() {
                self.undo.update_frontmatter_snapshots(&self.doc, old, &new_fm);
            }
        }
        if self.modes.verbatim.is_some() {
            self.modes.verbatim = Some(stamped);
        }
        self.bump_rev_keep_redo();
        if !self.doc.blocks.is_empty() {
            self.list.remeasure_items(0..1);
        }
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn request_save(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.has_shell_host() {
            self.emit_event(EditorEvent::SaveRequest, cx);
            return;
        }
        let _ = self.save_file(cx);
    }

    pub(crate) fn commit_pending_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_image_box(cx);
        self.commit_prop_edit(false, window, cx);
        self.commit_open_footnote();
        self.flush_source_before_save(cx);
    }

    /// Takes what is typed in an open field into the note before its tab or window closes.
    pub(crate) fn commit_before_leaving(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_image_box(cx);
        self.leave_math_pop(window, cx);
        self.commit_prop_edit(false, window, cx);
        self.commit_open_footnote();
    }

    /// Commits non-title edits before Save As and returns the written text,
    /// leaving an unfinished index title field open on the page it came from.
    pub(crate) fn prepare_for_save_as(
        &mut self,
        stamp: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        self.commit_non_title_edits(Some(window), cx);
        if stamp {
            self.stamp_modified_before_save(cx);
        }
        self.written_text()
    }

    pub(crate) fn prepare_for_save(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Option<PathBuf>, PathBuf, String, String, crate::history::NavAnchor)> {
        if !self.can_save() {
            return None;
        }
        self.commit_edits_quiet(cx);
        self.stamp_modified_before_save(cx);
        Some((
            self.library_root.clone(),
            self.file.clone(),
            self.saved_text().clone(),
            self.note_text(),
            self.nav_anchor(None),
        ))
    }

    pub(crate) fn apply_save_result(
        &mut self,
        text: &str,
        saved_id: Option<Option<marklore_core::treeops::FileIdentity>>,
        cx: &mut Context<Self>,
    ) {
        self.baseline.record_save(text.to_string(), saved_id);
        self.refresh_dirty(&self.written_text());
        self.notify_index_saved(text, cx);
        crate::breadcrumb::invalidate_breadcrumb_cache(Some(std::slice::from_ref(&self.file)));
        self.modes.save_failed = false;
        self.status = format!("saved {} bytes", self.saved_text().len());
        cx.notify();
    }

    pub(crate) fn apply_save_error(&mut self, err: &str, cx: &mut Context<Self>) {
        self.modes.save_failed = true;
        self.status = marklore_core::i18n::tf!("保存失败：{}", err);
        cx.notify();
    }

    pub(crate) fn save_file(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.commit_edits_quiet(cx);
        self.stamp_modified_before_save(cx);
        let result = self.write_file();
        if result.is_ok() {
            let text = self.saved_text().clone();
            self.notify_index_saved(&text, cx);
            crate::breadcrumb::invalidate_breadcrumb_cache(Some(std::slice::from_ref(&self.file)));
            if let Some(shell) = self.ai_marks.shell.clone() {
                let path = self.file.clone();
                let id = self.last_saved_id().cloned();
                cx.spawn(async move |_, cx| {
                    let _ = shell.update(cx, |s, _| s.record_marklore_save(&path, &text, id));
                })
                .detach();
            }
        }
        self.modes.save_failed = result.is_err();
        self.status = match &result {
            Ok(()) => format!("saved {} bytes", self.saved_text().len()),
            Err(e) => marklore_core::i18n::tf!("保存失败：{}", e),
        };
        cx.notify();
        result
    }

    /// Every save backs up the bytes it replaces first (Electron's
    /// `FileStore.save`); a backup that fails stops the save and the edits
    /// stay here.
    fn write_file(&mut self) -> Result<(), String> {
        if !self.can_save() { return Err("read-only".into()); }
        let text = self.note_text();
        let saved = marklore_core::library::save_note_with_identity(
            self.library_root.as_deref(),
            &self.file,
            self.saved_text(),
            &text,
            &crate::backups_dir(),
        )?;
        self.baseline.record_save(text.clone(), Some(saved.and_then(|(_, id)| id)));
        self.refresh_dirty(&self.written_text());
        Ok(())
    }

    // --- Rendering ------------------------------------------------------------

    pub(crate) fn reset_spy_cache(&mut self) {
        self.last_spy_sent = None;
    }

    /// After an edit replacing `lo..old_hi` with `lo..new_hi`: kept when it is
    /// the only edit since the outline was built.
    pub(crate) fn note_outline_touch(&mut self, lo: usize, old_hi: usize, new_hi: usize) {
        if self.is_index_view() {
            // Heading text can change while the index slots keep the same shape.
            self.outline_dirty = true;
        }
        self.outline_touch = (self.outline_rev + 1 == self.doc_rev).then_some(crate::sections::EditTouch {
            lo,
            old_hi,
            new_hi,
            rev: self.doc_rev,
        });
    }

    pub(crate) fn has_outline_target(&self) -> bool {
        self.outline_target.is_some()
    }

    /// Scrolled by hand: an outline entry clicked is no longer kept marked
    /// (Electron `outline.release`), and the place read decides again.
    pub(crate) fn note_manual_scroll(&mut self, cx: &mut Context<Self>) {
        self.pending_index_scroll = None;
        self.last_spy_sent = None;
        self.clear_pending_reveal();
        if self.outline_target.take().is_some() {
            self.smooth_scroll.cancel();
        }
        self.drag.pending_pin = None;
        if self.dragging {
            self.drag.pending_drag_sample = self.drag.last_pos;
            self.drag.follows_page = true;
        }
        self.emit_event(EditorEvent::ManualScroll, cx);
    }

    pub(crate) fn scroll_to_outline_path(
        &mut self,
        path: &TextPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_index_view() {
            return self.scroll_to_index_outline(path, window, cx);
        }
        if self.jump_outline_in_source(path, window, cx) || path.block >= self.doc.blocks.len() {
            return;
        }
        let unfolded = self.reveal_path_for_navigation(path);
        // Electron's `jump` records the place left and the heading in the
        // reading history (`readingHistory.visit`), as a link to a heading does.
        if self.has_shell_host() {
            let origin = self.nav_anchor(None);
            let dest = crate::history::NavAnchor {
                block: path.block,
                in_source: false,
                offset_y: 0.0,
                caret_path: Some(path.clone()),
                caret_at: 0,
                target_id: None,
            };
            self.emit_event(EditorEvent::HeadingJump { origin, dest }, cx);
        }
        // Electron's `jump` (`select: true`): in Edit mode the caret goes to
        // the heading's start. Set without a reveal, which would cut the glide.
        if self.marked.is_none() && self.flat_cached(path).is_some() {
            self.cells.sel = None;
            self.anchor = None;
            self.block_gap = None;
            self.quote_gap = None;
            if self.caret.path != *path {
                self.active = None;
            }
            self.caret = Caret { path: path.clone(), at: 0 };
            self.settle();
            cx.notify();
        }
        self.reveal = 0;
        self.zoom_pin = None;
        self.smooth_scroll.cancel();
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            self.outline_target = Some(OutlineJump::new(path.clone(), self.smooth_scroll.generation()));
            self.smooth_scroll.request_reveal_frame(window);
            return;
        }
        let span = self
            .list
            .item_span(path.block)
            .map(|(y, h)| (f32::from(y), f32::from(h)));
        let painted_y = self.painted.get(path).map(|(b, _)| f32::from(b.origin.y));
        let sa = self.places.get(path.block).map_or(0.0, |p| p.space_above)
            + if path.block == 0 { f32::from(self.note_top_inset) } else { 0.0 };
        let (est_offset, est_content, _) = crate::scrollbar::estimated_metrics(&self.list);
        let (delta, exact_now) = outline_initial_delta(
            unfolded,
            path.steps.is_empty(),
            painted_y,
            span,
            sa,
            f32::from(view.top() + self.block_jump_inset()) - OUTLINE_TOP_OFFSET,
            f32::from(est_offset),
            f32::from(est_content),
            path.block,
            self.doc.blocks.len(),
        );
        let short_limit = (f32::from(view.size.height) * 2.0).max(1200.0);
        let is_short = !unfolded && delta.abs() <= short_limit && (exact_now || path.steps.is_empty());
        let motion = if is_short { crate::smooth_scroll::Motion::Wheel } else { crate::smooth_scroll::Motion::Drag };
        if crate::smooth_scroll::is_instant(motion, cx) {
            let offset_in_item = outline_block_offset(path.steps.is_empty(), sa, self.block_jump_inset());
            self.list.scroll_to(gpui::ListOffset { item_ix: path.block, offset_in_item });
        } else if delta.abs() > 1.0 {
            self.smooth_scroll.clone().scroll_for_outline(delta, !is_short, window, cx);
        }
        self.outline_target = Some(OutlineJump::new(path.clone(), self.smooth_scroll.generation()));
        if !self.smooth_scroll.is_animating() {
            cx.notify();
            self.smooth_scroll.request_reveal_frame(window);
        }
    }

    pub(crate) fn is_at_doc_bottom(&self, view: gpui::Bounds<Pixels>) -> bool {
        let Some(last) = self.list.item_count().checked_sub(1) else { return true; };
        self.list.bounds_for_item(last).is_some_and(|b| b.bottom() <= view.bottom() + px(1.0))
    }

    fn scroll_up_exact(&self, current_top: gpui::ListOffset, need: Pixels) {
        let next = walk_back_offset(current_top, need, |ix| {
            if self.folded_away(ix) {
                Some(px(0.0))
            } else {
                self.list.item_span(ix).map(|(_, h)| h)
            }
        });
        self.list.scroll_to(next);
    }

    pub(crate) fn step_outline_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_index_view() {
            return self.step_index_outline_target(window, cx);
        }
        let Some(mut target) = self.outline_target.clone() else {
            return;
        };
        let smooth_gen = self.smooth_scroll.generation();
        if smooth_gen != target.smooth_gen || target.path.block >= self.doc.blocks.len() {
            self.outline_target = None;
        self.outline_dirty = true;
            return;
        }
        if self.smooth_scroll.is_animating() {
            return;
        }
        let view = self.list.viewport_bounds();
        if view.size.height <= px(0.0) {
            return;
        }
        let shown = self.drawn_text(&target.path);
        if shown.is_none() && self.reveal_path_for_navigation(&target.path) {
            cx.notify();
            self.smooth_scroll.request_reveal_frame(window);
            return;
        }
        if shown.as_ref().is_some_and(|shown| crate::rawdraw::hscroll::reveal_match(self, &target.path, shown, &[])) {
            self.smooth_scroll.request_reveal_frame(window);
        }
        let painted_y = shown.map(|shown| f32::from(shown.bounds.origin.y));
        let block_overlaps_view = self
            .list
            .bounds_for_item(target.path.block)
            .is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom());
        let current_top = self.list.logical_scroll_top();
        let at_bottom = self.is_at_doc_bottom(view);
        match decide_outline_step(
            &target,
            smooth_gen,
            false,
            painted_y,
            block_overlaps_view,
            f32::from(view.top() + self.block_jump_inset()) - OUTLINE_TOP_OFFSET,
            current_top,
            at_bottom,
        ) {
            OutlineStep::Wait => {}
            OutlineStep::Done => {
                self.outline_target = None;
        self.outline_dirty = true;
            }
            OutlineStep::Adjust(delta) => {
                target.tries -= 1;
                target.last_adjust_top = Some(current_top);
                target.repainted_once = false;
                self.outline_target = Some(target);
                if delta > 0.0 {
                    self.list.scroll_by(px(delta));
                } else {
                    self.scroll_up_exact(current_top, px(-delta));
                }
                cx.notify();
                self.smooth_scroll.request_reveal_frame(window);
            }
            OutlineStep::Repaint => {
                target.tries -= 1;
                target.repainted_once = true;
                target.last_adjust_top = None;
                self.outline_target = Some(target);
                cx.notify();
                self.smooth_scroll.request_reveal_frame(window);
            }
            OutlineStep::ScrollToBlock => {
                target.tries -= 1;
                target.last_adjust_top = None;
                target.repainted_once = false;
                let block = target.path.block;
                let sa = self.places.get(block).map_or(0.0, |p| p.space_above);
                let offset = outline_block_offset(target.path.steps.is_empty(), sa, self.block_jump_inset());
                self.outline_target = Some(target);
                self.list.scroll_to(gpui::ListOffset {
                    item_ix: block,
                    offset_in_item: offset,
                });
                cx.notify();
                self.smooth_scroll.request_reveal_frame(window);
            }
        }
    }

    pub(crate) fn spy_needs_update(&self) -> bool {
        self.last_spy_sent != Some((self.doc_rev, crate::outline::compute_spy_current(self, &self.outline_items)))
    }

    pub(crate) fn step_outline_spy(&mut self, cx: &mut Context<Self>) {
        let now = crate::outline::compute_spy_current(self, &self.outline_items);
        let key = (self.doc_rev, now);
        if self.last_spy_sent == Some(key) {
            return;
        }
        self.last_spy_sent = Some(key);
        self.emit_event(EditorEvent::OutlineSpy(now), cx);
    }
}

impl gpui::EventEmitter<EditorEvent> for Editor {}

#[cfg(test)]
mod outline_jump_tests {
    use super::*;
    use crate::indexview::index_slots_ready;

    fn target(epoch: u64) -> OutlineJump {
        OutlineJump::new(TextPath::top(10), epoch)
    }

    fn off(item_ix: usize, offset: f32) -> gpui::ListOffset {
        gpui::ListOffset { item_ix, offset_in_item: px(offset) }
    }

    #[test]
    fn decide_outline_step_handles_painted_and_clamps() {
        let mut t = target(5);
        // Generation mismatch cancels at once.
        assert_eq!(decide_outline_step(&t, 6, false, Some(200.0), true, 40.0, off(8, 0.0), false), OutlineStep::Done);
        // Active glide waits.
        assert_eq!(decide_outline_step(&t, 5, true, Some(200.0), true, 40.0, off(8, 0.0), false), OutlineStep::Wait);
        // Within tolerance (±4 px of view_top + 32 = 72) finishes.
        assert_eq!(decide_outline_step(&t, 5, false, Some(72.0), true, 40.0, off(8, 0.0), false), OutlineStep::Done);
        assert_eq!(decide_outline_step(&t, 5, false, Some(76.0), true, 40.0, off(8, 0.0), false), OutlineStep::Done);
        assert_eq!(decide_outline_step(&t, 5, false, Some(68.0), true, 40.0, off(8, 0.0), false), OutlineStep::Done);
        // Off-target positive and negative adjust by exact delta.
        assert_eq!(decide_outline_step(&t, 5, false, Some(120.0), true, 40.0, off(8, 0.0), false), OutlineStep::Adjust(48.0));
        assert_eq!(decide_outline_step(&t, 5, false, Some(50.0), true, 40.0, off(8, 0.0), false), OutlineStep::Adjust(-22.0));
        // Clamped at top or bottom finishes.
        assert_eq!(decide_outline_step(&t, 5, false, Some(50.0), true, 40.0, off(0, 0.0), false), OutlineStep::Done);
        assert_eq!(decide_outline_step(&t, 5, false, Some(400.0), true, 40.0, off(8, 0.0), true), OutlineStep::Done);
        // Unchanged scroll_top after an adjust means list clamped -> Done.
        t.last_adjust_top = Some(off(8, 10.0));
        assert_eq!(decide_outline_step(&t, 5, false, Some(120.0), true, 40.0, off(8, 10.0), false), OutlineStep::Done);
    }

    #[test]
    fn decide_outline_step_handles_unpainted_blocks() {
        let mut t = target(3);
        // Off-screen target jumps straight to block.
        assert_eq!(decide_outline_step(&t, 3, false, None, false, 40.0, off(2, 0.0), false), OutlineStep::ScrollToBlock);
        // Visible block not yet painted asks for one repaint first, then ScrollToBlock.
        assert_eq!(decide_outline_step(&t, 3, false, None, true, 40.0, off(9, 0.0), false), OutlineStep::Repaint);
        t.repainted_once = true;
        assert_eq!(decide_outline_step(&t, 3, false, None, true, 40.0, off(9, 0.0), false), OutlineStep::ScrollToBlock);
        // Tries exhausted stops cleanly.
        t.tries = 0;
        assert_eq!(decide_outline_step(&t, 3, false, None, false, 40.0, off(9, 0.0), false), OutlineStep::Done);
    }

    #[test]
    fn walk_back_offset_steps_across_measured_folded_and_unmeasured_items() {
        let heights = [Some(px(40.0)), Some(px(0.0)), Some(px(30.0)), Some(px(50.0))];
        // Within current item.
        assert_eq!(walk_back_offset(off(3, 25.0), px(10.0), |i| heights[i]), off(3, 15.0));
        // Across item 2 (30px) and folded item 1 (0px) into item 0 (40px).
        assert_eq!(walk_back_offset(off(3, 10.0), px(50.0), |i| heights[i]), off(0, 30.0));
        // Unmeasured gap stops cleanly at the unmeasured item's start.
        let with_gap = [Some(px(40.0)), None, Some(px(30.0)), Some(px(50.0))];
        assert_eq!(walk_back_offset(off(3, 10.0), px(50.0), |i| with_gap[i]), off(1, 0.0));
        // Clamps at item 0 offset 0.
        assert_eq!(walk_back_offset(off(2, 10.0), px(200.0), |i| heights[i]), off(0, 0.0));
    }

    #[test]
    fn outline_initial_delta_ignores_stale_painted_coords() {
        // Top-level heading prefers live `span` over stale `painted_y`.
        assert_eq!(
            outline_initial_delta(false, true, Some(72.0), Some((280.0, 22.0)), 18.0, 40.0, 0.0, 5000.0, 5, 100),
            (226.0, true)
        );
        // Nested heading uses `painted_y` when within `span`.
        assert_eq!(
            outline_initial_delta(false, false, Some(150.0), Some((120.0, 80.0)), 0.0, 40.0, 0.0, 5000.0, 5, 100),
            (78.0, true)
        );
        // Nested heading rejects stale `painted_y` outside `span` and falls back to `span`.
        assert_eq!(
            outline_initial_delta(false, false, Some(50.0), Some((300.0, 80.0)), 0.0, 40.0, 0.0, 5000.0, 5, 100),
            (228.0, false)
        );
        // Unfolded or unmeasured heading falls back to estimate when `span` is `None`.
        assert_eq!(
            outline_initial_delta(true, true, Some(72.0), None, 0.0, 40.0, 100.0, 5000.0, 10, 100),
            (368.0, false)
        );
    }

    #[cfg(feature = "shot")]
    fn outline_test_style() -> crate::textblock::TextStyle {
        let font = gpui::font("sans");
        crate::textblock::TextStyle {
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
            page_scale: 1.0,
        }
    }

    #[cfg(feature = "shot")]
    fn outline_long_list_note(cjk: bool) -> String {
        let item = if cjk {
            "列表条目记录长行说明 内容摘要测试数据一 补充描述格式校验二 展开细节跨行排布三 核对高度估算偏差四 保持字距稳定测试五 列表条目记录长行说明 内容摘要测试数据六 补充描述格式校验七 展开细节跨行排布八 结尾。"
        } else {
            "alpha012 beta3456 gamma789 delta012 epsilon3 zeta4567 eta89012 theta345 iota6789 kappa012 lambda34 mu567890 nu123456 xi789012 omicron3 pi456789 rho01234"
        };
        let mut out = String::from("# Outline Jump Long List Note\n\n");
        for s in 0..14 {
            out.push_str(&format!("## Section {s:02} Heading\n\n"));
            for i in 0..19 {
                if s == 0 && i == 2 {
                    out.push_str("### Near Subsection\n\n");
                }
                if i % 2 == 0 {
                    out.push_str(&format!("- {item}\n- {item}\n\n"));
                } else {
                    out.push_str(&format!("1. {item}\n2. {item}\n\n"));
                }
            }
        }
        out
    }

    #[cfg(feature = "shot")]
    fn find_heading_path(ed: &Editor, needle: &str) -> TextPath {
        let ix = (0..ed.doc.blocks.len())
            .find(|&ix| {
                ed.doc
                    .flat(&TextPath::top(ix))
                    .is_some_and(|f| f.text.contains(needle))
            })
            .unwrap_or_else(|| panic!("missing heading containing {needle:?}"));
        TextPath::top(ix)
    }

    #[cfg(feature = "shot")]
    fn open_outline_test_editor(
        cx: &mut gpui::TestAppContext,
        text: String,
        reduce_motion: bool,
    ) -> (Entity<Editor>, gpui::VisualTestContext) {
        cx.update(|cx| cx.set_reduce_motion(reduce_motion));
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            Editor::from_text(
                PathBuf::from("OutlineNote.md"),
                text,
                None,
                outline_test_style(),
                "test",
                18,
                PathBuf::new(),
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.run_until_parked();
        for _ in 0..4 {
            if vcx.update(|w, cx| w.simulate_next_frame(cx)) == 0 {
                break;
            }
            vcx.run_until_parked();
        }
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(
                e.doc.blocks.len() > 256,
                "expected >256 blocks to keep unmeasured hints active, got {}",
                e.doc.blocks.len()
            );
            assert!(e.list.viewport_bounds().size.height > px(0.0));
        });
        (ed, vcx.clone())
    }

    #[cfg(feature = "shot")]
    fn jump_outline_and_check_frames(
        vcx: &mut gpui::VisualTestContext,
        ed: &Entity<Editor>,
        target_path: &TextPath,
        direction: i8,
        expect_smooth: bool,
        label: &str,
    ) {
        let (initial_top, initial_gen, target_y) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let (_, top, list_gen) = e
                .list
                .scroll_delta_from_untracked(gpui::ListOffset::default(), u64::MAX);
            let target_y = e.list.viewport_bounds().top() + e.block_jump_inset();
            (top, list_gen, target_y)
        });

        let _guard = crate::modes::begin_frame_probe(
            ed.entity_id(),
            target_path.clone(),
            Some((initial_top, initial_gen)),
        );

        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| e.scroll_to_outline_path(target_path, w, cx));
        });
        vcx.run_until_parked();

        let mut steps = 0usize;
        while vcx.update(|_, cx| {
            let e = ed.read(cx);
            e.smooth_scroll.is_animating() || e.has_outline_target()
        }) {
            assert!(steps < 120, "{label}: outline jump did not settle within 120 frames");
            let ran = vcx.update(|w, cx| w.simulate_next_frame(cx));
            vcx.run_until_parked();
            if ran == 0 {
                vcx.update(|w, _| w.refresh());
                vcx.run_until_parked();
            }
            steps += 1;
        }

        for _ in 0..3 {
            vcx.update(|w, cx| {
                w.simulate_next_frame(cx);
                w.refresh();
            });
            vcx.run_until_parked();
        }

        let frames = crate::modes::take_frame_probe();
        assert!(
            !frames.is_empty(),
            "{label}: expected recorded frames during outline jump"
        );

        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(
                !e.smooth_scroll.is_animating() && !e.has_outline_target(),
                "{label}: outline jump still pending after settle"
            );
            if expect_smooth {
                let anim_frames = frames.iter().filter(|f| f.animating).count();
                assert!(
                    anim_frames >= 2,
                    "{label}: expected multi-frame smooth scroll, got {anim_frames} animating frames ({frames:?})"
                );
            } else {
                assert!(
                    frames.iter().all(|f| !f.animating),
                    "{label}: reduce_motion jump should not animate ({frames:?})"
                );
            }

            for (ix, frame) in frames.iter().enumerate() {
                let step = frame.step_px.unwrap_or(0.0);
                if direction > 0 {
                    assert!(
                        step >= -1.0,
                        "{label}: frame {ix} scrolled backward during downward jump: step={step:.2} frames={frames:?}"
                    );
                } else {
                    assert!(
                        step <= 1.0,
                        "{label}: frame {ix} scrolled backward during upward jump: step={step:.2} frames={frames:?}"
                    );
                }

                let rem_to_final = e
                    .list
                    .scroll_delta_from_untracked(frame.scroll_top, initial_gen)
                    .0
                    .map(f32::from)
                    .expect("same list structure generation during jump");
                if direction > 0 {
                    assert!(
                        rem_to_final >= -1.0,
                        "{label}: frame {ix} overshot final downward scroll_top by {:.2} px (frames={frames:?})",
                        -rem_to_final
                    );
                } else {
                    assert!(
                        rem_to_final <= 1.0,
                        "{label}: frame {ix} overshot final upward scroll_top by {:.2} px (frames={frames:?})",
                        rem_to_final
                    );
                }

                if let Some(y) = frame.target_top {
                    let diff = f32::from(y - target_y);
                    if direction > 0 {
                        assert!(
                            diff >= -1.0,
                            "{label}: frame {ix} overshot target heading above target_y={target_y:?}: y={y:?} (frames={frames:?})"
                        );
                    } else {
                        assert!(
                            diff <= 1.0,
                            "{label}: frame {ix} overshot target heading below target_y={target_y:?}: y={y:?} (frames={frames:?})"
                        );
                    }
                }
            }

            let first_settled_ix = frames
                .iter()
                .position(|f| !f.animating)
                .unwrap_or_else(|| panic!("{label}: missing settled frame ({frames:?})"));
            let y0 = frames[first_settled_ix].target_top.unwrap_or_else(|| {
                panic!(
                    "{label}: target heading {target_path:?} missing on first settled frame {first_settled_ix} (frames={frames:?})"
                )
            });
            assert!(
                f32::from(y0 - target_y).abs() <= 1.0,
                "{label}: first settled frame {first_settled_ix} off target: target_y={target_y:?} y0={y0:?} (frames={frames:?})"
            );

            for (ix, frame) in frames.iter().enumerate().skip(first_settled_ix + 1) {
                assert!(
                    !frame.outline_pending,
                    "{label}: outline target still pending on post-animation frame {ix} (frames={frames:?})"
                );
                let step = frame.step_px.unwrap_or(0.0);
                assert!(
                    step.abs() <= 1.0,
                    "{label}: frame {ix} moved scroll_top after animation ended by {step:.2} px (frames={frames:?})"
                );
                let y = frame.target_top.unwrap_or_else(|| {
                    panic!("{label}: target heading missing on post-animation frame {ix} (frames={frames:?})")
                });
                assert!(
                    f32::from(y - target_y).abs() <= 1.0 && f32::from(y - y0).abs() <= 1.0,
                    "{label}: frame {ix} moved target heading after animation ended: target_y={target_y:?} y0={y0:?} y={y:?} (frames={frames:?})"
                );
            }

            let last_y = frames
                .last()
                .and_then(|f| f.target_top)
                .unwrap_or_else(|| panic!("{label}: target heading missing on last frame ({frames:?})"));
            assert!(
                f32::from(last_y - target_y).abs() <= 1.0,
                "{label}: last frame missed target: target_y={target_y:?} last={last_y:?} (frames={frames:?})"
            );
        });
    }

    #[test]
    #[cfg(feature = "shot")]
    fn outline_jump_far_below_in_long_list_is_monotonic_and_lands_once() {
        for (cjk, label) in [
            (false, "far below ASCII underestimate"),
            (true, "far below CJK overestimate"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, mut vcx) = open_outline_test_editor(&mut cx, outline_long_list_note(cjk), false);
            let target = vcx.update(|_, cx| find_heading_path(ed.read(cx), "Section 10 Heading"));
            jump_outline_and_check_frames(&mut vcx, &ed, &target, 1, true, label);
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn outline_jump_far_above_in_long_list_is_monotonic_and_lands_once() {
        for (cjk, label) in [
            (true, "far above CJK overestimate"),
            (false, "far above ASCII underestimate"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, mut vcx) = open_outline_test_editor(&mut cx, outline_long_list_note(cjk), false);
            let (start_path, target) = vcx.update(|_, cx| {
                let e = ed.read(cx);
                (
                    find_heading_path(e, "Section 12 Heading"),
                    find_heading_path(e, "Section 02 Heading"),
                )
            });
            vcx.update(|_, cx| {
                ed.update(cx, |e, cx| {
                    e.list.scroll_to(gpui::ListOffset {
                        item_ix: start_path.block,
                        offset_in_item: px(0.0),
                    });
                    cx.notify();
                });
            });
            vcx.run_until_parked();
            jump_outline_and_check_frames(&mut vcx, &ed, &target, -1, true, label);
        }
    }

    #[test]
    #[cfg(feature = "shot")]
    fn outline_jump_short_is_monotonic_and_lands_once() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, mut vcx) = open_outline_test_editor(&mut cx, outline_long_list_note(false), false);
        let (near_sub, sec00) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (
                find_heading_path(e, "Near Subsection"),
                find_heading_path(e, "Section 00 Heading"),
            )
        });
        jump_outline_and_check_frames(&mut vcx, &ed, &near_sub, 1, true, "short jump down");
        jump_outline_and_check_frames(&mut vcx, &ed, &sec00, -1, true, "short jump up");
    }

    #[test]
    #[cfg(feature = "shot")]
    fn outline_jump_reduce_motion_lands_on_first_frame() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, mut vcx) = open_outline_test_editor(&mut cx, outline_long_list_note(true), true);
        let (sec10, sec02) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (
                find_heading_path(e, "Section 10 Heading"),
                find_heading_path(e, "Section 02 Heading"),
            )
        });
        jump_outline_and_check_frames(&mut vcx, &ed, &sec10, 1, false, "reduce motion far below");
        jump_outline_and_check_frames(&mut vcx, &ed, &sec02, -1, false, "reduce motion far above");
    }

    #[test]
    fn sanitize_caret_snaps_mid_utf8_and_clamps_missing_paths() {
        let doc = Document::open("中ab\n\n---\n");
        let p0 = TextPath::top(0);
        // "中" is 3 bytes (0..3); byte 1 and 2 must snap down to 0.
        assert_eq!(sanitize_caret(&doc, Caret { path: p0.clone(), at: 1 }).at, 0);
        assert_eq!(sanitize_caret(&doc, Caret { path: p0.clone(), at: 2 }).at, 0);
        // Valid char boundary stays unchanged; out-of-range clamps to len.
        assert_eq!(sanitize_caret(&doc, Caret { path: p0.clone(), at: 4 }).at, 4);
        assert_eq!(sanitize_caret(&doc, Caret { path: p0.clone(), at: 99 }).at, 5);
        // Non-flat raw block clamps to 0.
        let raw = TextPath::top(1);
        assert_eq!(sanitize_caret(&doc, Caret { path: raw.clone(), at: 7 }), Caret { path: raw, at: 0 });
        // Missing block falls back to a valid text path at 0.
        let missing = TextPath::top(99);
        assert_eq!(sanitize_caret(&doc, Caret { path: missing, at: 5 }), Caret { path: p0, at: 0 });
    }

    #[test]
    fn byte_to_utf16_handles_cjk_and_emoji() {
        use marklore_core::utf16::byte_to_utf16;
        let cjk = "中文"; // 3-byte chars: 0..3, 3..6
        assert_eq!(byte_to_utf16(cjk, 4), 1);

        let emoji = "a🎉b"; // 'a' 0..1, '🎉' 1..5 (2 UTF-16 units), 'b' 5..6
        assert_eq!(byte_to_utf16(emoji, 4), 1);
        assert_eq!(byte_to_utf16(emoji, 5), 3);
    }

    #[test]
    fn reloaded_and_nav_caret_clamp_mid_cjk_and_emoji() {
        let p0 = TextPath::top(0);
        let prev = Caret { path: p0.clone(), at: 4 };

        let doc_cjk = Document::open("中文字符\n");
        let reloaded_cjk = resolve_reloaded_caret(&doc_cjk, &prev);
        assert_eq!(reloaded_cjk, Caret { path: p0.clone(), at: 3 });

        let doc_emoji = Document::open("ab🎉cd\n");
        let reloaded_emoji = resolve_reloaded_caret(&doc_emoji, &prev);
        assert_eq!(reloaded_emoji, Caret { path: p0.clone(), at: 2 });

        let nav_anchor = crate::history::NavAnchor {
            block: 0,
            in_source: false,
            offset_y: 0.0,
            caret_path: Some(p0.clone()),
            caret_at: 4,
            target_id: None,
        };
        assert_eq!(resolve_nav_caret(&doc_cjk, &nav_anchor), Some(Caret { path: p0.clone(), at: 3 }));
        assert_eq!(resolve_nav_caret(&doc_emoji, &nav_anchor), Some(Caret { path: p0.clone(), at: 2 }));

        let doc_mix = Document::open("😀世界\n");
        assert_eq!(sanitize_caret(&doc_mix, Caret { path: p0.clone(), at: 2 }), Caret { path: p0.clone(), at: 0 });
        assert_eq!(sanitize_caret(&doc_mix, Caret { path: p0.clone(), at: 5 }), Caret { path: p0, at: 4 });
    }

    #[test]
    fn clamp_scroll_offset_handles_empty_index_and_source_counts() {
        assert_eq!(clamp_scroll_offset(10, 12.0, 0), None);
        // Folder index view with 50 slots preserves slot 37 + offset_y (even when doc.blocks.len() == 2).
        assert_eq!(clamp_scroll_offset(37, 51.25, 50), Some(off(37, 51.25)));
        // Out-of-range slot or source line clamps to item_count - 1.
        assert_eq!(clamp_scroll_offset(80, 14.0, 50), Some(off(49, 14.0)));
        assert_eq!(clamp_scroll_offset(150, 8.5, 120), Some(off(119, 8.5)));
    }

    #[test]
    fn index_slots_ready_waits_for_initialized_non_loading_slots() {
        use crate::indexview::{FolderInfo, IndexSlot, IndexViewState, LoadStatus};
        use std::path::PathBuf;

        let mut ix = IndexViewState::new();
        assert!(!index_slots_ready(&ix));

        ix.list_initialized = true;
        ix.list_rev = ix.slots_rev;
        let mut loading = FolderInfo::new(PathBuf::from("dir"));
        loading.status = LoadStatus::Loading;
        loading.has_presented = false;
        ix.folder = Some(loading);
        ix.slots = vec![IndexSlot::Loading];
        assert!(!index_slots_ready(&ix));

        ix.slots = vec![IndexSlot::RunFooter {
            run_idx: 0,
            is_edit: true,
            block_ix: None,
        }];
        assert!(!index_slots_ready(&ix));

        if let Some(f) = &mut ix.folder {
            f.status = LoadStatus::Ready;
            f.has_presented = true;
        }
        assert!(index_slots_ready(&ix));

        ix.mark_dirty();
        assert!(!index_slots_ready(&ix));

        ix.list_rev = ix.slots_rev;
        if let Some(f) = &mut ix.folder {
            f.status = LoadStatus::Error;
            f.has_presented = true;
        }
        assert!(index_slots_ready(&ix));
    }

    #[test]
    fn read_mode_undo_guard_allows_edit_to_read_and_blocks_readonly_views() {
        assert!(can_undo_or_redo(false, true, true, false, false, false, false, false, false));
        assert!(can_undo_or_redo(false, true, true, false, false, false, false, true, false));
        assert!(!can_undo_or_redo(false, true, true, true, false, false, false, false, false));
        assert!(!can_undo_or_redo(true, true, true, true, false, false, false, false, false));
        assert!(!can_undo_or_redo(false, true, false, false, false, false, false, false, false));
        assert!(!can_undo_or_redo(false, true, false, false, true, false, false, true, false));
        assert!(!can_undo_or_redo(false, true, true, false, false, true, true, true, false));
        assert!(can_undo_or_redo(false, false, true, false, false, true, false, false, false));
        assert!(!can_undo_or_redo(false, true, true, false, false, false, false, false, true));
    }

    #[test]
    fn resolve_library_root_refreshes_on_cross_library_outside_and_nested_moves() {
        let lib_a = PathBuf::from("C:/vault/LibA");
        let lib_a_nested = PathBuf::from("C:/vault/LibA/Sub");
        let lib_b = PathBuf::from("C:/vault/LibB");
        let roots = vec![lib_a.clone(), lib_a_nested.clone(), lib_b.clone()];

        assert_eq!(
            resolve_library_root_for_path(Path::new("C:/vault/LibB/moved.md"), Some(&roots), Some(&lib_a)),
            Some(lib_b.clone())
        );
        assert_eq!(
            resolve_library_root_for_path(Path::new("C:/vault/Outside/moved.md"), Some(&roots), Some(&lib_a)),
            None
        );
        assert_eq!(
            resolve_library_root_for_path(Path::new("C:/vault/LibA/Sub/child.md"), Some(&roots), Some(&lib_b)),
            Some(lib_a_nested.clone())
        );
        assert_eq!(
            resolve_library_root_for_path(Path::new("C:/vault/LibA/keep.md"), None, Some(&lib_a)),
            Some(lib_a.clone())
        );
        assert_eq!(
            resolve_library_root_for_path(Path::new("C:/vault/LibB/moved.md"), None, Some(&lib_a)),
            None
        );
        if cfg!(windows) {
            assert_eq!(
                resolve_library_root_for_path(Path::new("c:\\vault\\libb\\moved.md"), Some(&roots), Some(&lib_a)),
                Some(lib_b)
            );
        }
    }

    #[test]
    fn moved_note_save_succeeds_after_library_root_refresh() {
        let base = std::env::temp_dir().join(format!("marklore-move-save-{}", std::process::id()));
        let lib_a = base.join("LibA");
        let lib_b = base.join("LibB");
        let backups = base.join("backups");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&lib_a).unwrap();
        std::fs::create_dir_all(&lib_b).unwrap();
        std::fs::create_dir_all(&backups).unwrap();

        let src = lib_a.join("moved.md");
        let dest = lib_b.join("moved.md");
        std::fs::write(&src, "# Moved\n\ninitial\n").unwrap();
        std::fs::rename(&src, &dest).unwrap();

        let stale = marklore_core::library::save_note_with_identity(
            Some(&lib_a),
            &dest,
            "# Moved\n\ninitial\n",
            "# Moved\n\nupdated\n",
            &backups,
        );
        assert!(stale.is_err(), "stale library_root must reject save outside root");

        let refreshed = resolve_library_root_for_path(
            &dest,
            Some(&[lib_a.clone(), lib_b.clone()]),
            Some(&lib_a),
        );
        assert_eq!(refreshed, Some(lib_b));

        let saved = marklore_core::library::save_note_with_identity(
            refreshed.as_deref(),
            &dest,
            "# Moved\n\ninitial\n",
            "# Moved\n\nupdated\n",
            &backups,
        );
        assert!(saved.is_ok(), "refreshed library_root must save: {saved:?}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "# Moved\n\nupdated\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_library_root_tracks_root_add_nest_and_remove() {
        let outer = PathBuf::from("C:/vault");
        let inner = PathBuf::from("C:/vault/sub");
        let note = Path::new("C:/vault/sub/a.md");
        let outside = Path::new("C:/other/b.md");

        assert_eq!(resolve_library_root_for_path(note, Some(&[]), None), None);
        assert_eq!(resolve_library_root_for_path(note, Some(std::slice::from_ref(&outer)), None), Some(outer.clone()));
        assert_eq!(resolve_library_root_for_path(outside, Some(std::slice::from_ref(&outer)), None), None);
        let nested = vec![outer.clone(), inner.clone()];
        assert_eq!(resolve_library_root_for_path(note, Some(&nested), Some(&outer)), Some(inner.clone()));
        assert_eq!(resolve_library_root_for_path(note, Some(std::slice::from_ref(&outer)), Some(&inner)), Some(outer.clone()));
        assert_eq!(resolve_library_root_for_path(note, Some(&[]), Some(&outer)), None);
        if cfg!(windows) {
            let verbatim = PathBuf::from(r"\\?\C:\vault");
            assert_eq!(
                resolve_library_root_for_path(Path::new(r"C:\vault\sub\a.md"), Some(std::slice::from_ref(&verbatim)), None),
                Some(verbatim)
            );
        }
    }
}
